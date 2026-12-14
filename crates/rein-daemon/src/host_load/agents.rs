//! Which agents use the most memory and CPU (ADR-140).
//!
//! Each live thread's harness runs as one process that starts others (a
//! shell, a test run, a language server). Its use is the sum over that whole
//! tree, found by parent id in a table of every process on the machine. The
//! table is read only while memory or CPU is short, so a calm machine pays
//! nothing for it.

use std::collections::{HashMap, HashSet};

use rein_protocol::{HarnessKind, LoadAgent, ThreadId};

/// How many agents a warning names.
pub(crate) const HEAVIEST_COUNT: usize = 3;

/// One process in the machine's table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// When it started, in the platform's own unit: with the pid, it names
    /// one process even after the pid is reused.
    pub start: u64,
    pub rss_bytes: u64,
    /// CPU time used so far, in milliseconds.
    pub cpu_ms: u64,
}

/// A live thread's harness process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Root {
    pub thread_id: ThreadId,
    pub harness: HarnessKind,
    pub pid: u32,
    /// The session's agent id ([`super::agent_id`]).
    pub agent_id: String,
}

/// What one agent's tree used at one sample.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Usage {
    pub thread_id: ThreadId,
    pub harness: HarnessKind,
    pub agent_id: String,
    pub memory_bytes: u64,
    /// Cores in use since the last sample; `None` on the first.
    pub cpu_cores: Option<f64>,
}

/// CPU time each process had at the last sample, to turn totals into a rate.
#[derive(Clone, Debug, Default)]
pub(crate) struct CpuMemory {
    /// By pid and start time, so a reused pid starts from nothing.
    seen: HashMap<(u32, u64), u64>,
    /// When that sample was taken, in milliseconds of a monotonic clock.
    at_ms: Option<u64>,
}

impl CpuMemory {
    /// Forgets the last sample, so the next one has no rate (the table was
    /// not read for a while).
    pub(crate) fn clear(&mut self) {
        self.seen.clear();
        self.at_ms = None;
    }
}

/// Every pid in `root`'s tree, the root included, found by parent id.
fn tree(children: &HashMap<u32, Vec<usize>>, table: &[Proc], root: usize) -> Vec<usize> {
    let mut found = vec![root];
    let mut visited: HashSet<u32> = HashSet::from([table[root].pid]);
    let mut next = 0;
    while next < found.len() {
        let pid = table[found[next]].pid;
        next += 1;
        for &child in children.get(&pid).into_iter().flatten() {
            // A table read while processes come and go can name a cycle.
            if visited.insert(table[child].pid) {
                found.push(child);
            }
        }
    }
    found
}

/// Each root's tree's memory and CPU, from one read of the process table.
///
/// `now_ms` is a monotonic clock. A process found under two roots (one
/// harness started inside another's tree) counts once, for the root that
/// is nearer to it.
pub(crate) fn attribute(
    table: &[Proc],
    roots: &[Root],
    memory: &mut CpuMemory,
    now_ms: u64,
) -> Vec<Usage> {
    let mut children: HashMap<u32, Vec<usize>> = HashMap::new();
    let mut by_pid: HashMap<u32, usize> = HashMap::new();
    for (index, proc) in table.iter().enumerate() {
        by_pid.insert(proc.pid, index);
        if proc.ppid != proc.pid {
            children.entry(proc.ppid).or_default().push(index);
        }
    }
    let root_pids: HashSet<u32> = roots.iter().map(|root| root.pid).collect();
    let elapsed_ms = memory
        .at_ms
        .map(|before| now_ms.saturating_sub(before))
        .filter(|elapsed| *elapsed > 0);
    let mut usage = Vec::with_capacity(roots.len());
    for root in roots {
        let Some(&index) = by_pid.get(&root.pid) else {
            continue;
        };
        let mut memory_bytes = 0u64;
        let mut cpu_delta_ms = 0u64;
        for member in tree(&children, table, index) {
            let proc = &table[member];
            // A nested harness's tree is its own.
            if member != index && root_pids.contains(&proc.pid) {
                continue;
            }
            if member != index && nested_under_other_root(&by_pid, table, proc, root, &root_pids) {
                continue;
            }
            memory_bytes = memory_bytes.saturating_add(proc.rss_bytes);
            if let Some(before) = memory.seen.get(&(proc.pid, proc.start)) {
                cpu_delta_ms = cpu_delta_ms.saturating_add(proc.cpu_ms.saturating_sub(*before));
            }
        }
        usage.push(Usage {
            thread_id: root.thread_id.clone(),
            harness: root.harness,
            agent_id: root.agent_id.clone(),
            memory_bytes,
            cpu_cores: elapsed_ms.map(|elapsed| cpu_delta_ms as f64 / elapsed as f64),
        });
    }
    memory.seen = table
        .iter()
        .map(|proc| ((proc.pid, proc.start), proc.cpu_ms))
        .collect();
    memory.at_ms = Some(now_ms);
    usage
}

