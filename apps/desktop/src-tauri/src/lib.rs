//! rein desktop shell.
//!
//! The Tauri layer is deliberately thin (ADR-001): it owns window creation, the
//! local daemon's lifecycle, and the OS side-channels — deep links, opening
//! URLs, keychain access — while every piece of product behaviour stays in the
//! Rust daemon behind the WebSocket protocol.
//!
//! Startup sequence:
//!
//! 1. setup installs the window-state, deep-link, notification and autostart
//!    handlers and reads the tray choice. Linux registers the link schemes
//!    on a separate thread after scheduling bootstrap;
//! 2. `daemon::bootstrap` shows the window on a start page, starts the bundled
//!    `reind` sidecar when no daemon of this user runs (`ownership`), reads its
//!    access token, and loads the UI (index.html at the origin root) with
//!    `?daemon=<ws_url>&token=<token>`;
//! 3. on quit, only the daemon this shell spawned is stopped: SIGTERM first,
//!    then a bounded wait for it to exit and free its port (`shutdown`). The
//!    stop runs when the exit is requested, before the single-instance lock
//!    is let go, or on `RunEvent::Exit` for exits that skip the request. An
//!    exit request during an update's handoff to the installer is deferred
//!    (`lifecycle`).

mod browser;
mod browser_appearance;
#[cfg(any(target_os = "macos", windows))]
mod browser_capture;
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
mod browser_dialog;
mod browser_download;
mod browser_find;
mod browser_keys;
#[cfg(target_os = "macos")]
mod browser_proxy;
mod browser_socks;
mod browser_url;
mod capture;
mod commands;
mod control;
mod conversation_windows;
mod daemon;
mod device_info;
mod diagnostics;
mod install_mode;
mod instructions_edit;
mod keychain;
mod leftovers;
mod legacy;
mod lifecycle;
mod main_view;
mod managed_updates;
mod navigation_guard;
mod owned_children;
mod ownership;
mod platform;
mod port_forward;
mod preview;
mod prompt_links;
mod quit;
mod reload_policy;
mod remote_update;
mod remote_updates;
mod renderer;
mod settings;
mod shutdown;
mod ssh;
mod stall;
mod takeover;
mod title_bar;
mod tray;
mod update_files;
mod update_machine;
mod update_resume;
mod updates;
mod window_chrome;
mod wsl;

use tauri::{Manager, RunEvent};

pub use daemon::DaemonState;
pub use lifecycle::Quitting;
pub use settings::{ShellSettings, ShellSettingsState, TrayAvailability};
pub use updates::UpdateState;

/// Only rein's own pages have connections to resume. The main view can
/// share its window with browser tabs, so address that view directly.
fn resume_pages(app: &tauri::AppHandle, paused: std::time::Duration) {
    let script = app_resumed_script(paused);
    if let Some(view) = main_view::webview(app) {
        let _ = view.eval(&script);
    }
    for (label, window) in app.webview_windows() {
        if conversation_windows::is_conversation(&label) {
            let _ = window.eval(&script);
        }
    }
}

fn app_resumed_script(paused: std::time::Duration) -> String {
    format!(
        "window.dispatchEvent(new CustomEvent('rein-app-resumed', {{ detail: {{ pausedMs: {} }} }}));",
        paused.as_millis()
    )
}

fn register_schemes(app: &tauri::AppHandle) {
    use tauri_plugin_deep_link::DeepLinkExt;
    if let Err(error) = app.deep_link().register_all() {
        diagnostics::warn(&format!(
            "could not register the rein:// deep link: {error}"
        ));
    }
}

/// On Linux the plugin waits for xdg-mime and update-desktop-database.
/// Neither has a deadline. Schedule startup first and keep registration
/// off both the event loop and the runtime's worker pool.
#[cfg(any(target_os = "linux", test))]
fn start_linux(
    schedule_bootstrap: impl FnOnce(),
    register: impl FnOnce() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    schedule_bootstrap();
    std::thread::Builder::new()
        .name("rein-deep-link".to_owned())
        .spawn(register)
}

