//! The program a built-in harness starts from, and an administrator's pin on it.
//!
//! Without a pin an adapter finds its CLI itself and starts it with rein's own
//! arguments. A managed computer may pin one program per built-in harness
//! (docs/managed-deployments.md): its path, arguments that go in front of
//! rein's own, and environment variables. A pinned adapter runs that file and
//! no other: nothing is looked up on `PATH`, and a pin that does not work is
//! an error, never a reason to use another copy.
//!
//! There is no shell and no expansion: every argument and value reaches the
//! program as written.
//!
//! Environment values stay out of what rein says. [`HarnessProgram`] prints
//! only their names, and [`HiddenValues`] takes them out of the CLI output
//! rein quotes in an error.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rein_protocol::HarnessKind;

use crate::versions::{
    Probed, START_DETECT_TTL, START_VERSION_TIMEOUT, VERSION_TIMEOUT, VersionError, probe_first,
};
use crate::{Detection, HarnessError, HarnessInstall};

/// The programs an administrator pinned, by the harness that runs them.
pub type ManagedPrograms = HashMap<HarnessKind, HarnessProgram>;

/// What starts one harness CLI: a file, the arguments in front of rein's own,
/// and extra environment variables. Only a pinned program has the last two.
#[derive(Clone, PartialEq, Eq)]
pub struct HarnessProgram {
    path: PathBuf,
    args: Vec<String>,
    env: BTreeMap<String, String>,
}

impl HarnessProgram {
    /// The CLI at `path`, started with rein's own arguments only.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        }
    }

    /// The program an administrator pinned for `kind`. Refuses one this
    /// adapter could not run as written; the reason never has an environment
    /// value in it.
    pub fn managed(
        kind: HarnessKind,
        path: impl Into<PathBuf>,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    ) -> Result<Self, String> {
        let path = path.into();
        if kind == HarnessKind::Acp {
            return Err("an ACP agent has no program of its own to pin".into());
        }
        if !path.is_absolute() {
            return Err("the path must be absolute".into());
        }
        // `cmd.exe` runs these and reads the arguments again by its own rules
        // (`%VAR%` expands), so they would not arrive as written.
        if cfg!(windows)
            && path.extension().is_some_and(|extension| {
                extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
            })
        {
            return Err("name the .exe; a .cmd or .bat file runs through cmd.exe".into());
        }
        if let Some(name) = env.keys().find(|name| is_reins_own(kind, name)) {
            return Err(format!(
                "`{name}` can't be set here: rein sets or follows it itself"
            ));
        }
        Ok(Self { path, args, env })
    }

    /// The file that runs.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The pinned arguments, which go in front of rein's own.
    pub(crate) fn args(&self) -> &[String] {
        &self.args
    }

    /// The pinned variables.
    pub(crate) fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    /// The value the CLI sees for `name`: the pinned one, else the one this
    /// process passes on.
    pub(crate) fn lookup(&self, name: &str) -> Option<String> {
        self.env
            .get(name)
            .cloned()
            .or_else(|| std::env::var(name).ok())
    }

    /// The command to add rein's own arguments to.
    pub fn command(&self) -> std::process::Command {
        let mut command = crate::models::command_for(&self.path);
        command.args(&self.args);
        self.apply_env(&mut command);
        command
    }

    /// Sets the pinned variables again, after a session's own: the
    /// administrator's value wins.
    pub(crate) fn apply_env(&self, command: &mut std::process::Command) {
        command.envs(&self.env);
    }

    /// The pinned values, to take out of CLI output rein quotes.
    pub fn hidden_values(&self) -> HiddenValues {
        HiddenValues::new(self.env.values())
    }
}

