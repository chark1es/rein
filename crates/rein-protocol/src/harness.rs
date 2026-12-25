//! Harness CLI versions and self-updates.
//!
//! The daemon reports what each harness CLI on this host is installed at, what
//! the npm registry publishes, and how it would update it. Nothing here names a
//! vendor protocol: a harness version is an installation fact, not a harness
//! event, so it lives beside [`crate::HarnessKind`] rather than in
//! `rein-harness`'s normalized event vocabulary.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::HarnessKind;
use crate::proxy::ProxyProfileId;

/// How rein would install a newer harness CLI.
///
/// A display command is carried for every actionable method so the view never
/// reconstructs product copy, and `args` is present only where rein itself runs
/// the command (always without a shell).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HarnessUpdateMethod {
    /// The CLI updates itself (`claude update`, `opencode upgrade`).
    SelfUpdate {
        /// Absolute path of the CLI, or the bare name when detection failed.
        program: String,
        /// Arguments passed as an array, never through a shell.
        args: Vec<String>,
        /// The command as a person would type it.
        command: String,
    },
    /// Reinstall the npm package globally.
    Npm {
        /// Registry package, for example `@openai/codex`.
        package: String,
        /// The command as a person would type it.
        command: String,
    },
    /// Reinstall the package with bun, for a bun-global install.
    Bun {
        /// Registry package, for example `@openai/codex`.
        package: String,
        /// The command as a person would type it.
        command: String,
    },
    /// Reinstall the package with pnpm, for a pnpm-global install.
    ///
    /// A daemon older than ADR-161 reports these installs as
    /// [`Self::Manual`]; a view older than it shows this one's command.
    Pnpm {
        /// Registry package, for example `@openai/codex`.
        package: String,
        /// The command as a person would type it.
        command: String,
    },
    /// Reinstall the package with Yarn 1, for a `yarn global` install.
    Yarn {
        /// Registry package, for example `@openai/codex`.
        package: String,
        /// The command as a person would type it.
        command: String,
    },
    /// Upgrade the Homebrew formula or cask that installed the CLI.
    Homebrew {
        /// Formula or cask name, for example `codex`.
        name: String,
        /// Whether it is a cask (`brew upgrade --cask`).
        cask: bool,
        /// The command as a person would type it.
        command: String,
    },
    /// rein cannot run this here; `reason` says why, and the command is
    /// what a person would run instead.
    Manual {
        /// The command as a person would type it.
        command: String,
        /// Why rein cannot run it. Absent from a daemon older than ADR-161.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        reason: Option<HarnessManualReason>,
    },
    /// There is no known update source (for example Antigravity).
    Unavailable,
}

/// Why rein cannot update one harness CLI by itself (ADR-161).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HarnessManualReason {
    /// Nothing claims the install and the CLI has no updater of its own, and
    /// this machine has no npm to reinstall it with.
    NoPackageManager,
    /// Homebrew owns it, and rein runs as root, which Homebrew refuses.
    HomebrewAsRoot,
}

/// One harness installation and its available update.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HarnessVersionInfo {
    /// Which CLI this row describes.
    pub harness: HarnessKind,
    /// Version the installed CLI reports; `None` when it is not installed.
    pub installed: Option<String>,
    /// Newest version the registry publishes; `None` when unknown or offline.
    pub latest: Option<String>,
    /// Whether `latest` is strictly newer than `installed`.
    pub update_available: bool,
    /// How rein would update it.
    pub method: HarnessUpdateMethod,
    /// Absolute path of the detected CLI, for provenance.
    pub path: Option<String>,
    /// `true` when the CLI is on disk but did not report its version in
    /// time, and no earlier answer is known: it is installed, its version
    /// unknown. Absent (false) from an older daemon.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub version_timed_out: bool,
    /// For a harness that is not installed: whether `InstallHarness` can
    /// install it here (ADR-161). Absent for an installed one, and from a
    /// daemon older than ADR-161, which a client treats as "update rein on
    /// that machine first".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub install: Option<HarnessInstallOffer>,
}

