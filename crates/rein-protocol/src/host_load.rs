//! A machine's load warnings (ADR-140).
//!
//! Each daemon samples its own machine every few seconds: how much memory is
//! still available, how much disk is free where rein keeps its data and where
//! its projects live, and how much work waits for a CPU. While one of those
//! is short it says so, and it names the agents using the most memory or
//! CPU, so the person can stop one and free the machine for the rest.
//!
//! The state is sent in `Hello` and, whenever it changes, as a
//! [`crate::ServerFrame::HostLoadChanged`] frame on the `hosts` topic. A busy
//! machine is not a loaded one: the levels move only well past ordinary work,
//! and with hysteresis, so a warning does not come and go.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::common::HarnessKind;
use crate::ids::ThreadId;

/// How short a machine is of one resource.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS,
)]
#[serde(rename_all = "snake_case")]
pub enum LoadLevel {
    /// Enough of it.
    #[default]
    None,
    /// Getting short: work may slow down.
    Elevated,
    /// Nearly out: agents may fail or be killed.
    Severe,
}

/// Which resource a warning is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LoadKind {
    /// Available memory.
    Memory,
    /// Free disk space where rein keeps its data and where projects live.
    Disk,
    /// Work waiting for a CPU, relative to the number of cores.
    Cpu,
}

impl LoadKind {
    /// Every kind, most actionable first.
    pub const ALL: [Self; 3] = [Self::Memory, Self::Disk, Self::Cpu];
}

/// What the agents in a warning are ranked by, and so which of their
/// figures a client shows.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS,
)]
#[serde(rename_all = "snake_case")]
pub enum LoadMeasure {
    /// Resident memory: while memory is the worse shortage, on a tie, and
    /// until two samples give a CPU rate.
    #[default]
    Memory,
    /// CPU in use, in cores: while CPU is the worse shortage and a rate exists.
    Cpu,
}

/// One agent's share of the machine, while memory or CPU is short.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct LoadAgent {
    /// The thread whose harness this is.
    pub thread_id: ThreadId,
    /// The harness running it.
    pub harness: HarnessKind,
    /// Opaque id of this one agent run (the thread's harness session) on this
    /// daemon: a later agent on the same thread has another. A client sends it
    /// back with [`crate::ClientRequest::ForceStopAgent`], so a stop chosen
    /// from an older sample can never end the agent that replaced it. Absent
    /// from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_id: Option<String>,
    /// Resident memory of the harness and every process it started, rounded
    /// coarsely (to within an eighth) so ordinary growth sends nothing.
    #[ts(type = "number")]
    pub memory_bytes: u64,
    /// CPU in use by that tree, in cores (`1.5` is one and a half cores);
    /// absent until two samples exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cpu_cores: Option<f32>,
}

/// When each kind's current problem began: it leaves `None` and comes back
/// with a new time, so a client's "hide until it clears" ends with it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LoadEpisodes {
    /// When memory became short; absent while it is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "string")]
    pub memory: Option<DateTime<Utc>>,
    /// When disk space became short; absent while it is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "string")]
    pub disk: Option<DateTime<Utc>>,
    /// When the machine became overloaded; absent while it is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "string")]
    pub cpu: Option<DateTime<Utc>>,
}

impl LoadEpisodes {
    /// When `kind`'s problem began.
    pub fn of(&self, kind: LoadKind) -> Option<DateTime<Utc>> {
        match kind {
            LoadKind::Memory => self.memory,
            LoadKind::Disk => self.disk,
            LoadKind::Cpu => self.cpu,
        }
    }

    /// Sets when `kind`'s problem began.
    pub fn set(&mut self, kind: LoadKind, at: Option<DateTime<Utc>>) {
        match kind {
            LoadKind::Memory => self.memory = at,
            LoadKind::Disk => self.disk = at,
            LoadKind::Cpu => self.cpu = at,
        }
    }
}

/// What a daemon says about its machine's load (ADR-140).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct HostLoad {
    /// Available memory.
    #[serde(default)]
    pub memory: LoadLevel,
    /// Free disk space on the fullest volume rein uses.
    #[serde(default)]
    pub disk: LoadLevel,
    /// Work waiting for a CPU.
    #[serde(default)]
    pub cpu: LoadLevel,
    /// When each current problem began.
    #[serde(default)]
    pub since: LoadEpisodes,
    /// Memory still available, rounded down coarsely; absent when unreadable or
    /// while memory is not short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub memory_available_bytes: Option<u64>,
    /// Free space on the fullest volume rein uses, rounded down coarsely; absent
    /// when unreadable or while disk space is not short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub disk_free_bytes: Option<u64>,
    /// The agents using the most of the resource that is short (memory on a
    /// tie), heaviest first; empty while memory and CPU are fine, and where
    /// the machine cannot attribute use to agents.
    #[serde(default)]
    pub agents: Vec<LoadAgent>,
    /// What [`Self::agents`] are ranked by; a client shows that figure for
    /// each and marks rows with it.
    #[serde(default)]
    pub agents_by: LoadMeasure,
    /// Whether the daemon answers [`crate::ClientRequest::GetMachineCapacity`].
    /// An older daemon omits it (`false`) and cannot parse that request, so a
    /// client does not send it there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub answers_capacity: bool,
}

