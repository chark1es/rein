//! Updating a machine from another rein (ADR-095).
//!
//! Any client with the admin scope can ask a daemon to update the rein on its
//! machine, the way T3 Code's "Update everything" does:
//!
//! - a standalone `reind` that a service restarts (systemd, launchd, the
//!   Windows task) downloads and verifies the signed release, then replaces
//!   its binary and exits so the service starts the new one ([`SelfUpdateMethod::Daemon`]);
//! - the bundled daemon of a desktop app forwards the request to the app that
//!   started it, which runs its own updater ([`SelfUpdateMethod::Desktop`]).
//!
//! Both take two steps. [`crate::ClientRequest::PrepareHostUpdate`] checks and
//! downloads, and ends in [`HostUpdateStage::ReadyToInstall`] (or up to date,
//! or a failure). [`crate::ClientRequest::CommitHostUpdate`] installs what was
//! prepared, within a few minutes of it, and the daemon goes away; the update
//! is proven only when the machine comes back reporting the new version.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// How this daemon can be updated from another rein.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SelfUpdateMethod {
    /// Not from here; [`SelfUpdate::blocked`] says why.
    #[default]
    None,
    /// A standalone daemon replaces its own binary and its service starts it
    /// again.
    Daemon,
    /// The desktop app that started this daemon installs its own update.
    Desktop,
}

/// Why a daemon cannot be updated from another rein.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SelfUpdateBlock {
    /// A development build: no signing key (or release source) is compiled in.
    DevBuild,
    /// Started by hand or by something other than its service, so nothing
    /// would start it again after it exits.
    NoService,
    /// The service would not start it again after an update (an older
    /// Windows task, or a unit or agent without a restart policy);
    /// `reind service install` writes one that does.
    ServiceNoRestart,
    /// The bundled daemon of a desktop app that is not attached to it: it
    /// was started some other way, or by an older app.
    DesktopNotAttached,
}

/// What a daemon says, in `Hello`, about updating it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SelfUpdate {
    /// How it updates.
    #[serde(default)]
    pub method: SelfUpdateMethod,
    /// Why it cannot, when `method` is `none`.
    #[serde(default)]
    pub blocked: Option<SelfUpdateBlock>,
    /// Whether this connection may ask: updating needs the admin scope.
    #[serde(default)]
    pub allowed: bool,
    /// An update is running on that machine now.
    #[serde(default)]
    pub busy: bool,
    /// A version whose install did not take on that machine. It is not
    /// installed again from another rein; someone retries it there.
    #[serde(default)]
    pub not_applied_version: Option<String>,
    /// The newest release this machine's own update would install, when it
    /// is newer than the version it runs (ADR-138). The machine reads it from
    /// the same feed, channel and target its update installs from, and keeps
    /// the answer for a few hours. Absent when it runs the newest release,
    /// has not checked yet or cannot check, and from an older daemon: a
    /// client then compares the machine with its own idea of the newest
    /// release only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub available_version: Option<String>,
}

/// Why an update did not happen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostUpdateFailure {
    /// This machine cannot be updated from here.
    Unavailable {
        /// Why, when the daemon knows.
        blocked: Option<SelfUpdateBlock>,
    },
    /// Another update is already running on that machine.
    Busy,
    /// The newest release is one that did not apply on that machine before.
    NotApplied {
        /// That version.
        version: String,
    },
    /// The release server could not be reached.
    CheckFailed,
    /// The release did not download or did not verify.
    DownloadFailed,
    /// The new version could not be put in place.
    InstallFailed,
    /// Nothing is prepared under this request: it expired, was replaced or
    /// was cancelled. Prepare again.
    NotPrepared,
    /// Work runs on that machine that a restart ends, and the request did not
    /// say to stop it.
    ActiveTurns {
        /// How many turns, harness installs and terminals.
        count: u32,
        /// How many of them are terminals whose shell or command still runs.
        /// Absent when there is none, and from a daemon that does not say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        terminals: Option<u32>,
    },
    /// The desktop app on that machine did not answer in time.
    AppUnresponsive,
}

