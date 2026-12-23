//! The argument lists rein passes to the system `ssh` (ADR-142).
//!
//! Key sign-in uses the person's own config and agent in BatchMode.
//! An explicit password enables only OpenSSH's password method and a
//! single askpass prompt. On top of the person's config, each session:
//!
//! - checks host keys strictly against the person's own known hosts, which
//!   it leaves to their config exactly as it is, plus the keys they confirmed
//!   in rein (`rein_known_hosts`), added beside the global files; it never
//!   accepts a new key by itself;
//! - forwards no agent and no X11, and runs no `LocalCommand` and no
//!   `RemoteCommand` from the config, so a host running agents cannot reach
//!   back into this computer and a `tmux attach` setup does not get in the way;
//! - ends the options with `--`, so the destination is never an option.
//!
//! A command uses the person's live master when there is one (their
//! `ControlPath`), so a host behind 2FA works once they open a master in a
//! terminal, but it never becomes a master itself (`ControlMaster=no`,
//! `ControlPersist=no`). rein ends each of its calls with everything in its
//! process group (`process`), and a master it created would leave its
//! `ProxyCommand` or `ProxyJump` helper in that group while the person's own
//! sessions came to depend on it: a timed-out call would then cut them off.
//! An existing master is the person's, outside rein's group, and stays
//! untouched.
//!
//! A forward never becomes a master or a mux client by accident: a direct one
//! opts out of multiplexing, and one through a live master holds a session
//! open and cancels its exact forward when it ends (`mux_forward_args`,
//! `cancel_args`), as T3 Code does (`packages/ssh/src/tunnel.ts`).

use std::path::Path;

use super::target::SshTarget;

/// How long `ssh` may take to connect before it gives up, in seconds.
pub const CONNECT_TIMEOUT_SECS: u32 = 10;

/// Seconds between keep-alives on every call that opens a session. A link
/// that stops answering for `ALIVE_INTERVAL_SECS × ALIVE_COUNT` seconds
/// (after sleep, a network change) ends the call with exit 255: a forward is
/// dialed again, and an upload or a pairing fails in about a minute instead
/// of waiting out its whole budget.
pub const ALIVE_INTERVAL_SECS: u32 = 15;
/// Unanswered keep-alives before a call ends.
pub const ALIVE_COUNT: u32 = 3;

/// Which known-hosts files a call checks besides the person's own, which it
/// never names: `ssh` reads those from their config, spaces and all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHosts {
    /// The global files, as `ssh -G` resolved them for this host.
    pub global_files: Vec<String>,
    /// The file of keys the person confirmed in rein.
    pub rein_file: String,
}

/// One path in an option's value: double-quoted, since a home folder may hold
/// a space (`ssh` reads double quotes in `-o` values), with Windows
/// backslashes written as slashes, which Windows' OpenSSH reads the same and
/// which its quote parser leaves alone.
fn quoted_path(path: &str) -> String {
    format!("\"{}\"", path.replace('"', "").replace('\\', "/"))
}

