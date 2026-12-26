//! The space a computer's thread history takes on its disk (ADR-263).

use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// How large the thread history is and how much of it could be given back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JournalSpace {
    /// Size of the history file, in bytes.
    #[ts(type = "number")]
    pub file_bytes: u64,
    /// How much of it holds nothing any more, in bytes.
    #[ts(type = "number")]
    pub free_bytes: u64,
    /// Enough is free that `ReclaimJournalSpace` is worth its wait. A client
    /// offers it only then.
    pub worth_reclaiming: bool,
    /// The file is being rebuilt now. Ask again until it is not.
    pub reclaiming: bool,
    /// Why the last rebuild since the daemon started did not work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub failed: Option<String>,
}