/// Without the environment's values: this ends up in logs.
impl std::fmt::Debug for HarnessProgram {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HarnessProgram")
            .field("path", &self.path)
            .field("args", &self.args)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl From<&Path> for HarnessProgram {
    fn from(path: &Path) -> Self {
        Self::new(path)
    }
}

impl From<&PathBuf> for HarnessProgram {
    fn from(path: &PathBuf) -> Self {
        Self::new(path)
    }
}

impl From<&HarnessProgram> for HarnessProgram {
    fn from(program: &HarnessProgram) -> Self {
        program.clone()
    }
}

/// Whether rein sets `name` for `kind`, keeps it from its agents, or reads the
/// harness's own files where it points. rein would look in the wrong folder,
/// or lose its session, if a pin changed one of these.
fn is_reins_own(kind: HarnessKind, name: &str) -> bool {
    let is = |other: &str| name.eq_ignore_ascii_case(other);
    let starts = |prefix: &str| {
        name.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    let scrubbed = match kind {
        HarnessKind::ClaudeCode => crate::claude_code::SCRUBBED_ENV,
        HarnessKind::Codex => crate::codex::SCRUBBED_ENV,
        HarnessKind::Opencode => crate::opencode::SCRUBBED_ENV,
        HarnessKind::Antigravity => crate::antigravity::SCRUBBED_ENV,
        HarnessKind::Acp => &[],
    };
    starts("REIN_")
        || starts("H4RN_")
        || starts("XDG_")
        || is("HOME")
        || is("USERPROFILE")
        || is("APPDATA")
        || is("LOCALAPPDATA")
        || crate::homes::home_variable(kind).is_some_and(is)
        || scrubbed.iter().any(|other| is(other))
}

/// Values shorter than this are left alone: `1` or `true` names nothing, and
/// taking it out would garble the message.
const HIDDEN_MIN_CHARS: usize = 6;

/// Values to take out of text before rein keeps or shows it.
#[derive(Clone, Default)]
pub struct HiddenValues(Arc<Vec<String>>);

impl HiddenValues {
    fn new<'a>(values: impl Iterator<Item = &'a String>) -> Self {
        let mut hidden: Vec<String> = values
            .flat_map(|value| value.lines())
            .map(str::trim)
            .filter(|value| value.chars().count() >= HIDDEN_MIN_CHARS)
            .map(str::to_owned)
            .collect();
        // Longest first, so a value inside another leaves nothing of it.
        hidden.sort_by_key(|value| std::cmp::Reverse(value.len()));
        Self(Arc::new(hidden))
    }

    /// `text` with every hidden value replaced.
    pub fn redact(&self, text: &str) -> String {
        self.0.iter().fold(text.to_owned(), |text, value| {
            text.replace(value.as_str(), "[managed]")
        })
    }
}

impl std::fmt::Debug for HiddenValues {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "HiddenValues({})", self.0.len())
    }
}

/// Asks a CLI for its version. The command has the pinned arguments and
/// environment; the adapter adds its `--version`.
pub(crate) type VersionProbe =
    fn(std::process::Command, Duration) -> Result<Option<String>, VersionError>;

/// One adapter's pinned program, and the install its last session start found.
#[derive(Debug)]
pub(crate) struct ManagedProgram {
    kind: HarnessKind,
    program: HarnessProgram,
    version: VersionProbe,
    started: Mutex<Option<(Instant, HarnessInstall)>>,
}

impl ManagedProgram {
    pub(crate) fn new(
        kind: HarnessKind,
        program: HarnessProgram,
        version: VersionProbe,
    ) -> Arc<Self> {
        Arc::new(Self {
            kind,
            program,
            version,
            started: Mutex::new(None),
        })
    }

    pub(crate) fn program(&self) -> &HarnessProgram {
        &self.program
    }

    fn probe(&self, timeout: Duration) -> Probed {
        probe_first([self.program.path.clone()], |_| {
            (self.version)(self.program.command(), timeout)
        })
    }

    /// Whether the pinned program is there and answers. Blocking.
    pub(crate) fn detect(&self) -> Detection {
        self.probe(VERSION_TIMEOUT).detection
    }

