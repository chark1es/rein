//! Command-line surface for `reind`.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::config::{Config, parse_addr};

pub(crate) mod client;
pub mod control;
mod output;
mod projects;
pub(crate) mod theme;
mod threads;
mod trace;
mod transcript;
mod triage;
mod usage;

/// The rein per-host daemon.
#[derive(Clone, Debug, Parser)]
#[command(
    name = "reind",
    version,
    about = "Run the local rein daemon, inspect it, or manage its access token"
)]
pub struct Cli {
    /// Data directory (default: platform application data directory).
    #[arg(long, global = true, value_name = "PATH", env = "REIN_DATA_DIR")]
    pub data_dir: Option<PathBuf>,

    /// Primary listen address.
    #[arg(long, global = true, value_name = "ADDR", env = "REIN_BIND")]
    pub bind: Option<String>,

    /// Extra listen address, for example a tailnet IP.
    #[arg(long, global = true, value_name = "ADDR", env = "REIN_EXTRA_BIND")]
    pub extra_bind: Option<String>,

    /// Tailscale handling: `auto` (detect and use) or `off`.
    #[arg(long, global = true, value_name = "MODE", env = "REIN_TAILSCALE")]
    pub tailscale: Option<String>,

    /// Let other devices reach this daemon directly on the LAN or tailnet.
    ///
    /// Persisted in the data directory; `reind pair --direct` needs it on.
    #[arg(
        long,
        global = true,
        value_name = "on|off",
        env = "REIN_NETWORK_ACCESS",
        value_parser = parse_switch
    )]
    pub network_access: Option<bool>,

    /// Port for the direct network listener (wildcard, Noise routes only).
    #[arg(long, global = true, value_name = "PORT", env = "REIN_NETWORK_PORT")]
    pub network_port: Option<u16>,

    /// Log filter directive.
    #[arg(long, global = true, value_name = "DIRECTIVE", env = "REIN_LOG")]
    pub log_level: Option<String>,

    /// Write `serve`'s log to this file instead of standard output, capped
    /// at 10 MB with two older files kept beside it. `REIN_LOG_FILE` sets the
    /// same; `reind` takes that out of its environment at startup (see
    /// [`capture_log_file_env`]), so clap never reads it.
    #[arg(long, global = true, value_name = "PATH")]
    pub log_file: Option<PathBuf>,

    /// Finish an interrupted update and exit (used by the Windows logon task).
    #[arg(long, hide = true)]
    pub recover_only: bool,

    /// What to do.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Daemon subcommands.
