//! The per-host rein daemon.
//!
//! The daemon owns every behaviour behind the UI (ADR-001): it runs harness
//! sessions, projects their events through the `rein-core` lifecycle into the
//! local SQLite journal (ADR-003), and serves one typed WebSocket contract to
//! every client. Machine-specific concerns — the access token, WSL host
//! inventory, harness detection, process supervision — live here rather than in
//! the wire contract.
//!
//! Phase 1b ships:
//! - config, CLI (`serve`, `token`, `doctor`, `service`, `update`) and
//!   data-directory defaults;
//! - 256-bit local access-token authentication for the WebSocket upgrade;
//! - `GET /healthz` and `GET /ws`;
//! - Hello, ListHosts, ListThreads, GetThread, CreateThread, SendMessage,
//!   Interrupt, RespondApproval, SetThreadTab, SetThreadRuntimeMode,
//!   SetThreadModel, SetThreadReasoningEffort, SetThreadFast, Snooze and
//!   Subscribe;
//! - a thread manager with live harness sessions, durable replay and a
//!   background placement ticker;
//! - per-connection bounded queues with resume hints, and graceful shutdown.

#![deny(missing_docs)]

/// Chooses the process-wide TLS crypto provider.
///
/// The daemon links rustls with two providers: reqwest builds it with
/// aws-lc-rs and sqlx with ring. With both compiled in, rustls will not choose
/// one itself, so the first client that builds its TLS config from the process
/// default panics. That client is tokio-tungstenite opening the `wss://` relay
/// link, so a daemon signed in to an `https://` relay never came online.
/// Call this before anything opens a TLS connection; a second call is a no-op.
pub fn install_tls_crypto_provider() {
    // An error only means a provider is already installed, which is the goal.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

pub mod account_limits;
pub mod acp_agents;
#[cfg(unix)]
pub(crate) mod agent_ledger;
pub mod alerts;
pub mod app_appearance;
pub(crate) mod atomic_file;
pub mod auth;
pub mod blobs;
pub mod browser_agent;
pub mod chats;
pub mod cli;
pub(crate) mod coalesce;
pub mod compaction;
pub mod computer_name;
pub mod config;
pub mod daemon;
pub mod data_compat;
pub mod devices;
pub mod doctor;
pub mod forge;
pub mod fs;
pub mod git_actions;
pub mod git_settings;
pub mod goals;
pub mod guest;
pub mod handoff;
pub mod harness_commands;
pub mod harness_models;
pub mod harness_setup;
pub mod harness_versions;
pub mod harnesses;
pub mod home_widgets;
pub mod host_load;
pub(crate) mod host_network;
pub mod host_update;
pub mod hosts;
pub mod html_tools;
pub mod import;
pub mod instructions;
pub mod issue_links;
pub mod jira;
pub mod journal;
pub(crate) mod keep_awake;
pub mod legacy;
pub mod linear;
pub mod local_servers;
pub mod local_speech;
pub mod machine_appearance;
pub mod managed_policy;
pub mod mcp;
pub mod mcp_peers;
pub mod mcp_server;
pub mod memory;
pub mod message_images;
pub mod network_access;
pub mod pr_links;
pub mod process_tree;
pub mod project_config;
pub mod project_folders;
pub mod projects;
pub mod provider_switch;
pub mod remote;
pub mod rewind;
pub mod schedules;
pub(crate) mod scrubbed_session;
pub mod secret_requests;
pub mod secrets;
pub mod server;
pub mod server_browser;
pub mod service;
pub mod serving;
pub mod ssh_pair;
pub mod subagents;
pub mod supervisor;
pub(crate) mod telemetry;
pub mod terminal;
pub mod text_generation;
pub mod thread_lifecycle;
mod thread_move_git;
pub mod thread_recall;
pub mod thread_search;
pub mod thread_starts;
pub mod thread_waits;
pub mod threads;
pub mod update;
pub mod uptime;
pub mod vault;
pub mod workflows;
pub mod worktrees;

pub use cli::{Cli, Command};
pub use config::Config;
pub use daemon::{BoundDaemon, Daemon, DaemonBuilder};

use crate::auth::TokenStore;

/// Daemon application version.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Crates whose own TRACE and DEBUG output prints whole WebSocket frames.
///
/// A frame can carry anything a client sends, such as the values a person
/// types into a secret card (ADR-151), so these never log below `info`
/// whatever level or directives the daemon runs with.
const FRAME_LOGGERS: [&str; 2] = ["tungstenite", "tokio_tungstenite"];

/// Whether `target` is one of [`FRAME_LOGGERS`] or a module inside one.
fn is_frame_logger(target: &str) -> bool {
    FRAME_LOGGERS.iter().any(|logger| {
        target
            .strip_prefix(logger)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
    })
}

fn under_frame_ceiling(metadata: &tracing::Metadata<'_>) -> bool {
    *metadata.level() <= tracing::Level::INFO || !is_frame_logger(metadata.target())
}

/// A filter that caps the frame loggers at `info` (ADR-151).
///
/// It is separate from the level filter, so no directive (`trace`,
/// `tungstenite=trace`, `tungstenite::protocol=trace`, `RUST_LOG`) can lift
/// it.
pub fn frame_ceiling() -> tracing_subscriber::filter::FilterFn<fn(&tracing::Metadata<'_>) -> bool> {
    tracing_subscriber::filter::FilterFn::new(
        under_frame_ceiling as fn(&tracing::Metadata<'_>) -> bool,
    )
}

/// The daemon's level filter for `log_level`.
pub fn log_filter(log_level: &str) -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_new(rein_protocol::legacy::log_directive(log_level))
        .or_else(|_| {
            let from_env = std::env::var("RUST_LOG").unwrap_or_default();
            tracing_subscriber::EnvFilter::try_new(rein_protocol::legacy::log_directive(&from_env))
        })
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("rein_daemon=info"))
}