    /// The install a session start uses, asked for off the runtime. Like
    /// [`crate::versions::detect_for_start`], it is reused for a short while
    /// and stands in for a `--version` that timed out, but only ever names the
    /// pinned program.
    pub(crate) async fn detect_for_start(self: &Arc<Self>) -> Result<HarnessInstall, HarnessError> {
        let managed = Arc::clone(self);
        let detection = tokio::task::spawn_blocking(move || managed.find_for_start())
            .await
            .unwrap_or(Detection::Missing);
        let path = self.program.path.display();
        let message = match detection {
            Detection::Installed(install) => return Ok(install),
            Detection::Missing => format!(
                "the program an administrator chose for this agent, {path}, is missing, cannot \
                 run or did not report a version; ask them to check it"
            ),
            Detection::TimedOut => format!(
                "the program an administrator chose for this agent, {path}, did not report its \
                 version within {} s; try again",
                START_VERSION_TIMEOUT.as_secs()
            ),
        };
        Err(HarnessError::Spawn {
            harness: self.kind,
            message,
        })
    }

    fn find_for_start(&self) -> Detection {
        let remembered = self.started().clone();
        if let Some((at, install)) = &remembered
            && at.elapsed() < START_DETECT_TTL
            && self.program.path.is_file()
        {
            return Detection::Installed(install.clone());
        }
        match (self.probe(START_VERSION_TIMEOUT).detection, remembered) {
            (Detection::Installed(install), _) => {
                *self.started() = Some((Instant::now(), install.clone()));
                Detection::Installed(install)
            }
            // Slow, not gone.
            (Detection::TimedOut, Some((_, install))) => Detection::Installed(install),
            (Detection::TimedOut, None) => Detection::TimedOut,
            (Detection::Missing, _) => {
                *self.started() = None;
                Detection::Missing
            }
        }
    }

    fn started(&self) -> MutexGuard<'_, Option<(Instant, HarnessInstall)>> {
        self.started
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// What an adapter starts: its pinned program, else the CLI it found.
pub(crate) fn program_for(
    managed: Option<&Arc<ManagedProgram>>,
    install: &HarnessInstall,
) -> HarnessProgram {
    managed.map_or_else(
        || HarnessProgram::new(&install.path),
        |managed| managed.program.clone(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn absolute(name: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!(r"C:\tools\{name}.exe"))
        } else {
            PathBuf::from(format!("/opt/tools/{name}"))
        }
    }

    fn env(name: &str, value: &str) -> BTreeMap<String, String> {
        BTreeMap::from([(name.to_owned(), value.to_owned())])
    }

    #[test]
    fn a_pin_runs_its_file_with_its_arguments_first_and_nothing_expanded() {
        let program = HarnessProgram::managed(
            HarnessKind::Codex,
            absolute("codex"),
            vec!["-c".into(), "note=$HOME ~ %PATH% *".into()],
            env("OPENAI_BASE_URL", "https://gateway.example/$USER"),
        )
        .unwrap();
        let mut command = program.command();
        command.arg("app-server");
        assert_eq!(command.get_program(), absolute("codex").as_os_str());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["-c", "note=$HOME ~ %PATH% *", "app-server"]
        );
        // A session's own value gives way to the administrator's.
        command.env("OPENAI_BASE_URL", "http://127.0.0.1:1");
        program.apply_env(&mut command);
        assert_eq!(
            command.get_envs().collect::<Vec<_>>(),
            [(
                std::ffi::OsStr::new("OPENAI_BASE_URL"),
                Some(std::ffi::OsStr::new("https://gateway.example/$USER"))
            )]
        );
    }

    #[test]
    fn an_unpinned_program_adds_nothing() {
        let command = HarnessProgram::new("/usr/bin/claude").command();
        assert_eq!(command.get_args().count(), 0);
        assert_eq!(command.get_envs().count(), 0);
    }

