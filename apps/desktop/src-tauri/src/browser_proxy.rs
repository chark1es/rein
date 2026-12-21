//! A macOS browser tab's SOCKS proxy (ADR-216).
//!
//! WebKit takes a proxy per data store (`WKWebsiteDataStore.proxyConfigurations`,
//! macOS 14+), built with Network.framework's `nw_proxy_config_*` calls. wry's
//! own `mac-proxy` feature links those calls directly, and they do not exist
//! before macOS 14, so the app (which runs on macOS 11) would not start on an
//! older Mac. They are looked up at run time here instead, and a Mac without
//! them has no SOCKS tabs: its remote tabs keep the plain forward (ADR-158).
//!
//! The proxy matches loopback names only, so every other page loads directly,
//! and it never falls back to a direct connection: a refused tunnel is an
//! error page, never this Mac's own server. Whether WebKit really sends a
//! name through it is not taken on trust: the shell probes each new store
//! (`browser.rs`) before a page loads.

use std::ffi::{CString, c_char, c_void};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use objc2::runtime::AnyObject;
use objc2::{class, msg_send, sel};
use tauri::Runtime;
use tokio::sync::oneshot;

/// The loopback names the proxy is used for; everything else goes direct.
/// The view sends a page on `0.0.0.0` or `::` to `localhost` (the policy's
/// `proxied`), and lists it here too in case a page's own request uses it.
const MATCH_DOMAINS: &[&str] = &["localhost", "127.0.0.1", "::1", "0.0.0.0"];

/// How long the main thread may take to set a proxy.
const APPLY_WAIT: Duration = Duration::from_secs(5);

type CreateHost = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut AnyObject;
type CreateSocks = unsafe extern "C" fn(*mut AnyObject) -> *mut AnyObject;
type AddDomain = unsafe extern "C" fn(*mut AnyObject, *const c_char);
type SetFailover = unsafe extern "C" fn(*mut AnyObject, bool);
type Release = unsafe extern "C" fn(*mut AnyObject);

struct Network {
    endpoint: CreateHost,
    socks: CreateSocks,
    match_domain: AddDomain,
    failover: SetFailover,
    release: Release,
}

/// Network.framework's proxy calls, when this macOS has them.
fn network() -> Option<&'static Network> {
    static NETWORK: OnceLock<Option<Network>> = OnceLock::new();
    NETWORK
        .get_or_init(|| {
            // SAFETY: dlopen of a system framework by its absolute path, and
            // dlsym of C functions whose signatures are the ones above
            // (Network/proxy_config.h, Network/endpoint.h, os/object.h).
            unsafe {
                let path = c"/System/Library/Frameworks/Network.framework/Network";
                let handle = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL);
                if handle.is_null() {
                    return None;
                }
                let find = |name: &std::ffi::CStr| -> Option<*mut c_void> {
                    let symbol = libc::dlsym(handle, name.as_ptr());
                    (!symbol.is_null()).then_some(symbol)
                };
                Some(Network {
                    endpoint: std::mem::transmute::<*mut c_void, CreateHost>(find(
                        c"nw_endpoint_create_host",
                    )?),
                    socks: std::mem::transmute::<*mut c_void, CreateSocks>(find(
                        c"nw_proxy_config_create_socksv5",
                    )?),
                    match_domain: std::mem::transmute::<*mut c_void, AddDomain>(find(
                        c"nw_proxy_config_add_match_domain",
                    )?),
                    failover: std::mem::transmute::<*mut c_void, SetFailover>(find(
                        c"nw_proxy_config_set_failover_allowed",
                    )?),
                    release: std::mem::transmute::<*mut c_void, Release>(find(c"nw_release")?),
                })
            }
        })
        .as_ref()
}

/// Whether this Mac can give a tab a SOCKS proxy.
pub fn available() -> bool {
    network().is_some()
}

/// Sends `webview`'s loopback names to the SOCKS listener on `port`. Runs on
/// the main thread, before the tab loads anything but `about:blank`.
pub async fn apply<R: Runtime>(webview: &tauri::Webview<R>, port: u16) -> Result<(), String> {
    let (send, answer) = oneshot::channel();
    let send = Mutex::new(Some(send));
    webview
        .with_webview(move |platform| {
            // SAFETY: Tauri hands out the tab's live WKWebView on the main
            // thread, which owns it.
            let result = unsafe { set(platform.inner(), port) };
            if let Some(send) = send.lock().unwrap_or_else(|p| p.into_inner()).take() {
                let _ = send.send(result);
            }
        })
        .map_err(|error| error.to_string())?;
    match tokio::time::timeout(APPLY_WAIT, answer).await {
        Ok(Ok(result)) => result,
        _ => Err("refused:proxy".into()),
    }
}

/// Sets the proxy on the data store of the WKWebView at `view`.
///
/// # Safety
///
/// `view` is a live `WKWebView`, and this runs on the main thread.
unsafe fn set(view: *mut c_void, port: u16) -> Result<(), String> {
    let refused = || "refused:proxy".to_owned();
    let network = network().ok_or_else(refused)?;
    let host = CString::new("127.0.0.1").map_err(|_| refused())?;
    let service = CString::new(port.to_string()).map_err(|_| refused())?;
    let domains: Vec<CString> = MATCH_DOMAINS
        .iter()
        .filter_map(|domain| CString::new(*domain).ok())
        .collect();
    // SAFETY: see the function's contract; every object is checked for null
    // before use, and each `nw_*` object made here is released once the data
    // store's array holds it.
    unsafe {
        let view = view.cast::<AnyObject>();
        if view.is_null() {
            return Err(refused());
        }
        let configuration: *mut AnyObject = msg_send![&*view, configuration];
        if configuration.is_null() {
            return Err(refused());
        }
        let store: *mut AnyObject = msg_send![&*configuration, websiteDataStore];
        if store.is_null() {
            return Err(refused());
        }
        let settable: bool = msg_send![&*store, respondsToSelector: sel!(setProxyConfigurations:)];
        if !settable {
            return Err(refused());
        }
        let endpoint = (network.endpoint)(host.as_ptr(), service.as_ptr());
        if endpoint.is_null() {
            return Err(refused());
        }
        let proxy = (network.socks)(endpoint);
        (network.release)(endpoint);
        if proxy.is_null() {
            return Err(refused());
        }
        for domain in &domains {
            (network.match_domain)(proxy, domain.as_ptr());
        }
        (network.failover)(proxy, false);
        let proxies: *mut AnyObject = msg_send![class!(NSArray), arrayWithObject: proxy];
        if !proxies.is_null() {
            let _: () = msg_send![&*store, setProxyConfigurations: proxies];
        }
        (network.release)(proxy);
        if proxies.is_null() {
            return Err(refused());
        }
    }
    Ok(())
}