/// Initializes `tracing` with the configured filter and the frame ceiling.
pub fn init_tracing(log_level: &str) {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;
    let _ = tracing_subscriber::registry()
        .with(frame_ceiling())
        .with(tracing_subscriber::fmt::layer().with_filter(log_filter(log_level)))
        .with(telemetry::log_layer())
        .try_init();
}

/// The size at which `serve --log-file` rotates its file.
pub const LOG_FILE_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// How many older files `serve --log-file` keeps beside the active one.
pub const LOG_FILE_BACKUPS: usize = 2;

/// A log file larger than this was written by an older release that let the
/// service append to it without limit; it is emptied rather than kept.
const LOG_FILE_INHERITED_LIMIT: u64 = 4 * LOG_FILE_MAX_BYTES;

/// [`init_tracing`], writing to `log_file` instead of standard output when
/// one is given: a size-capped file with [`LOG_FILE_BACKUPS`] older files, so
/// a service that runs for months keeps at most a few tens of MB. Returns a
/// line to log once tracing is up.
pub fn init_tracing_to(log_level: &str, log_file: Option<&std::path::Path>) -> Option<String> {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;
    let Some(path) = log_file else {
        init_tracing(log_level);
        return None;
    };
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        init_tracing(log_level);
        return Some(format!(
            "could not create the log folder {}, logging to standard output: {error}",
            parent.display()
        ));
    }
    if let Err(error) = rein_log_file::check_path(path) {
        init_tracing(log_level);
        return Some(format!(
            "not logging to {}, logging to standard output: {error}",
            path.display()
        ));
    }
    let note = clear_inherited_log(path, dirs::home_dir().as_deref(), LOG_FILE_INHERITED_LIMIT);
    let log =
        rein_log_file::RotatingLog::new(path, LOG_FILE_MAX_BYTES).with_backups(LOG_FILE_BACKUPS);
    let _ = tracing_subscriber::registry()
        .with(frame_ceiling())
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(log))
                .with_filter(log_filter(log_level)),
        )
        .with(telemetry::log_layer())
        .try_init();
    note
}

/// The log files an older release let a service append to without limit:
/// the launch agent's (`~/Library/Logs/rein/reind.log`) and the SSH-started
/// background daemon's (`~/.rein/reind.log`).
fn inherited_log_paths(home: &std::path::Path) -> [std::path::PathBuf; 2] {
    [
        home.join("Library")
            .join("Logs")
            .join("rein")
            .join("reind.log"),
        home.join(".rein").join("reind.log"),
    ]
}

/// Empties `path` once when it is one of [`inherited_log_paths`] and an
/// older release let it grow past `limit` (four caps); any other
/// `--log-file` is left as it is. Returns a line to log.
fn clear_inherited_log(
    path: &std::path::Path,
    home: Option<&std::path::Path>,
    limit: u64,
) -> Option<String> {
    let home = home?;
    if !inherited_log_paths(home)
        .iter()
        .any(|managed| managed == path)
    {
        return None;
    }
    match rein_log_file::clear_if_larger_than(path, limit) {
        Ok(Some(size)) => Some(format!(
            "emptied {}: an older release had let it grow to {} MB",
            path.display(),
            size / (1024 * 1024)
        )),
        Ok(None) => None,
        Err(error) => Some(format!(
            "could not check {} for an older release's oversized log: {error}",
            path.display()
        )),
    }
}

/// How much of a panic's text the log keeps, in characters.
const PANIC_TEXT_CHARS: usize = 120;

/// Writes every panic through `tracing`, with where it happened (ADR-196).
///
/// The default hook prints to stderr, outside the log's filter and format.
/// A task that carries a thread catches its own panic and ends the turn; this
/// is what puts the panic itself in the log. Only a short summary of the text
/// is kept: std's string slicing panics quote the string they sliced, and the
/// log must not carry a payload. With `RUST_BACKTRACE` set, the backtrace the
/// replaced default hook would have printed is logged too.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let payload = info.payload();
        let text = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("a panic without a message");
        let location = info.location().map_or_else(
            || "an unknown location".to_owned(),
            |location| {
                format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                )
            },
        );
        let thread = std::thread::current();
        let thread = thread.name().unwrap_or("unnamed");
        let panic = panic_summary(text);
        let backtrace = std::backtrace::Backtrace::capture();
        if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
            tracing::error!(%location, thread, %panic, %backtrace, "rein panicked");
        } else {
            tracing::error!(%location, thread, %panic, "rein panicked");
        }
    }));
}

/// What the log keeps of a panic's text: its first line, without the quoted
/// string of a std slicing panic, cut to [`PANIC_TEXT_CHARS`] characters on a
/// character boundary.
fn panic_summary(text: &str) -> String {
    let mut lines = text.lines();
    let line = lines.next().unwrap_or_default();
    let mut cut_short = lines.next().is_some();
    // `byte index 9 is not a char boundary; it is inside 'é' (bytes 8..10) of
    // `…``, `byte index 9 is out of bounds of `…``, `begin <= end (4 <= 2)
    // when slicing `…``: everything from the quote on is the sliced string,
    // and the character named after "it is" is part of it too. Newer
    // toolchains say `end byte index 1 is not a char boundary; it is inside
    // 'é' (bytes 0..2 of string)` and no longer quote the string.
    let line = if line.contains("byte index ") || line.starts_with("begin <= end") {
        let end = ["; it is ", " of `", " when slicing `", "`"]
            .iter()
            .filter_map(|marker| line.find(marker))
            .min()
            .unwrap_or(line.len());
        cut_short |= end < line.len();
        &line[..end]
    } else {
        line
    };
    let line = match line.char_indices().nth(PANIC_TEXT_CHARS) {
        Some((end, _)) => {
            cut_short = true;
            &line[..end]
        }
        None => line,
    };
    if cut_short {
        format!("{line}…")
    } else {
        line.to_owned()
    }
}