    #[test]
    fn a_pin_rein_could_not_follow_is_refused_without_the_value() {
        let pin = |kind, path: PathBuf, env| HarnessProgram::managed(kind, path, Vec::new(), env);
        assert!(pin(HarnessKind::Codex, "codex".into(), BTreeMap::new()).is_err());
        assert!(pin(HarnessKind::Acp, absolute("agent"), BTreeMap::new()).is_err());
        for (kind, name) in [
            (HarnessKind::ClaudeCode, "CLAUDE_CONFIG_DIR"),
            (HarnessKind::ClaudeCode, "CLAUDE_CODE_ENTRYPOINT"),
            (HarnessKind::Codex, "CODEX_HOME"),
            (HarnessKind::Opencode, "OPENCODE_CONFIG_CONTENT"),
            (HarnessKind::Opencode, "XDG_DATA_HOME"),
            (HarnessKind::Antigravity, "AGY_SESSION_ID"),
            (HarnessKind::Antigravity, "HOME"),
            (HarnessKind::Antigravity, "rein_agy_path"),
        ] {
            let error = pin(kind, absolute("cli"), env(name, "hidden-value")).unwrap_err();
            assert!(error.contains(name), "{error}");
            assert!(!error.contains("hidden-value"), "{error}");
        }
        // Another harness's folder is no concern of this one.
        assert!(
            pin(
                HarnessKind::Codex,
                absolute("codex"),
                env("CLAUDE_CONFIG_DIR", "x")
            )
            .is_ok()
        );
    }

    #[test]
    fn environment_values_stay_out_of_debug_output_and_quoted_errors() {
        let program = HarnessProgram::managed(
            HarnessKind::ClaudeCode,
            absolute("claude"),
            Vec::new(),
            BTreeMap::from([
                ("GATEWAY".to_owned(), "https://gateway.example".to_owned()),
                (
                    "GATEWAY_PATH".to_owned(),
                    "https://gateway.example/v2".to_owned(),
                ),
                ("SWITCH".to_owned(), "1".to_owned()),
            ]),
        )
        .unwrap();
        let shown = format!("{program:?} {:?}", program.hidden_values());
        assert!(shown.contains("GATEWAY"), "{shown}");
        assert!(!shown.contains("gateway.example"), "{shown}");
        assert_eq!(
            program
                .hidden_values()
                .redact("1 failure: https://gateway.example/v2 and https://gateway.example"),
            "1 failure: [managed] and [managed]"
        );
    }

    #[cfg(unix)]
    mod processes {
        use super::*;

        fn version(
            mut command: std::process::Command,
            timeout: Duration,
        ) -> Result<Option<String>, VersionError> {
            command.arg("--version");
            let output = crate::versions::run_version(command, timeout)?;
            Ok(output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()))
        }

        fn managed(path: PathBuf) -> Arc<ManagedProgram> {
            let program = HarnessProgram::managed(
                HarnessKind::Codex,
                path,
                vec!["--profile=acme".into()],
                env("ACME", "gateway"),
            )
            .unwrap();
            ManagedProgram::new(HarnessKind::Codex, program, version)
        }

        #[tokio::test]
        async fn detection_asks_the_pinned_program_as_a_session_would_start_it() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("codex");
            crate::test_scripts::write_script(&path, "#!/bin/sh\necho \"$ACME $*\"\n");
            let managed = managed(path.clone());
            let expected = HarnessInstall {
                path,
                version: "gateway --profile=acme --version".into(),
            };
            assert_eq!(managed.detect(), Detection::Installed(expected.clone()));
            assert_eq!(managed.detect_for_start().await.unwrap(), expected);
        }

        #[tokio::test]
        async fn a_missing_pin_is_an_error_not_another_copy() {
            let dir = tempfile::tempdir().unwrap();
            // `sh` is on every PATH; a lookup by name would find it.
            let managed = managed(dir.path().join("sh"));
            assert_eq!(managed.detect(), Detection::Missing);
            let error = managed.detect_for_start().await.unwrap_err().to_string();
            assert!(error.contains("administrator"), "{error}");
            assert!(!error.contains("gateway"), "{error}");
        }
    }
}
