//! This machine's load warnings (ADR-140).
//!
//! A sampler reads the machine every [`SAMPLE_INTERVAL`]: available memory,
//! free disk on the volumes rein keeps data and projects on, and CPU load
//! per core. [`levels`] grades each with hysteresis. While memory or CPU is
//! short it also reads the process table and sums each live thread's harness
//! tree ([`agents`]), so the warning can name the heaviest agents.
//!
//! `Hello` reads the current state, and each connection forwards a change
//! as `HostLoadChanged` on the `hosts` topic. A change of
//! level is sent at once; a change only in the figures or the agents named
//! waits at least [`DETAIL_GAP`] after the last one, so a loaded machine
//! does not stream updates.

pub(crate) mod agents;
pub(crate) mod kill;
pub(crate) mod levels;
pub(crate) mod system;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rein_protocol::{HostLoad, LoadKind, LoadLevel, LoadMeasure, MachineCapacity};
use tokio::sync::broadcast;

use self::agents::{CpuMemory, Proc, Root};
use self::levels::{Grader, Sample};

/// How often the machine is read.
pub(crate) const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
/// How long one read may take (a stuck network volume) before that sample
/// is skipped.
const SAMPLE_DEADLINE: Duration = Duration::from_secs(10);
/// How often the list of volumes (the data folder and every project) is
/// read again.
const PATHS_REFRESH: Duration = Duration::from_secs(60);
/// The least time between two updates that change no level.
pub(crate) const DETAIL_GAP: Duration = Duration::from_secs(30);
/// The most volumes checked, so a machine with hundreds of projects does
/// not stat them all every few seconds.
const MAX_PATHS: usize = 32;

/// This daemon run's part of every agent id. A thread's session generations
/// start again after a restart, so the run is what keeps an id from an older
/// run from naming a later agent.
static AGENT_RUN: std::sync::LazyLock<u64> = std::sync::LazyLock::new(rand::random);

/// The [`rein_protocol::LoadAgent::agent_id`] of a thread's session
/// `generation` on this daemon run: one agent, never the one after it.
pub(crate) fn agent_id(generation: u64) -> String {
    format!("{:016x}.{generation}", *AGENT_RUN)
}

/// The live threads' harness processes.
#[async_trait]
pub(crate) trait AgentSource: Send + Sync {
    /// Every live session's harness process, with its thread.
    async fn live_agents(&self) -> Vec<Root>;
}

/// Where rein keeps data and projects.
#[async_trait]
pub(crate) trait VolumeSource: Send + Sync {
    /// Folders whose volumes count: the data folder, the managed projects
    /// folder and every project.
    async fn paths(&self) -> Vec<PathBuf>;
}

/// Reads the machine; the real one is [`system`], tests give their own.
pub(crate) trait Probe: Send + Sync {
    fn sample(&self, paths: &[PathBuf]) -> Sample;
    fn process_table(&self) -> Option<Vec<Proc>>;
}

/// The machine this daemon runs on.
struct SystemProbe {
    reader: Mutex<system::SystemReader>,
}

impl Probe for SystemProbe {
    fn sample(&self, paths: &[PathBuf]) -> Sample {
        self.reader
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .sample(paths)
    }

    fn process_table(&self) -> Option<Vec<Proc>> {
        system::process_table()
    }
}

/// The data folder, the managed root and every registered project.
pub(crate) struct ProjectVolumes {
    /// The daemon's data folder.
    pub data_dir: PathBuf,
    /// The projects, and the folder new ones are cloned into.
    pub projects: Arc<crate::projects::ProjectService>,
}

#[async_trait]
impl VolumeSource for ProjectVolumes {
    async fn paths(&self) -> Vec<PathBuf> {
        let mut paths = vec![self.data_dir.clone(), self.projects.managed_root()];
        for project in self.projects.list().await {
            paths.push(PathBuf::from(project.path));
        }
        paths.dedup();
        paths.truncate(MAX_PATHS);
        paths
    }
}

/// The current load state and the task that keeps it current.
pub struct HostLoadService {
    current: Mutex<HostLoad>,
    /// The machine's room for work at the last sample, and when that was.
    capacity: Mutex<Option<(MachineCapacity, Instant)>>,
    changes: broadcast::Sender<HostLoad>,
    /// Whether the sampling loop is alive: set as it starts, cleared when its
    /// task ends or is aborted.
    sampling: Arc<std::sync::atomic::AtomicBool>,
}