/// Where one host update is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum HostUpdateStage {
    /// Asking the release server.
    Checking,
    /// Downloading the release.
    Downloading {
        /// 0–100 when the size is known.
        percent: Option<u8>,
    },
    /// Downloaded and verified; [`crate::ClientRequest::CommitHostUpdate`]
    /// installs it until the preparation expires.
    ReadyToInstall {
        /// The version that will be installed.
        target_version: String,
    },
    /// The commit was accepted and the install is starting.
    Installing {
        /// The version being installed.
        target_version: String,
    },
    /// The daemon is about to stop; it comes back on the new version.
    Restarting {
        /// The version it comes back on.
        target_version: String,
    },
    /// Nothing newer is published.
    UpToDate,
    /// The update stopped.
    Failed {
        /// Why.
        failure: HostUpdateFailure,
        /// The underlying error, in English, for logs and a tooltip.
        detail: Option<String>,
    },
    /// The preparation was cancelled.
    Cancelled,
}

impl HostUpdateStage {
    /// Whether nothing follows this stage for its request.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::ReadyToInstall { .. } | Self::UpToDate | Self::Failed { .. } | Self::Cancelled
        )
    }
}

/// One progress frame of a host update, outside the durable log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HostUpdateEvent {
    /// The id the client chose in its prepare or commit.
    pub request_id: String,
    /// The version the daemon runs now.
    pub from_version: String,
    /// The new stage.
    pub state: HostUpdateStage,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_daemon_hello_decodes_to_no_update() {
        let decoded: SelfUpdate = serde_json::from_str("{}").expect("defaults");
        assert_eq!(decoded, SelfUpdate::default());
        assert_eq!(decoded.method, SelfUpdateMethod::None);
    }

    #[test]
    fn the_available_version_is_additive() {
        // An older client reads a newer daemon's hello: the field is extra.
        let with = SelfUpdate {
            method: SelfUpdateMethod::Daemon,
            allowed: true,
            available_version: Some("2.6.0".into()),
            ..SelfUpdate::default()
        };
        let value = serde_json::to_value(&with).expect("json");
        assert_eq!(value["available_version"], "2.6.0");
        assert_eq!(
            serde_json::from_value::<SelfUpdate>(value).expect("back"),
            with
        );
        // A daemon with nothing newer leaves it out.
        let without = serde_json::to_value(SelfUpdate::default()).expect("json");
        assert!(without.get("available_version").is_none());
        // An older daemon's hello decodes to none.
        let older: SelfUpdate = serde_json::from_str(
            r#"{"method":"daemon","blocked":null,"allowed":true,"busy":false,"not_applied_version":null}"#,
        )
        .expect("older hello");
        assert_eq!(older.available_version, None);
    }

    #[test]
    fn a_later_release_is_its_own_frame() {
        let frame = crate::ServerFrame::HostUpdateAvailable {
            available_version: Some("2.6.0".into()),
        };
        let value = serde_json::to_value(&frame).expect("json");
        assert_eq!(value["kind"], "host_update_available");
        assert_eq!(value["available_version"], "2.6.0");
        let none = serde_json::to_value(crate::ServerFrame::HostUpdateAvailable {
            available_version: None,
        })
        .expect("json");
        assert!(none["available_version"].is_null());
    }

    #[test]
    fn stages_and_failures_have_stable_tags() {
        let event = HostUpdateEvent {
            request_id: "r1".into(),
            from_version: "2.2.0".into(),
            state: HostUpdateStage::Failed {
                failure: HostUpdateFailure::NotApplied {
                    version: "2.3.0".into(),
                },
                detail: None,
            },
        };
        let value = serde_json::to_value(&event).expect("json");
        assert_eq!(value["state"]["stage"], "failed");
        assert_eq!(value["state"]["failure"]["kind"], "not_applied");
        assert_eq!(value["state"]["failure"]["version"], "2.3.0");
        let back: HostUpdateEvent = serde_json::from_value(value).expect("round trip");
        assert_eq!(back, event);
        assert_eq!(
            serde_json::to_value(SelfUpdateBlock::ServiceNoRestart).expect("json"),
            "service_no_restart"
        );
    }

    #[test]
    fn terminal_stages_end_a_request() {
        assert!(
            HostUpdateStage::ReadyToInstall {
                target_version: "2.3.0".into()
            }
            .is_terminal()
        );
        assert!(HostUpdateStage::UpToDate.is_terminal());
        assert!(HostUpdateStage::Cancelled.is_terminal());
        assert!(!HostUpdateStage::Checking.is_terminal());
        assert!(
            !HostUpdateStage::Restarting {
                target_version: "2.3.0".into()
            }
            .is_terminal()
        );
    }
}
