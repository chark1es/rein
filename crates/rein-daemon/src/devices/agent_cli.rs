//! The thread-bound device command (ADR-153).
//!
//! `device_open` gives an agent a command of its own for the device it
//! opened: `agent-device` (`npm install -g agent-device`), which launches
//! apps, opens links, reads the screen's elements and more. The command is a
//! small launcher under rein's data folder that runs `reind device-cli`,
//! which adds the device and the thread's own session to each call and
//! refuses a call that names another.
//!
//! The launcher works only while the device is open in that thread and both
//! Labs switches are on: `reind device-cli` reads them itself for every call,
//! and again while a call runs, and ends the call when one goes off. The
//! folder of launchers is emptied when rein starts.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use rein_protocol::ThreadId;
use serde::{Deserialize, Serialize};

use super::command;
use super::hosts::{Reach, Route, remote_command};
use super::providers::RemoteDaemon;
use super::{DeviceSettings, parse};

/// The launchers' folder in the data folder.
const TARGETS_DIR: &str = "device/targets";
/// `agent-device`'s own state, apart from the person's.
const STATE_DIR: &str = "device/agent-device";
/// How often a running call checks that it may go on.
const RECHECK: Duration = Duration::from_millis(500);
/// How long after a command is taken away a call it was running may go on.
pub(super) const LINGER: Duration = Duration::from_secs(1);
/// How long asking an emulator which AVD it runs may take.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(10);
/// How long ending a session may take.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(15);

/// The `agent-device` commands an agent may run: those that act on the bound
/// device. Left out are the ones that manage connections and daemons, start
/// or stop devices, or read steps with targets of their own from elsewhere.
const COMMANDS: &[&str] = &[
    "alert",
    "app-switcher",
    "apps",
    "appstate",
    "back",
    "click",
    "clipboard",
    "close",
    "diff",
    "fill",
    "find",
    "focus",
    "get",
    "home",
    "install",
    "install-from-source",
    "is",
    "keyboard",
    "logs",
    "longpress",
    "network",
    "open",
    "perf",
    "pinch",
    "press",
    "push",
    "record",
    "reinstall",
    "rotate",
    "screenshot",
    "scroll",
    "scrollintoview",
    "settings",
    "snapshot",
    "swipe",
    "trace",
    "trigger-app-event",
    "type",
    "wait",
];

/// Options that would point a call at another device, session or daemon.
const BOUND_OPTIONS: &[&str] = &[
    "--android-device-allowlist",
    "--config",
    "--device",
    "--ios-simulator-device-set",
    "--platform",
    "--proxy-base-url",
    "--remote-config",
    "--run-id",
    "--serial",
    // Turning a device off is device_close's, which checks who else uses it.
    "--shutdown",
    "--state-dir",
    "--target",
    "--tenant",
    "--udid",
    "--vendor",
];
/// The same, by how they start.
const BOUND_PREFIXES: &[&str] = &["--daemon-", "--lease-", "--provider", "--session"];

/// The emulator a serial has to be running for a call to go ahead: another
/// one can take the serial after this one stops.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Confirm {
    adb: PathBuf,
    serial: String,
    avd: String,
}

/// What one launcher is bound to, as its folder's `target.json` holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Target {
    /// The Labs switches' file.
    settings: PathBuf,
    /// `agent-device`, on the device's computer.
    program: PathBuf,
    /// The options every call gets: the device and the session.
    bound: Vec<String>,
    /// `agent-device`'s state folder, on the device's computer.
    state_dir: String,
    /// `PATH` for a call on this computer.
    path: Option<String>,
    route: Route,
    confirm: Option<Confirm>,
    /// The daemon a device provider runs for the device: its address and
    /// token, for this computer's `agent-device`. The token is good for this
    /// device only.
    #[serde(default)]
    daemon: Vec<(String, String)>,
    /// Whether ending the session would give the device back, which is
    /// device_close's.
    #[serde(default)]
    holds_lease: bool,
}

/// Which device a launcher is for.
#[derive(Clone, Debug)]
pub struct Bind<'a> {
    /// The thread it belongs to.
    pub thread: &'a ThreadId,
    /// The device's id with its host.
    pub device: &'a str,
    /// The `adb` serial or the Simulator's UDID.
    pub raw: &'a str,
    /// Whether it is a Simulator.
    pub ios: bool,
    /// The emulator's AVD, when it is one: without it an emulator gets no
    /// command.
    pub avd: Option<&'a str>,
    /// The device's own daemon, when a device provider has it.
    pub daemon: Option<RemoteDaemon>,
}