/// Whether `proc` sits under another root that is itself inside `root`'s
/// tree: that nearer root owns it.
fn nested_under_other_root(
    by_pid: &HashMap<u32, usize>,
    table: &[Proc],
    proc: &Proc,
    root: &Root,
    root_pids: &HashSet<u32>,
) -> bool {
    let mut pid = proc.ppid;
    let mut steps = 0;
    while pid != root.pid && steps < 256 {
        if root_pids.contains(&pid) {
            return true;
        }
        let Some(&parent) = by_pid.get(&pid) else {
            return false;
        };
        pid = table[parent].ppid;
        steps += 1;
    }
    false
}

/// Rounds up to within an eighth, so ordinary growth sends no update.
pub(crate) fn round_coarsely(bytes: u64) -> u64 {
    if bytes == 0 {
        return 0;
    }
    let step = 1u64 << (63 - bytes.leading_zeros()).saturating_sub(3).max(20);
    bytes.div_ceil(step).saturating_mul(step)
}

/// Rounds down to within an eighth: what is left is never said to be more
/// than it is, and ordinary changes send no update.
pub(crate) fn round_down_coarsely(bytes: u64) -> u64 {
    if bytes == 0 {
        return 0;
    }
    let step = 1u64 << (63 - bytes.leading_zeros()).saturating_sub(3).max(20);
    (bytes / step).saturating_mul(step)
}

/// Cores to the half below two, to the whole above; a busy agent never
/// reads as none.
fn round_cores(cores: f64) -> f32 {
    if !cores.is_finite() || cores <= 0.0 {
        return 0.0;
    }
    let rounded = if cores < 2.0 {
        ((cores * 2.0).round() / 2.0).max(0.5)
    } else {
        cores.round()
    };
    rounded as f32
}

/// The heaviest agents by `by`, rounded for the wire. Ranked by exact use:
/// rounding first could tie two and drop the larger.
pub(crate) fn heaviest(usage: &[Usage], by: rein_protocol::LoadMeasure) -> Vec<LoadAgent> {
    let size = |usage: &Usage| match by {
        rein_protocol::LoadMeasure::Cpu => usage.cpu_cores.unwrap_or(0.0),
        rein_protocol::LoadMeasure::Memory => usage.memory_bytes as f64,
    };
    let mut ranked: Vec<&Usage> = usage.iter().filter(|usage| size(usage) > 0.0).collect();
    ranked.sort_by(|left, right| size(right).total_cmp(&size(left)));
    ranked
        .into_iter()
        .take(HEAVIEST_COUNT)
        .map(|usage| LoadAgent {
            thread_id: usage.thread_id.clone(),
            harness: usage.harness,
            agent_id: Some(usage.agent_id.clone()),
            memory_bytes: round_coarsely(usage.memory_bytes),
            cpu_cores: usage.cpu_cores.map(round_cores),
        })
        .collect()
}

/// Parses one `/proc/<pid>/stat` line (Linux). `page` is the page size and
/// `tick_ms` the length of a clock tick in milliseconds.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_proc_stat(line: &str, page: u64, tick_ms: f64) -> Option<Proc> {
    let pid = line.split(' ').next()?.parse().ok()?;
    // The command name is in parentheses and may hold spaces or parentheses
    // itself; the fields after the last one are fixed.
    let rest = &line[line.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // Field 3 of stat(5) is fields[0]; ppid is field 4, utime 14, stime 15,
    // starttime 22, rss 24.
    let ppid = fields.get(1)?.parse().ok()?;
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    let start = fields.get(19)?.parse().ok()?;
    let rss_pages: i64 = fields.get(21)?.parse().ok()?;
    Some(Proc {
        pid,
        ppid,
        start,
        rss_bytes: u64::try_from(rss_pages).unwrap_or(0).saturating_mul(page),
        cpu_ms: ((utime + stime) as f64 * tick_ms) as u64,
    })
}