/// Runs one CLI command.
pub async fn run(config: Config, command: Command) -> anyhow::Result<()> {
    match command {
        Command::Serve => daemon::serve(config).await,
        Command::RestartWatch(args) => host_update::in_place::watch_main(args).await,
        Command::DeviceCli { target, args } => {
            match devices::agent_cli::run(&target, &args).await {
                // The call's own exit code, so an agent's script can use it.
                Ok(code) => std::process::exit(code),
                Err(error) => anyhow::bail!("{error}"),
            }
        }
        Command::Token { rotate } => {
            let tokens = TokenStore::new(&config.data_dir);
            let token = if rotate {
                tokens.rotate()?
            } else {
                tokens.load_or_create()?
            };
            // stdout is the token alone so scripts can capture it.
            println!("{token}");
            Ok(())
        }
        Command::Doctor => doctor::run(&config).await,
        Command::Login {
            connect,
            provider,
            name,
        } => login(&config, &connect, &provider, name.as_deref()).await,
        Command::Up {
            connect,
            provider,
            name,
            no_service,
            explicit_data_dir,
        } => {
            up(
                &config,
                &connect,
                &provider,
                name.as_deref(),
                no_service,
                explicit_data_dir,
            )
            .await
        }
        Command::Logout => logout(&config).await,
        Command::Name { name, reset } => {
            println!("{}", name_command(&config.data_dir, name, reset)?);
            Ok(())
        }
        Command::Pair {
            ssh: true,
            label,
            scopes,
            wait_secs,
            upgrade,
            install_to,
            ..
        } => {
            ssh_pair::pair_command(
                &config,
                label,
                &scopes,
                std::time::Duration::from_secs(wait_secs.min(120)),
                upgrade.then_some(ssh_pair::UpgradeRequest { install_to }),
            )
            .await
        }
        Command::JournalId => {
            if let Some(id) = journal::read_journal_id(&config.event_db_path()).await? {
                println!("{id}");
            }
            Ok(())
        }
        Command::Pair {
            direct,
            label,
            scopes,
            ..
        } => pair(&config, direct, label, scopes).await,
        Command::FetchRelease {
            target,
            version,
            out,
        } => ssh_pair::fetch_command(&target, version.as_deref(), out.as_deref()).await,
        Command::Service { command } => service::run(&config, command),
        Command::Workflow { command } => {
            println!("{}", workflows::cli::run(&config, command).await?);
            Ok(())
        }
        Command::Control(command) => cli::control::run(&config, command).await,
        Command::Update {
            check,
            version,
            rollback,
            force,
        } => {
            update::run(
                &config,
                update::UpdateOptions {
                    check,
                    version,
                    rollback,
                    force,
                },
            )
            .await
        }
    }
}

/// Loads (or creates) the daemon's transport identity.
fn daemon_identity(config: &Config) -> anyhow::Result<rein_transport::keys::DeviceIdentity> {
    config.ensure_data_dir()?;
    rein_transport::keys::load_or_create(&rein_transport::keys::FileKeyStore::new(
        config.transport_identity_path(),
    ))
    .map_err(|error| anyhow::anyhow!("load the transport identity: {error}"))
}

/// `reind name` (ADR-141): shows the computer's name, or renames it in the
/// name file, which a running daemon reads within seconds. Returns what to
/// print.
pub fn name_command(
    data_dir: &std::path::Path,
    name: Option<String>,
    reset: bool,
) -> anyhow::Result<String> {
    let host_name = hosts::local_host_name();
    if reset {
        computer_name::rename_on_disk(data_dir, None)?;
        return Ok(format!(
            "This computer goes by its host name again: {host_name}."
        ));
    }
    let Some(raw) = name else {
        let stored = computer_name::read(data_dir)?;
        return Ok(match stored.name {
            Some(name) => name,
            None => format!("{host_name} (the host name)"),
        });
    };
    let name = rein_protocol::normalize_computer_name(&raw)
        .map_err(|error| anyhow::anyhow!("{error}"))?
        .ok_or_else(|| {
            anyhow::anyhow!("the name is empty; use `reind name --reset` for the host name")
        })?;
    computer_name::rename_on_disk(data_dir, Some(name.clone()))?;
    Ok(format!(
        "Renamed this computer to {name}. Your devices show it while rein runs here."
    ))
}

/// Takes a `--name` given to `reind login` or `reind up` as the computer's
/// name (ADR-141), so it signs in under it and keeps it.
fn name_from_flag(config: &Config, name: Option<&str>) -> anyhow::Result<()> {
    let Some(raw) = name else {
        return Ok(());
    };
    if let Some(name) =
        rein_protocol::normalize_computer_name(raw).map_err(|error| anyhow::anyhow!("{error}"))?
    {
        computer_name::rename_on_disk(&config.data_dir, Some(name))?;
    }
    Ok(())
}

