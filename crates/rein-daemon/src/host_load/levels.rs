//! Turning raw samples into load levels, with hysteresis (ADR-140).
//!
//! Pure: no clock and no system calls, so every threshold is a test.
//!
//! A level is entered at its threshold and left only well past it, and a
//! change must hold for a few samples in a row, so a reading that hovers at a
//! threshold, or one spike, never makes the warning come and go.

use chrono::{DateTime, Utc};
use rein_protocol::{LoadEpisodes, LoadKind, LoadLevel};

const GIB: u64 = 1024 * 1024 * 1024;

/// Memory is getting short below this share of the total, or below
/// [`MEMORY_ELEVATED_CAP`], whichever is less.
pub(crate) const MEMORY_ELEVATED_SHARE: f64 = 0.10;
/// A machine with plenty of memory is short at a few gigabytes, not at a
/// tenth of what it has.
pub(crate) const MEMORY_ELEVATED_CAP: u64 = 3 * GIB;
/// Memory is nearly out below this share, or [`MEMORY_SEVERE_CAP`].
pub(crate) const MEMORY_SEVERE_SHARE: f64 = 0.05;
pub(crate) const MEMORY_SEVERE_CAP: u64 = GIB;
/// Disk space is getting short below this share of the volume, or
/// [`DISK_ELEVATED_CAP`].
pub(crate) const DISK_ELEVATED_SHARE: f64 = 0.10;
pub(crate) const DISK_ELEVATED_CAP: u64 = 10 * GIB;
/// Disk space is nearly out below this share, or [`DISK_SEVERE_CAP`].
pub(crate) const DISK_SEVERE_SHARE: f64 = 0.03;
pub(crate) const DISK_SEVERE_CAP: u64 = 2 * GIB;
/// A "below" level is left only once the reading is this much above its
/// threshold.
pub(crate) const BELOW_EXIT_MARGIN: f64 = 1.25;
/// The one-minute load average per core at which work waits for a CPU.
pub(crate) const CPU_ELEVATED_LOAD: f64 = 1.5;
pub(crate) const CPU_SEVERE_LOAD: f64 = 3.0;
/// An "above" level is left only once the reading falls below this share of
/// its threshold.
pub(crate) const ABOVE_EXIT_RATIO: f64 = 0.75;
/// Load counts as overload only while the CPUs are nearly all busy: the
/// load average also counts processes waiting for the disk.
pub(crate) const CPU_BUSY_IDLE: f64 = 0.10;
/// ... and stops counting once this much is idle again.
pub(crate) const CPU_BUSY_EXIT_IDLE: f64 = 0.25;
/// Samples in a row a worse level must hold before it is reported.
pub(crate) const RISE_SAMPLES: u32 = 2;
/// Samples in a row a better level must hold before it is reported.
pub(crate) const FALL_SAMPLES: u32 = 3;

/// One volume rein uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Volume {
    pub free: u64,
    pub total: u64,
}

/// What the machine looks like now. `None` is a reading the platform could
/// not take; its level stays where it was.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Sample {
    pub memory_available: Option<u64>,
    pub memory_total: Option<u64>,
    /// The platform's own memory-pressure verdict, where it has one instead
    /// of an available figure (macOS).
    pub memory_verdict: Option<LoadLevel>,
    /// Every distinct volume rein keeps data or projects on.
    pub volumes: Vec<Volume>,
    /// The CPU cores work here can use, a quota counted in.
    pub cores: Option<f64>,
    /// The one-minute load average divided by the number of cores.
    pub load_per_core: Option<f64>,
    /// The share of CPU time idle since the last sample.
    pub cpu_idle: Option<f64>,
}

/// The level `value` (smaller is worse) grades to, given the level it held.
fn below(previous: LoadLevel, value: u64, elevated: u64, severe: u64) -> LoadLevel {
    let limit = |level: LoadLevel, threshold: u64| {
        if previous >= level {
            (threshold as f64 * BELOW_EXIT_MARGIN) as u64
        } else {
            threshold
        }
    };
    if value < limit(LoadLevel::Severe, severe) {
        LoadLevel::Severe
    } else if value < limit(LoadLevel::Elevated, elevated) {
        LoadLevel::Elevated
    } else {
        LoadLevel::None
    }
}