/// Whether rein can install a missing harness on this machine (ADR-161).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HarnessInstallOffer {
    /// `InstallHarness` runs this vendor installer.
    Available {
        /// The installer, as a person would type it.
        command: String,
    },
    /// rein knows no installer for this harness on this platform.
    Unknown,
}

/// Which output stream one line came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HarnessOutputStream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// One step of a harness update, streamed while it runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HarnessUpdateEvent {
    /// One line of child-process output.
    Output {
        /// Harness being updated.
        harness: HarnessKind,
        /// Stream the line came from.
        stream: HarnessOutputStream,
        /// The complete line, without its newline.
        line: String,
    },
    /// The update finished and the version was re-detected.
    Finished {
        /// Harness that was updated.
        harness: HarnessKind,
        /// Whether the command exited successfully.
        ok: bool,
        /// A sentence for the person, safe to render verbatim.
        message: String,
        /// Version before the update, when known.
        from_version: Option<String>,
        /// Version after the update, when known.
        to_version: Option<String>,
        /// How it ended (ADR-161). Absent from older daemons, whose `ok`
        /// alone stands.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        outcome: Option<HarnessUpdateOutcome>,
        /// Why it did not update, as a code the client words in its own
        /// language; `message` keeps rein's English sentence and the log has
        /// the rest (ADR-161).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        reason: Option<HarnessUpdateReason>,
    },
}

/// How one harness update ended (ADR-161).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HarnessUpdateOutcome {
    /// The CLI now runs another (newer) version. `ok` is true.
    Updated,
    /// It already runs the newest version, so nothing ran. `ok` is true.
    AlreadyCurrent,
    /// The update ran but the CLI's version did not change while a newer
    /// one exists, for example Homebrew trailing npm or pnpm waiting for a
    /// release to age. It still needs an update; `ok` is false.
    StillOutdated,
    /// The update ran, but rein no longer finds the CLI. `ok` is false.
    NotFound,
    /// The update failed. `ok` is false.
    Failed,
}

/// Why a harness update did not update (ADR-161).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HarnessUpdateReason {
    /// The package manager could not write its global folder.
    PermissionDenied,
    /// The command asked for an administrator password; rein never uses sudo.
    PasswordPrompt,
    /// Homebrew refuses to run as root, which rein does here.
    HomebrewAsRoot,
    /// Homebrew has no newer version yet (it trails npm).
    HomebrewBehind,
    /// The machine's `yarn` is Yarn 2 or later, which has no global installs.
    YarnBerry,
    /// pnpm has no global bin folder for the user rein runs as.
    PnpmNoGlobalBin,
    /// pnpm's global bin folder is not on rein's `PATH` (pnpm 11 moved it to
    /// `PNPM_HOME/bin`).
    PnpmBinNotOnPath,
    /// pnpm installs a release only once it has aged past its
    /// `minimumReleaseAge`.
    PnpmReleaseAge,
    /// The package registry could not be reached.
    RegistryUnreachable,
    /// rein could not read the newest version from the registry, so it
    /// cannot tell whether the update would move forward (pnpm can resolve
    /// `latest` to an older release). Retryable.
    LatestUnknown,
    /// The package manager left an older version than was installed.
    Downgraded,
    /// The update ran past rein's time limit and was stopped.
    TimedOut,
    /// A turn started on the harness while the update waited.
    TurnRunning,
    /// rein cannot run this harness's update here (see its update method).
    NotRunnable,
}

