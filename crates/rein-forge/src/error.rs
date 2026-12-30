//! Errors raised by the forge layer.
//!
//! The daemon maps these onto [`rein_protocol::ProtoErrorCode`] at the
//! protocol boundary. Messages are written for the user; a token, an
//! `Authorization` header or a response body that could contain one never
//! appears in an error.

use rein_protocol::ForgeKind;

/// A forge failure.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ForgeError {
    /// No account or host mapping matches the request.
    #[error("{0}")]
    NotConfigured(String),
    /// The token is missing, expired or rejected.
    #[error("the {} token was rejected: {message}", forge.display_name())]
    Unauthorized {
        /// Forge that rejected it.
        forge: ForgeKind,
        /// What the forge said, with secrets removed.
        message: String,
    },
    /// The token is valid but lacks a scope.
    #[error("the {} token lacks a required scope: {message}", forge.display_name())]
    Forbidden {
        /// Forge that rejected it.
        forge: ForgeKind,
        /// What the forge said.
        message: String,
    },
    /// The repository, PR or comment does not exist (or is not visible).
    #[error("{0}")]
    NotFound(String),
    /// The forge reports a conflicting state.
    #[error("{0}")]
    Conflict(String),
    /// The request is malformed.
    #[error("{0}")]
    InvalidRequest(String),
    /// Linear refused the request, for a workspace rule rather than a scope.
    #[error("Linear refused the request: {message}")]
    LinearForbidden {
        /// What Linear said, with secrets removed.
        message: String,
    },
    /// Linear is rate limiting this workspace.
    #[error("Linear is rate limiting requests: {message}")]
    LinearRateLimited {
        /// What Linear said, with secrets removed.
        message: String,
    },
    /// The account lacks a permission in Jira, or rein does not let this
    /// project write there.
    #[error("{message}")]
    JiraForbidden {
        /// Who refused and why, with secrets removed.
        message: String,
    },
    /// Jira is rate limiting this account.
    #[error("Jira is rate limiting requests: {message}")]
    JiraRateLimited {
        /// What Jira said, with secrets removed.
        message: String,
    },
    /// The forge is rate limiting this account.
    #[error("the {} API is rate limited{}", forge.display_name(), retry_suffix(*retry_after_secs))]
    RateLimited {
        /// Forge that rate limited the request.
        forge: ForgeKind,
        /// Seconds until the documented reset, when known.
        retry_after_secs: Option<u64>,
        /// When the documented reset happens, when known.
        retry_at: Option<chrono::DateTime<chrono::Utc>>,
        /// The forge's message.
        message: String,
    },
    /// The forge does not support the operation.
    #[error("{0}")]
    Unsupported(String),
    /// The network request failed, or the forge could not answer it. Nothing
    /// was changed: a write that may have arrived is [`Self::Unanswered`].
    #[error("could not reach the forge: {0}")]
    Network(String),
    /// A write was sent, and no usable answer came back. It may have gone
    /// through.
    #[error("the forge did not confirm it, so it may have gone through: {0}")]
    Unanswered(String),
    /// The forge answered with an unexpected status.
    #[error("the forge returned HTTP {status}: {message}")]
    Http {
        /// HTTP status.
        status: u16,
        /// Short, redacted message.
        message: String,
    },
    /// The response shape did not match what the client expected.
    #[error("could not parse the forge response: {0}")]
    Parse(String),
    /// A local filesystem or git operation failed.
    #[error("{0}")]
    Local(String),
    /// The forge's answer is larger than rein reads.
    #[error("{0}")]
    TooLarge(String),
}

fn retry_suffix(retry_after_secs: Option<u64>) -> String {
    match retry_after_secs {
        Some(seconds) => format!("; try again in {seconds}s"),
        None => String::new(),
    }
}

/// A forge result.
pub type Result<T> = std::result::Result<T, ForgeError>;

impl ForgeError {
    /// Whether a retry later could succeed without changing the request. Not
    /// said of [`Self::Unanswered`]: it could do the same thing twice.
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Self::RateLimited { .. }
                | Self::LinearRateLimited { .. }
                | Self::JiraRateLimited { .. }
                | Self::Network(_)
        )
    }
}