/// The level `value` (larger is worse) grades to, given the level it held.
fn above(previous: LoadLevel, value: f64, elevated: f64, severe: f64) -> LoadLevel {
    let limit = |level: LoadLevel, threshold: f64| {
        if previous >= level {
            threshold * ABOVE_EXIT_RATIO
        } else {
            threshold
        }
    };
    if value >= limit(LoadLevel::Severe, severe) {
        LoadLevel::Severe
    } else if value >= limit(LoadLevel::Elevated, elevated) {
        LoadLevel::Elevated
    } else {
        LoadLevel::None
    }
}

/// The lesser of a share of `total` and a fixed cap.
fn share_or_cap(total: u64, share: f64, cap: u64) -> u64 {
    ((total as f64 * share) as u64).min(cap)
}

/// Memory's level for this sample, before the dwell.
pub(crate) fn memory_grade(previous: LoadLevel, sample: &Sample) -> Option<LoadLevel> {
    if let (Some(available), Some(total)) = (sample.memory_available, sample.memory_total)
        && total > 0
    {
        return Some(below(
            previous,
            available,
            share_or_cap(total, MEMORY_ELEVATED_SHARE, MEMORY_ELEVATED_CAP),
            share_or_cap(total, MEMORY_SEVERE_SHARE, MEMORY_SEVERE_CAP),
        ));
    }
    sample.memory_verdict
}

/// Disk's level: the worst of the volumes rein uses.
pub(crate) fn disk_grade(previous: LoadLevel, sample: &Sample) -> Option<LoadLevel> {
    worst_volume(previous, sample).map(|(level, _)| level)
}

/// The volume that earns disk its level, with that level: the worst graded,
/// and of those the one nearest its own warning line (free space over the
/// space at which it warns). Its figures are the ones shown, so a warning
/// never quotes a healthy volume's free space.
pub(crate) fn worst_volume(previous: LoadLevel, sample: &Sample) -> Option<(LoadLevel, Volume)> {
    sample
        .volumes
        .iter()
        .filter(|volume| volume.total > 0)
        .map(|volume| {
            let elevated = share_or_cap(volume.total, DISK_ELEVATED_SHARE, DISK_ELEVATED_CAP);
            let level = below(
                previous,
                volume.free,
                elevated,
                share_or_cap(volume.total, DISK_SEVERE_SHARE, DISK_SEVERE_CAP),
            );
            (level, *volume, elevated.max(1))
        })
        .max_by(|(left, a, a_line), (right, b, b_line)| {
            // a.free / a_line against b.free / b_line, without rounding.
            let a_ratio = u128::from(a.free) * u128::from(*b_line);
            let b_ratio = u128::from(b.free) * u128::from(*a_line);
            left.cmp(right).then(b_ratio.cmp(&a_ratio))
        })
        .map(|(level, volume, _)| (level, volume))
}

/// CPU's level: load per core, while the CPUs are nearly all busy.
pub(crate) fn cpu_grade(previous: LoadLevel, sample: &Sample) -> Option<LoadLevel> {
    let load = sample.load_per_core?;
    let level = above(previous, load, CPU_ELEVATED_LOAD, CPU_SEVERE_LOAD);
    let Some(idle) = sample.cpu_idle else {
        return Some(level);
    };
    let busy_below = if previous > LoadLevel::None {
        CPU_BUSY_EXIT_IDLE
    } else {
        CPU_BUSY_IDLE
    };
    Some(if idle < busy_below {
        level
    } else {
        LoadLevel::None
    })
}

/// The levels a change can move to, by index (`None`, `Elevated`, `Severe`).
const LEVELS: [LoadLevel; 3] = [LoadLevel::None, LoadLevel::Elevated, LoadLevel::Severe];

/// One kind's reported level and the run of samples behind it.
///
/// Each threshold keeps its own count, so readings that alternate between
/// two grades still count for the threshold both of them cross: samples
/// that go elevated, severe, elevated, severe are all "at least elevated",
/// and raise the warning to elevated even though neither grade held twice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Track {
    level: LoadLevel,
    since: Option<DateTime<Utc>>,
    /// Samples in a row graded at least each level.
    at_least: [u32; 3],
    /// Samples in a row graded at most each level.
    at_most: [u32; 3],
}