/// `"a" "b"`: a list option's value.
fn quoted_list(paths: &[String]) -> String {
    paths
        .iter()
        .map(|path| quoted_path(path))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The options every rein call carries.
///
/// `ConnectTimeout` bounds only the connection's setup; the keep-alives end an
/// authenticated connection whose traffic is black-holed.
///
/// rein's file goes in `GlobalKnownHostsFile`, after the global files the
/// person's config names: their own `UserKnownHostsFile` is never re-read or
/// rewritten, so a key that changed against it is still reported as changed.
pub fn common_options(known: &KnownHosts, password: bool) -> Vec<String> {
    let mut files = known.global_files.clone();
    files.push(known.rein_file.clone());
    let auth = if password {
        &[
            "BatchMode=no",
            "PreferredAuthentications=password",
            "PasswordAuthentication=yes",
            "NumberOfPasswordPrompts=1",
            "KbdInteractiveAuthentication=no",
            "PubkeyAuthentication=no",
            "ControlPath=none",
        ][..]
    } else {
        &["BatchMode=yes"][..]
    };
    auth.iter()
        .map(|option| (*option).to_owned())
        .chain([
            // Even a quiet config must report refusals and dropped connections.
            "LogLevel=INFO".to_owned(),
            format!("ConnectTimeout={CONNECT_TIMEOUT_SECS}"),
            format!("ServerAliveInterval={ALIVE_INTERVAL_SECS}"),
            format!("ServerAliveCountMax={ALIVE_COUNT}"),
            "StrictHostKeyChecking=yes".to_owned(),
            format!("GlobalKnownHostsFile={}", quoted_list(&files)),
            "UpdateHostKeys=no".to_owned(),
            "ForwardAgent=no".to_owned(),
            "ForwardX11=no".to_owned(),
            "PermitLocalCommand=no".to_owned(),
            "RemoteCommand=none".to_owned(),
            "RequestTTY=no".to_owned(),
        ])
        .flat_map(|option| ["-o".to_owned(), option])
        .collect()
}

/// `ssh -G -- target`: the person's config resolved for this host.
pub fn resolve_args(target: &SshTarget) -> Vec<String> {
    let mut args = vec!["-G".into()];
    target.append_to(&mut args);
    args
}

/// Runs `remote` on the host. A script goes on standard input to `sh -s`,
/// so it never passes through the person's login shell's quoting.
///
/// A live master is used as a client, but the call never starts one: see the
/// module notes. Options given here win over the person's config.
pub fn exec_args(
    target: &SshTarget,
    known: &KnownHosts,
    remote: &str,
    password: bool,
) -> Vec<String> {
    let mut args = vec![
        "-T".to_owned(),
        "-o".to_owned(),
        "ControlMaster=no".to_owned(),
        "-o".to_owned(),
        "ControlPersist=no".to_owned(),
    ];
    args.extend(common_options(known, password));
    target.append_to(&mut args);
    args.push(remote.into());
    args
}

/// `-L`'s value: this computer's loopback only, whatever `GatewayPorts` or
/// a master's own settings say.
pub fn forward_spec(local_port: u16, remote_host: &str, remote_port: u16) -> String {
    let remote_host = if remote_host.contains(':') {
        format!("[{remote_host}]")
    } else {
        remote_host.to_owned()
    };
    format!("127.0.0.1:{local_port}:{remote_host}:{remote_port}")
}

/// The options that reach the person's live master at `control_path` and
/// nothing else: no config (so no `ProxyCommand` dials out when the master
/// is gone), and the master's socket.
fn master_options(control_path: &str) -> Vec<String> {
    vec![
        "-F".into(),
        "none".into(),
        "-o".into(),
        format!("ControlPath={}", quoted_path(control_path)),
        "-o".into(),
        "ProxyCommand=false".into(),
        "-o".into(),
        "BatchMode=yes".into(),
    ]
}

/// `ssh -O check`: whether a master is live at `control_path`.
pub fn check_args(target: &SshTarget, control_path: &str) -> Vec<String> {
    let mut args = master_options(control_path);
    args.extend(["-O".into(), "check".into()]);
    target.append_to(&mut args);
    args
}

/// The forward through the person's live master (a host behind 2FA). A mux
/// client with `-N` exits once the master takes the forward, so this one
/// holds a session open on its standard input (`exec cat`): its exit means
/// the tunnel is gone. The master keeps the forward after it, so
/// [`cancel_args`] ends it.
pub fn mux_forward_args(
    target: &SshTarget,
    control_path: &str,
    local_port: u16,
    remote_host: &str,
    remote_port: u16,
) -> Vec<String> {
    let mut args = master_options(control_path);
    args.extend([
        "-o".into(),
        "ExitOnForwardFailure=yes".into(),
        "-o".into(),
        "ControlMaster=no".into(),
        "-T".into(),
        "-L".into(),
        forward_spec(local_port, remote_host, remote_port),
    ]);
    target.append_to(&mut args);
    args.push("sh -c 'exec cat >/dev/null'".into());
    args
}

/// `ssh -O cancel -L …`: ends exactly the forward [`mux_forward_args`] asked
/// the master for.
pub fn cancel_args(
    target: &SshTarget,
    control_path: &str,
    local_port: u16,
    remote_host: &str,
    remote_port: u16,
) -> Vec<String> {
    let mut args = master_options(control_path);
    args.extend([
        "-O".into(),
        "cancel".into(),
        "-L".into(),
        forward_spec(local_port, remote_host, remote_port),
    ]);
    target.append_to(&mut args);
    args
}

/// The forward to the host's daemon: bound to this computer's loopback only,
/// whatever `GatewayPorts` says, and gone if the port could not be bound. It
/// never becomes a master or a mux client: with `ControlMaster auto` and
/// `ControlPersist`, `ssh -N` would hand its forward to a background master
/// and exit, and the forward would outlive Remove.
pub fn forward_args(
    target: &SshTarget,
    known: &KnownHosts,
    local_port: u16,
    remote_host: &str,
    remote_port: u16,
    password: bool,
) -> Vec<String> {
    let mut args = vec![
        "-N".to_owned(),
        "-T".to_owned(),
        "-o".to_owned(),
        "ExitOnForwardFailure=yes".to_owned(),
        "-o".to_owned(),
        "ControlMaster=no".to_owned(),
        "-o".to_owned(),
        "ControlPersist=no".to_owned(),
        "-L".to_owned(),
        forward_spec(local_port, remote_host, remote_port),
    ];
    if !password {
        args.extend(["-o".into(), "ControlPath=none".into()]);
    }
    args.extend(common_options(known, password));
    target.append_to(&mut args);
    args
}

/// Reads the host's key without trusting it: `accept-new` into an empty file
/// of rein's own, and no way to sign in, so nothing runs on the host. The
/// key lands in `scan_file`, from which the person sees its fingerprint.
/// A master connection is not reused, since it would skip the key exchange.
pub fn scan_args(target: &SshTarget, scan_file: &Path, empty_file: &Path) -> Vec<String> {
    let path = |file: &Path| quoted_path(&file.display().to_string());
    let mut args: Vec<String> = [
        "BatchMode=yes".to_owned(),
        format!("ConnectTimeout={CONNECT_TIMEOUT_SECS}"),
        "StrictHostKeyChecking=accept-new".to_owned(),
        format!("UserKnownHostsFile={}", path(scan_file)),
        format!("GlobalKnownHostsFile={}", path(empty_file)),
        "HashKnownHosts=no".to_owned(),
        "ControlMaster=no".to_owned(),
        "ControlPath=none".to_owned(),
        "PubkeyAuthentication=no".to_owned(),
        "PasswordAuthentication=no".to_owned(),
        "KbdInteractiveAuthentication=no".to_owned(),
        "HostbasedAuthentication=no".to_owned(),
        "GSSAPIAuthentication=no".to_owned(),
        "NumberOfPasswordPrompts=0".to_owned(),
        "ForwardAgent=no".to_owned(),
        "ForwardX11=no".to_owned(),
        "PermitLocalCommand=no".to_owned(),
        // An alias with `RemoteCommand` would refuse the `exit` below
        // before the key exchange.
        "RemoteCommand=none".to_owned(),
    ]
    .into_iter()
    .flat_map(|option| ["-o".to_owned(), option])
    .collect();
    args.push("-T".to_owned());
    target.append_to(&mut args);
    args.push("exit".to_owned());
    args
}

/// Quotes `value` for a POSIX shell script: single quotes, with each `'`
/// written as `'\''`.
pub fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> KnownHosts {
        KnownHosts {
            global_files: vec![
                "/etc/ssh/ssh_known_hosts".into(),
                "/etc/ssh/ssh_known_hosts2".into(),
            ],
            rein_file: "/home/Jo Ann/Library/Application Support/rein/ssh_known_hosts".into(),
        }
    }

    fn option_values(args: &[String]) -> Vec<&str> {
        args.windows(2)
            .filter(|pair| pair[0] == "-o")
            .map(|pair| pair[1].as_str())
            .collect()
    }

    #[test]
    fn password_sessions_are_direct_and_strict_and_the_port_applies_to_every_call() {
        let target = SshTarget::parse("me@192.0.2.7:2222").unwrap();
        assert_eq!(target.host(), "192.0.2.7");
        assert_eq!(target.as_str(), "me@192.0.2.7:2222");
        let exec = exec_args(&target, &known(), "sh -s", true);
        let forward = forward_args(&target, &known(), 52011, "127.0.0.1", 47800, true);
        for args in [&exec, &forward] {
            let options = option_values(args);
            for expected in [
                "BatchMode=no",
                "StrictHostKeyChecking=yes",
                "NumberOfPasswordPrompts=1",
                "PreferredAuthentications=password",
                "PasswordAuthentication=yes",
                "PubkeyAuthentication=no",
                "KbdInteractiveAuthentication=no",
                "ControlPath=none",
                "ForwardAgent=no",
            ] {
                assert!(options.contains(&expected), "{expected} in {args:?}");
            }
            assert!(!options.contains(&"BatchMode=yes"));
        }
        for args in [
            exec,
            forward,
            resolve_args(&target),
            scan_args(&target, Path::new("scan"), Path::new("empty")),
            check_args(&target, "socket"),
            mux_forward_args(&target, "socket", 52011, "127.0.0.1", 47800),
            cancel_args(&target, "socket", 52011, "127.0.0.1", 47800),
        ] {
            assert!(
                args.windows(4)
                    .any(|args| args == ["-p", "2222", "--", "me@192.0.2.7"]),
                "{args:?}"
            );
        }
        assert_eq!(
            resolve_args(&SshTarget::parse("me@2001:db8::22").unwrap()),
            ["-G", "--", "me@2001:db8::22"]
        );
        for bad in [
            "box:0",
            "box:",
            ":22",
            "box:-1",
            "box:65536",
            "box:foo",
            "user:pass@box",
        ] {
            assert!(SshTarget::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn key_sign_in_is_batch_mode_strict_and_ends_options_before_the_target() {
        let target = SshTarget::parse("me@box").unwrap();
        let args = exec_args(&target, &known(), "sh -s", false);
        let options = option_values(&args);
        for expected in [
            "BatchMode=yes",
            "LogLevel=INFO",
            "StrictHostKeyChecking=yes",
            "ForwardAgent=no",
            "ForwardX11=no",
            "PermitLocalCommand=no",
            "RemoteCommand=none",
        ] {
            assert!(options.contains(&expected), "{expected} in {args:?}");
        }
        let separator = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(args[separator + 1], "me@box");
        assert_eq!(args[separator + 2], "sh -s");
        assert_eq!(args.len(), separator + 3);
        // No option sits after the separator.
        assert!(args[separator + 1..].iter().all(|arg| arg != "-o"));
    }

    #[test]
    fn every_session_ends_when_the_link_stops_answering() {
        // An upload or a pairing over a link that went silent (sleep, a
        // network change) ends in about a minute, like a forward, instead of
        // waiting out its whole budget.
        let target = SshTarget::parse("me@box").unwrap();
        let exec = exec_args(&target, &known(), "cat > ~/.rein/bin/reind.part", false);
        let forward = forward_args(&target, &known(), 52011, "127.0.0.1", 47800, false);
        for args in [&exec, &forward] {
            let options = option_values(args);
            for expected in [
                "ConnectTimeout=10",
                "ServerAliveInterval=15",
                "ServerAliveCountMax=3",
            ] {
                assert_eq!(
                    options.iter().filter(|option| **option == expected).count(),
                    1,
                    "{expected} once in {args:?}"
                );
            }
        }
    }

    #[test]
    fn a_command_uses_a_live_master_but_never_starts_one() {
        // A master rein started would keep its proxy helper in rein's
        // process group, which a timed-out call ends, cutting off every
        // session the person had multiplexed through it since.
        let target = SshTarget::parse("me@box").unwrap();
        let args = exec_args(&target, &known(), "sh -s", false);
        let options = option_values(&args);
        assert!(options.contains(&"ControlMaster=no"), "{args:?}");
        assert!(options.contains(&"ControlPersist=no"), "{args:?}");
        // The person's ControlPath is left alone, so a live master (a host
        // behind 2FA) is still used.
        assert!(
            options
                .iter()
                .all(|option| !option.starts_with("ControlPath=")),
            "{args:?}"
        );
    }

    /// The real `ssh`, when this computer has one: the options rein passes
    /// win over a config that would make the call a persistent master, and
    /// the config's `ProxyJump` and `ControlPath` still apply.
    #[cfg(unix)]
    #[test]
    fn the_persons_control_master_config_cannot_make_a_call_a_master() {
        let Ok(found) = std::process::Command::new("ssh").arg("-V").output() else {
            eprintln!("no ssh here: skipped");
            return;
        };
        if !found.status.success() {
            eprintln!("no working ssh here: skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::write(
            &config,
            "Host box\n  ControlMaster auto\n  ControlPersist yes\n  ControlPath /tmp/rein-test-cm-%r@%h:%p\n  ProxyJump jump.example\n",
        )
        .unwrap();
        let target = SshTarget::parse("box").unwrap();
        let mut args = vec![
            "-G".to_owned(),
            "-F".to_owned(),
            config.display().to_string(),
        ];
        args.extend(exec_args(&target, &known(), "sh -s", false));
        let output = std::process::Command::new("ssh")
            .args(&args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let resolved = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<&str> = resolved.lines().collect();
        for expected in [
            "controlmaster false",
            "controlpersist no",
            "proxyjump jump.example",
        ] {
            assert!(lines.contains(&expected), "{expected} in {resolved}");
        }
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("controlpath /tmp/rein-test-cm-")),
            "{resolved}"
        );
    }

    #[test]
    fn reins_keys_sit_beside_the_global_files_and_the_persons_are_left_alone() {
        let options = common_options(&known(), false);
        let values = option_values(&options);
        // The person's own files stay their config's, spaces and all: a key
        // that changed there is still refused as changed.
        assert!(
            values
                .iter()
                .all(|option| !option.starts_with("UserKnownHostsFile=")),
            "{values:?}"
        );
        let global = values
            .iter()
            .find(|option| option.starts_with("GlobalKnownHostsFile="))
            .unwrap();
        assert_eq!(
            *global,
            "GlobalKnownHostsFile=\"/etc/ssh/ssh_known_hosts\" \"/etc/ssh/ssh_known_hosts2\" \
             \"/home/Jo Ann/Library/Application Support/rein/ssh_known_hosts\""
        );
    }

    #[test]
    fn the_forward_binds_loopback_only_and_fails_rather_than_half_works() {
        let target = SshTarget::parse("box").unwrap();
        let args = forward_args(&target, &known(), 52011, "127.0.0.1", 47800, false);
        let local = args.iter().position(|arg| arg == "-L").unwrap();
        assert_eq!(args[local + 1], "127.0.0.1:52011:127.0.0.1:47800");
        assert!(args.contains(&"-N".to_owned()));
        let options = option_values(&args);
        assert!(options.contains(&"ExitOnForwardFailure=yes"));
        // Never a master, never a mux client of one.
        for expected in ["ControlMaster=no", "ControlPath=none", "ControlPersist=no"] {
            assert!(options.contains(&expected), "{expected} in {args:?}");
        }
        assert_eq!(args.last().unwrap(), "box");

        let v6 = forward_args(&target, &known(), 52011, "::1", 47800, false);
        let local = v6.iter().position(|arg| arg == "-L").unwrap();
        assert_eq!(v6[local + 1], "127.0.0.1:52011:[::1]:47800");
    }

    #[test]
    fn a_forward_through_a_live_master_holds_a_session_and_is_cancelled_exactly() {
        let target = SshTarget::parse("me@2fa-box").unwrap();
        let path = "/home/me/.ssh/cm-me@2fa-box:22";
        let args = mux_forward_args(&target, path, 52011, "127.0.0.1", 47800);
        let options = option_values(&args);
        assert!(options.contains(&"ControlPath=\"/home/me/.ssh/cm-me@2fa-box:22\""));
        assert!(options.contains(&"ProxyCommand=false"));
        assert!(options.contains(&"ControlMaster=no"));
        assert!(!args.contains(&"-N".to_owned()), "a session holds it open");
        let local = args.iter().position(|arg| arg == "-L").unwrap();
        assert_eq!(args[local + 1], "127.0.0.1:52011:127.0.0.1:47800");
        let separator = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(
            &args[separator + 1..],
            ["me@2fa-box", "sh -c 'exec cat >/dev/null'"]
        );

        let cancel = cancel_args(&target, path, 52011, "127.0.0.1", 47800);
        let op = cancel.iter().position(|arg| arg == "-O").unwrap();
        assert_eq!(cancel[op + 1], "cancel");
        assert_eq!(cancel[op + 2], "-L");
        assert_eq!(cancel[op + 3], "127.0.0.1:52011:127.0.0.1:47800");
        assert_eq!(cancel.last().unwrap(), "me@2fa-box");

        let check = check_args(&target, path);
        assert_eq!(
            &check[check.len() - 4..],
            ["-O", "check", "--", "me@2fa-box"]
        );
        assert_eq!(&check[..2], ["-F", "none"]);
    }

    #[test]
    fn a_key_scan_can_sign_in_with_nothing_and_writes_only_reins_file() {
        let target = SshTarget::parse("box").unwrap();
        let args = scan_args(
            &target,
            Path::new("/tmp/scan/known"),
            Path::new("/tmp/scan/empty"),
        );
        let options = option_values(&args);
        assert!(options.contains(&"StrictHostKeyChecking=accept-new"));
        assert!(options.contains(&"UserKnownHostsFile=\"/tmp/scan/known\""));
        assert!(options.contains(&"PubkeyAuthentication=no"));
        assert!(options.contains(&"PasswordAuthentication=no"));
        assert!(options.contains(&"ControlPath=none"));
        assert!(options.contains(&"RemoteCommand=none"));
        let separator = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(&args[separator + 1..], ["box", "exit"]);
    }

    #[test]
    fn resolving_reads_the_config_for_the_target_only() {
        let target = SshTarget::parse("alias").unwrap();
        assert_eq!(resolve_args(&target), ["-G", "--", "alias"]);
    }

    #[test]
    fn windows_paths_reach_ssh_with_slashes() {
        assert_eq!(
            quoted_path("C:\\Users\\Jo Ann\\.ssh\\known_hosts"),
            "\"C:/Users/Jo Ann/.ssh/known_hosts\""
        );
    }

    #[test]
    fn shell_quoting_survives_quotes_and_spaces() {
        assert_eq!(sh_quote("/opt/rein/bin/reind"), "'/opt/rein/bin/reind'");
        assert_eq!(sh_quote("it's here"), "'it'\\''s here'");
    }
}