/// Stops the daemon on its own thread and then exits with `code`. Returns
/// `false` when the thread could not start: the stop has then run here,
/// bounded, and the exit can go ahead.
fn stop_daemon_then_exit(handle: &tauri::AppHandle, code: i32) -> bool {
    // The person asked to quit: the window goes now, the process follows
    // within the stop budget.
    if let Some(window) = main_view::window(handle) {
        let _ = window.hide();
    }
    conversation_windows::hide_all(handle);
    let app = handle.clone();
    let spawned = std::thread::Builder::new()
        .name("rein-quit".to_owned())
        .spawn(move || {
            app.state::<DaemonState>()
                .stop_and_wait(std::time::Instant::now() + shutdown::QUIT_STOP_BUDGET);
            app.state::<Quitting>().exit_stop_done();
            app.exit(code);
        });
    if spawned.is_ok() {
        return true;
    }
    handle
        .state::<DaemonState>()
        .stop_and_wait(std::time::Instant::now() + shutdown::QUIT_STOP_BUDGET);
    handle.state::<Quitting>().exit_stop_done();
    false
}

/// The id of the macOS app menu's own Quit item.
#[cfg(target_os = "macos")]
const APP_MENU_QUIT: &str = "rein-app-menu-quit";

/// Tauri's default macOS menu with its Quit item swapped for one of ours.
///
/// The predefined Quit sends `terminate:`, which tao turns straight into
/// `RunEvent::Exit`: no `ExitRequested`, so an update handoff could not
/// defer it and the daemon would only be stopped after the single-instance
/// lock was gone. Ours (same label, Cmd-Q) goes through `quit::request` like
/// tray Quit. Every other item, Edit's copy and paste included, is kept.
#[cfg(target_os = "macos")]
fn macos_menu(handle: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem, MenuItemKind};

    let menu = Menu::default(handle)?;
    // The app submenu comes first and ends with Quit (`Menu::default`).
    let Some(MenuItemKind::Submenu(app_menu)) = menu.items()?.into_iter().next() else {
        return Ok(menu);
    };
    let Some(MenuItemKind::Predefined(quit)) = app_menu.items()?.pop() else {
        return Ok(menu);
    };
    let label = quit.text()?;
    app_menu.remove(&quit)?;
    let ours = MenuItem::with_id(handle, APP_MENU_QUIT, label, true, Some("CmdOrCtrl+Q"))?;
    app_menu.append(&ours)?;
    Ok(menu)
}

/// Turns "start at login" on for rein when h4rn 1.x had it on, then removes
/// the 1.x login item, which names a binary the update replaced (ADR-066).
fn carry_over_login_item(app: &tauri::AppHandle) {
    use tauri_plugin_autostart::ManagerExt;
    if !legacy::legacy_login_item_present() {
        return;
    }
    match app.autolaunch().enable() {
        Ok(()) => {
            legacy::remove_legacy_login_item();
            diagnostics::info("carried h4rn's start-at-login setting over");
        }
        Err(error) => diagnostics::warn(&format!(
            "could not carry h4rn's start-at-login setting over: {error}"
        )),
    }
}

/// Raises this process's soft limit on open files to its hard limit (capped)
/// at startup (ADR-205). A macOS app starts with 256, and each forwarded
/// connection holds a descriptor; a page with many sockets would otherwise
/// run the forward out of them.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn raise_open_file_limit() {
    /// Enough for every forward's connections with room to spare, and under
    /// macOS's `OPEN_MAX` for `setrlimit`.
    const WANT: libc::rlim_t = 10_240;
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid, writable `rlimit` for the call.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return;
    }
    let target = WANT.min(limit.rlim_max);
    if limit.rlim_cur >= target {
        return;
    }
    limit.rlim_cur = target;
    // SAFETY: `limit` is a valid `rlimit` whose soft limit is within its hard one.
    let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) };
}

/// Elsewhere the limit is already high (Windows) or the OS's to set (phones).
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn raise_open_file_limit() {}