/// A device's command for one thread. Dropping it removes the command.
#[derive(Debug)]
pub struct Launcher {
    dir: PathBuf,
    /// The command's path.
    pub command: PathBuf,
    program: PathBuf,
    bound: Vec<String>,
    state_dir: String,
    reach: Reach,
    daemon: Option<RemoteDaemon>,
}

impl Drop for Launcher {
    fn drop(&mut self) {
        self.revoke();
    }
}

fn targets_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(TARGETS_DIR)
}

/// A new folder for the state of an `agent-device` connected to a leased
/// device; emptied with the launchers.
pub(super) fn leased_dir(data_dir: &Path) -> PathBuf {
    targets_dir(data_dir).join(format!("lease-{:016x}", rand::random::<u64>()))
}

/// Removes every launcher: none outlives the daemon that wrote it.
pub fn clear(data_dir: &Path) {
    let _ = std::fs::remove_dir_all(targets_dir(data_dir));
}

/// A thread's session for one device: no two threads share one, and the name
/// says nothing about either.
fn session(thread: &ThreadId, device: &str) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(thread.as_str().as_bytes());
    hash.update(&[0]);
    hash.update(device.as_bytes());
    format!("rein-{}", &hash.finalize().to_hex()[..24])
}

pub(super) fn private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// The launcher's name and text: it runs `reind device-cli` with whatever it
/// is given.
fn script(reind: &Path, target: &Path) -> (&'static str, String) {
    let (reind, target) = (reind.to_string_lossy(), target.to_string_lossy());
    if cfg!(windows) {
        let quoted = |value: &str| format!("\"{}\"", value.replace('%', "%%"));
        (
            "agent-device.cmd",
            format!(
                "@echo off\r\n{} device-cli --target {} -- %*\r\n",
                quoted(&reind),
                quoted(&target)
            ),
        )
    } else {
        (
            "agent-device",
            format!(
                "#!/bin/sh\nexec {} device-cli --target {} -- \"$@\"\n",
                super::hosts::sh_word(&reind),
                super::hosts::sh_word(&target)
            ),
        )
    }
}