/// The connect client the CLI commands use: the transport identity's Noise key
/// is registered, the separate connect identity signs.
fn connect_client(config: &Config) -> anyhow::Result<remote::ConnectClient> {
    let identity = daemon_identity(config)?;
    let proof_key = remote::ProofKey::load(
        config.connect_identity_path(),
        &config.transport_identity_path(),
    )?;
    remote::ConnectClient::new(&config.data_dir, identity, proof_key)
}

/// Signs the daemon in with a device authorization grant.
async fn login(
    config: &Config,
    connect: &str,
    provider: &str,
    machine_name: Option<&str>,
) -> anyhow::Result<()> {
    name_from_flag(config, machine_name)?;
    let client = connect_client(config)?;
    println!("Requesting a device code from {connect} ...");
    let outcome = client
        .login(connect, provider, machine_name, |summary| {
            println!();
            println!("  Open:  {}", summary.verification_uri);
            if let Some(complete) = &summary.verification_uri_complete {
                println!("  Or:    {complete}");
            }
            println!("  Code:  {}", summary.user_code);
            println!();
            println!(
                "Waiting for approval (code expires in {}s) ...",
                summary.expires_in
            );
        })
        .await?;

    println!();
    match &outcome.email {
        Some(email) => println!("Signed in as {email}."),
        None => println!("Signed in."),
    }
    println!("  device:  {}", outcome.device_id);
    println!("  machine: {}", outcome.machine_id);
    publish_machine(config, &client, connect).await;
    println!();
    println!("Start `reind serve` to come online, then run `reind pair`.");
    Ok(())
}

/// The hosted rein-connect `reind up` signs in to unless told otherwise.
/// A build for another deployment sets `REIN_DEFAULT_CONNECT_URL`.
pub const DEFAULT_CONNECT_URL: &str = match option_env!("REIN_DEFAULT_CONNECT_URL") {
    Some(url) => url,
    None => "https://rein.spwnd.dev",
};

/// The link a signed-in app opens to approve this computer (ADR-121): the
/// web app on the same relay, which any phone can open.
pub fn approve_link(connect: &str, user_code: &str) -> String {
    let base = connect.trim_end_matches('/');
    let code: String = user_code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    format!("{base}/app/approve?code={code}")
}

/// Signs this computer in and installs the service, in one step (ADR-121).
async fn up(
    config: &Config,
    connect: &str,
    provider: &str,
    machine_name: Option<&str>,
    no_service: bool,
    explicit_data_dir: bool,
) -> anyhow::Result<()> {
    name_from_flag(config, machine_name)?;
    let client = connect_client(config)?;
    if client.is_logged_in() {
        println!("This computer is already signed in to rein-connect.");
        // A run of `up` that ended while the computer still waited.
        if wait_for_approval(&client, APPROVAL_POLL, print_waiting).await? == Approval::Granted {
            publish_machine(config, &client, connect).await;
        }
    } else {
        println!("Signing this computer in to {connect} …");
        let outcome = client
            .login(connect, provider, machine_name, |summary| {
                let link = approve_link(connect, &summary.user_code);
                println!();
                println!("Approve this computer from any device signed in to your rein account.");
                println!("Open this link there (or scan it with your phone):");
                println!();
                println!("  {link}");
                println!();
                if let Ok(qr) = remote::render_qr(&link) {
                    println!("{qr}");
                }
                println!("  Code:  {}", summary.user_code);
                println!();
                println!("Or sign in with a browser instead:");
                println!(
                    "  Open:  {}",
                    summary
                        .verification_uri_complete
                        .as_deref()
                        .unwrap_or(&summary.verification_uri)
                );
                println!();
                println!(
                    "Waiting for approval (the code expires in {} minutes) …",
                    (summary.expires_in + 59) / 60
                );
            })
            .await?;
        println!();
        match &outcome.email {
            Some(email) => println!("Signed in as {email}."),
            None => println!("Signed in."),
        }
        // Signed in through the identity provider to an account that asks
        // for new devices to be approved (ADR-121): nothing it publishes is
        // accepted until one of the person's apps lets it in.
        wait_for_approval(&client, APPROVAL_POLL, print_waiting).await?;
        publish_machine(config, &client, connect).await;
    }
    if no_service {
        println!();
        println!("Start `reind serve` to come online.");
        return Ok(());
    }
    println!();
    println!("Installing the background service …");
    service::install(config, false, explicit_data_dir)?;
    println!();
    println!(
        "Done. This computer is online; your devices signed in to the same account can reach it."
    );
    Ok(())
}

/// How often `reind up` asks whether a waiting computer was let in.
const APPROVAL_POLL: std::time::Duration = std::time::Duration::from_secs(3);

/// What became of a session that may need another device's approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Approval {
    /// The account did not ask for one, or rein-connect could not say.
    NotNeeded,
    /// It waited, and one of the person's apps let it in.
    Granted,
}

/// Prints the waiting computer's code, as its approver's screen shows it.
fn print_waiting(code: &str, minutes_left: i64) {
    println!();
    println!("Your account asks for new devices to be approved.");
    println!("This computer is waiting for approval from one of your apps:");
    println!("open rein on a device already signed in and approve the device");
    println!("with this code.");
    println!();
    println!("  Code:  {code}");
    println!();
    println!("Waiting for approval (the request lapses in {minutes_left} minutes) …");
}