/// Build and run the desktop shell.
pub fn run() {
    ssh::askpass::run_if_requested();
    raise_open_file_limit();
    let mut context = tauri::generate_context!();
    // The updater plugin reads its Windows install mode once, when it is
    // built: an NSIS install updates silently, an MSI one passively (ADR-095).
    let windows_install = install_mode::configure(&mut context);
    // h4rn 1.x's folders, WebView storage included, move to the rein
    // identifier before Tauri reads a file or creates a webview (ADR-066).
    let carried_over = legacy::migrate_app_dirs(&context.config().identifier);
    let builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let builder = builder.menu(macos_menu).on_menu_event(|app, event| {
        if event.id().as_ref() == APP_MENU_QUIT {
            quit::request(app);
        }
    });
    // Window capture's shortcut uses the OS hot-key API on macOS and
    // Windows; Linux binds it through the Wayland portal instead (ADR-154).
    #[cfg(any(target_os = "macos", windows))]
    let builder = builder.plugin(tauri_plugin_global_shortcut::Builder::new().build());
    // A dead page reloads with a backoff (ADR-220); Windows and Linux watch
    // it in setup (`renderer::watch`).
    #[cfg(target_os = "macos")]
    let builder =
        builder.on_web_content_process_terminate(renderer::on_web_content_process_terminate);
    let app = builder
        // A second launch focuses the running app instead of starting another
        // daemon and window. On Linux the AppIndicator can exist without a
        // tray host ever showing it, so this is the guaranteed way back to a
        // hidden window; macOS dock clicks arrive as `RunEvent::Reopen` below.
        // The plugin's `deep-link` feature hands the second launch's argv to
        // the deep-link plugin first, so `rein://` links opened while rein
        // runs reach the window that already exists.
        // Ignored while a quit is stopping the daemon (`tray::show_main`).
        // `rein --capture-window` captures instead (ADR-154): a desktop
        // shortcut for Wayland desktops without the GlobalShortcuts portal.
        // Only there, and only alone: elsewhere it is an ordinary launch.
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if capture::wants_capture(&argv) {
                capture::trigger(app);
                return;
            }
            tray::show_main(app);
        }))
        .plugin(tauri_plugin_shell::init())
        // The main view never leaves the app's own origin (navigation_guard).
        .plugin(navigation_guard::plugin())
        // No click handler injected into pages: it would run in every
        // webview, browser tabs too, and cancel their `target="_blank"` links
        // before asking for a permission tabs lack (ADR-148). The main view
        // hands its own new-window links to the opener itself
        // (`installExternalLinks` in the view).
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .plugin(tauri_plugin_deep_link::init())
        // The OS notification channel. Clicks come back through
        // `rein://notification-click` below.
        .plugin(tauri_plugin_notification::init())
        // Registers this binary as a login item; the view owns the switch.
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        // Signed updates are opt-in: the endpoint and public key live in
        // `plugins.updater`, and release builds replace them from CI secrets.
        // A dev build with the placeholder key simply fails `check()`.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(
            tauri_plugin_window_state::Builder::default()
                // Size, position and maximised state remember the user's
                // layout; visibility and the frame stay owned by the shell
                // (`window_chrome::remembered_state`).
                .with_state_flags(window_chrome::remembered_state())
                // A conversation's window is not a layout to remember: each
                // thread's would leave an entry behind.
                .with_filter(|label| !conversation_windows::is_conversation(label))
                .build(),
        )
        // The window shows once its start page can be seen (ADR-261).
        .on_page_load(|webview, payload| {
            if webview.label() == main_view::MAIN
                && payload.event() == tauri::webview::PageLoadEvent::Finished
                && payload.url().path() == daemon::STARTING_PAGE
            {
                webview.state::<DaemonState>().start_page_loaded();
            }
        })
        .manage(DaemonState::default())
        .manage(Quitting::default())
        .manage(quit::QuitPrompt::default())
        .manage(preview::PreviewStore::default())
        .manage(port_forward::Forwards::default())
        .manage(browser::Browsers::default())
        .manage(remote_updates::RemoteUpdates::default())
        .manage(ssh::SshState::default())
        .manage(capture::CaptureState::default())
        .manage(prompt_links::WaitingLinks::default())
        // A prepared preview gets its own origin, because a `srcdoc` frame
        // would inherit this window's `script-src 'self'` policy.
        .register_uri_scheme_protocol(preview::PREVIEW_SCHEME, |context, request| {
            let store = context.app_handle().state::<preview::PreviewStore>();
            preview::respond(&store, &request)
        })
        // Commands answer the main view, and a few a conversation's own
        // window, never a browser tab (ADR-148).
        .invoke_handler(main_view::only_main(tauri::generate_handler![
            commands::daemon_endpoints,
            commands::own_daemon,
            daemon::daemon_state,
            daemon::local_connect_endpoint,
            commands::open_external,
            preview::preview_capabilities,
            preview::preview_prepare,
            preview::preview_release,
            port_forward::forward_listen,
            port_forward::forward_next,
            port_forward::forward_write,
            port_forward::forward_credit,
            port_forward::forward_eof,
            port_forward::forward_close,
            port_forward::forward_stop,
            port_forward::forward_stop_all,
            browser_socks::forward_socks,
            browser_socks::forward_answer,
            commands::keychain_get,
            commands::keychain_set,
            commands::keychain_delete,
            commands::device_info,
            conversation_windows::conversation_window_open,
            conversation_windows::conversation_window_title,
            prompt_links::prompt_links_take,
            instructions_edit::instructions_edit_open,
            instructions_edit::instructions_edit_read,
            instructions_edit::instructions_edit_close,
            settings::shell_settings,
            settings::shell_set_keep_in_tray,
            tray::shell_quit,
            quit::shell_quit_answer,
            updates::app_update_state,
            updates::app_update_check,
            updates::app_update_download,
            updates::app_update_set_auto,
            updates::app_update_install,
            window_chrome::window_snap_layouts,
            window_chrome::window_system_menu,
            window_chrome::window_title_double_click,
            window_chrome::window_start_drag,
            window_chrome::window_press,
            window_chrome::window_touch_move,
            ssh::ssh_check,
            ssh::ssh_forwards_run,
            ssh::ssh_forwards_stop,
            ssh::ssh_trust_host_key,
            ssh::ssh_add,
            ssh::ssh_pair_again,
            ssh::ssh_computers,
            ssh::ssh_suggestions,
            ssh::ssh_reconnect,
            ssh::ssh_remove,
            ssh::ssh_keys,
            ssh::ssh_key_record,
            ssh::ssh_key_revoked,
            browser::browser_capabilities,
            browser::browser_open,
            browser::browser_layout,
            browser::browser_navigate,
            browser::browser_go,
            browser::browser_reload,
            browser::browser_focus,
            browser::browser_eval,
            browser::browser_dialog,
            browser::browser_appearance,
            browser::browser_find,
            browser::browser_screenshot,
            browser::browser_keys,
            browser::browser_show_download,
            browser::browser_close,
            browser::browser_close_all,
            browser::browser_policy,
            capture::window_capture_status,
            capture::window_capture_set,
            capture::window_capture_request,
            capture::window_capture_open_settings,
            capture::window_capture_take,
            capture::window_capture_image,
            wsl::wsl_state,
            wsl::wsl_install_all,
            wsl::wsl_install_distro,
            wsl::wsl_update_all,
            wsl::wsl_set_only,
            wsl::wsl_relaunch,
            wsl::wsl_translate_path,
            wsl::wsl_dismiss_fallback,
            wsl::wsl_connect_endpoint,
        ]))
        .setup(move |app| {
            let handle = app.handle().clone();
            diagnostics::init(&handle);
            // Before any webview exists: macOS reports a dead page to it
            // from the main window built below (ADR-220).
            app.manage(renderer::RendererState::default());
            for note in &carried_over {
                diagnostics::info(note);
            }
            #[cfg(windows)]
            diagnostics::info(&format!("updates install in {windows_install} mode"));
            #[cfg(not(windows))]
            let _ = windows_install;
            carry_over_login_item(&handle);
            // macOS builds the main window here, with the traffic lights'
            // inset measured on this Mac (ADR-133); elsewhere config made it.
            #[cfg(target_os = "macos")]
            match window_chrome::build_macos_main_window(&handle) {
                Ok((_, note)) => diagnostics::info(&note),
                Err(error) => {
                    return Err(format!("could not create the main window: {error}").into());
                }
            }
            // Windows and Linux draw their own title bar (ADR-131); the window
            // is still hidden here, so the native frame never shows. macOS
            // watches presses so its drag regions can move the window.
            if let Some(window) = main_view::window(&handle) {
                if let Err(error) = window_chrome::apply(&window) {
                    diagnostics::warn(&format!("could not set the window frame: {error}"));
                }
                if let Err(error) = window_chrome::install_drag_monitor(&window) {
                    diagnostics::warn(&format!("could not watch window drags: {error}"));
                }
                let drop_handle = handle.clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop {
                        paths, position
                    }) = event
                    {
                        wsl::emit_native_drop(&drop_handle, paths, position.x, position.y);
                    }
                });
            }
            // A page whose process dies is reloaded (ADR-220).
            renderer::watch(&handle);
            // Reads the install record, so it needs the app's paths.
            app.manage(UpdateState::new(&handle));
            // Opened from the Start menu while the Windows installer is still
            // replacing this version: leave it alone, before any daemon or
            // window starts and holds its files. The installer opens the new
            // version when it is done.
            if handle.state::<UpdateState>().installer_running() {
                diagnostics::info(
                    "the update installer is still running; leaving it to open the new version",
                );
                std::process::exit(0);
            }
            // Reads persisted WSL settings before daemon::bootstrap decides
            // whether WSL-only mode is active (ADR-179).
            app.manage(wsl::WslState::new(&handle));

            // Where the close button puts the window has to be known before
            // the UI loads, so the shell reads it during setup and owns the
            // file.
            let shell_settings = settings::load(&handle);
            diagnostics::info(if shell_settings.keep_in_tray {
                "keep running in tray is on"
            } else {
                "keep running in tray is off"
            });
            app.manage(ShellSettingsState(std::sync::Mutex::new(shell_settings)));
            // Only a created tray may hide the window: without one, closing
            // minimizes it (or hides it to the Dock on macOS) instead.
            let tray_available = match tray::create(&handle) {
                Ok(()) => true,
                Err(error) => {
                    diagnostics::warn(&format!("could not create the tray icon: {error}"));
                    false
                }
            };
            app.manage(TrayAvailability(std::sync::atomic::AtomicBool::new(
                tray_available,
            )));
            tray::watch_window(&handle);
            // Off until the person turns it on; then the shortcut is
            // registered before the window shows.
            capture::init(&handle);

            #[cfg(desktop)]
            {
                use tauri::Emitter;
                use tauri_plugin_deep_link::DeepLinkExt;

                #[cfg(not(target_os = "linux"))]
                register_schemes(&handle);

                let deep_link_handle = app.handle().clone();
                app.deep_link().on_open_url(move |event| {
                    // Windows and Linux already raise the window through the
                    // single-instance handler; a macOS URL open arrives only
                    // here, and a sign-in callback must not land behind a
                    // hidden window.
                    tray::show_main(&deep_link_handle);
                    // To the main view alone: a sign-in callback carries a
                    // code no browser tab may hear (ADR-148).
                    let opened = event.urls();
                    prompt_links::receive(&deep_link_handle, &opened);
                    let urls: Vec<String> = opened
                        .into_iter()
                        .map(|url| url.to_string())
                        .collect();
                    let _ = deep_link_handle.emit_to(
                        tauri::EventTarget::webview(main_view::MAIN),
                        "rein://deep-link",
                        urls,
                    );
                });
                // On Windows and Linux the link that started the app came
                // before the listener above; its page takes it once it runs.
                if let Ok(Some(urls)) = app.deep_link().get_current() {
                    prompt_links::receive(app.handle(), &urls);
                }

                // The notification plugin reports a tap here; the view opens
                // the thread named in the notification's `extra`.
                use tauri_plugin_notification::NotificationExt;
                let notification_handle = app.handle().clone();
                if let Err(error) = app.notification().on_action(move |action| {
                    if action.action_id() != "tap" {
                        return;
                    }
                    if let Some(window) = main_view::window(&notification_handle) {
                        let _ = window.show();
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                        let _ = notification_handle.emit_to(
                            tauri::EventTarget::webview(main_view::MAIN),
                            "rein://notification-click",
                            action.clone(),
                        );
                    }
                }) {
                    diagnostics::warn(&format!(
                        "could not listen for notification clicks: {error}"
                    ));
                }
            }

            updates::spawn_background_checks(handle.clone());

            let waking = handle.clone();
            if let Err(error) = ssh::wake::spawn(move |paused| {
                resume_pages(&waking, paused);
                // Only checks forwards the normal session already started.
                ssh::wake_forwards(&waking);
            }) {
                diagnostics::warn(&format!("could not watch for sleep: {error}"));
            }

            let schedule_bootstrap = move || {
                tauri::async_runtime::spawn(async move {
                    // The same decision as the "did not apply" notice: while a
                    // Windows update install may still be running and nothing
                    // could tell, no daemon starts (an old reind.exe would hold
                    // files the installer replaces).
                    if updates::settle_pending_install(&handle).await {
                        daemon::bootstrap(handle).await;
                    }
                });
            };
            #[cfg(not(target_os = "linux"))]
            schedule_bootstrap();
            #[cfg(target_os = "linux")]
            {
                let app = app.handle().clone();
                if let Err(error) = start_linux(schedule_bootstrap, move || register_schemes(&app)) {
                    diagnostics::warn(&format!("could not start deep link registration: {error}"));
                }
            }

            Ok(())
        })
        .build(context)
        .expect("error while building the rein desktop shell");

    app.run(|handle, event| match event {
        // A quit: tray Quit, Cmd/Ctrl+Q, Settings' Quit, or the window
        // closing for real once one of those began (closing it otherwise
        // only hides or minimizes it, `tray::watch_window`). During an update's handoff
        // to the installer the quit is deferred, or the app would exit with
        // the daemon stopped and no update applied. Otherwise the daemon is
        // stopped first, off the main thread, and the app exits once it is
        // gone: by `RunEvent::Exit` the single-instance plugin has let go of
        // its lock, and a quick reopen would start a second shell beside the
        // old daemon. The updater's own relaunch (`RESTART_EXIT_CODE`) cannot
        // be prevented and is not asked to be.
        RunEvent::ExitRequested { code, api, .. } => {
            // Browser tabs go first, so the window's state is saved for a
            // plain webview window (ADR-148).
            browser::close_all(handle, &handle.state::<browser::Browsers>());
            let restart = code == Some(tauri::RESTART_EXIT_CODE);
            match handle.state::<Quitting>().on_exit_requested(restart) {
                lifecycle::ExitStep::Proceed => {}
                lifecycle::ExitStep::Defer => {
                    diagnostics::info("deferring quit until the update handoff ends");
                    api.prevent_exit();
                }
                lifecycle::ExitStep::AwaitStop => api.prevent_exit(),
                lifecycle::ExitStep::StopDaemonFirst => {
                    if stop_daemon_then_exit(handle, code.unwrap_or(0)) {
                        api.prevent_exit();
                    }
                }
            }
        }
        // Every exit ends here, including one that skipped the request.
        // Bounded: a quit never waits more than a few seconds on reind. Not
        // again after the stop above (a daemon that outlived it would only
        // double the wait); after an update install the sidecar is gone and
        // this returns at once.
        RunEvent::Exit => {
            // The SSH forwards this shell owns (ADR-142) and the
            // desktop-supervised non-systemd WSL daemons (ADR-179) go with it.
            let _ = owned_children::stop(handle);
            let quitting = handle.state::<Quitting>();
            quitting.request_exit();
            if quitting.exit_stop_needed() {
                handle
                    .state::<DaemonState>()
                    .stop_and_wait(std::time::Instant::now() + shutdown::QUIT_STOP_BUDGET);
            }
        }
        // A dock click on macOS with no visible window (or with one behind
        // other apps) is the same request as a second launch: show and focus
        // the window that closing it hid.
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows,
            ..
        } if tray::reopen_action(has_visible_windows) == tray::Reveal::ShowAndFocus => {
            tray::show_main(handle);
        }
        _ => {}
    });
}

#[test]
fn linux_scheme_registration_runs_off_the_startup_path() {
    use std::thread;

    let setup = thread::current().id();
    let (send, received) = std::sync::mpsc::channel();
    let boot = send.clone();
    let worker = start_linux(
        move || boot.send(("bootstrap", thread::current().id())).unwrap(),
        move || send.send(("register", thread::current().id())).unwrap(),
    )
    .unwrap();
    let registration = worker.thread().id();
    worker.join().unwrap();
    assert_ne!(registration, setup);
    assert_eq!(
        received.try_iter().collect::<Vec<_>>(),
        [("bootstrap", setup), ("register", registration)]
    );
}

#[test]
fn a_desktop_wake_reports_the_pause_in_milliseconds_like_the_phone() {
    assert_eq!(
        app_resumed_script(std::time::Duration::from_secs(23)),
        "window.dispatchEvent(new CustomEvent('rein-app-resumed', { detail: { pausedMs: 23000 } }));"
    );
}