impl Launcher {
    /// Writes the command for `bind`, or `None` when the device's computer
    /// has no `agent-device`.
    pub async fn write(
        data_dir: &Path,
        settings: &Path,
        reind: &Path,
        reach: &Reach,
        bind: Bind<'_>,
    ) -> Result<Option<Self>, String> {
        let Some(program) = reach.tools.agent_device.clone() else {
            return Ok(None);
        };
        let own_session = session(bind.thread, bind.device);
        let given = bind.daemon.as_ref();
        let session = given
            .and_then(|daemon| daemon.session.clone())
            .unwrap_or_else(|| own_session.clone());
        let (platform, flag) = if bind.ios {
            ("ios", "--udid")
        } else {
            ("android", "--serial")
        };
        let confirm = bind
            .avd
            .zip(reach.tools.adb.clone())
            .map(|(avd, adb)| Confirm {
                adb,
                serial: bind.raw.to_owned(),
                avd: avd.to_owned(),
            });
        // Its serial is any emulator's: a command that can't tell which one
        // it was made for would drive the next one to take it.
        if confirm.is_none()
            && bind.daemon.is_none()
            && !bind.ios
            && parse::is_emulator_serial(bind.raw)
        {
            return Err(super::UNNAMED_EMULATOR.to_owned());
        }
        let mut bound = match &bind.daemon {
            // It has one device; its id here is rein's, not one it knows.
            Some(daemon) => daemon.bound.clone(),
            None => ["--platform", platform, flag, bind.raw]
                .map(str::to_owned)
                .to_vec(),
        };
        bound.extend(["--session".to_owned(), session]);
        let failed =
            |error: std::io::Error| format!("the device command could not be written: {error}");
        let state_dir = match (&reach.home, given.and_then(|d| d.state_dir.as_ref())) {
            (_, Some(dir)) => dir.to_string_lossy().into_owned(),
            (Some(home), None) => {
                let dir = format!("{home}/.rein/{STATE_DIR}");
                let args = ["-p", "-m", "700", &dir].map(str::to_owned);
                reach
                    .exec
                    .run(Path::new("mkdir"), &args, CONFIRM_TIMEOUT)
                    .await?;
                dir
            }
            (None, None) => {
                let dir = data_dir.join(STATE_DIR);
                private_dir(&dir).map_err(failed)?;
                dir.to_string_lossy().into_owned()
            }
        };
        let target = Target {
            settings: settings.to_owned(),
            program: program.clone(),
            bound: bound.clone(),
            state_dir: state_dir.clone(),
            path: std::env::var("PATH").ok(),
            route: reach.exec.route(),
            confirm,
            daemon: bind.daemon.as_ref().map(daemon_vars).unwrap_or_default(),
            holds_lease: bind.daemon.as_ref().is_some_and(|d| d.holds_lease),
        };
        // A folder no other command had: one that is taken away late, or
        // called late, never touches the one that came after it.
        let folder = format!("{own_session}-{:016x}", rand::random::<u64>());
        let dir = targets_dir(data_dir).join(folder);
        private_dir(&dir).map_err(failed)?;
        let file = dir.join("target.json");
        let bytes = serde_json::to_vec(&target).map_err(|error| error.to_string())?;
        crate::rewind::write_atomic(&file, &bytes)?;
        let (name, text) = script(reind, &file);
        let command = dir.join(name);
        crate::rewind::write_atomic(&command, text.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700))
                .map_err(failed)?;
        }
        Ok(Some(Self {
            dir,
            command,
            program,
            bound,
            state_dir,
            reach: reach.clone(),
            daemon: bind.daemon,
        }))
    }

    /// Takes the command away, whoever still holds this: new calls are
    /// refused, and one under way ends within [`LINGER`].
    pub fn revoke(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    /// Whether the command still is there and is what `reach` would give.
    pub fn serves(&self, reach: &Reach) -> bool {
        reach.tools.agent_device.as_ref() == Some(&self.program) && self.command.exists()
    }

    /// Whether it drives the one session its device has, which no other
    /// thread may use meanwhile.
    pub fn exclusive(&self) -> bool {
        self.daemon
            .as_ref()
            .is_some_and(|daemon| daemon.session.is_some())
    }

    /// Ends the thread's `agent-device` session, so the device is free for
    /// another thread. Best effort: there may be none.
    pub async fn end_session(&self) {
        if self.daemon.as_ref().is_some_and(|d| d.holds_lease) {
            // It would give the device back, which nobody asked for here.
            return;
        }
        let mut args = vec!["close".to_owned()];
        args.extend(self.bound.iter().cloned());
        let state = self.state_dir.as_str();
        let ended = match self.reach.exec.route() {
            Route::Local => {
                let mut command = tokio::process::Command::new(&self.program);
                command.args(&args);
                own_environment(&mut command, state, None);
                command.envs(self.daemon.as_ref().map(daemon_vars).unwrap_or_default());
                command::output(command, CLOSE_TIMEOUT).await.map(|_| ())
            }
            Route::Ssh {
                ssh,
                args: mut to,
                path,
            } => {
                to.push(remote_command(
                    &path,
                    &remote_vars(state),
                    &self.program,
                    &args,
                ));
                command::run(&ssh, &to, CLOSE_TIMEOUT).await.map(|_| ())
            }
        };
        if let Err(error) = ended {
            tracing::debug!(%error, "no device session to end");
        }
    }
}

const NO_NOTIFIER: (&str, &str) = ("AGENT_DEVICE_NO_UPDATE_NOTIFIER", "1");

fn remote_vars(state: &str) -> [(&str, &str); 2] {
    [("AGENT_DEVICE_STATE_DIR", state), NO_NOTIFIER]
}

/// Gives a local `agent-device` rein's own state folder, and none of the
/// person's settings for it: those can name another daemon or device.
fn own_environment(command: &mut tokio::process::Command, state: &str, path: Option<&str>) {
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("AGENT_DEVICE_") {
            command.env_remove(name);
        }
    }
    command.envs(remote_vars(state));
    if let Some(path) = path {
        command.env("PATH", path);
    }
}

/// What points `agent-device` at a device provider's daemon.
fn daemon_vars(daemon: &RemoteDaemon) -> Vec<(String, String)> {
    let mut vars = vec![(
        "AGENT_DEVICE_DAEMON_AUTH_TOKEN".to_owned(),
        daemon.token.clone(),
    )];
    vars.extend(
        daemon
            .url
            .clone()
            .map(|url| ("AGENT_DEVICE_DAEMON_BASE_URL".to_owned(), url)),
    );
    vars
}

