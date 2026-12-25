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

#[cfg(test)]
mod tests {
    use super::*;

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
