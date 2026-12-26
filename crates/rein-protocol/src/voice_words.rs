//! Words dictation gets right: a project's preferred spellings, and the
//! optional model that cleans up a transcript.
//!
//! Both belong to the computer that owns the project, so every device that
//! dictates into it writes the same names the same way. They apply to a
//! transcript whichever engine heard it.

use serde::{Deserialize, Serialize};

use crate::PairScope;
use crate::ids::HostId;
use crate::text_generation::TextGeneratorId;
use crate::ts::TS;

/// The most preferred spellings one project keeps.
pub const MAX_PREFERRED_SPELLINGS: usize = 200;
/// The longest spelling, or way it is heard, in characters.
pub const MAX_SPELLING_CHARS: usize = 80;
/// The most ways one spelling lists that speech recognition hears it.
pub const MAX_HEARD_AS: usize = 8;
/// The longest transcript a cleanup model is sent, in characters.
pub const MAX_CLEANUP_CHARS: usize = 16_000;

/// One word or name and how it is written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PreferredSpelling {
    /// How it is written, for example `PostgreSQL`.
    pub word: String,
    /// What speech recognition writes instead, for example `post gress`.
    #[serde(default)]
    pub heard: Vec<String>,
}

/// The model that cleans up transcripts. Off until a generator is picked.
///
/// It is its own choice: neither the transcription model, the title model nor
/// the prompt enhancement model stands in for it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TranscriptCleanup {
    /// Text generator that gets the transcript; `None` turns cleanup off.
    #[serde(default)]
    pub generator_id: Option<TextGeneratorId>,
    /// Model to use; `None` uses the generator's stored model.
    #[serde(default)]
    pub model: Option<String>,
}

impl TranscriptCleanup {
    /// Whether the person turned cleanup on.
    pub fn enabled(&self) -> bool {
        self.generator_id.is_some()
    }
}

/// What dictation needs to know for one project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct VoiceWordsView {
    /// The project's spellings, in the person's order. Empty without one.
    pub spellings: Vec<PreferredSpelling>,
    /// This computer's cleanup model.
    pub cleanup: TranscriptCleanup,
}

/// Reads, changes or uses the words dictation gets right.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VoiceWordsRequest {
    /// Read a project's spellings and the cleanup model.
    Get {
        /// Host that owns the folder.
        host: HostId,
        /// The project's folder, or a worktree of it; absent for a chat.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        path: Option<String>,
    },
    /// Replace a project's spellings.
    SetSpellings {
        /// Host that owns the folder.
        host: HostId,
        /// The project's folder, or a worktree of it.
        path: String,
        /// Every spelling the project keeps.
        spellings: Vec<PreferredSpelling>,
    },
    /// Pick the cleanup model, or turn cleanup off.
    SetCleanup {
        /// Host whose setting changes.
        host: HostId,
        /// The new choice.
        cleanup: TranscriptCleanup,
    },
    /// Clean up one transcript with the chosen model. Answered with
    /// [`crate::ResponseBody::Transcription`]; refused while cleanup is off.
    Clean {
        /// Folder the words were dictated for, for its spellings.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        path: Option<String>,
        /// The transcript.
        text: String,
    },
}

impl VoiceWordsRequest {
    /// The scope a paired device needs: cleaning a transcript is like
    /// transcribing one, and the settings are like the dictation settings.
    pub fn required_scope(&self) -> PairScope {
        match self {
            Self::Get { .. } => PairScope::View,
            Self::Clean { .. } => PairScope::Approve,
            Self::SetSpellings { .. } | Self::SetCleanup { .. } => PairScope::Admin,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn cleanup_is_off_until_a_generator_is_picked() {
        let cleanup: TranscriptCleanup = serde_json::from_value(json!({})).unwrap();
        assert!(!cleanup.enabled());
        let cleanup: TranscriptCleanup =
            serde_json::from_value(json!({ "model": "small" })).unwrap();
        assert!(!cleanup.enabled(), "a model alone sends nothing anywhere");
    }

    #[test]
    fn requests_ask_for_the_scope_of_what_they_do() {
        let request = |value| serde_json::from_value::<VoiceWordsRequest>(value).unwrap();
        assert_eq!(
            request(json!({ "type": "get", "host": "host_atlas" })).required_scope(),
            PairScope::View
        );
        assert_eq!(
            request(json!({ "type": "clean", "text": "ship it" })).required_scope(),
            PairScope::Approve
        );
        assert_eq!(
            request(json!({
                "type": "set_spellings",
                "host": "host_atlas",
                "path": "/srv/api",
                "spellings": [{ "word": "PostgreSQL" }],
            }))
            .required_scope(),
            PairScope::Admin
        );
        assert_eq!(
            request(json!({ "type": "set_cleanup", "host": "host_atlas", "cleanup": {} }))
                .required_scope(),
            PairScope::Admin
        );
    }
}