impl Track {
    /// Takes one sample's grade; returns whether the reported level changed.
    fn step(&mut self, grade: Option<LoadLevel>, now: DateTime<Utc>) -> bool {
        let Some(grade) = grade else {
            // Unreadable this time: keep what was reported, and start the
            // counts again when it reads.
            self.at_least = [0; 3];
            self.at_most = [0; 3];
            return false;
        };
        for (index, level) in LEVELS.iter().enumerate() {
            self.at_least[index] = if grade >= *level {
                self.at_least[index] + 1
            } else {
                0
            };
            self.at_most[index] = if grade <= *level {
                self.at_most[index] + 1
            } else {
                0
            };
        }
        // The worst level held long enough, else the best one recovered to.
        let rise = LEVELS
            .iter()
            .enumerate()
            .rev()
            .find(|(index, level)| **level > self.level && self.at_least[*index] >= RISE_SAMPLES)
            .map(|(_, level)| *level);
        let next = rise.or_else(|| {
            LEVELS
                .iter()
                .enumerate()
                .find(|(index, level)| **level < self.level && self.at_most[*index] >= FALL_SAMPLES)
                .map(|(_, level)| *level)
        });
        let Some(next) = next else {
            return false;
        };
        if self.level == LoadLevel::None {
            self.since = Some(now);
        } else if next == LoadLevel::None {
            self.since = None;
        }
        self.level = next;
        true
    }
}

/// Every kind's level, carried from one sample to the next.
#[derive(Clone, Debug, Default)]
pub(crate) struct Grader {
    memory: Track,
    disk: Track,
    cpu: Track,
}

impl Grader {
    fn track(&self, kind: LoadKind) -> &Track {
        match kind {
            LoadKind::Memory => &self.memory,
            LoadKind::Disk => &self.disk,
            LoadKind::Cpu => &self.cpu,
        }
    }

    /// `kind`'s reported level.
    pub(crate) fn level(&self, kind: LoadKind) -> LoadLevel {
        self.track(kind).level
    }

    /// When each kind's current problem began.
    pub(crate) fn episodes(&self) -> LoadEpisodes {
        let mut episodes = LoadEpisodes::default();
        for kind in LoadKind::ALL {
            episodes.set(kind, self.track(kind).since);
        }
        episodes
    }

    /// The volume whose free space the disk warning quotes now.
    ///
    /// None while a warning clears: with every volume graded fine again, no
    /// volume earns the warning, and the nearest to its own line may be a
    /// different one from the volume that warned, so quoting it would switch
    /// the figure to an unrelated disk.
    pub(crate) fn shown_volume(&self, sample: &Sample) -> Option<Volume> {
        worst_volume(self.disk.level, sample)
            .filter(|(level, _)| *level > LoadLevel::None)
            .map(|(_, volume)| volume)
    }

    /// Takes one sample; returns whether any reported level changed.
    pub(crate) fn step(&mut self, sample: &Sample, now: DateTime<Utc>) -> bool {
        let memory = memory_grade(self.memory.level, sample);
        let disk = disk_grade(self.disk.level, sample);
        let cpu = cpu_grade(self.cpu.level, sample);
        // Each kind steps whatever the others did.
        let memory = self.memory.step(memory, now);
        let disk = self.disk.step(disk, now);
        let cpu = self.cpu.step(cpu, now);
        memory || disk || cpu
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn at(second: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + second, 0).expect("time")
    }

    fn memory(available: u64, total: u64) -> Sample {
        Sample {
            memory_available: Some(available),
            memory_total: Some(total),
            ..Sample::default()
        }
    }