/// Gives a local `agent-device` the environment that reaches `daemon`, with
/// its state in `dir`.
pub(super) fn remote_environment(
    command: &mut tokio::process::Command,
    daemon: &RemoteDaemon,
    dir: &Path,
) {
    own_environment(command, &dir.to_string_lossy(), None);
    command.envs(daemon_vars(daemon));
}

/// The version of the `agent-device` at `program`, when it says one.
pub async fn version(program: &Path) -> Option<String> {
    let output = command::run(program, &["--version".to_owned()], CONFIRM_TIMEOUT)
        .await
        .ok()?;
    let version = output.text().trim().trim_start_matches('v').to_owned();
    semver::Version::parse(&version).ok().map(|v| v.to_string())
}

/// Whether `args` only ask for help or the version.
fn informational(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        None | Some("help" | "--help" | "-h" | "--version" | "version") => true,
        Some(first) => {
            COMMANDS.contains(&first)
                && args
                    .iter()
                    .take_while(|arg| *arg != "--")
                    .any(|arg| arg == "--help" || arg == "-h")
        }
    }
}

/// The arguments `agent-device` gets for a call with `args`: its own, then
/// the bound ones, before any `--`. Refuses a command or option that would
/// leave the bound device.
fn compose(args: &[String], bound: &[String]) -> Result<Vec<String>, String> {
    if informational(args) {
        return Ok(args.to_vec());
    }
    let name = args[0].as_str();
    if name.starts_with('-') {
        return Err("put the command before its options".into());
    }
    if !COMMANDS.contains(&name) {
        return Err(format!(
            "`{name}` is not available here: rein manages which device this command drives. Use device_open and device_close to open, start or stop one"
        ));
    }
    let end = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    let (options, rest) = args.split_at(end);
    for option in options.iter().filter(|arg| arg.starts_with("--")) {
        let flag = option.split('=').next().unwrap_or(option);
        if BOUND_OPTIONS.contains(&flag) || BOUND_PREFIXES.iter().any(|p| flag.starts_with(p)) {
            return Err(format!(
                "`{flag}` is not available here: rein sets the device and session, and device_close turns a device off"
            ));
        }
    }
    let mut all = options.to_vec();
    all.extend(bound.iter().cloned());
    all.extend(rest.iter().cloned());
    Ok(all)
}

const CLOSED: &str = "this device is not open in this thread any more. Call device_open again";
const OFF: &str = "agents can't use devices on this computer. The person can turn it on in Settings → Labs → Devices";

/// Why a call may not run now, if it may not.
fn refusal(file: &Path, target: &Target) -> Option<&'static str> {
    if !file.exists() {
        return Some(CLOSED);
    }
    let settings: DeviceSettings = std::fs::read(&target.settings)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    (!settings.enabled || !settings.agent_tools).then_some(OFF)
}

impl Target {
    /// Refuses when the serial runs another emulator than the one opened.
    async fn confirm(&self) -> Result<(), String> {
        let Some(confirm) = &self.confirm else {
            return Ok(());
        };
        let args = ["-s", &confirm.serial, "emu", "avd", "name"].map(str::to_owned);
        let output = match &self.route {
            Route::Local => command::run(&confirm.adb, &args, CONFIRM_TIMEOUT).await,
            Route::Ssh {
                ssh,
                args: to,
                path,
            } => {
                let mut to = to.clone();
                to.push(remote_command(path, &[], &confirm.adb, &args));
                command::run(ssh, &to, CONFIRM_TIMEOUT).await
            }
        }?;
        if parse::emu_avd_name(&output.text()).as_deref() == Some(confirm.avd.as_str()) {
            Ok(())
        } else {
            Err("another emulator has taken this device's place. Call device_list, then device_open".into())
        }
    }

    fn command(&self, args: &[String]) -> tokio::process::Command {
        match &self.route {
            Route::Local => {
                let mut command = tokio::process::Command::new(&self.program);
                command.args(args);
                own_environment(&mut command, &self.state_dir, self.path.as_deref());
                command.envs(self.daemon.iter().map(|(name, value)| (name, value)));
                command
            }
            Route::Ssh {
                ssh,
                args: to,
                path,
            } => {
                let mut command = tokio::process::Command::new(ssh);
                command.args(to).arg(remote_command(
                    path,
                    &remote_vars(&self.state_dir),
                    &self.program,
                    args,
                ));
                command
            }
        }
    }
}