/// Parses `ps -axo pid=,ppid=,rss=,time=,lstart=`-style lines as macOS
/// prints `ps -axo pid=,ppid=,rss=,cputime=`: rss in KiB, CPU time as
/// `[[dd-]hh:]mm:ss[.cc]`. macOS has no cheap start time, so it is 0 and a
/// reused pid's first rate can be off for one sample.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn parse_ps_line(line: &str) -> Option<Proc> {
    let mut fields = line.split_whitespace();
    let pid = fields.next()?.parse().ok()?;
    let ppid = fields.next()?.parse().ok()?;
    let rss_kib: u64 = fields.next()?.parse().ok()?;
    let cpu_ms = parse_cpu_time(fields.next()?)?;
    Some(Proc {
        pid,
        ppid,
        start: 0,
        rss_bytes: rss_kib.saturating_mul(1024),
        cpu_ms,
    })
}

/// `[[dd-]hh:]mm:ss[.cc]` in milliseconds.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_cpu_time(text: &str) -> Option<u64> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let (whole, fraction) = match clock.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (clock, ""),
    };
    let mut seconds = 0u64;
    for part in whole.split(':') {
        seconds = seconds.checked_mul(60)?.checked_add(part.parse().ok()?)?;
    }
    let fraction_ms = match fraction.len() {
        0 => 0,
        len => {
            let value: u64 = fraction.parse().ok()?;
            value * 1000 / 10u64.checked_pow(u32::try_from(len).ok()?)?
        }
    };
    Some((days * 86_400 + seconds) * 1000 + fraction_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn proc(pid: u32, ppid: u32, rss_mib: u64, cpu_ms: u64) -> Proc {
        Proc {
            pid,
            ppid,
            start: u64::from(pid) * 10,
            rss_bytes: rss_mib * MIB,
            cpu_ms,
        }
    }

    fn root(thread: &str, pid: u32) -> Root {
        Root {
            thread_id: ThreadId::new(thread),
            harness: HarnessKind::ClaudeCode,
            pid,
            agent_id: format!("{thread}.1"),
        }
    }

    #[test]
    fn a_tree_counts_every_process_its_harness_started() {
        let table = vec![
            proc(1, 0, 10, 0),
            // The daemon, and a harness under it with a shell and a test run.
            proc(100, 1, 50, 0),
            proc(200, 100, 300, 0),
            proc(201, 200, 20, 0),
            proc(202, 201, 900, 0),
            // Another harness with nothing under it.
            proc(300, 100, 120, 0),
            // Something else on the machine.
            proc(400, 1, 4000, 0),
        ];
        let usage = attribute(
            &table,
            &[root("t_a", 200), root("t_b", 300)],
            &mut CpuMemory::default(),
            0,
        );
        assert_eq!(usage[0].memory_bytes, 1220 * MIB);
        assert_eq!(usage[1].memory_bytes, 120 * MIB);
        // The first read has no rate yet.
        assert_eq!(usage[0].cpu_cores, None);
    }

    #[test]
    fn cpu_is_a_rate_between_two_reads_and_ignores_reused_pids() {
        let mut memory = CpuMemory::default();
        let before = vec![proc(200, 1, 10, 1_000), proc(201, 200, 10, 5_000)];
        attribute(&before, &[root("t_a", 200)], &mut memory, 10_000);
        // Five seconds later: 2.5 s more on the harness, 5 s more on the child.
        let mut after = vec![proc(200, 1, 10, 3_500), proc(201, 200, 10, 10_000)];
        let usage = attribute(&after, &[root("t_a", 200)], &mut memory, 15_000);
        assert_eq!(usage[0].cpu_cores, Some(1.5));
        // The child's pid now names a new process: its whole time is not a rate.
        after[1].start += 1;
        after[1].cpu_ms = 60_000;
        let usage = attribute(&after, &[root("t_a", 200)], &mut memory, 20_000);
        assert_eq!(usage[0].cpu_cores, Some(0.0));
    }

    #[test]
    fn a_harness_inside_another_tree_keeps_its_own_use() {
        // A thread's harness started a subagent harness of its own thread.
        let table = vec![
            proc(200, 1, 100, 0),
            proc(210, 200, 400, 0),
            proc(211, 210, 50, 0),
        ];
        let usage = attribute(
            &table,
            &[root("t_parent", 200), root("t_child", 210)],
            &mut CpuMemory::default(),
            0,
        );
        assert_eq!(usage[0].memory_bytes, 100 * MIB);
        assert_eq!(usage[1].memory_bytes, 450 * MIB);
    }

    #[test]
    fn a_root_that_is_gone_is_left_out_and_a_cycle_ends() {
        let table = vec![proc(5, 6, 1, 0), proc(6, 5, 1, 0)];
        let usage = attribute(
            &table,
            &[root("t_gone", 99), root("t_loop", 5)],
            &mut CpuMemory::default(),
            0,
        );
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].memory_bytes, 2 * MIB);
    }

    #[test]
    fn the_heaviest_are_ranked_exactly_and_rounded_after() {
        let usage = |thread: &str, memory_mib: u64, cores: Option<f64>| Usage {
            thread_id: ThreadId::new(thread),
            harness: HarnessKind::Codex,
            agent_id: format!("{thread}.1"),
            memory_bytes: memory_mib * MIB,
            cpu_cores: cores,
        };
        let all = [
            usage("t_a", 1000, Some(0.2)),
            usage("t_b", 1010, Some(3.4)),
            usage("t_c", 10, Some(1.2)),
            usage("t_d", 500, None),
            usage("t_e", 0, None),
        ];
        let by_memory = heaviest(&all, rein_protocol::LoadMeasure::Memory);
        let ids: Vec<&str> = by_memory.iter().map(|a| a.thread_id.as_str()).collect();
        assert_eq!(ids, ["t_b", "t_a", "t_d"]);
        // 1010 MiB and 1000 MiB both round up to 1024 MiB.
        assert_eq!(by_memory[0].memory_bytes, 1024 * MIB);
        assert_eq!(by_memory[1].memory_bytes, 1024 * MIB);
        let by_cpu = heaviest(&all, rein_protocol::LoadMeasure::Cpu);
        let ids: Vec<&str> = by_cpu.iter().map(|a| a.thread_id.as_str()).collect();
        assert_eq!(ids, ["t_b", "t_c", "t_a"]);
        assert_eq!(by_cpu[0].cpu_cores, Some(3.0));
        assert_eq!(by_cpu[1].cpu_cores, Some(1.0));
        // A little is still half a core.
        assert_eq!(by_cpu[2].cpu_cores, Some(0.5));
    }

    #[test]
    fn what_is_left_rounds_down_within_an_eighth() {
        assert_eq!(round_down_coarsely(0), 0);
        for bytes in [3 * MIB + 1, 500 * MIB, 5 * 1024 * MIB + 17] {
            let rounded = round_down_coarsely(bytes);
            assert!(rounded <= bytes);
            assert!(bytes - rounded <= bytes / 8, "{bytes} -> {rounded}");
        }
    }

    #[test]
    fn rounding_is_within_an_eighth_and_at_least_a_mebibyte() {
        assert_eq!(round_coarsely(0), 0);
        assert_eq!(round_coarsely(1), MIB);
        for bytes in [3 * MIB + 1, 700 * MIB, 5 * 1024 * MIB + 17] {
            let rounded = round_coarsely(bytes);
            assert!(rounded >= bytes);
            assert!(rounded - bytes <= bytes / 8 + MIB, "{bytes} -> {rounded}");
        }
    }

    #[test]
    fn proc_stat_lines_parse_with_odd_command_names() {
        let line = "4242 (node (worker) x) S 4200 4242 4242 0 -1 4194560 100 0 0 0 \
                    150 50 0 0 20 0 11 0 987654 123456789 2560 18446744073709551615";
        let proc = parse_proc_stat(line, 4096, 10.0).expect("parses");
        assert_eq!(proc.pid, 4242);
        assert_eq!(proc.ppid, 4200);
        assert_eq!(proc.start, 987_654);
        assert_eq!(proc.rss_bytes, 2560 * 4096);
        assert_eq!(proc.cpu_ms, 2_000);
        assert_eq!(parse_proc_stat("garbage", 4096, 10.0), None);
    }

    #[test]
    fn ps_lines_parse_with_every_cpu_time_shape() {
        let proc = parse_ps_line("  812   1  204800   1-02:03:04.50").expect("parses");
        assert_eq!(proc.pid, 812);
        assert_eq!(proc.ppid, 1);
        assert_eq!(proc.rss_bytes, 200 * MIB);
        assert_eq!(proc.cpu_ms, ((86_400 + 7_384) * 1000) + 500);
        assert_eq!(
            parse_ps_line("9 8 1 0:01.25").map(|p| p.cpu_ms),
            Some(1_250)
        );
        assert_eq!(
            parse_ps_line("9 8 1 12:00").map(|p| p.cpu_ms),
            Some(720_000)
        );
        assert_eq!(parse_ps_line("not a process"), None);
    }
}
