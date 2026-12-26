//! `reind` process entry point.

use clap::Parser;
use rein_daemon::update::BuildSettings;
use rein_daemon::{Cli, init_tracing_to};

/// The update settings, read here rather than in the library so that changing
/// them recompiles only this file (see [`BuildSettings`]). rustc records the
/// variables, so cargo rebuilds the binary when one changes. The `H4RN_*`
/// names are the pre-rename ones (ADR-066).
const BUILD_SETTINGS: BuildSettings = BuildSettings {
    repository: match option_env!("REIN_REPOSITORY") {
        Some(value) => Some(value),
        None => option_env!("H4RN_REPOSITORY"),
    },
    public_key: match option_env!("REIN_UPDATER_PUBKEY") {
        Some(value) => Some(value),
        None => option_env!("H4RN_UPDATER_PUBKEY"),
    },
};

fn main() -> anyhow::Result<()> {
    rein_daemon::update::init_build_settings(BUILD_SETTINGS);
    rein_daemon::terminal::init_launcher(std::env::current_exe()?)?;
    // `H4RN_*` settings from 1.x become `REIN_*` ones (ADR-066). This mutates
    // the environment, so it runs before the async runtime starts threads.
    // SAFETY: no other thread exists yet.
    unsafe { rein_daemon::legacy::promote_legacy_env() };
    // The desktop app's control channel and the Windows launcher announce
    // themselves through the environment; read them once and keep them from
    // the harnesses (ADR-095). SAFETY: no other thread exists yet.
    unsafe { rein_daemon::host_update::capture_launch_env() };
    // An operator's one-time pairing secret is read once and removed, so no
    // agent, terminal or dev server inherits it. SAFETY: no other thread
    // exists yet.
    unsafe { rein_daemon::daemon::capture_pairing_psk() };
    // The service's log file is read once and removed too, so a `reind serve`
    // an agent or terminal starts doesn't write into (and rotate) the
    // service's own log. SAFETY: no other thread exists yet.
    unsafe { rein_daemon::cli::capture_log_file_env() };
    // The launch agent starts reind with launchd's bare environment; add the
    // login shell's PATH and friends (ADR-220). SAFETY: no other thread
    // exists yet.
    let login_env_note = unsafe { rein_daemon::service::apply_login_shell_env() };
    // Started from the Linux AppImage: drop the AppImage runtime's variables
    // so no agent, terminal or tool loads the bundle's libraries instead of
    // the system's (ADR-206). SAFETY: no other thread exists yet.
    let appimage_cleaned = unsafe { rein_daemon::terminal::env::clean_appimage_env() };
    rein_daemon::install_tls_crypto_provider();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async_main(login_env_note, appimage_cleaned))
}

async fn async_main(
    login_env_note: Option<String>,
    appimage_cleaned: Vec<String>,
) -> anyhow::Result<()> {
    // Finish an interrupted update before doing anything else: a Windows
    // replace moves the running binary aside and a rollback moves the current
    // one aside, so the install path may be missing. This holds the same
    // per-installation lock as an update and works from a moved-aside image.
    rein_daemon::update::startup_recovery();
    let cli = Cli::parse();
    if cli.recover_only {
        // The scheduled task's launcher: take the same lock as an update and
        // publish a recovered binary atomically, then exit.
        rein_daemon::update::recover_only()?;
        return Ok(());
    }
    let explicit_data_dir = cli.data_dir.clone();
    let log_file = cli.log_file.clone();
    let (mut config, command) = cli.into_parts()?;
    let log_file = rein_daemon::cli::log_file_for(&command, log_file);
    // Before anything creates the new folder, carry a 1.x one over. Only the
    // real process does this; tests never move a home folder.
    config.data_dir = rein_daemon::config::resolve_data_dir(explicit_data_dir.as_deref());
    let log_note = init_tracing_to(&config.log_level, log_file.as_deref());
    rein_daemon::install_panic_hook();
    if let Some(note) = log_note {
        tracing::info!("{note}");
    }
    if let Some(note) = login_env_note {
        tracing::info!("{note}");
    }
    if !appimage_cleaned.is_empty() {
        tracing::info!(variables = ?appimage_cleaned, "removed the AppImage runtime from the environment child processes inherit");
    }
    rein_daemon::legacy::log_startup_notices();
    // Read once, by the real process only, before any setting is.
    rein_daemon::managed_policy::init(&command)?;
    let result = rein_daemon::run(config, command).await;
    // A git still waiting leads its own process group or job, out of the
    // desktop app's reach: end it on the way out, and start none after this
    // (ADR-099). Here rather than in the daemon's own shutdown because the
    // registry is process-wide, and tests run several daemons in one process.
    rein_harness::resources::shutdown();
    let ended = rein_daemon::process_tree::end_running_trees();
    if ended > 0 {
        tracing::info!(ended, "ended child processes still running at exit");
    }
    // Data a newer rein wrote: starting again cannot help, and the code says
    // so to whatever started this daemon (ADR-220).
    if let Err(error) = &result
        && let Some(code) = rein_daemon::data_compat::exit_code(error)
    {
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), "Error: {error:#}");
        std::process::exit(code);
    }
    result
}
