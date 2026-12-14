//! The argument lists rein passes to the system `ssh` (ADR-142).
//!
//! rein runs the person's own `ssh` with their config and keys, and never
//! asks for or stores a password: every call is `BatchMode`, so a host that
//! would need typing fails at once with an error rein can explain. On top of
//! the person's config, every call:
//!
//! - checks host keys strictly against the person's known hosts plus the keys
//!   they confirmed in rein (`rein_known_hosts`), and never accepts a new key
//!   by itself;
//! - forwards no agent and no X11, and runs no `LocalCommand`, so a host
//!   running agents cannot reach back into this computer;
//! - ends the options with `--`, so the destination is never an option.
//!
//! ControlMaster is left to the person's config: a host behind 2FA works once
//! they open a master connection in a terminal.

use std::path::Path;

use super::target::SshTarget;

/// How long `ssh` may take to connect before it gives up, in seconds.
pub const CONNECT_TIMEOUT_SECS: u32 = 10;

/// Seconds between keep-alives on a forward. A link that stops answering
/// for `ALIVE_INTERVAL_SECS × ALIVE_COUNT` seconds (after sleep, a network
/// change) ends, and the shell dials again.
pub const ALIVE_INTERVAL_SECS: u32 = 15;
/// Unanswered keep-alives before a forward ends.
pub const ALIVE_COUNT: u32 = 3;

/// Which known-hosts files a call checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHosts {
    /// The person's own files, as `ssh -G` resolved them for this host.
    pub user_files: Vec<String>,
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
pub fn common_options(known: &KnownHosts) -> Vec<String> {
    let mut files = known.user_files.clone();
    files.push(known.rein_file.clone());
    [
        "BatchMode=yes".to_owned(),
        format!("ConnectTimeout={CONNECT_TIMEOUT_SECS}"),
        "StrictHostKeyChecking=yes".to_owned(),
        format!("UserKnownHostsFile={}", quoted_list(&files)),
        "UpdateHostKeys=no".to_owned(),
        "ForwardAgent=no".to_owned(),
        "ForwardX11=no".to_owned(),
        "PermitLocalCommand=no".to_owned(),
        "RequestTTY=no".to_owned(),
    ]
    .into_iter()
    .flat_map(|option| ["-o".to_owned(), option])
    .collect()
}

/// `ssh -G -- target`: the person's config resolved for this host.
pub fn resolve_args(target: &SshTarget) -> Vec<String> {
    vec!["-G".into(), "--".into(), target.as_str().into()]
}

/// Runs `remote` on the host. A script goes on standard input to `sh -s`,
/// so it never passes through the person's login shell's quoting.
pub fn exec_args(target: &SshTarget, known: &KnownHosts, remote: &str) -> Vec<String> {
    let mut args = vec!["-T".to_owned()];
    args.extend(common_options(known));
    args.push("--".into());
    args.push(target.as_str().into());
    args.push(remote.into());
    args
}

/// The forward to the host's daemon: bound to this computer's loopback only,
/// whatever `GatewayPorts` says, and gone if the port could not be bound.
pub fn forward_args(
    target: &SshTarget,
    known: &KnownHosts,
    local_port: u16,
    remote_host: &str,
    remote_port: u16,
) -> Vec<String> {
    let remote_host = if remote_host.contains(':') {
        format!("[{remote_host}]")
    } else {
        remote_host.to_owned()
    };
    let mut args = vec![
        "-N".to_owned(),
        "-T".to_owned(),
        "-o".to_owned(),
        "ExitOnForwardFailure=yes".to_owned(),
        "-o".to_owned(),
        format!("ServerAliveInterval={ALIVE_INTERVAL_SECS}"),
        "-o".to_owned(),
        format!("ServerAliveCountMax={ALIVE_COUNT}"),
        "-L".to_owned(),
        format!("127.0.0.1:{local_port}:{remote_host}:{remote_port}"),
    ];
    args.extend(common_options(known));
    args.push("--".into());
    args.push(target.as_str().into());
    args
}

/// Reads the host's key without trusting it: `accept-new` into an empty file
/// of rein's own, and no way to sign in, so nothing runs on the host. The
/// key lands in `scan_file`, from which the person sees its fingerprint.
/// A master connection is not reused, since it would skip the key exchange.
pub fn scan_args(target: &SshTarget, scan_file: &Path, empty_file: &Path) -> Vec<String> {
    let path = |file: &Path| quoted_path(&file.display().to_string());
    [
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
    ]
    .into_iter()
    .flat_map(|option| ["-o".to_owned(), option])
    .chain([
        "-T".to_owned(),
        "--".to_owned(),
        target.as_str().to_owned(),
        "exit".to_owned(),
    ])
    .collect()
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
            user_files: vec!["/home/me/.ssh/known_hosts".into()],
            rein_file: "/home/me/Library/Application Support/rein/ssh_known_hosts".into(),
        }
    }

    fn option_values(args: &[String]) -> Vec<&str> {
        args.windows(2)
            .filter(|pair| pair[0] == "-o")
            .map(|pair| pair[1].as_str())
            .collect()
    }

    #[test]
    fn every_call_is_batch_mode_strict_and_ends_options_before_the_target() {
        let target = SshTarget::parse("me@box").unwrap();
        let args = exec_args(&target, &known(), "sh -s");
        let options = option_values(&args);
        for expected in [
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "ForwardAgent=no",
            "ForwardX11=no",
            "PermitLocalCommand=no",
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
    fn the_known_hosts_list_keeps_the_persons_files_and_quotes_spaces() {
        let options = common_options(&known());
        let value = option_values(&options)
            .into_iter()
            .find(|option| option.starts_with("UserKnownHostsFile="))
            .unwrap();
        assert_eq!(
            value,
            "UserKnownHostsFile=\"/home/me/.ssh/known_hosts\" \
             \"/home/me/Library/Application Support/rein/ssh_known_hosts\""
        );
    }

    #[test]
    fn the_forward_binds_loopback_only_and_fails_rather_than_half_works() {
        let target = SshTarget::parse("box").unwrap();
        let args = forward_args(&target, &known(), 52011, "127.0.0.1", 47800);
        let local = args.iter().position(|arg| arg == "-L").unwrap();
        assert_eq!(args[local + 1], "127.0.0.1:52011:127.0.0.1:47800");
        assert!(args.contains(&"-N".to_owned()));
        assert!(option_values(&args).contains(&"ExitOnForwardFailure=yes"));
        assert_eq!(args.last().unwrap(), "box");

        let v6 = forward_args(&target, &known(), 52011, "::1", 47800);
        let local = v6.iter().position(|arg| arg == "-L").unwrap();
        assert_eq!(v6[local + 1], "127.0.0.1:52011:[::1]:47800");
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