    #[test]
    fn memory_thresholds_are_a_share_capped_in_bytes() {
        // 16 GiB: a tenth is 1.6 GiB (below the 3 GiB cap), a twentieth 0.8 GiB.
        let total = 16 * GIB;
        let grade = |available| memory_grade(LoadLevel::None, &memory(available, total));
        assert_eq!(grade(2 * GIB), Some(LoadLevel::None));
        assert_eq!(grade(1500 * MIB), Some(LoadLevel::Elevated));
        assert_eq!(grade(700 * MIB), Some(LoadLevel::Severe));
        // 128 GiB: the caps apply, so 5 GiB free is fine and 2 GiB is short.
        let big = |available| memory_grade(LoadLevel::None, &memory(available, 128 * GIB));
        assert_eq!(big(5 * GIB), Some(LoadLevel::None));
        assert_eq!(big(2 * GIB), Some(LoadLevel::Elevated));
        assert_eq!(big(900 * MIB), Some(LoadLevel::Severe));
    }

    #[test]
    fn a_level_is_left_only_well_past_its_threshold() {
        let total = 16 * GIB;
        // Entered below 1.6 GiB; left only above 2 GiB.
        let held = |available| memory_grade(LoadLevel::Elevated, &memory(available, total));
        assert_eq!(held(1700 * MIB), Some(LoadLevel::Elevated));
        assert_eq!(held(2100 * MIB), Some(LoadLevel::None));
        // Severe holds up to 1 GiB (0.8 × 1.25) once entered.
        let severe = |available| memory_grade(LoadLevel::Severe, &memory(available, total));
        assert_eq!(severe(900 * MIB), Some(LoadLevel::Severe));
        assert_eq!(severe(1100 * MIB), Some(LoadLevel::Elevated));
    }

    #[test]
    fn the_platform_verdict_stands_in_for_an_available_figure() {
        let sample = Sample {
            memory_verdict: Some(LoadLevel::Severe),
            ..Sample::default()
        };
        assert_eq!(
            memory_grade(LoadLevel::None, &sample),
            Some(LoadLevel::Severe)
        );
        assert_eq!(memory_grade(LoadLevel::None, &Sample::default()), None);
    }

    #[test]
    fn disk_is_graded_by_its_fullest_volume() {
        let sample = Sample {
            volumes: vec![
                Volume {
                    free: 400 * GIB,
                    total: 1000 * GIB,
                },
                // 1.5 GiB free of 100 GiB: under 2 GiB.
                Volume {
                    free: 1536 * MIB,
                    total: 100 * GIB,
                },
            ],
            ..Sample::default()
        };
        assert_eq!(
            disk_grade(LoadLevel::None, &sample),
            Some(LoadLevel::Severe)
        );
        let roomy = Sample {
            volumes: vec![Volume {
                free: 50 * GIB,
                total: 1000 * GIB,
            }],
            ..Sample::default()
        };
        // 50 GiB of 1 TB: 5 % but over the 10 GiB cap.
        assert_eq!(disk_grade(LoadLevel::None, &roomy), Some(LoadLevel::None));
        // 8 GiB of 1 TB: elevated.
        let tight = Sample {
            volumes: vec![Volume {
                free: 8 * GIB,
                total: 1000 * GIB,
            }],
            ..Sample::default()
        };
        assert_eq!(
            disk_grade(LoadLevel::None, &tight),
            Some(LoadLevel::Elevated)
        );
        assert_eq!(disk_grade(LoadLevel::None, &Sample::default()), None);
    }

    #[test]
    fn load_counts_only_while_the_cpus_are_busy() {
        let sample = |load, idle| Sample {
            load_per_core: Some(load),
            cpu_idle: idle,
            ..Sample::default()
        };
        assert_eq!(
            cpu_grade(LoadLevel::None, &sample(2.0, Some(0.02))),
            Some(LoadLevel::Elevated)
        );
        assert_eq!(
            cpu_grade(LoadLevel::None, &sample(3.5, Some(0.02))),
            Some(LoadLevel::Severe)
        );
        // Plenty idle: the load is processes waiting on the disk, not a CPU.
        assert_eq!(
            cpu_grade(LoadLevel::None, &sample(3.5, Some(0.40))),
            Some(LoadLevel::None)
        );
        // Once overloaded, 15 % idle still counts as busy.
        assert_eq!(
            cpu_grade(LoadLevel::Elevated, &sample(1.3, Some(0.15))),
            Some(LoadLevel::Elevated)
        );
        // Below three quarters of the threshold, it is over.
        assert_eq!(
            cpu_grade(LoadLevel::Elevated, &sample(1.0, Some(0.02))),
            Some(LoadLevel::None)
        );
        // No idle figure (macOS): load alone decides.
        assert_eq!(
            cpu_grade(LoadLevel::None, &sample(1.6, None)),
            Some(LoadLevel::Elevated)
        );
        assert_eq!(cpu_grade(LoadLevel::None, &Sample::default()), None);
    }