/// Waits while this computer's session waits for another device's approval
/// (ADR-121), asking `/v1/me` every `poll`. Fails with a clear message once
/// the request lapses, after forgetting the session rein-connect removed so
/// the next `reind up` starts afresh.
async fn wait_for_approval(
    client: &remote::ConnectClient,
    poll: std::time::Duration,
    announce: impl Fn(&str, i64),
) -> anyhow::Result<Approval> {
    const LAPSED: &str = "Nobody approved this computer in time, so rein-connect removed it. \
                          Run `reind up` again for a new code.";
    let Some(own) = client
        .credentials()
        .map(|credentials| credentials.device_id)
    else {
        return Ok(Approval::NotNeeded);
    };
    let own_wait = |me: &rein_protocol::ConnectMeResponse| {
        me.waiting
            .iter()
            .find(|entry| entry.device_id == own)
            .cloned()
    };
    let me = match client.me().await {
        Ok(me) => me,
        Err(error) => {
            // An older relay, or a network failure: nothing to wait for that
            // this run can see. The service retries everything it publishes.
            eprintln!("warning: could not read this computer's account: {error}");
            return Ok(Approval::NotNeeded);
        }
    };
    let Some(mut wait) = own_wait(&me) else {
        return Ok(Approval::NotNeeded);
    };
    let minutes_left = |expires_at: chrono::DateTime<chrono::Utc>| {
        ((expires_at - chrono::Utc::now()).num_seconds().max(0) + 59) / 60
    };
    announce(&wait.code, minutes_left(wait.expires_at));
    loop {
        tokio::time::sleep(poll).await;
        match client.me().await {
            Ok(me) => match own_wait(&me) {
                None => {
                    println!();
                    println!("Approved.");
                    return Ok(Approval::Granted);
                }
                Some(next) => {
                    // Signing in again while waiting gets a fresh code.
                    if next.code != wait.code {
                        announce(&next.code, minutes_left(next.expires_at));
                    }
                    wait = next;
                }
            },
            Err(error) if remote::connect::refuses_session(&error) || refused_status(&error) => {
                // The request lapsed and rein-connect removed this device.
                let _ = client.logout().await;
                anyhow::bail!(LAPSED);
            }
            // The network, or rein-connect restarting: ask again, until the
            // request has certainly lapsed.
            Err(_) => {}
        }
        if chrono::Utc::now() > wait.expires_at + chrono::Duration::seconds(30) {
            let _ = client.logout().await;
            anyhow::bail!(LAPSED);
        }
    }
}

/// Whether rein-connect refused the session outright (`401`).
fn refused_status(error: &anyhow::Error) -> bool {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<remote::connect::ConnectStatusError>())
        .is_some_and(|status| status.status() == reqwest::StatusCode::UNAUTHORIZED)
}

/// Registers this machine's hosts and address candidates now, so a client
/// sees them before the next `serve`. A failure is only a warning: the
/// daemon republishes on startup.
async fn publish_machine(config: &Config, client: &remote::ConnectClient, connect: &str) {
    // Register this machine's hosts and address candidates now, so a client
    // sees them before the next `serve`. A failure is only a warning: the
    // daemon republishes on startup.
    let inventory = crate::hosts::HostInventory::detect(std::sync::Arc::new(
        crate::harnesses::StaticHarnessCatalog::new(),
    ));
    if let Err(error) = client
        .update_hosts(crate::daemon::machine_hosts(&inventory))
        .await
    {
        eprintln!("warning: could not publish hosts: {error}");
    }
    let candidates = remote::advertised_addresses(config, Some(connect), None);
    if let Err(error) = client.update_addresses(candidates).await {
        eprintln!("warning: could not publish addresses: {error}");
    }
}

/// Revokes the daemon's connect session and forgets it locally.
async fn logout(config: &Config) -> anyhow::Result<()> {
    let client = connect_client(config)?;
    let signed_in = client.is_logged_in();
    client.logout().await?;
    if !signed_in {
        println!("This daemon is not signed in to rein-connect.");
        return Ok(());
    }
    println!("Signed out of rein-connect and removed the local session.");
    Ok(())
}

/// Prints a pairing QR for a new device.
async fn pair(
    config: &Config,
    direct: bool,
    label: Option<String>,
    scopes: Vec<rein_protocol::PairScope>,
) -> anyhow::Result<()> {
    if direct {
        return direct_pair(config, label, scopes);
    }
    let client = connect_client(config)?;
    if !client.is_logged_in() {
        anyhow::bail!(
            "not signed in to rein-connect; run `reind login --connect <url>` or use `--direct`"
        );
    }
    let response = client
        .create_pairing((!scopes.is_empty()).then_some(scopes))
        .await?;
    println!("Scan this code with the rein app to pair a device:");
    println!();
    println!("{}", remote::render_qr(&response.qr)?);
    println!();
    println!("  {}", response.qr);
    println!();
    let code = &response.short_code;
    println!(
        "Or type this code in the app: {}-{}",
        &code[..4],
        &code[4..]
    );
    let granted: Vec<&str> = response
        .pairing
        .scopes
        .iter()
        .map(|scope| scope.as_str())
        .collect();
    println!("  Grants: {}", granted.join(", "));
    println!(
        "  Expires {}",
        response.pairing.expires_at.format("%Y-%m-%d %H:%M:%S UTC")
    );
    Ok(())
}

/// The scopes a direct pairing grants: `view` and `approve` when none were
/// requested, otherwise exactly the requested ones plus the always-held `view`.
///
/// A LAN/tailnet window is short but a QR can be photographed, so terminal,
/// files and admin authority must be asked for explicitly.
pub fn direct_scopes(requested: &[rein_protocol::PairScope]) -> Vec<rein_protocol::PairScope> {
    if requested.is_empty() {
        rein_protocol::PairScope::MINIMAL.to_vec()
    } else {
        rein_protocol::PairScope::normalize(requested.iter().copied())
    }
}

