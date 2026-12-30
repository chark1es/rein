//! Speech models a computer downloads and runs itself.
//!
//! The daemon has a fixed list of models. A person downloads one, picks it,
//! and dictation on that computer then never leaves it. Nothing downloads on
//! its own, and a client can only name a model from the list, never a URL.

use serde::{Deserialize, Serialize};

use crate::PairScope;
use crate::ts::TS;

/// Whether one model can be used on the computer now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LocalSpeechModelState {
    /// Nothing of it is on the computer.
    Absent,
    /// The model is there, but the program that runs it is missing (rein
    /// moved to a newer one). Downloading again fetches only that.
    NeedsRuntime,
    /// Downloaded, checked and ready.
    Ready,
}

/// One model the computer can run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LocalSpeechModel {
    /// Id requests name it by.
    pub id: String,
    /// The model's own name.
    pub name: String,
    /// The licence its files are published under.
    pub license: String,
    /// The page its files come from.
    pub source: String,
    /// Languages it understands, as short codes.
    pub languages: Vec<String>,
    /// Whether a person may name the spoken language. Otherwise the model
    /// always detects it.
    pub picks_language: bool,
    /// Bytes the model takes on disk, which removing it frees.
    #[ts(type = "number")]
    pub size_bytes: u64,
    /// Bytes a download would still fetch, the program included when it is
    /// missing. Zero when ready.
    #[ts(type = "number")]
    pub download_bytes: u64,
    /// Bytes saved for a retry, omitted when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number", optional)]
    pub partial_bytes: Option<u64>,
    /// Whether it can be used now.
    pub state: LocalSpeechModelState,
}

/// The download running now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LocalSpeechDownload {
    /// The model being downloaded.
    pub model_id: String,
    /// Bytes received so far.
    #[ts(type = "number")]
    pub received_bytes: u64,
    /// Bytes in all.
    #[ts(type = "number")]
    pub total_bytes: u64,
}

/// Why the last download ended without a model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LocalSpeechFailure {
    /// The model that was being downloaded.
    pub model_id: String,
    /// What went wrong.
    pub message: String,
}

/// Local speech on one computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LocalSpeechView {
    /// Whether there is a program for this computer's system and processor.
    pub supported: bool,
    /// Every model on offer, smallest first.
    pub models: Vec<LocalSpeechModel>,
    /// The model dictation uses. `None` leaves dictation to the text
    /// generator in [`crate::DictationSettings`].
    pub selected: Option<String>,
    /// Dictation is blocked because the saved choice could not be read.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub choice_required: bool,
    /// Changes when the host dictation choice changes or the host restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub speech_epoch: Option<String>,
    /// The spoken language, for a model that takes one; `None` detects it.
    pub language: Option<String>,
    /// The download running now.
    pub download: Option<LocalSpeechDownload>,
    /// The last download's failure, until the next one starts.
    pub failure: Option<LocalSpeechFailure>,
}

/// What an app asks about local speech. Each is answered with the
/// [`LocalSpeechView`] after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LocalSpeechRequest {
    /// Read the models and any download's progress.
    Status,
    /// Start downloading one model. One download runs at a time.
    Download {
        /// The model to download.
        model_id: String,
    },
    /// Stop the running download and keep its progress.
    CancelDownload,
    /// Delete only an unfinished download, even if the model is now installed.
    RemovePartial {
        /// The unfinished download to delete.
        model_id: String,
    },
    /// Delete one model's files without changing the dictation choice.
    Remove {
        /// The model to delete.
        model_id: String,
    },
    /// Pick the model dictation uses.
    Configure {
        /// A model that is ready, or `None` to stop using one.
        // An incomplete request is not permission to send audio elsewhere.
        #[serde(deserialize_with = "Deserialize::deserialize")]
        model_id: Option<String>,
        /// The spoken language, or `None` to detect it.
        #[serde(default)]
        language: Option<String>,
    },
}

impl LocalSpeechRequest {
    /// The scope a paired device needs.
    pub fn required_scope(&self) -> PairScope {
        match self {
            Self::Status => PairScope::View,
            Self::Download { .. }
            | Self::CancelDownload
            | Self::RemovePartial { .. }
            | Self::Remove { .. }
            | Self::Configure { .. } => PairScope::Admin,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_language_alone_cannot_opt_out_of_local_dictation() {
        assert!(
            serde_json::from_str::<LocalSpeechRequest>(r#"{"type":"configure","language":"ja"}"#)
                .is_err()
        );
        assert!(matches!(
            serde_json::from_str::<LocalSpeechRequest>(r#"{"type":"configure","model_id":null}"#),
            Ok(LocalSpeechRequest::Configure { model_id: None, .. })
        ));
    }

    #[test]
    fn reading_needs_view_and_every_change_needs_admin() {
        assert_eq!(LocalSpeechRequest::Status.required_scope(), PairScope::View);
        for change in [
            LocalSpeechRequest::Download {
                model_id: "m".into(),
            },
            LocalSpeechRequest::CancelDownload,
            LocalSpeechRequest::RemovePartial {
                model_id: "m".into(),
            },
            LocalSpeechRequest::Remove {
                model_id: "m".into(),
            },
            LocalSpeechRequest::Configure {
                model_id: None,
                language: None,
            },
        ] {
            assert_eq!(change.required_scope(), PairScope::Admin, "{change:?}");
        }
    }
}