#[derive(Clone, Debug, Subcommand)]
pub enum Command {
    /// Start the daemon and listen for clients.
    Serve,
    /// Watch a daemon restarting in place after a remote update, and put
    /// the previous version back when it does not start (ADR-161). Started
    /// by the daemon itself.
    #[command(name = "__restart-watch", hide = true)]
    RestartWatch(crate::host_update::in_place::WatchArgs),
    /// Run one call of the device command an agent was given for its thread
    /// (ADR-153). The launcher `device_open` writes starts it.
    #[command(name = "device-cli", hide = true)]
    DeviceCli {
        /// What the launcher is bound to.
        #[arg(long, value_name = "FILE")]
        target: PathBuf,
        /// The call, for `agent-device`.
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Print the local access token, optionally rotating it first.
    Token {
        /// Replace the token before printing it.
        #[arg(long)]
        rotate: bool,
    },
    /// Report hosts, harnesses, WSL distributions and state paths.
    Doctor,
    /// Sign this daemon in to an rein-connect deployment.
    Login {
        /// Public base URL of the connect deployment.
        #[arg(long, value_name = "URL", env = "REIN_CONNECT_URL")]
        connect: String,
        /// OIDC provider id configured on the deployment.
        #[arg(long, default_value = "orbitid", value_name = "ID")]
        provider: String,
        /// Machine name shown to other devices.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
    },
    /// Set this computer up in one step: sign it in to rein-connect and run
    /// reind as a background service (ADR-121).
    ///
    /// Prints a link and code you approve from any device signed in to your
    /// rein account (or in a browser), waits for it, then installs the
    /// service. Run it again any time; a signed-in computer skips the sign-in.
    Up {
        /// rein-connect to sign in to. Defaults to the hosted relay.
        #[arg(
            long,
            value_name = "URL",
            env = "REIN_CONNECT_URL",
            default_value = crate::DEFAULT_CONNECT_URL
        )]
        connect: String,
        /// OIDC provider id configured on the deployment, for the browser
        /// sign-in.
        #[arg(long, default_value = "orbitid", value_name = "ID")]
        provider: String,
        /// Machine name shown to other devices (default: the host name).
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Sign in only; don't install the background service.
        #[arg(long)]
        no_service: bool,
        /// Whether `--data-dir`/`REIN_DATA_DIR` named the data directory.
        #[arg(skip)]
        explicit_data_dir: bool,
    },
    /// Revoke this daemon's connect session and forget it locally.
    Logout,
    /// Show or change the name this computer goes by on every device.
    ///
    /// Without a name it prints the current one. Works whether or not the
    /// daemon is running; a running daemon picks the new name up within
    /// seconds and tells your other devices.
    Name {
        /// The new name (at most 64 characters). Leave it out to show the
        /// current one.
        #[arg(value_name = "NAME")]
        name: Option<String>,
        /// Go back to the computer's host name.
        #[arg(long, conflicts_with = "name")]
        reset: bool,
    },
    /// Pair a new device: over connect by default, or directly over LAN/tailnet.
    Pair {
        /// Skip connect and pair over a LAN or Tailscale endpoint.
        #[arg(long)]
        direct: bool,
        /// Pair the desktop app that reaches this daemon through an SSH port
        /// forward to its loopback address (ADR-142). Prints one JSON line
        /// for the app to read; network access does not need to be on.
        #[arg(long, conflicts_with = "direct")]
        ssh: bool,
        /// With `--ssh`: wait up to this many seconds for the daemon to
        /// answer before giving up with exit code 3.
        #[arg(long, value_name = "SECS", default_value_t = 0, requires = "ssh")]
        wait_secs: u64,
        /// With `--ssh`: first bring the daemon onto this reind, starting it
        /// or restarting an older one, only while it runs no turn; checked
        /// again right before the restart, here (ADR-142). Exits with code 5
        /// when it is busy or cannot say.
        #[arg(long, requires = "ssh")]
        upgrade: bool,
        /// With `--upgrade`: this reind is a staged copy; move it here before
        /// the daemon starts on it.
        #[arg(long, value_name = "PATH", requires = "upgrade")]
        install_to: Option<PathBuf>,
        /// Label printed on the QR (defaults to the host name).
        #[arg(long, value_name = "NAME")]
        label: Option<String>,
        /// Scope to grant the new device (repeatable): view, approve, terminal,
        /// files, admin. `view` is always granted. Over connect the default is
        /// everything but admin. With `--direct` and no `--scope` the device
        /// gets only `view` and `approve`; add `--scope terminal`, `--scope
        /// files` or `--scope admin` to widen it.
        #[arg(long = "scope", value_name = "SCOPE", value_parser = parse_scope)]
        scopes: Vec<rein_protocol::PairScope>,
    },
    /// Run reind as a per-user background service.
    Service {
        /// What to do with the service.
        #[command(subcommand)]
        command: crate::service::ServiceCommand,
    },
    /// List, start, follow, signal and cancel workflows (Settings → Labs →
    /// Workflows must be on to start one).
    Workflow {
        /// What to do.
        #[command(subcommand)]
        command: crate::workflows::cli::WorkflowCommand,
    },
    /// Threads, projects, usage, the theme, troubleshooting and traces.
    #[command(flatten)]
    Control(control::ControlCommand),
    /// Print the id this computer's daemon journal was created with, as its
    /// hello reports it (ADR-094), or nothing when there is no journal yet.
    /// The desktop app runs this to tell its own daemon apart (ADR-142).
    #[command(hide = true)]
    JournalId,
    /// Download and verify a signed release of reind for another computer
    /// (ADR-142). The desktop app runs this before it copies reind to a
    /// computer it adds over SSH; prints one JSON line.
    #[command(hide = true)]
    FetchRelease {
        /// The release target, for example `x86_64-unknown-linux-musl`.
        #[arg(long, value_name = "TRIPLE")]
        target: String,
        /// Fetch this exact version instead of the latest release.
        #[arg(long, value_name = "X.Y.Z")]
        version: Option<String>,
        /// Where to write the verified binary. Without it only the version
        /// is printed.
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// Install the latest signed release, or roll back the last update.
    Update {
        /// Print the current and latest versions without changing anything.
        #[arg(long)]
        check: bool,
        /// Install this exact version instead of the latest release.
        #[arg(long, value_name = "X.Y.Z")]
        version: Option<String>,
        /// Restore the binary saved as reind.previous by the last update.
        #[arg(long)]
        rollback: bool,
        /// Update even while a turn is active or a running daemon cannot be
        /// reached or report its turns. Also applies to --rollback.
        #[arg(long)]
        force: bool,
    },
}