/// Clears [`HostLoadService::sampling`] when the loop's future is dropped.
struct SamplingGuard(Arc<std::sync::atomic::AtomicBool>);

impl Drop for SamplingGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Default for HostLoadService {
    fn default() -> Self {
        Self::new()
    }
}

impl HostLoadService {
    /// A service with a calm state and no sampler yet.
    pub fn new() -> Self {
        Self {
            current: Mutex::new(HostLoad::default()),
            capacity: Mutex::new(None),
            changes: broadcast::channel(16).0,
            sampling: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// The state now, as `Hello` says it.
    pub fn current(&self) -> HostLoad {
        self.current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The state as a client is told it: also that this daemon answers
    /// `GetMachineCapacity`.
    pub(crate) fn told(load: HostLoad) -> HostLoad {
        HostLoad {
            answers_capacity: true,
            ..load
        }
    }

    /// The machine's room for work at the last sample, with its age now;
    /// `None` before the first one. Reads nothing.
    pub fn capacity(&self) -> Option<MachineCapacity> {
        let (capacity, at) = (*self
            .capacity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()))?;
        Some(MachineCapacity {
            age_ms: u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX),
            ..capacity
        })
    }

    fn note_capacity(&self, read: Option<(MachineCapacity, Instant)>) {
        *self
            .capacity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = read;
    }

    /// Whether the sampler runs now.
    pub fn is_sampling(&self) -> bool {
        self.sampling.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Every change from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<HostLoad> {
        self.changes.subscribe()
    }

    /// Samples this machine until the returned task is aborted, as the
    /// daemon's shutdown does.
    pub(crate) fn start(
        self: &Arc<Self>,
        agents: Arc<dyn AgentSource>,
        volumes: Arc<dyn VolumeSource>,
    ) -> tokio::task::JoinHandle<()> {
        let probe: Arc<dyn Probe> = Arc::new(SystemProbe {
            reader: Mutex::new(system::SystemReader::default()),
        });
        let service = Arc::clone(self);
        tokio::spawn(async move { service.run(probe, agents, volumes).await })
    }

    async fn run(
        self: Arc<Self>,
        probe: Arc<dyn Probe>,
        agents: Arc<dyn AgentSource>,
        volumes: Arc<dyn VolumeSource>,
    ) {
        self.sampling
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _guard = SamplingGuard(Arc::clone(&self.sampling));
        let mut sampler = Sampler::new(probe, agents, volumes);
        let mut ticks = tokio::time::interval(SAMPLE_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let load = sampler.tick().await;
            // A skipped sample keeps the last one, whose age then says so.
            self.note_capacity(sampler.capacity);
            if let Some(load) = load {
                self.publish(load);
            }
        }
    }

    fn publish(&self, load: HostLoad) {
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *current == load {
            return;
        }
        *current = load.clone();
        // Sent under the lock, so changes go out in the order they were made.
        let _ = self.changes.send(load);
    }
}

/// `sample` as the machine's room for work, with the levels the warnings
/// have. Whole-machine figures only.
fn capacity_of(
    sample: &Sample,
    memory: LoadLevel,
    disk: LoadLevel,
    cpu: LoadLevel,
) -> MachineCapacity {
    MachineCapacity {
        age_ms: 0,
        memory,
        disk,
        cpu,
        memory_available_bytes: sample.memory_available,
        memory_total_bytes: sample.memory_total,
        cpu_cores: sample.cores.map(|cores| cores as f32),
        cpu_load_per_core: sample.load_per_core.map(|load| load as f32),
        cpu_idle: sample.cpu_idle.map(|idle| idle as f32),
    }
}

/// One machine's sampling state from tick to tick.
pub(crate) struct Sampler {
    probe: Arc<dyn Probe>,
    agents: Arc<dyn AgentSource>,
    volumes: Arc<dyn VolumeSource>,
    paths: Vec<PathBuf>,
    paths_at: Option<Instant>,
    grader: Grader,
    /// The machine's room for work at the last sample.
    capacity: Option<(MachineCapacity, Instant)>,
    cpu: Arc<Mutex<CpuMemory>>,
    /// What was last published, and when.
    published: HostLoad,
    published_at: Option<Instant>,
    /// Set while a read that overran its deadline still runs: the next one
    /// waits for it instead of piling up blocked threads.
    stuck: Option<tokio::task::JoinHandle<()>>,
    started: Instant,
}

impl Sampler {
    pub(crate) fn new(
        probe: Arc<dyn Probe>,
        agents: Arc<dyn AgentSource>,
        volumes: Arc<dyn VolumeSource>,
    ) -> Self {
        Self {
            probe,
            agents,
            volumes,
            paths: Vec::new(),
            paths_at: None,
            grader: Grader::default(),
            capacity: None,
            cpu: Arc::new(Mutex::new(CpuMemory::default())),
            published: HostLoad::default(),
            published_at: None,
            stuck: None,
            started: Instant::now(),
        }
    }

    /// Reads the machine once; returns the state to publish, if it changed
    /// enough to send.
    pub(crate) async fn tick(&mut self) -> Option<HostLoad> {
        if let Some(stuck) = &self.stuck {
            if !stuck.is_finished() {
                return None;
            }
            self.stuck = None;
        }
        if self.paths_at.is_none_or(|at| at.elapsed() >= PATHS_REFRESH) {
            self.paths = self.volumes.paths().await;
            self.paths_at = Some(Instant::now());
        }
        let probe = Arc::clone(&self.probe);
        let paths = self.paths.clone();
        let sample = self.blocking(move || probe.sample(&paths)).await?;
        self.grader.step(&sample, chrono::Utc::now());

        let memory = self.grader.level(LoadKind::Memory);
        let cpu = self.grader.level(LoadKind::Cpu);
        let disk = self.grader.level(LoadKind::Disk);
        self.capacity = Some((capacity_of(&sample, memory, disk, cpu), Instant::now()));
        let (agents, agents_by) = if memory > LoadLevel::None || cpu > LoadLevel::None {
            self.heaviest(cpu > memory).await
        } else {
            // Rates start over the next time the table is read.
            self.cpu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
            (Vec::new(), LoadMeasure::Memory)
        };
        let load = HostLoad {
            memory,
            disk,
            cpu,
            since: self.grader.episodes(),
            memory_available_bytes: (memory > LoadLevel::None)
                .then_some(sample.memory_available)
                .flatten()
                .map(agents::round_down_coarsely),
            disk_free_bytes: (disk > LoadLevel::None)
                .then(|| self.grader.shown_volume(&sample))
                .flatten()
                .map(|volume| agents::round_down_coarsely(volume.free)),
            agents,
            agents_by,
            answers_capacity: false,
        };
        self.decide(load)
    }

    /// Whether `load` is sent now: a level change at once, anything else
    /// only [`DETAIL_GAP`] after the last update.
    fn decide(&mut self, load: HostLoad) -> Option<HostLoad> {
        if load == self.published {
            return None;
        }
        let levels_changed = LoadKind::ALL
            .iter()
            .any(|kind| load.level(*kind) != self.published.level(*kind));
        let gap_passed = self
            .published_at
            .is_none_or(|at| at.elapsed() >= DETAIL_GAP);
        if !levels_changed && !gap_passed {
            return None;
        }
        self.published = load.clone();
        self.published_at = Some(Instant::now());
        Some(load)
    }

    /// The heaviest agents now, and what they were ranked by: CPU when that
    /// is the worse shortage and a rate exists (from the second read on),
    /// else memory. Clients show the figure named, so list and rows agree.
    async fn heaviest(&mut self, cpu_worse: bool) -> (Vec<rein_protocol::LoadAgent>, LoadMeasure) {
        let roots = self.agents.live_agents().await;
        if roots.is_empty() {
            return (Vec::new(), LoadMeasure::Memory);
        }
        let probe = Arc::clone(&self.probe);
        let cpu = Arc::clone(&self.cpu);
        let now_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let usage = self
            .blocking(move || {
                let table = probe.process_table()?;
                let mut cpu = cpu.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                Some(agents::attribute(&table, &roots, &mut cpu, now_ms))
            })
            .await
            .flatten()
            .unwrap_or_default();
        let has_rate = usage.iter().any(|usage| usage.cpu_cores.is_some());
        let by = if cpu_worse && has_rate {
            LoadMeasure::Cpu
        } else {
            LoadMeasure::Memory
        };
        (agents::heaviest(&usage, by), by)
    }

    /// Runs `work` on a blocking thread, giving up on it (this tick only)
    /// after [`SAMPLE_DEADLINE`].
    async fn blocking<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let task = tokio::task::spawn_blocking(move || {
            let _ = sender.send(work());
        });
        match tokio::time::timeout(SAMPLE_DEADLINE, receiver).await {
            Ok(Ok(value)) => Some(value),
            Ok(Err(_)) => None,
            Err(_) => {
                tracing::warn!("reading this machine's load took too long; skipping a sample");
                self.stuck = Some(task);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::{HarnessKind, ThreadId};

    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;

    struct FakeProbe {
        sample: Mutex<Sample>,
        table: Mutex<Vec<Proc>>,
        table_reads: Mutex<u32>,
    }

    impl Probe for FakeProbe {
        fn sample(&self, _paths: &[PathBuf]) -> Sample {
            self.sample.lock().unwrap().clone()
        }

        fn process_table(&self) -> Option<Vec<Proc>> {
            *self.table_reads.lock().unwrap() += 1;
            Some(self.table.lock().unwrap().clone())
        }
    }

    struct FakeAgents(Vec<Root>);

    #[async_trait]
    impl AgentSource for FakeAgents {
        async fn live_agents(&self) -> Vec<Root> {
            self.0.clone()
        }
    }

    struct NoVolumes;

    #[async_trait]
    impl VolumeSource for NoVolumes {
        async fn paths(&self) -> Vec<PathBuf> {
            Vec::new()
        }
    }

    fn proc(pid: u32, ppid: u32, rss: u64) -> Proc {
        Proc {
            pid,
            ppid,
            start: 1,
            rss_bytes: rss,
            cpu_ms: 0,
        }
    }

    fn memory(available: u64) -> Sample {
        Sample {
            memory_available: Some(available),
            memory_total: Some(16 * GIB),
            ..Sample::default()
        }
    }

    fn sampler(probe: &Arc<FakeProbe>) -> Sampler {
        Sampler::new(
            Arc::clone(probe) as Arc<dyn Probe>,
            Arc::new(FakeAgents(vec![
                Root {
                    thread_id: ThreadId::new("t_small"),
                    harness: HarnessKind::Codex,
                    pid: 10,
                    agent_id: agent_id(1),
                },
                Root {
                    thread_id: ThreadId::new("t_big"),
                    harness: HarnessKind::ClaudeCode,
                    pid: 20,
                    agent_id: agent_id(1),
                },
            ])),
            Arc::new(NoVolumes),
        )
    }

    fn fake(sample: Sample) -> Arc<FakeProbe> {
        Arc::new(FakeProbe {
            sample: Mutex::new(sample),
            table: Mutex::new(vec![
                proc(10, 1, 200 * MIB),
                proc(20, 1, 3 * GIB),
                proc(21, 20, GIB),
            ]),
            table_reads: Mutex::new(0),
        })
    }

    #[tokio::test]
    async fn a_calm_machine_publishes_nothing_and_reads_no_process_table() {
        let probe = fake(memory(8 * GIB));
        let mut sampler = sampler(&probe);
        for _ in 0..10 {
            assert_eq!(sampler.tick().await, None);
        }
        assert_eq!(*probe.table_reads.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn short_memory_names_the_heaviest_agents_with_their_whole_tree() {
        let probe = fake(memory(500 * MIB));
        let mut sampler = sampler(&probe);
        // The first sample is not enough on its own.
        assert_eq!(sampler.tick().await, None);
        let load = sampler.tick().await.expect("a level change");
        assert_eq!(load.memory, LoadLevel::Severe);
        assert!(load.since.memory.is_some());
        // Rounded down: what is left is never overstated.
        assert_eq!(load.memory_available_bytes, Some(480 * MIB));
        let named: Vec<(&str, u64)> = load
            .agents
            .iter()
            .map(|agent| (agent.thread_id.as_str(), agent.memory_bytes))
            .collect();
        // Use rounds up to within an eighth: 200 MiB reads as 208 MiB.
        assert_eq!(named, [("t_big", 4 * GIB), ("t_small", 208 * MIB)]);
    }

    #[tokio::test]
    async fn figures_alone_wait_for_the_gap_but_a_level_change_does_not() {
        let probe = fake(memory(500 * MIB));
        let mut sampler = sampler(&probe);
        sampler.tick().await;
        let first = sampler.tick().await.expect("severe");
        // The heavy agent grows: same level, so nothing is sent yet.
        probe.table.lock().unwrap()[2].rss_bytes = 4 * GIB;
        assert_eq!(sampler.tick().await, None);
        // Memory recovers: three calm samples, then the change goes at once.
        *probe.sample.lock().unwrap() = memory(8 * GIB);
        assert_eq!(sampler.tick().await, None);
        assert_eq!(sampler.tick().await, None);
        let calm = sampler.tick().await.expect("calm again");
        assert_eq!(calm.memory, LoadLevel::None);
        assert!(calm.agents.is_empty());
        assert_ne!(calm, first);
    }

    /// With CPU worse than memory, agents are ranked by memory until a CPU
    /// rate exists (the first read has none), then by CPU, and the state says
    /// which, so a client shows the figure the list is ordered by.
    #[tokio::test]
    async fn the_ranking_measure_is_sent_with_the_agents() {
        let probe = fake(Sample {
            memory_available: Some(1500 * MIB),
            memory_total: Some(16 * GIB),
            load_per_core: Some(4.0),
            cpu_idle: Some(0.0),
            ..Sample::default()
        });
        let mut sampler = sampler(&probe);
        assert_eq!(sampler.tick().await, None);
        let first = sampler.tick().await.expect("a level change");
        assert_eq!(first.cpu, LoadLevel::Severe);
        assert_eq!(first.memory, LoadLevel::Elevated);
        // No rate yet: by memory, and said so.
        assert_eq!(first.agents_by, LoadMeasure::Memory);
        assert_eq!(first.agents[0].thread_id.as_str(), "t_big");
        // The small agent spins; a rate exists from the next read.
        tokio::time::sleep(Duration::from_millis(20)).await;
        probe.table.lock().unwrap()[0].cpu_ms = 1_000;
        let (agents, by) = sampler.heaviest(true).await;
        assert_eq!(by, LoadMeasure::Cpu);
        assert_eq!(agents[0].thread_id.as_str(), "t_small");
        assert!(agents[0].cpu_cores.is_some());
        // Memory the worse shortage: by memory even with a rate.
        let (agents, by) = sampler.heaviest(false).await;
        assert_eq!(by, LoadMeasure::Memory);
        assert_eq!(agents[0].thread_id.as_str(), "t_big");
    }

    #[tokio::test]
    async fn each_sample_says_how_much_room_there_is_even_on_a_calm_machine() {
        let probe = fake(Sample {
            cores: Some(8.0),
            load_per_core: Some(0.5),
            cpu_idle: Some(0.75),
            ..memory(8 * GIB)
        });
        let mut sampler = sampler(&probe);
        assert_eq!(sampler.tick().await, None, "no warning to publish");
        let (capacity, _) = sampler.capacity.expect("a reading");
        assert_eq!(capacity.memory_available_bytes, Some(8 * GIB));
        assert_eq!(capacity.free_cores(), Some(4.0));
        assert_eq!(capacity.worst(), LoadLevel::None);
        // Whole-machine totals: nothing in it can name an agent or process.
        assert_eq!(*probe.table_reads.lock().unwrap(), 0);

        let service = HostLoadService::new();
        assert_eq!(service.capacity(), None, "nothing read yet");
        service.note_capacity(Some((
            capacity,
            Instant::now() - Duration::from_millis(1_500),
        )));
        let told = service.capacity().expect("a reading");
        assert!(told.age_ms >= 1_500, "{}", told.age_ms);
        assert_eq!(told.memory_available_bytes, Some(8 * GIB));
    }

    #[tokio::test]
    async fn the_service_forwards_each_published_state() {
        let service = HostLoadService::new();
        let mut changes = service.subscribe();
        let load = HostLoad {
            disk: LoadLevel::Elevated,
            ..HostLoad::default()
        };
        service.publish(load.clone());
        assert_eq!(changes.try_recv().expect("a change"), load);
        // The same state again is not a change.
        service.publish(load.clone());
        assert!(changes.try_recv().is_err());
        assert_eq!(service.current(), load);
    }
}