    #[test]
    fn a_change_must_hold_before_it_is_reported() {
        let total = 16 * GIB;
        let short = memory(500 * MIB, total);
        let fine = memory(8 * GIB, total);
        let mut grader = Grader::default();
        // One spike says nothing.
        assert!(!grader.step(&short, at(0)));
        assert!(!grader.step(&fine, at(5)));
        assert_eq!(grader.level(LoadKind::Memory), LoadLevel::None);
        // Two in a row report it, and the episode starts then.
        assert!(!grader.step(&short, at(10)));
        assert!(grader.step(&short, at(15)));
        assert_eq!(grader.level(LoadKind::Memory), LoadLevel::Severe);
        assert_eq!(grader.episodes().memory, Some(at(15)));
        // Clearing takes three samples in a row.
        assert!(!grader.step(&fine, at(20)));
        assert!(!grader.step(&fine, at(25)));
        assert!(grader.step(&fine, at(30)));
        assert_eq!(grader.level(LoadKind::Memory), LoadLevel::None);
        assert_eq!(grader.episodes().memory, None);
    }

    #[test]
    fn a_reading_that_hovers_at_a_threshold_does_not_flap() {
        let total = 16 * GIB;
        let mut grader = Grader::default();
        let mut changes = 0;
        // Around the 1.6 GiB entry: 1.55, 1.65, 1.55, ... GiB for a minute.
        for step in 0..24 {
            let available = if step % 2 == 0 {
                1587 * MIB
            } else {
                1690 * MIB
            };
            if grader.step(&memory(available, total), at(step * 5)) {
                changes += 1;
            }
        }
        // It never held twice in a row below the entry, so it never entered.
        assert_eq!(changes, 0);
        // Entered, then hovering just above the entry stays in.
        grader.step(&memory(1500 * MIB, total), at(200));
        assert!(grader.step(&memory(1500 * MIB, total), at(205)));
        for step in 0..24 {
            let available = if step % 2 == 0 {
                1650 * MIB
            } else {
                1900 * MIB
            };
            assert!(!grader.step(&memory(available, total), at(210 + step * 5)));
        }
        assert_eq!(grader.level(LoadKind::Memory), LoadLevel::Elevated);
    }

    #[test]
    fn elevated_to_severe_is_the_same_episode() {
        let total = 16 * GIB;
        let mut grader = Grader::default();
        grader.step(&memory(1500 * MIB, total), at(0));
        grader.step(&memory(1500 * MIB, total), at(5));
        assert_eq!(grader.episodes().memory, Some(at(5)));
        grader.step(&memory(500 * MIB, total), at(10));
        assert!(grader.step(&memory(500 * MIB, total), at(15)));
        assert_eq!(grader.level(LoadKind::Memory), LoadLevel::Severe);
        assert_eq!(grader.episodes().memory, Some(at(5)));
    }

    #[test]
    fn readings_that_alternate_between_two_grades_raise_the_lesser() {
        // 16 GiB: 900 MiB is elevated (under 1.6 GiB, over 0.8 GiB) and
        // 700 MiB severe. Neither grade holds twice, but every reading is at
        // least elevated.
        let total = 16 * GIB;
        let mut grader = Grader::default();
        let mut raised_at = None;
        for step in 0..12 {
            let available = if step % 2 == 0 { 700 * MIB } else { 900 * MIB };
            if grader.step(&memory(available, total), at(step * 5)) && raised_at.is_none() {
                raised_at = Some(step);
            }
        }
        assert_eq!(raised_at, Some(1), "raised on the second reading");
        assert_eq!(grader.level(LoadKind::Memory), LoadLevel::Elevated);
        // Two severe readings in a row then take it to severe.
        grader.step(&memory(700 * MIB, total), at(100));
        assert!(grader.step(&memory(700 * MIB, total), at(105)));
        assert_eq!(grader.level(LoadKind::Memory), LoadLevel::Severe);
        // And alternating fine and elevated readings bring severe down to
        // elevated (all at most elevated), never to calm.
        for step in 0..6 {
            let available = if step % 2 == 0 { 8 * GIB } else { 1500 * MIB };
            grader.step(&memory(available, total), at(110 + step * 5));
        }
        assert_eq!(grader.level(LoadKind::Memory), LoadLevel::Elevated);
    }