fn parse_scope(value: &str) -> Result<rein_protocol::PairScope, String> {
    rein_protocol::PairScope::parse(&value.to_ascii_lowercase()).ok_or_else(|| {
        format!("unknown scope `{value}`; expected view, approve, terminal, files or admin")
    })
}

fn parse_switch(value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        _ => Err(format!("expected on or off, not {value:?}")),
    }
}

impl Cli {
    /// Resolves configuration and returns the subcommand.
    pub fn into_parts(self) -> Result<(Config, Command)> {
        let mut config = Config::default();
        let data_dir_named = self.data_dir.is_some();
        let bind_named = self.bind.is_some();
        if let Some(data_dir) = self.data_dir {
            config.data_dir = data_dir;
        }
        if let Some(bind) = self.bind {
            config.bind = parse_addr(&bind)?;
        }
        if let Some(extra_bind) = self.extra_bind {
            config.extra_bind = Some(parse_addr(&extra_bind)?);
        }
        if let Some(tailscale) = self.tailscale {
            config.tailscale =
                crate::remote::TailscaleMode::parse(&tailscale).ok_or_else(|| {
                    anyhow::anyhow!(
                        "invalid tailscale mode {tailscale:?}; expected `auto` or `off`"
                    )
                })?;
        }
        if let Some(network_access) = self.network_access {
            config.network_access = Some(network_access);
        }
        if let Some(port) = self.network_port {
            if port == 0 {
                anyhow::bail!("--network-port must be between 1 and 65535");
            }
            config.network_port = port;
        }
        if let Some(log_level) = self.log_level {
            config.log_level = log_level;
        }
        let mut command = self
            .command
            .ok_or_else(|| anyhow::anyhow!("a subcommand is required (try `reind --help`)"))?;
        if let Command::Service {
            command:
                crate::service::ServiceCommand::Install {
                    explicit_data_dir,
                    explicit_bind,
                    ..
                },
        } = &mut command
        {
            *explicit_data_dir = data_dir_named;
            *explicit_bind = bind_named;
        } else if let Command::Up {
            explicit_data_dir, ..
        } = &mut command
        {
            *explicit_data_dir = data_dir_named;
        }
        Ok((config, command))
    }
}

/// The variable a service manager (the launch agent, the SSH start script)
/// names `serve`'s log file in.
pub const LOG_FILE_ENV: &str = "REIN_LOG_FILE";

/// The log file [`capture_log_file_env`] took out of the environment.
static CAPTURED_LOG_FILE: std::sync::OnceLock<Option<std::ffi::OsString>> =
    std::sync::OnceLock::new();

/// Takes [`LOG_FILE_ENV`] out of the process environment and keeps it for
/// [`log_file_for`] and [`log_file_for_restart`].
///
/// Every agent, its tools, MCP servers, git and terminals inherit the
/// daemon's environment. A `reind serve` one of them starts (a test run, a
/// try-out) would otherwise log into the service's own file and rotate it
/// with a size count of its own, so the service's log would go missing.
/// Removing it once at startup keeps it from every child at once, as for the
/// pairing secret (ADR-231).
///
/// # Safety
///
/// Changes the environment: call it before any other thread exists.
pub unsafe fn capture_log_file_env() {
    // SAFETY: the caller guarantees no other thread reads the environment.
    let value = unsafe { take_env_os(LOG_FILE_ENV) };
    let _ = CAPTURED_LOG_FILE.set(value);
}

/// Reads `name` and removes it from the environment.
///
/// # Safety
///
/// Changes the environment: no other thread may read or write it meanwhile.
unsafe fn take_env_os(name: &str) -> Option<std::ffi::OsString> {
    let value = std::env::var_os(name).filter(|value| !value.is_empty());
    // SAFETY: the caller guarantees exclusive access to the environment.
    unsafe { std::env::remove_var(name) };
    value
}