/// `reind device-cli --target <file> -- <args>`: runs one call of a thread's
/// device command and returns its exit code.
pub async fn run(file: &Path, args: &[String]) -> Result<i32, String> {
    let target: Target = std::fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(CLOSED)?;
    if let Some(reason) = refusal(file, &target) {
        return Err(reason.into());
    }
    let composed = compose(args, &target.bound)?;
    if !informational(args) {
        if target.holds_lease && args[0] == "close" {
            return Err("`close` would give this device back to its pool. Use device_close with shutdown for that, or open another app".into());
        }
        target.confirm().await?;
        // Asking took a moment.
        if let Some(reason) = refusal(file, &target) {
            return Err(reason.into());
        }
    }
    let mut child = target
        .command(&composed)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("agent-device could not start: {error}"))?;
    loop {
        tokio::select! {
            ended = child.wait() => {
                let status = ended.map_err(|error| error.to_string())?;
                return Ok(status.code().unwrap_or(1));
            }
            () = tokio::time::sleep(RECHECK) => {
                if let Some(reason) = refusal(file, &target) {
                    let _ = child.kill().await;
                    return Err(reason.into());
                }
            }
        }
    }
}

/// How an agent uses the command it was given.
pub fn quick_start(command: &Path, ios: bool, host: Option<&str>) -> String {
    let run = command.to_string_lossy();
    let run = if cfg!(windows) {
        format!("\"{run}\"")
    } else {
        super::hosts::sh_word(&run)
    };
    let mut lines = vec![
        format!(
            "Drive it with {run}. It is bound to this device and this thread, so it takes no --platform, --udid, --serial or --session."
        ),
        "Run open <app> before snapshots or input; apps lists what is installed.".to_owned(),
        format!("  {run} open <bundle-or-package-id> --relaunch"),
        format!("  {run} open <bundle-or-package-id> <deep-link-url>"),
        format!("  {run} snapshot -i   # the screen's elements, with @eN refs"),
        format!("  {run} press @e3"),
        format!("  {run} fill @e5 \"text\""),
        format!("  {run} help <command>"),
        "Prefer refs over positions. device_screenshot shows you the screen.".to_owned(),
    ];
    if ios {
        lines.push(
            "The first command on a Simulator builds a test runner and can take a few minutes."
                .to_owned(),
        );
    }
    if let Some(host) = host {
        lines.push(format!(
            "It runs on {host}, so file paths in its arguments are paths on that computer."
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    fn bound() -> Vec<String> {
        words("--platform ios --udid U --session S")
    }

    #[test]
    fn a_call_gets_the_device_and_session_before_any_double_dash() {
        assert_eq!(
            compose(&words("open com.app myapp://x"), &bound()).unwrap(),
            words("open com.app myapp://x --platform ios --udid U --session S")
        );
        assert_eq!(
            compose(&words("fill @e5 -- --session"), &bound()).unwrap(),
            words("fill @e5 --platform ios --udid U --session S -- --session")
        );
        assert_eq!(
            compose(&words("help open"), &bound()).unwrap(),
            words("help open")
        );
    }

    #[test]
    fn a_call_cannot_leave_its_device_or_session() {
        for line in [
            "open app --udid OTHER",
            "open app --serial=emulator-5556",
            "snapshot --session other",
            "snapshot --session-lock none",
            "snapshot --config /tmp/x",
            "snapshot --daemon-base-url http://x",
            "snapshot --state-dir /tmp",
            "close --shutdown",
            "daemon stop",
            "connect proxy",
            "devices",
            "batch --steps x",
            "shutdown",
            "daemon --help",
            "--udid OTHER open app",
        ] {
            assert!(compose(&words(line), &bound()).is_err(), "{line}");
        }
    }

    #[test]
    fn threads_and_devices_have_sessions_of_their_own() {
        let one = ThreadId::new("t1");
        let two = ThreadId::new("t2");
        assert_eq!(session(&one, "a"), session(&one, "a"));
        assert_ne!(session(&one, "a"), session(&two, "a"));
        assert_ne!(session(&one, "a"), session(&one, "mini/a"));
    }
}