    #[test]
    fn the_volume_shown_is_the_one_that_earned_the_warning() {
        // A small volume with a quarter free is fine; a 1 TiB one with 8 GiB
        // free is short. The warning quotes the large one's 8 GiB, not the
        // small one's 1 GiB.
        let sample = Sample {
            volumes: vec![
                Volume {
                    free: GIB,
                    total: 4 * GIB,
                },
                Volume {
                    free: 8 * GIB,
                    total: 1024 * GIB,
                },
            ],
            ..Sample::default()
        };
        assert_eq!(
            worst_volume(LoadLevel::None, &sample),
            Some((
                LoadLevel::Elevated,
                Volume {
                    free: 8 * GIB,
                    total: 1024 * GIB,
                }
            ))
        );
        // Two volumes at the same level: the one with less free space.
        let tie = Sample {
            volumes: vec![
                Volume {
                    free: 9 * GIB,
                    total: 1024 * GIB,
                },
                Volume {
                    free: 5 * GIB,
                    total: 512 * GIB,
                },
            ],
            ..Sample::default()
        };
        assert_eq!(
            worst_volume(LoadLevel::None, &tie).map(|(_, volume)| volume.free),
            Some(5 * GIB)
        );
        assert_eq!(worst_volume(LoadLevel::None, &Sample::default()), None);
    }

    #[test]
    fn a_clearing_disk_warning_never_quotes_another_volume() {
        // A 4 GiB volume with 1 GiB free is fine; a 1 TiB one with 8 GiB free
        // is short, and the warning quotes it.
        let disks = |large_free| Sample {
            volumes: vec![
                Volume {
                    free: GIB,
                    total: 4 * GIB,
                },
                Volume {
                    free: large_free,
                    total: 1024 * GIB,
                },
            ],
            ..Sample::default()
        };
        let mut grader = Grader::default();
        for step in 0..RISE_SAMPLES {
            grader.step(&disks(8 * GIB), at(i64::from(step) * 5));
        }
        assert_eq!(grader.level(LoadKind::Disk), LoadLevel::Elevated);
        assert_eq!(
            grader
                .shown_volume(&disks(8 * GIB))
                .map(|volume| volume.free),
            Some(8 * GIB)
        );
        // It recovers to 40 GiB free: every volume grades fine, and the
        // warning holds for a few samples before it clears. Meanwhile the
        // small volume is the nearer to its own line, but it never warned,
        // so its 1 GiB is not quoted; nor is the large one, now healthy.
        let recovered = disks(40 * GIB);
        for step in 1..FALL_SAMPLES {
            assert!(!grader.step(&recovered, at(100 + i64::from(step) * 5)));
            assert_eq!(grader.level(LoadKind::Disk), LoadLevel::Elevated);
            assert_eq!(grader.shown_volume(&recovered), None);
        }
        assert!(grader.step(&recovered, at(200)));
        assert_eq!(grader.level(LoadKind::Disk), LoadLevel::None);
    }

    #[test]
    fn an_unreadable_kind_keeps_its_level() {
        let mut grader = Grader::default();
        let total = 16 * GIB;
        grader.step(&memory(500 * MIB, total), at(0));
        grader.step(&memory(500 * MIB, total), at(5));
        for step in 2..10 {
            assert!(!grader.step(&Sample::default(), at(step * 5)));
        }
        assert_eq!(grader.level(LoadKind::Memory), LoadLevel::Severe);
    }
}