/// The captured log file as the variable a restarted `reind` reads: an
/// in-place restart after an update starts the new binary (or the watcher
/// that starts it) from this process's environment, from which the variable
/// is gone, so the restart hands it to that `reind` alone and a standalone
/// daemon keeps its capped log across the update.
pub(crate) fn log_file_for_restart() -> Option<(&'static str, std::ffi::OsString)> {
    CAPTURED_LOG_FILE
        .get()?
        .clone()
        .map(|value| (LOG_FILE_ENV, value))
}

/// The log file `command` writes to: `--log-file`, else the captured
/// `REIN_LOG_FILE`, and only for `serve`. Every other command prints to the
/// terminal, even when it inherited `REIN_LOG_FILE` from the service it runs
/// beside.
pub fn log_file_for(command: &Command, log_file: Option<PathBuf>) -> Option<PathBuf> {
    let captured = CAPTURED_LOG_FILE
        .get()
        .and_then(|value| value.clone())
        .map(PathBuf::from);
    choose_log_file(command, log_file, captured)
}

fn choose_log_file(
    command: &Command,
    explicit: Option<PathBuf>,
    captured: Option<PathBuf>,
) -> Option<PathBuf> {
    explicit
        .or(captured)
        .filter(|_| matches!(command, Command::Serve))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_device_command_passes_its_call_on_untouched() {
        let cli = Cli::try_parse_from([
            "reind",
            "device-cli",
            "--target",
            "/t.json",
            "--",
            "fill",
            "@e5",
            "--help",
            "--",
            "--data-dir",
        ])
        .unwrap();
        let Some(Command::DeviceCli { target, args }) = cli.command else {
            panic!("the device command");
        };
        assert_eq!(target, PathBuf::from("/t.json"));
        assert_eq!(args, ["fill", "@e5", "--help", "--", "--data-dir"]);
    }

    #[test]
    fn only_serve_writes_to_the_log_file() {
        let cli =
            Cli::try_parse_from(["reind", "--log-file", "/var/log/reind.log", "serve"]).unwrap();
        let log_file = cli.log_file.clone();
        let (_, command) = cli.into_parts().unwrap();
        assert_eq!(
            choose_log_file(&command, log_file.clone(), None),
            Some(PathBuf::from("/var/log/reind.log"))
        );
        let (_, doctor) = Cli::try_parse_from(["reind", "doctor"])
            .unwrap()
            .into_parts()
            .unwrap();
        assert_eq!(choose_log_file(&doctor, log_file.clone(), None), None);
        // The captured variable is the fallback, and only for `serve`.
        let captured = Some(PathBuf::from("/home/u/.rein/reind.log"));
        assert_eq!(
            choose_log_file(&command, None, captured.clone()),
            captured.clone()
        );
        assert_eq!(
            choose_log_file(&command, log_file.clone(), captured.clone()),
            log_file
        );
        assert_eq!(choose_log_file(&doctor, None, captured), None);
    }

    #[test]
    fn a_taken_log_file_reaches_no_child_process() {
        // A name of its own, so no other test sees the variable come and go.
        let name = format!("REIN_TEST_TAKEN_LOG_FILE_{}", std::process::id());
        let path = format!("/tmp/reind-{}.log", std::process::id());
        // SAFETY: the variable is unique to this test; nothing else reads it.
        unsafe { std::env::set_var(&name, &path) };
        // SAFETY: as above.
        let taken = unsafe { take_env_os(&name) };
        assert_eq!(taken, Some(std::ffi::OsString::from(&path)));
        assert!(std::env::var_os(&name).is_none());
        #[cfg(unix)]
        let output = std::process::Command::new("env").output().unwrap();
        #[cfg(windows)]
        let output = std::process::Command::new("cmd")
            .args(["/C", "set"])
            .output()
            .unwrap();
        let child_env = String::from_utf8_lossy(&output.stdout);
        assert!(!child_env.contains(&name), "a child inherited {name}");
        // SAFETY: as above.
        assert_eq!(unsafe { take_env_os(&name) }, None);
    }

    #[test]
    fn clap_no_longer_reads_the_log_file_variable() {
        // `REIN_LOG_FILE` is taken out of the environment before parsing; a
        // clap `env` binding would make a child `reind` read it again.
        use clap::CommandFactory as _;
        let cli = Cli::command();
        let arg = cli
            .get_arguments()
            .find(|arg| arg.get_id() == "log_file")
            .unwrap();
        assert_eq!(arg.get_env(), None);
    }

    #[test]
    fn the_approve_link_opens_the_web_app_on_the_same_relay() {
        assert_eq!(
            crate::approve_link("https://rein.spwnd.dev/", "G795-S6KT"),
            "https://rein.spwnd.dev/app/approve?code=G795-S6KT"
        );
        // Nothing but the code's own characters reaches the query.
        assert_eq!(
            crate::approve_link("https://r.example", "AB&x=1 CD"),
            "https://r.example/app/approve?code=ABx1CD"
        );
    }

    #[test]
    fn up_defaults_to_the_hosted_relay_and_can_be_pointed_elsewhere() {
        let cli = Cli::try_parse_from(["reind", "up"]).expect("parse");
        let (_, command) = cli.into_parts().expect("parts");
        let Command::Up {
            connect,
            no_service,
            ..
        } = command
        else {
            panic!("up");
        };
        assert_eq!(connect, crate::DEFAULT_CONNECT_URL);
        assert!(!no_service);
        let cli = Cli::try_parse_from([
            "reind",
            "--data-dir",
            "/tmp/x",
            "up",
            "--connect",
            "https://relay.example.com",
            "--no-service",
        ])
        .expect("parse");
        let (_, command) = cli.into_parts().expect("parts");
        let Command::Up {
            connect,
            no_service,
            explicit_data_dir,
            ..
        } = command
        else {
            panic!("up");
        };
        assert_eq!(connect, "https://relay.example.com");
        assert!(no_service);
        assert!(explicit_data_dir);
    }

    #[test]
    fn service_install_records_explicit_bind() {
        let cli = Cli::try_parse_from(["reind", "--bind", "127.0.0.1:47802", "service", "install"])
            .expect("parse");
        let (config, command) = cli.into_parts().expect("parts");
        assert_eq!(
            config.bind,
            "127.0.0.1:47802".parse::<std::net::SocketAddr>().unwrap()
        );
        let Command::Service {
            command:
                crate::service::ServiceCommand::Install {
                    explicit_bind,
                    explicit_data_dir,
                    ..
                },
        } = command
        else {
            panic!("expected service install");
        };
        assert!(explicit_bind);
        assert!(!explicit_data_dir);
    }

    #[test]
    fn global_flags_apply_to_every_subcommand() {
        let cli = Cli::try_parse_from([
            "reind",
            "--data-dir",
            "/tmp/rein-cli",
            "--bind",
            "127.0.0.1:0",
            "token",
            "--rotate",
        ])
        .unwrap();
        let (config, command) = cli.into_parts().unwrap();
        assert_eq!(config.data_dir, PathBuf::from("/tmp/rein-cli"));
        assert_eq!(config.bind.port(), 0);
        assert!(matches!(command, Command::Token { rotate: true }));
    }

    #[test]
    fn invalid_bind_is_rejected() {
        let cli = Cli::try_parse_from(["reind", "--bind", "nonsense", "serve"]).unwrap();
        assert!(cli.into_parts().is_err());
    }

    #[test]
    fn network_access_flags_apply_to_every_subcommand() {
        let cli = Cli::try_parse_from([
            "reind",
            "--network-access",
            "on",
            "--network-port",
            "47910",
            "pair",
            "--direct",
        ])
        .unwrap();
        let (config, command) = cli.into_parts().unwrap();
        assert_eq!(config.network_access, Some(true));
        assert_eq!(config.network_port, 47910);
        assert!(matches!(command, Command::Pair { direct: true, .. }));
    }

    #[test]
    fn ssh_pairing_parses_and_refuses_direct_beside_it() {
        let cli = Cli::try_parse_from(["reind", "pair", "--ssh", "--scope", "admin"]).unwrap();
        let (_, command) = cli.into_parts().unwrap();
        let Command::Pair {
            ssh,
            direct,
            scopes,
            ..
        } = command
        else {
            panic!("pair");
        };
        assert!(ssh);
        assert!(!direct);
        assert_eq!(scopes, vec![rein_protocol::PairScope::Admin]);
        assert!(Cli::try_parse_from(["reind", "pair", "--ssh", "--direct"]).is_err());
        let cli = Cli::try_parse_from([
            "reind",
            "pair",
            "--ssh",
            "--upgrade",
            "--install-to",
            "/home/me/.rein/bin/reind",
        ])
        .unwrap();
        let (_, command) = cli.into_parts().unwrap();
        let Command::Pair {
            upgrade,
            install_to,
            ..
        } = command
        else {
            panic!("pair");
        };
        assert!(upgrade);
        assert_eq!(install_to, Some(PathBuf::from("/home/me/.rein/bin/reind")));
        // An upgrade is only ever part of an SSH pairing.
        assert!(Cli::try_parse_from(["reind", "pair", "--upgrade"]).is_err());
        assert!(Cli::try_parse_from(["reind", "pair", "--ssh", "--install-to", "/x"]).is_err());
    }

    #[test]
    fn fetch_release_takes_a_target_and_an_output() {
        let cli = Cli::try_parse_from([
            "reind",
            "fetch-release",
            "--target",
            "x86_64-unknown-linux-musl",
            "--out",
            "/tmp/reind-host",
        ])
        .unwrap();
        let (_, command) = cli.into_parts().unwrap();
        let Command::FetchRelease {
            target,
            version,
            out,
        } = command
        else {
            panic!("fetch-release");
        };
        assert_eq!(target, "x86_64-unknown-linux-musl");
        assert_eq!(version, None);
        assert_eq!(out, Some(PathBuf::from("/tmp/reind-host")));
    }

    #[test]
    fn an_unknown_network_access_value_is_rejected() {
        assert!(Cli::try_parse_from(["reind", "--network-access", "maybe", "serve"]).is_err());
        assert!(
            Cli::try_parse_from(["reind", "--network-port", "0", "serve"])
                .unwrap()
                .into_parts()
                .is_err()
        );
    }

    #[test]
    fn service_and_update_subcommands_parse() {
        let cli = Cli::try_parse_from(["reind", "service", "install", "--force"]).unwrap();
        assert!(matches!(
            cli.into_parts().unwrap().1,
            Command::Service {
                command: crate::service::ServiceCommand::Install {
                    force: true,
                    explicit_data_dir: false,
                    explicit_bind: false,
                }
            }
        ));
        // A named data directory reaches the install, even the default one.
        let default = crate::config::platform_data_dir().join("rein");
        let cli = Cli::try_parse_from([
            "reind".as_ref(),
            "--data-dir".as_ref(),
            default.as_os_str(),
            "service".as_ref(),
            "install".as_ref(),
        ])
        .unwrap();
        assert!(matches!(
            cli.into_parts().unwrap().1,
            Command::Service {
                command: crate::service::ServiceCommand::Install {
                    explicit_data_dir: true,
                    ..
                }
            }
        ));

        let cli = Cli::try_parse_from([
            "reind",
            "update",
            "--check",
            "--version",
            "1.2.3",
            "--force",
        ])
        .unwrap();
        assert!(matches!(
            cli.into_parts().unwrap().1,
            Command::Update {
                check: true,
                version: Some(version),
                rollback: false,
                force: true,
            } if version == "1.2.3"
        ));
    }

    #[test]
    fn name_shows_sets_or_resets_the_computer_name() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(args)
                .map(|cli| cli.into_parts().expect("parts").1)
                .map_err(|error| error.kind())
        };
        assert!(matches!(
            parse(&["reind", "name"]),
            Ok(Command::Name {
                name: None,
                reset: false
            })
        ));
        assert!(matches!(
            parse(&["reind", "name", "Big box"]),
            Ok(Command::Name { name: Some(name), reset: false }) if name == "Big box"
        ));
        assert!(matches!(
            parse(&["reind", "name", "--reset"]),
            Ok(Command::Name {
                name: None,
                reset: true
            })
        ));
        assert_eq!(
            parse(&["reind", "name", "Big box", "--reset"]).err(),
            Some(clap::error::ErrorKind::ArgumentConflict)
        );
    }

    #[test]
    fn recover_only_is_a_hidden_top_level_flag() {
        let cli = Cli::try_parse_from(["reind", "--recover-only"]).unwrap();
        assert!(cli.recover_only);
        assert!(cli.command.is_none());
        let help = Cli::try_parse_from(["reind", "--help"])
            .unwrap_err()
            .to_string();
        assert!(
            !help.contains("recover-only"),
            "the internal flag stays out of help output"
        );
    }
}