/// Writes a LAN/Tailscale pairing for a daemon that is not signed in.
fn direct_pair(
    config: &Config,
    label: Option<String>,
    scopes: Vec<rein_protocol::PairScope>,
) -> anyhow::Result<()> {
    use crate::remote::pairing::{
        DEFAULT_DIRECT_TTL_SECS, DirectPairingFile, direct_payload, expiry_hint,
        write_direct_pairing,
    };

    config.ensure_data_dir()?;
    // A direct QR points at the network listener; without it the address would
    // be a dead end. Say so instead of printing an unusable QR.
    if !config.network_access_enabled() {
        let policy = managed_policy::current();
        let access = managed_policy::network_access(&policy, || None);
        if access.locked && !access.enabled {
            anyhow::bail!(
                "direct pairing is disabled: {}",
                policy.locked_message("network.access")
            );
        }
        anyhow::bail!(
            "network access is off, so no device can reach this daemon directly; \
             run `reind serve --network-access on` (or enable it in Settings → Remote), then retry"
        );
    }
    let identity = daemon_identity(config)?;
    let endpoints = remote::advertised_addresses(config, None, None);
    if endpoints.is_empty() {
        anyhow::bail!(
            "no network address found to advertise; connect this machine to a LAN or tailnet, \
             or pass --extra-bind, then retry"
        );
    }
    let label = label.or_else(|| Some(crate::hosts::hostname()));
    let psk: [u8; rein_transport::keys::KEY_LEN] = rand::random();
    let expires_at = chrono::Utc::now().timestamp() + DEFAULT_DIRECT_TTL_SECS;
    let pairing = DirectPairingFile {
        psk: hex::encode(psk),
        expires_at,
        endpoints: endpoints.clone(),
        label: label.clone(),
        scopes: direct_scopes(&scopes),
        loopback_only: false,
    };
    let path = write_direct_pairing(&config.data_dir, &pairing)?;
    let payload = direct_payload(&endpoints, identity.public().noise_public, psk, label)?;
    let uri = payload.encode();

    println!("Direct pairing opened until {}.", expiry_hint(expires_at));
    println!();
    println!("{}", remote::render_qr(&uri)?);
    println!();
    println!("  {uri}");
    println!();
    println!("  Endpoints: {}", endpoints.join(", "));
    let granted: Vec<&str> = pairing.scopes.iter().map(|scope| scope.as_str()).collect();
    println!("  Grants:    {}", granted.join(", "));
    println!("  State:     {}", path.display());
    println!("A running daemon picks this up within a couple of seconds.");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_managed_log_is_emptied_once() {
        let home = tempfile::tempdir().unwrap();
        let big = vec![b'x'; 101];
        let managed = home.path().join(".rein").join("reind.log");
        std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
        std::fs::write(&managed, &big).unwrap();
        let elsewhere = home.path().join("custom.log");
        std::fs::write(&elsewhere, &big).unwrap();

        assert_eq!(
            super::clear_inherited_log(&elsewhere, Some(home.path()), 100),
            None
        );
        assert_eq!(
            std::fs::metadata(&elsewhere).unwrap().len(),
            big.len() as u64,
            "a log the person chose is never emptied"
        );
        assert!(super::clear_inherited_log(&managed, Some(home.path()), 100).is_some());
        assert_eq!(std::fs::metadata(&managed).unwrap().len(), 0);
        assert_eq!(
            super::clear_inherited_log(&managed, Some(home.path()), 100),
            None,
            "once"
        );
        assert_eq!(super::clear_inherited_log(&managed, None, 100), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_managed_log_that_is_a_link_leaves_its_target_alone() {
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("precious");
        let big = vec![b'x'; 101];
        std::fs::write(&target, &big).unwrap();
        let managed = home.path().join(".rein").join("reind.log");
        std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &managed).unwrap();
        let note = super::clear_inherited_log(&managed, Some(home.path()), 100).unwrap();
        assert!(note.starts_with("could not check"), "{note}");
        assert_eq!(std::fs::metadata(&target).unwrap().len(), big.len() as u64);
        assert!(rein_log_file::check_path(&managed).is_err());
    }

    use rein_protocol::PairScope;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{computer_name, harnesses, hosts, name_command};
    use crate::remote::{ConnectClient, Credentials, ProofKey};

    /// A computer signed in to `connect` as `device-1` on `machine-1`.
    fn signed_in_computer(dir: &std::path::Path, connect: &str) -> ConnectClient {
        // A fresh public key stands in for each token: built at run time,
        // never a literal.
        let token = || {
            rein_transport::keys::DeviceIdentity::generate()
                .expect("identity")
                .public()
                .signing_public
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        Credentials {
            sign_in_id: "sign-in-1".into(),
            connect_url: connect.to_owned(),
            user_id: "user-1".to_owned(),
            device_id: "device-1".to_owned(),
            machine_id: "machine-1".to_owned(),
            access_token: token(),
            refresh_token: token(),
            expires_at: chrono::Utc::now().timestamp() + 600,
            token_type: "Bearer".to_owned(),
        }
        .save(dir)
        .expect("save credentials");
        let identity = rein_transport::keys::DeviceIdentity::generate().expect("identity");
        ConnectClient::new(dir, identity.clone(), ProofKey::ephemeral(identity)).expect("client")
    }

    fn me(waiting: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "user": {"id": "user-1", "email": null, "display_name": null, "avatar_url": null},
            "devices": [],
            "waiting": waiting,
        })
    }

    #[tokio::test]
    async fn a_waiting_computer_publishes_itself_once_it_is_approved() {
        let server = MockServer::start().await;
        let expires = (chrono::Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();
        // Waiting for the first two reads, then let in.
        Mock::given(method("GET"))
            .and(path("/v1/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(me(serde_json::json!([
                    {"device_id": "device-1", "code": "482913", "expires_at": expires},
                ]))),
            )
            .up_to_n_times(2)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(me(serde_json::json!([]))))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/v1/machines/machine-1/hosts"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/v1/machines/machine-1/addresses"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_computer(dir.path(), &server.uri());
        let shown = std::sync::Mutex::new(Vec::new());

        let approval = super::wait_for_approval(
            &client,
            std::time::Duration::from_millis(10),
            |code, minutes| shown.lock().unwrap().push((code.to_owned(), minutes)),
        )
        .await
        .expect("approved");
        assert_eq!(approval, super::Approval::Granted);
        assert_eq!(*shown.lock().unwrap(), vec![("482913".to_owned(), 10)]);
        // Nothing was published while it waited: the relay refuses it all.
        let published = |requests: &[wiremock::Request]| {
            requests
                .iter()
                .filter(|request| request.method.as_str() == "PUT")
                .count()
        };
        assert_eq!(published(&server.received_requests().await.unwrap()), 0);

        let config = crate::config::Config {
            data_dir: dir.path().to_path_buf(),
            ..crate::config::Config::default()
        };
        super::publish_machine(&config, &client, &server.uri()).await;
        assert_eq!(published(&server.received_requests().await.unwrap()), 2);
    }

    #[tokio::test]
    async fn a_lapsed_approval_says_so_and_forgets_the_session() {
        let server = MockServer::start().await;
        let expires = (chrono::Utc::now() + chrono::Duration::minutes(1)).to_rfc3339();
        Mock::given(method("GET"))
            .and(path("/v1/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(me(serde_json::json!([
                    {"device_id": "device-1", "code": "482913", "expires_at": expires},
                ]))),
            )
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        // rein-connect removed the device whose request lapsed.
        Mock::given(method("GET"))
            .and(path("/v1/me"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "code": "device_revoked", "message": "device was revoked", "hint": null,
            })))
            .mount(&server)
            .await;
        // Its session went with it, so the refresh after that 401 is refused.
        Mock::given(method("POST"))
            .and(path("/v1/auth/refresh"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "code": "invalid_grant", "message": "refresh token revoked", "hint": null,
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/logout"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_computer(dir.path(), &server.uri());

        // Noticed at the first refusal, not at the request's deadline.
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            super::wait_for_approval(&client, std::time::Duration::from_millis(10), |_, _| {}),
        )
        .await
        .expect("noticed at once")
        .expect_err("lapsed");
        assert!(error.to_string().contains("reind up"), "{error}");
        assert!(!client.is_logged_in());
    }

    #[tokio::test]
    async fn a_computer_nobody_needs_to_approve_does_not_wait() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(me(serde_json::json!([]))))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_computer(dir.path(), &server.uri());
        let approval =
            super::wait_for_approval(&client, std::time::Duration::from_millis(10), |_, _| {
                panic!("nothing to announce")
            })
            .await
            .expect("no wait");
        assert_eq!(approval, super::Approval::NotNeeded);
    }

    #[test]
    fn a_direct_pairing_honours_requested_scopes() {
        // Previously `--scope` was dropped and a direct pairing was always full.
        assert_eq!(
            super::direct_scopes(&[PairScope::Files]),
            vec![PairScope::View, PairScope::Files]
        );
        // Without `--scope` the QR grants read and reply only; widening it
        // needs an explicit `--scope`.
        assert_eq!(
            super::direct_scopes(&[]),
            vec![PairScope::View, PairScope::Approve]
        );
    }

    #[test]
    fn reind_name_shows_renames_and_resets_without_a_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let host = hosts::local_host_name();
        assert_eq!(
            name_command(dir.path(), None, false).unwrap(),
            format!("{host} (the host name)")
        );
        name_command(dir.path(), Some("  Big box ".into()), false).unwrap();
        assert_eq!(name_command(dir.path(), None, false).unwrap(), "Big box");
        let stored = computer_name::read(dir.path()).unwrap();
        assert!(
            stored.pending,
            "the running daemon still has to tell rein-connect"
        );

        let too_long = "x".repeat(rein_protocol::COMPUTER_NAME_MAX_CHARS + 1);
        assert!(name_command(dir.path(), Some(too_long), false).is_err());
        assert!(name_command(dir.path(), Some("   ".into()), false).is_err());
        assert!(name_command(dir.path(), Some("a\nb".into()), false).is_err());
        assert_eq!(name_command(dir.path(), None, false).unwrap(), "Big box");

        name_command(dir.path(), None, true).unwrap();
        assert_eq!(
            name_command(dir.path(), None, false).unwrap(),
            format!("{host} (the host name)")
        );
    }

    /// A machine read that began before a rename here was pushed answers
    /// with the name from before. It must not be taken as a rename made
    /// through rein-connect and put back over the name that won (ADR-141).
    #[tokio::test]
    async fn a_machine_read_older_than_a_pushed_rename_is_not_taken() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "user": {"id": "user-1", "email": null, "display_name": null, "avatar_url": null},
                "devices": [],
            })))
            .mount(&server)
            .await;
        let machine = rein_protocol::MachineSummary {
            id: "machine-1".into(),
            name: "One".into(),
            online: true,
            last_seen: None,
            last_seen_at: None,
            online_since: None,
            daemon_device_id: None,
            hosts: Vec::new(),
            addresses: Vec::new(),
            account_trusted: false,
        };
        // The list answers late, with the name the two agreed on before.
        Mock::given(method("GET"))
            .and(path("/v1/machines"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([machine]))
                    .set_delay(std::time::Duration::from_millis(1500)),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        computer_name::write(
            dir.path(),
            &computer_name::Stored {
                name: Some("One".into()),
                synced: Some("One".into()),
                pending: false,
            },
        )
        .unwrap();
        let client = signed_in_computer(dir.path(), &server.uri());
        let hosts = std::sync::Arc::new(
            hosts::HostInventory::detect(std::sync::Arc::new(
                harnesses::StaticHarnessCatalog::new(),
            ))
            .with_local(rein_protocol::HostId::new("host_box"), "box"),
        );
        let names = computer_name::ComputerNames::load(dir.path(), std::sync::Arc::clone(&hosts));

        let read = {
            let names = std::sync::Arc::clone(&names);
            let hosts = std::sync::Arc::clone(&hosts);
            tokio::spawn(async move {
                crate::remote::peers::refresh(&client, &hosts, &names)
                    .await
                    .map(|_| ())
            })
        };
        // While the read is out: renamed here, and rein-connect took it.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        names.rename(Some("Two".into())).unwrap();
        names.pushed_for_test("Two", "Two");
        read.await.unwrap().unwrap();

        assert_eq!(hosts.computer_name(), "Two");
        assert_eq!(
            computer_name::read(dir.path()).unwrap(),
            computer_name::Stored {
                name: Some("Two".into()),
                synced: Some("Two".into()),
                pending: false,
            }
        );
    }

    /// A rein-connect older than computer names has no rename route: it
    /// answers 404 with no code of its own, which a current one never does.
    #[tokio::test]
    async fn an_older_rein_connect_is_told_apart_from_a_refusal() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/v1/machines/machine-1/name"))
            .respond_with(ResponseTemplate::new(404))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/v1/machines/machine-1/name"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "code": "machine_not_found",
                "message": "machine does not exist",
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let client = signed_in_computer(dir.path(), &server.uri());
        let older = client.rename_machine("Big box").await.unwrap_err();
        assert!(computer_name::is_older_relay(&older), "{older:#}");
        let refused = client.rename_machine("Big box").await.unwrap_err();
        assert!(!computer_name::is_older_relay(&refused), "{refused:#}");
    }

    /// A rename made here reaches rein-connect, and the answer marks the two
    /// in step (ADR-141).
    #[tokio::test]
    async fn a_rename_made_here_is_given_to_rein_connect() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/v1/machines/machine-1/name"))
            .and(wiremock::matchers::body_json(
                serde_json::json!({"name": "Big box"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "machine_id": "machine-1",
                "name": "Big box",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let client = std::sync::Arc::new(signed_in_computer(dir.path(), &server.uri()));
        let hosts = std::sync::Arc::new(
            hosts::HostInventory::detect(std::sync::Arc::new(
                harnesses::StaticHarnessCatalog::new(),
            ))
            .with_local(rein_protocol::HostId::new("host_box"), "box"),
        );
        let names = computer_name::ComputerNames::load(dir.path(), hosts);
        names.rename(Some("Big box".into())).unwrap();
        let task = tokio::spawn(std::sync::Arc::clone(&names).run(client));
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let stored = computer_name::read(dir.path()).unwrap();
            if !stored.pending {
                assert_eq!(stored.synced.as_deref(), Some("Big box"));
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "never pushed");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        task.abort();
    }

    #[test]
    fn a_long_panic_text_is_cut_on_a_character_boundary() {
        let long = "é".repeat(500);
        let cut = super::panic_summary(&long);
        assert_eq!(cut.chars().count(), super::PANIC_TEXT_CHARS + 1);
        assert!(cut.ends_with('…'));
        assert_eq!(super::panic_summary("short"), "short");
        assert_eq!(super::panic_summary("first\nsecond"), "first…");
    }

    /// std's string slicing panics quote the string they sliced: none of it
    /// reaches the log.
    #[test]
    fn a_slicing_panic_keeps_none_of_the_sliced_string() {
        let secret = ["hunter", "2-payload"].concat();
        let text = format!("é{secret}");
        // std's own wording for each, as older toolchains wrote it.
        let quoted = format!("`{text}; it is quoted`");
        for prefix in [
            "byte index 1 is not a char boundary; it is inside 'é' (bytes 0..2) of ",
            "byte index 99 is out of bounds of ",
            "begin <= end (4 <= 2) when slicing ",
        ] {
            let summary = super::panic_summary(&format!("{prefix}{quoted}"));
            assert!(!summary.contains("hunter"), "{summary}");
            assert!(!summary.contains('é'), "{summary}");
            assert!(summary.ends_with('…'), "{summary}");
        }
        // And whatever this toolchain says: not a char boundary, out of
        // bounds, and begin after end.
        for (begin, end) in [(0, 1), (0, 99), (4, 2)] {
            let caught = std::panic::catch_unwind(|| {
                std::hint::black_box(&text[begin..end]);
            });
            let payload = caught.expect_err("the slice panics");
            let message = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| {
                    payload
                        .downcast_ref::<&str>()
                        .map(|text| (*text).to_owned())
                })
                .expect("a message");
            // Older toolchains quote the whole string; newer ones only name
            // the character the index fell inside. Neither reaches the log.
            let summary = super::panic_summary(&message);
            assert!(!summary.contains("hunter"), "{message} -> {summary}");
            assert!(!summary.contains('é'), "{message} -> {summary}");
            assert!(!summary.is_empty(), "{message}");
        }
    }
}