impl HostLoad {
    /// `kind`'s level.
    pub fn level(&self, kind: LoadKind) -> LoadLevel {
        match kind {
            LoadKind::Memory => self.memory,
            LoadKind::Disk => self.disk,
            LoadKind::Cpu => self.cpu,
        }
    }

    /// The worst level of any kind.
    pub fn worst(&self) -> LoadLevel {
        self.memory.max(self.disk).max(self.cpu)
    }
}

/// The oldest a [`MachineCapacity`] may be and still describe its machine.
/// A daemon samples every few seconds, so an older one means its sampler is
/// stuck (a network volume that does not answer) or the answer waited.
pub const CAPACITY_STALE_MS: u64 = 60_000;

/// How much room a machine has for more work, for choosing where to start it.
///
/// Totals for the whole machine only: it names no process, agent, thread,
/// folder or volume. A figure the platform cannot read is absent (macOS
/// gives no available memory, Windows no CPU load), and its level then says
/// what is known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct MachineCapacity {
    /// How long ago the machine was read, in milliseconds, when this was
    /// answered. An age and not a time, so two clocks need not agree.
    #[ts(type = "number")]
    pub age_ms: u64,
    /// How short memory is, as the load warnings say it.
    #[serde(default)]
    pub memory: LoadLevel,
    /// How short disk space is.
    #[serde(default)]
    pub disk: LoadLevel,
    /// How overloaded the CPUs are.
    #[serde(default)]
    pub cpu: LoadLevel,
    /// Memory available to new work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub memory_available_bytes: Option<u64>,
    /// All of the memory work here can use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub memory_total_bytes: Option<u64>,
    /// CPU cores work here can use; a quota can make it a fraction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cpu_cores: Option<f32>,
    /// The one-minute load average divided by those cores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cpu_load_per_core: Option<f32>,
    /// The share of CPU time that was idle, from 0 to 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cpu_idle: Option<f32>,
}

impl MachineCapacity {
    /// Whether it is too old to describe the machine now.
    pub fn is_stale(&self) -> bool {
        self.age_ms > CAPACITY_STALE_MS
    }

    /// The worst level of any kind.
    pub fn worst(&self) -> LoadLevel {
        self.memory.max(self.disk).max(self.cpu)
    }

    /// Cores not in use: the lower of what the load average and the idle
    /// time say, since either alone misses a kind of busy.
    pub fn free_cores(&self) -> Option<f32> {
        let cores = self.cpu_cores?;
        let by_load = self.cpu_load_per_core.map(|load| cores * (1.0 - load));
        let by_idle = self.cpu_idle.map(|idle| cores * idle);
        let free = match (by_load, by_idle) {
            (Some(load), Some(idle)) => load.min(idle),
            (Some(free), None) | (None, Some(free)) => free,
            (None, None) => return None,
        };
        Some(free.clamp(0.0, cores.max(0.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_cores_take_the_busier_of_the_two_readings() {
        let capacity = |load, idle| MachineCapacity {
            cpu_cores: Some(8.0),
            cpu_load_per_core: load,
            cpu_idle: idle,
            ..MachineCapacity::default()
        };
        assert_eq!(capacity(Some(0.25), Some(0.5)).free_cores(), Some(4.0));
        assert_eq!(capacity(Some(0.75), Some(0.9)).free_cores(), Some(2.0));
        assert_eq!(capacity(Some(0.5), None).free_cores(), Some(4.0));
        // More work than cores is no room, never a negative amount.
        assert_eq!(capacity(Some(3.0), None).free_cores(), Some(0.0));
        assert_eq!(capacity(None, None).free_cores(), None);
    }

    #[test]
    fn an_old_or_partial_capacity_still_reads() {
        let partial: MachineCapacity =
            serde_json::from_str(r#"{"age_ms": 60001, "memory": "severe", "later": 1}"#)
                .expect("readable");
        assert!(partial.is_stale());
        assert_eq!(partial.worst(), LoadLevel::Severe);
        assert_eq!(partial.memory_available_bytes, None);
        assert!(
            !MachineCapacity {
                age_ms: CAPACITY_STALE_MS,
                ..partial
            }
            .is_stale()
        );
    }

    #[test]
    fn only_a_daemon_that_answers_capacity_says_so() {
        let calm = serde_json::to_value(HostLoad::default()).expect("serialize");
        assert!(calm.get("answers_capacity").is_none());
    }

    #[test]
    fn a_calm_load_serializes_small_and_reads_back_from_nothing() {
        let calm = HostLoad::default();
        let value = serde_json::to_value(&calm).expect("serialize");
        assert_eq!(value["memory"], "none");
        assert!(value.get("memory_available_bytes").is_none());
        // A newer daemon's extra fields, or an older one's missing ones, still read.
        let decoded: HostLoad = serde_json::from_str("{}").expect("defaults");
        assert_eq!(decoded, calm);
        assert_eq!(decoded.worst(), LoadLevel::None);
    }

    #[test]
    fn levels_order_from_none_to_severe() {
        assert!(LoadLevel::None < LoadLevel::Elevated);
        assert!(LoadLevel::Elevated < LoadLevel::Severe);
        let load = HostLoad {
            disk: LoadLevel::Elevated,
            cpu: LoadLevel::Severe,
            ..HostLoad::default()
        };
        assert_eq!(load.worst(), LoadLevel::Severe);
        assert_eq!(load.level(LoadKind::Disk), LoadLevel::Elevated);
    }
}
