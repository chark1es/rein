//! The desktop shell's entire IPC surface (ADR-001).
//!
//! Tauri commands are reserved for what only the shell can do: discovering and
//! starting daemon hosts, opening a link in the OS browser, and reading or
//! writing OS-keychain secrets (ADR-016). Product behaviour stays behind the
//! WebSocket protocol, so a remote daemon and a local one use the same code.

use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt;

use crate::daemon::{self, DaemonEndpoint};
use crate::device_info::{self, DeviceInfo};
use crate::diagnostics;
use crate::keychain::{self, Limits, Slots};

/// Maximum length of a keychain service or account name.
const MAX_KEYCHAIN_FIELD: usize = 256;

/// Maximum size of a keychain secret, in bytes.
const MAX_KEYCHAIN_SECRET: usize = 64 * 1024;

/// Lists the daemon hosts this shell can reach.
///
/// The local host is always first and its sidecar is started if no daemon of
/// this user answers on this computer (`ownership`, ADR-261). On Windows, each WSL distribution is listed after it.
/// Passing `activate` starts the daemon in that distribution on `127.0.0.1:47801`
/// (WSL2 localhost forwarding) before the list is returned.
#[tauri::command]
pub async fn daemon_endpoints(
    app: AppHandle,
    activate: Option<String>,
) -> Result<Vec<DaemonEndpoint>, String> {
    let mut endpoints = vec![daemon::local_endpoint(&app).await];
    endpoints.extend(daemon::wsl_endpoints(&app, activate.as_deref()).await);
    diagnostics::info(&format!("reported {} daemon endpoint(s)", endpoints.len()));
    Ok(endpoints)
}

/// What this shell knows of the daemon it runs on this computer.
#[derive(Clone, Debug, serde::Serialize)]
pub struct OwnDaemon {
    /// The id that daemon's journal was created with, as its hello reports
    /// it; `None` when it could not be read.
    pub journal_id: Option<String>,
}

/// The daemon this desktop runs, by the one thing only it shows: its journal
/// id, read from its own data folder. The app counts a connection as "this
/// computer" only when that connection's hello names the same id (ADR-142),
/// so a direct pairing or an SSH computer is never mistaken for it. `seen` is
/// the id the view met on its local connection; another one cached here is
/// read again.
#[tauri::command]
pub async fn own_daemon(app: AppHandle, seen: Option<String>) -> OwnDaemon {
    OwnDaemon {
        journal_id: daemon::local_journal_id(&app, seen).await,
    }
}

/// Opens an http(s) or mailto link in the user's default application.
///
/// The allowlist is deliberate: the view must not be able to launch arbitrary
/// schemes (`file:`, `rein:`) through the shell.
#[tauri::command]
pub fn open_external(app: AppHandle, url: String) -> Result<(), String> {
    let parsed = tauri::Url::parse(&url).map_err(|_| "the link is not a valid URL".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https" | "mailto") {
        return Err("only http, https and mailto links can be opened from rein".to_owned());
    }
    app.opener()
        .open_url(parsed.as_str().to_owned(), None::<String>)
        .map_err(|error| format!("could not open the link: {error}"))
}

/// This computer's host name and platform, which the app registers its
/// rein-connect device with (ADR-100) instead of its WebView's engine.
#[tauri::command]
pub fn device_info() -> DeviceInfo {
    device_info::current()
}

/// The entries of one OS keychain service, for [`keychain`]'s split values.
struct KeyringSlots {
    service: String,
}

impl Slots for KeyringSlots {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        match keyring::Entry::new(&self.service, account) {
            Ok(entry) => match entry.get_password() {
                Ok(secret) => Ok(Some(secret)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => Err(format!(
                    "the OS keychain could not read the secret: {error}"
                )),
            },
            Err(error) => Err(format!("the OS keychain is not available: {error}")),
        }
    }

    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        keyring::Entry::new(&self.service, account)
            .and_then(|entry| entry.set_password(value))
            .map_err(|error| format!("the OS keychain could not store the secret: {error}"))
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        match keyring::Entry::new(&self.service, account) {
            Ok(entry) => match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(error) => Err(format!(
                    "the OS keychain could not delete the secret: {error}"
                )),
            },
            Err(error) => Err(format!("the OS keychain is not available: {error}")),
        }
    }
}

/// Reads a secret from the OS keychain.
///
/// A missing entry is `Ok(None)`, not an error: callers use it to decide
/// whether onboarding is needed. A value too large for one entry was split
/// when it was stored (ADR-100) and is joined again here.
#[tauri::command]
pub async fn keychain_get(service: String, account: String) -> Result<Option<String>, String> {
    check_field("service", &service)?;
    check_field("account", &account)?;

    blocking(move || keychain::read(&KeyringSlots { service }, &account)).await
}

/// Stores a secret in the OS keychain, split over several entries when one
/// cannot hold it (Windows Credential Manager's 2560-byte cap, ADR-100).
#[tauri::command]
pub async fn keychain_set(service: String, account: String, secret: String) -> Result<(), String> {
    check_field("service", &service)?;
    check_field("account", &account)?;
    if secret.len() > MAX_KEYCHAIN_SECRET {
        return Err("the secret is too large for the OS keychain".to_owned());
    }

    blocking(move || {
        keychain::write(
            &KeyringSlots { service },
            &account,
            &secret,
            Limits::for_this_platform(),
        )
    })
    .await
}

/// Removes a secret, and any entries it was split over, from the OS
/// keychain. Removing a missing entry is fine.
#[tauri::command]
pub async fn keychain_delete(service: String, account: String) -> Result<(), String> {
    check_field("service", &service)?;
    check_field("account", &account)?;

    blocking(move || keychain::delete(&KeyringSlots { service }, &account)).await
}

fn check_field(name: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("the keychain {name} is required"));
    }
    if value.len() > MAX_KEYCHAIN_FIELD {
        return Err(format!("the keychain {name} is too long"));
    }
    Ok(())
}

async fn blocking<T, F>(task: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|error| format!("the keychain operation was interrupted: {error}"))?
}