/// One model a harness can run, as the harness (or its proxy) reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HarnessModel {
    /// The id passed back to the harness when a thread starts.
    pub id: String,
    /// Human label, when the source reports one.
    #[serde(default)]
    pub display_name: Option<String>,
    /// One-line description, when the source reports one.
    #[serde(default)]
    pub description: Option<String>,
    /// The model the harness itself runs when none is named, as it reports
    /// it (Codex's configured model or `isDefault`, the model Claude Code's
    /// `default` alias resolves to, OpenCode's configured model, an ACP
    /// session's `currentModelId`). The picker starts on it (else on the
    /// first model); rein never hard-codes one. At most one per list.
    #[serde(default)]
    pub is_default: bool,
    /// Reasoning-effort levels the CLI reports for this model (Claude Code's
    /// `supportedEffortLevels`, Codex's `supportedReasoningEfforts`), in the
    /// CLI's order. Empty when the CLI reports none.
    #[serde(default)]
    pub efforts: Vec<String>,
    // The CLI said this model has no effort control at all (Claude Code's
    // `supportsEffort: false`), so no level may be offered or sent for it.
    // Distinct from empty `efforts`, which only means the CLI listed none. A
    // plain comment, kept last: ts-rs writes a doc comment's field with a
    // trailing space before it.
    #[allow(missing_docs)]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub effort_unsupported: bool,
    // The reasoning level the CLI says this model runs at when none is named
    // (Codex's `defaultReasoningEffort`, an ACP session's current thought
    // level); the picker starts on it. Absent when the CLI does not say. A
    // plain comment, kept last: ts-rs writes a doc comment's field with a
    // trailing space before it.
    #[allow(missing_docs)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub default_effort: Option<String>,
}

/// Where a harness's model list came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HarnessModelSource {
    /// The harness CLI (or the configured ACP agent) itself listed the models.
    Harness,
    /// The harness is routed through a CLIProxyAPI profile; the list is that
    /// profile's catalogue.
    Proxy {
        /// Profile whose catalogue this is.
        profile_id: ProxyProfileId,
        /// The access key the catalogue was read with, the one the
        /// harness's toggle uses; `None` when the profile has no key. Absent
        /// from an older daemon.
        #[serde(default)]
        #[ts(optional = nullable)]
        access_key: Option<String>,
    },
}

/// Where model detection for one harness stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HarnessModelStatus {
    /// No list has been read yet and detection is running.
    Detecting,
    /// `models` is the last list read successfully.
    Ready,
    /// The last detection failed; `models` keeps the previous list, if any.
    Error,
    /// The harness is not installed on this host.
    Unavailable,
}

/// The cached model list for one harness (or one configured ACP agent) on
/// this host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HarnessModelCatalog {
    /// Harness this list belongs to.
    pub harness: HarnessKind,
    /// The configured ACP agent this list belongs to, for `acp`; every
    /// configured agent has its own list. `None` for the built-in harnesses.
    #[serde(default)]
    #[ts(optional)]
    pub agent_id: Option<String>,
    /// Detection state.
    pub status: HarnessModelStatus,
    /// Models in the order the source listed them. At most one is marked
    /// `is_default` (the one the harness runs when none is named); proxy
    /// catalogues mark none. No list carries a `default` placeholder entry.
    pub models: Vec<HarnessModel>,
    /// Who listed the models.
    pub source: HarnessModelSource,
    /// When `models` was read; `None` before the first successful read.
    pub fetched_at: Option<DateTime<Utc>>,
    /// Why the last detection failed, safe to render verbatim.
    pub error: Option<String>,
    /// Whether a re-detection is running right now.
    #[serde(default)]
    pub refreshing: bool,
    /// Orders copies of this catalogue: the daemon bumps it on every change
    /// (seeded from its start time, so it keeps rising across restarts). A
    /// client keeps whichever copy, from a reply or an event, is higher.
    #[serde(default)]
    #[ts(type = "number")]
    pub revision: u64,
}

/// What kind of entry a harness command is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HarnessCommandKind {
    /// A slash command the harness runs (`/compact`, a custom command file).
    Command,
    /// A skill the harness can be asked to use.
    Skill,
}

/// One command or skill a harness offers, for the composer's `/` menu.
///
/// Only what the harness itself reports (its own command list, an ACP
/// agent's `available_commands`, or a skill or command file it reads) is
/// listed; rein never adds a command a harness did not name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HarnessCommand {
    /// The name without its prefix (`compact`, `release-notes`).
    pub name: String,
    /// Whether it is a command or a skill.
    pub kind: HarnessCommandKind,
    /// What the composer inserts to run it: `/compact` for Claude Code,
    /// `$release-notes` for a Codex skill.
    pub invocation: String,
    /// The harness's own description, when it gives one.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub description: Option<String>,
    /// The arguments it takes, as the harness spells them (`<model>`).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub argument_hint: Option<String>,
}
