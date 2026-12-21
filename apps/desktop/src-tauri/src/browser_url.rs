//! What a browser tab may load, and how tabs are named (ADR-148).
//!
//! A browser tab is a child webview inside the main window. Tauri treats a
//! webview as "local" (and lets it call the shell's commands) when its URL is
//! on the app's own origin, the dev server's origin, or a scheme the shell
//! registers (`tauri:`, `rein-preview:`; on Windows `http://<scheme>.localhost`).
//! A tab must therefore never load any of those: it loads plain `http:` and
//! `https:` pages, plus `about:blank`, and nothing else. `file:`, `data:`,
//! `blob:` and `javascript:` URLs are refused, both when the app asks for them
//! and when a page navigates to them.
//!
//! Each tab also has a navigation [`Policy`] the shell holds and checks on
//! every top-level navigation, not only on the addresses the view asks for:
//! a redirect, a clicked link, `history` and a popup's follow-up all pass
//! through it. It keeps a thread's `localhost` meaning the thread's computer
//! (ADR-148): for a thread on another computer the desktop's own loopback and
//! private network are refused except for the thread's forwards, and an
//! agent reaches loopback only on the ports its thread's server list names.
//!
//! A tab of a thread on another computer may instead send its loopback
//! traffic to a SOCKS listener in the shell (ADR-216): its pages keep their
//! `localhost` origin and the listener carries each connection to the
//! thread's computer. Such a tab's policy is `proxied`, and this module also
//! holds what that needs from the webview: WebView2's proxy arguments and a
//! profile of its own per computer.
//!
//! The module is pure (std plus `url`), so its rules are unit-tested without a
//! webview.

// Linux has no browser tabs; the rules are still compiled there for the tests.
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]

use std::net::{Ipv4Addr, Ipv6Addr};

use serde::Deserialize;
use tauri::Url;

/// Why a URL is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Not a URL at all.
    Invalid,
    /// A scheme a tab never loads (`file:`, `data:`, `javascript:`, a custom one).
    Scheme,
    /// The app's own origin, the dev server's, or a scheme the shell serves.
    AppOrigin,
    /// This desktop's loopback on a port the tab's policy does not allow:
    /// the view may route it through the thread's forward.
    NotForwarded,
    /// A private or link-local address, from a tab whose thread runs on
    /// another computer.
    Private,
}

impl Refused {
    /// The code the view maps to words.
    pub fn code(self) -> &'static str {
        match self {
            Refused::Invalid => "invalid",
            Refused::Scheme => "scheme",
            Refused::AppOrigin => "app_origin",
            Refused::NotForwarded => "not_forwarded",
            Refused::Private => "private",
        }
    }
}

/// Hosts that name a scheme the shell (or Tauri) serves on Windows and
/// Android, where `rein-preview://x` becomes `http://rein-preview.localhost/x`.
const SHELL_HOSTS: &[&str] = &[
    "tauri.localhost",
    "ipc.localhost",
    "asset.localhost",
    "rein-preview.localhost",
];

/// Whether `url` may load in a browser tab. `dev_origin` is the dev server the
/// main view loads from in a debug build (none in a release build).
pub fn check(raw: &str, dev_origin: Option<&Url>) -> Result<Url, Refused> {
    let url = Url::parse(raw.trim()).map_err(|_| Refused::Invalid)?;
    check_url(url, dev_origin)
}

/// Schemes a page's own frames use for content it made itself (an `srcdoc`
/// widget, a `blob:` PDF, a `data:` image frame). macOS asks about every
/// frame's navigation, not only the page's, and Tauri does not say which
/// frame asked, so these are let through for a page's navigations: they
/// never get a Tauri origin, and the capability bound to the main webview
/// keeps rein's commands away from them whatever they load.
fn frame_scheme(url: &Url) -> bool {
    match url.scheme() {
        "data" | "blob" => true,
        "about" => matches!(url.as_str(), "about:srcdoc" | "about:blank"),
        _ => false,
    }
}

/// A page's own navigation (a link, a redirect, `history`, a frame): the
/// scheme and app-origin rules, then the tab's policy.
pub fn check_navigation(
    url: Url,
    dev_origin: Option<&Url>,
    policy: &Policy,
) -> Result<Url, Refused> {
    if frame_scheme(&url) {
        return Ok(url);
    }
    let url = check_url(url, dev_origin)?;
    policy.check(&url)?;
    Ok(url)
}

/// [`check`] then the tab's policy, for an address the view asks for.
pub fn check_with(raw: &str, dev_origin: Option<&Url>, policy: &Policy) -> Result<Url, Refused> {
    let url = check(raw, dev_origin)?;
    policy.check(&url)?;
    Ok(url)
}

/// [`check`] for an already parsed URL.
pub fn check_url(url: Url, dev_origin: Option<&Url>) -> Result<Url, Refused> {
    match url.scheme() {
        "http" | "https" => {}
        "about" if url.as_str() == "about:blank" => return Ok(url),
        _ => return Err(Refused::Scheme),
    }
    let Some(host) = url.host_str() else {
        return Err(Refused::Invalid);
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if SHELL_HOSTS.contains(&host.as_str()) {
        return Err(Refused::AppOrigin);
    }
    if let Some(dev) = dev_origin
        && same_origin(&url, dev)
    {
        return Err(Refused::AppOrigin);
    }
    Ok(url)
}

/// Same scheme, host and port (with the scheme's default port filled in).
/// `localhost`, `127.0.0.1` and `[::1]` are different hosts to a browser, but
/// all reach the dev server, so each counts as the dev server's host.
fn same_origin(a: &Url, b: &Url) -> bool {
    fn loopback(host: &str) -> bool {
        matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
    }
    let (Some(ha), Some(hb)) = (a.host_str(), b.host_str()) else {
        return false;
    };
    let ha = ha.to_ascii_lowercase();
    let hb = hb.to_ascii_lowercase();
    let host = ha == hb || (loopback(&ha) && loopback(&hb));
    a.scheme() == b.scheme() && host && a.port_or_known_default() == b.port_or_known_default()
}

/// What a host is to this desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    /// This desktop itself: `localhost`, `*.localhost`, 127/8, `0.0.0.0`,
    /// `::1`, `::` and their IPv4-mapped forms.
    Loopback,
    /// A private, link-local or shared address on the desktop's networks.
    Private,
    /// Anything else (a DNS name is taken at its word; see ADR-148).
    Public,
}

fn ipv4_kind(ip: Ipv4Addr) -> HostKind {
    if ip.is_loopback() || ip.is_unspecified() {
        HostKind::Loopback
    } else if ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        // 100.64.0.0/10, carrier-grade NAT and Tailscale's addresses.
        || (ip.octets()[0] == 100 && (ip.octets()[1] & 0xc0) == 64)
    {
        HostKind::Private
    } else {
        HostKind::Public
    }
}

fn ipv6_kind(ip: Ipv6Addr) -> HostKind {
    if ip.is_loopback() || ip.is_unspecified() {
        return HostKind::Loopback;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return ipv4_kind(v4);
    }
    let first = ip.segments()[0];
    // fc00::/7 (unique local) and fe80::/10 (link-local).
    if (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80 {
        HostKind::Private
    } else {
        HostKind::Public
    }
}

/// What `url`'s host is to this desktop.
pub fn host_kind(url: &Url) -> HostKind {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ipv4_kind(ip),
        Some(url::Host::Ipv6(ip)) => ipv6_kind(ip),
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            if name == "localhost" || name.ends_with(".localhost") {
                HostKind::Loopback
            } else {
                HostKind::Public
            }
        }
        None => HostKind::Public,
    }
}

/// Where a tab may go, held by the shell for each tab and set by the view
/// (`browser_open`, `browser_policy`). The default allows nothing local.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Policy {
    /// Any loopback port may load (a person's tab on a thread of this same
    /// computer).
    #[serde(default)]
    pub any_loopback: bool,
    /// Otherwise, the loopback ports the tab may load: the thread's forwards,
    /// or an agent's listed ports.
    #[serde(default)]
    pub loopback_ports: Vec<u16>,
    /// Whether private and link-local addresses may load (false for a thread
    /// on another computer, whose own network is not this desktop's).
    #[serde(default)]
    pub private: bool,
    /// The tab's loopback names go to the shell's SOCKS listener (ADR-216).
    /// `0.0.0.0` and `::` are then refused as not forwarded, so the view
    /// sends them to `localhost`: WebView2's bypass list cannot route them,
    /// and they would reach this desktop. On a Mac so is every loopback name
    /// but [`PROBED_HOSTS`] (see [`PROXY_NAMES_ONLY`]).
    #[serde(default)]
    pub proxied: bool,
}

impl Policy {
    /// Anything a tab may load at all: a person's tab on this computer.
    #[cfg(test)]
    pub fn open() -> Self {
        Self {
            any_loopback: true,
            loopback_ports: Vec::new(),
            private: true,
            proxied: false,
        }
    }

    /// Whether `url` (already past [`check_url`]) fits the policy.
    pub fn check(&self, url: &Url) -> Result<(), Refused> {
        if url.scheme() == "about" {
            return Ok(());
        }
        match host_kind(url) {
            HostKind::Public => Ok(()),
            HostKind::Private if self.private => Ok(()),
            HostKind::Private => Err(Refused::Private),
            HostKind::Loopback if self.proxied && skips_proxy(url, PROXY_NAMES_ONLY) => {
                Err(Refused::NotForwarded)
            }
            HostKind::Loopback if self.any_loopback => Ok(()),
            HostKind::Loopback => match url.port_or_known_default() {
                Some(port) if self.loopback_ports.contains(&port) => Ok(()),
                _ => Err(Refused::NotForwarded),
            },
        }
    }
}

/// The loopback names a Mac's proxied tab proves go through its proxy
/// (`browser.rs` probes each), in probe order.
pub const PROBED_HOSTS: &[&str] = &["localhost", "127.0.0.1"];

/// Whether a proxied tab may load only [`PROBED_HOSTS`]: on a Mac, where
/// Network.framework's match domains are not proved to cover `*.localhost`,
/// other 127/8 addresses or `[::1]`. A failed match there would load this
/// Mac's own server, so such a host comes back to the view as not
/// forwarded, and the view loads it as `localhost`. WebView2's `<-loopback>`
/// rule covers every loopback name.
pub const PROXY_NAMES_ONLY: bool = cfg!(target_os = "macos");

/// Whether a proxied tab's load of loopback `url` would skip its proxy: the
/// unspecified address always, and with `names_only` any host but
/// [`PROBED_HOSTS`].
fn skips_proxy(url: &Url, names_only: bool) -> bool {
    if unspecified(url) {
        return true;
    }
    if !names_only {
        return false;
    }
    let host = match url.host() {
        Some(url::Host::Domain(name)) => name.trim_end_matches('.').to_ascii_lowercase(),
        Some(url::Host::Ipv4(ip)) => ip.to_string(),
        Some(url::Host::Ipv6(ip)) => ip.to_string(),
        None => return true,
    };
    !PROBED_HOSTS.contains(&host.as_str())
}

/// Whether `url`'s host is the unspecified address (`0.0.0.0`, `::`, or the
/// IPv4-mapped `::ffff:0.0.0.0`).
fn unspecified(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_unspecified() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_unspecified())
        }
        _ => false,
    }
}

/// WebView2's browser arguments for a tab whose loopback names go to the
/// SOCKS listener on `port` (ADR-216): wry's own defaults, then a fixed
/// proxy with t3code's bypass list. Chromium bypasses loopback by itself and
/// lets the last matching rule win, so `*` sends everything direct,
/// `<-loopback>` takes loopback back out of that bypass (with link-local,
/// which the last two hand back to the direct route). A fixed proxy has no
/// direct retry: a refused connection is an error page, never this
/// desktop's own server. The rules match names, not resolved addresses.
#[cfg_attr(not(windows), allow(dead_code))] // WebView2 only.
pub fn socks_browser_args(port: u16) -> String {
    format!(
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
         --proxy-server=socks5://127.0.0.1:{port} \
         --proxy-bypass-list=*,<-loopback>,169.254.0.0/16,fe80::/10"
    )
}

/// 64-bit FNV-1a of `bytes`, from `basis`: stable across releases, unlike
/// the standard library's hasher.
fn fnv1a(basis: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(basis, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// A stable 16-byte id for the profile of the SOCKS listener named `key`
/// (one per computer): its macOS data store, and the name of its Windows data
/// folder. Each computer's `localhost:5173` is its own site, so its cookies
/// and storage stay apart from this desktop's and other computers', and a
/// WebView2 data folder serves only browsers started with one proxy.
pub fn profile_id(key: &str) -> [u8; 16] {
    let input = format!("rein-browser-proxy:{key}");
    let high = fnv1a(0xcbf2_9ce4_8422_2325, input.as_bytes());
    let low = fnv1a(0x6c62_272e_07bb_0142, input.as_bytes());
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&high.to_be_bytes());
    id[8..].copy_from_slice(&low.to_be_bytes());
    id
}

/// The Windows data folder name for `key`'s profile.
#[cfg_attr(not(windows), allow(dead_code))] // WebView2 only.
pub fn profile_folder(key: &str) -> String {
    let id = profile_id(key);
    let hex: String = id[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("remote-{hex}")
}

/// The prefix of every browser tab's webview label.
pub const LABEL_PREFIX: &str = "browser-";

/// Whether `id` is a tab id the view may use: 1 to 32 lowercase letters and
/// digits, so the label is valid for Tauri and cannot name another webview.
pub fn valid_tab_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// The webview label for a tab id.
pub fn label(id: &str) -> String {
    format!("{LABEL_PREFIX}{id}")
}

/// The tab id behind a webview label, if it is a browser tab's.
pub fn tab_of(label: &str) -> Option<&str> {
    label
        .strip_prefix(LABEL_PREFIX)
        .filter(|id| valid_tab_id(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev() -> Url {
        Url::parse("http://127.0.0.1:1420").unwrap()
    }

    #[test]
    fn loads_http_https_and_blank() {
        assert!(check("http://localhost:5173/app?x=1#y", None).is_ok());
        assert!(check("https://example.com", None).is_ok());
        assert!(check("  https://example.com/  ", None).is_ok());
        assert_eq!(check("about:blank", None).unwrap().as_str(), "about:blank");
    }

    #[test]
    fn refuses_other_schemes() {
        for raw in [
            "file:///etc/passwd",
            "data:text/html,<b>x</b>",
            "javascript:alert(1)",
            "blob:https://example.com/123",
            "tauri://localhost/",
            "rein-preview://localhost/doc",
            "ipc://localhost/cmd",
            "about:srcdoc",
            "ftp://example.com/",
            "chrome://settings",
        ] {
            assert_eq!(check(raw, None), Err(Refused::Scheme), "{raw}");
        }
    }

    #[test]
    fn refuses_shell_hosts_on_windows_style_urls() {
        for raw in [
            "http://tauri.localhost/",
            "https://tauri.localhost/index.html",
            "http://rein-preview.localhost/abc",
            "http://IPC.localhost/plugin",
            "http://asset.localhost./x",
        ] {
            assert_eq!(check(raw, None), Err(Refused::AppOrigin), "{raw}");
        }
        assert!(check("http://app.localhost:3000/", None).is_ok());
    }

    #[test]
    fn refuses_the_dev_origin_by_any_loopback_name() {
        let dev = dev();
        for raw in [
            "http://127.0.0.1:1420/",
            "http://localhost:1420/settings",
            "http://[::1]:1420/",
        ] {
            assert_eq!(check(raw, Some(&dev)), Err(Refused::AppOrigin), "{raw}");
        }
        assert!(check("http://127.0.0.1:1421/", Some(&dev)).is_ok());
        assert!(check("https://127.0.0.1:1420/", Some(&dev)).is_ok());
        // A release build has no dev origin: the port is a dev server like any other.
        assert!(check("http://127.0.0.1:1420/", None).is_ok());
    }

    fn remote(ports: &[u16]) -> Policy {
        Policy {
            any_loopback: false,
            loopback_ports: ports.to_vec(),
            private: false,
            proxied: false,
        }
    }

    fn nav(raw: &str, policy: &Policy) -> Result<Url, Refused> {
        check_navigation(Url::parse(raw).unwrap(), None, policy)
    }

    #[test]
    fn every_loopback_alias_is_loopback() {
        for raw in [
            "http://localhost:8384/",
            "http://LOCALHOST.:8384/",
            "http://localhost.:8384/",
            "http://x.localhost:8384/",
            "http://a.b.localhost./",
            "http://127.0.0.1:8384/",
            "http://127.0.0.2:8384/",
            "http://127.1:8384/",
            "http://2130706433:8384/",
            "http://0x7f000001:8384/",
            "http://0.0.0.0:8384/",
            "http://[::1]:8384/",
            "http://[::]:8384/",
            "http://[::ffff:127.0.0.1]:8384/",
            "http://[::ffff:7f00:1]:8384/",
        ] {
            let url = Url::parse(raw).unwrap();
            assert_eq!(host_kind(&url), HostKind::Loopback, "{raw}");
            assert_eq!(remote(&[]).check(&url), Err(Refused::NotForwarded), "{raw}");
        }
    }

    #[test]
    fn private_and_link_local_addresses_are_private() {
        for raw in [
            "http://10.0.0.5/",
            "http://172.16.3.4/",
            "http://192.168.1.10:8080/",
            "http://169.254.169.254/latest/meta-data",
            "http://100.101.102.103/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:192.168.1.1]/",
        ] {
            let url = Url::parse(raw).unwrap();
            assert_eq!(host_kind(&url), HostKind::Private, "{raw}");
            assert_eq!(remote(&[]).check(&url), Err(Refused::Private), "{raw}");
            assert!(Policy::open().check(&url).is_ok(), "{raw}");
        }
        for raw in [
            "https://example.com/",
            "http://8.8.8.8/",
            "http://[2001:db8::1]/",
        ] {
            assert_eq!(
                host_kind(&Url::parse(raw).unwrap()),
                HostKind::Public,
                "{raw}"
            );
        }
    }

    #[test]
    fn a_remote_threads_tab_reaches_only_its_forwards() {
        let policy = remote(&[51000]);
        // The forward itself, by any loopback name.
        assert!(nav("http://127.0.0.1:51000/app", &policy).is_ok());
        assert!(nav("http://localhost:51000/app", &policy).is_ok());
        // A link or redirect to the desktop's own services.
        assert_eq!(
            nav("http://localhost:8384/", &policy),
            Err(Refused::NotForwarded)
        );
        assert_eq!(
            nav("http://localhost:5173/callback", &policy),
            Err(Refused::NotForwarded)
        );
        assert_eq!(
            nav("http://a.localhost:11434/", &policy),
            Err(Refused::NotForwarded)
        );
        assert_eq!(nav("http://192.168.1.1/", &policy), Err(Refused::Private));
        assert!(nav("https://example.com/", &policy).is_ok());
        // What the view asks for goes through the same policy.
        assert_eq!(
            check_with("http://localhost:8384/", None, &policy),
            Err(Refused::NotForwarded)
        );
        assert!(check_with("http://127.0.0.1:51000/", None, &policy).is_ok());
    }

    #[test]
    fn an_agent_on_this_computer_reaches_only_listed_ports() {
        let agent = Policy {
            any_loopback: false,
            loopback_ports: vec![5173],
            private: true,
            proxied: false,
        };
        assert!(nav("http://localhost:5173/", &agent).is_ok());
        assert_eq!(
            nav("http://localhost:8384/", &agent),
            Err(Refused::NotForwarded)
        );
        assert_eq!(
            nav("http://127.0.0.2:5174/", &agent),
            Err(Refused::NotForwarded)
        );
        // The person's own tab on this computer may open any localhost.
        assert!(nav("http://localhost:8384/", &Policy::open()).is_ok());
        // An empty policy (an older view) allows nothing local.
        assert_eq!(
            nav("http://localhost:8384/", &Policy::default()),
            Err(Refused::NotForwarded)
        );
    }

    #[test]
    fn a_pages_own_frames_may_use_their_schemes() {
        let policy = remote(&[]);
        for raw in [
            "about:srcdoc",
            "about:blank",
            "data:text/html,<b>x</b>",
            "blob:https://example.com/0b6b-41",
        ] {
            assert!(nav(raw, &policy).is_ok(), "{raw}");
        }
        for raw in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "tauri://localhost/",
        ] {
            assert_eq!(nav(raw, &policy), Err(Refused::Scheme), "{raw}");
        }
        assert_eq!(
            nav("http://tauri.localhost/", &Policy::open()),
            Err(Refused::AppOrigin)
        );
        // The view never asks a tab to open one itself.
        assert_eq!(check("data:text/html,x", None), Err(Refused::Scheme));
        assert_eq!(check("about:srcdoc", None), Err(Refused::Scheme));
    }

    #[test]
    fn a_proxied_tab_sends_the_unspecified_address_back_to_the_view() {
        let proxied = Policy {
            proxied: true,
            ..remote(&[5173, 8000])
        };
        // Listed ports load by their own name, so the page keeps its origin.
        assert!(nav("http://localhost:5173/", &proxied).is_ok());
        assert!(nav("http://127.0.0.1:8000/api", &proxied).is_ok());
        assert!(nav("https://localhost:5173/", &proxied).is_ok());
        assert_eq!(
            nav("http://app.localhost:5173/", &proxied).is_ok(),
            !PROXY_NAMES_ONLY
        );
        // `0.0.0.0` and `::` would bypass the proxy: the view rewrites them.
        for raw in [
            "http://0.0.0.0:5173/",
            "http://[::]:5173/",
            "http://[::ffff:0.0.0.0]:5173/",
        ] {
            assert_eq!(nav(raw, &proxied), Err(Refused::NotForwarded), "{raw}");
            // Without the proxy they are loopback like any other name.
            assert!(nav(raw, &remote(&[5173])).is_ok(), "{raw}");
        }
        assert_eq!(
            nav("http://localhost:9999/", &proxied),
            Err(Refused::NotForwarded)
        );
        assert_eq!(nav("http://10.0.0.2/", &proxied), Err(Refused::Private));
        // A Mac proves only `localhost` and `127.0.0.1` go through its proxy.
        if PROXY_NAMES_ONLY {
            for raw in [
                "http://app.localhost:5173/",
                "http://[::1]:5173/",
                "http://127.0.0.2:5173/",
            ] {
                assert_eq!(nav(raw, &proxied), Err(Refused::NotForwarded), "{raw}");
            }
        }
        // An older view's policy has no `proxied`.
        let old: Policy =
            serde_json::from_str(r#"{"any_loopback":false,"loopback_ports":[1],"private":false}"#)
                .unwrap();
        assert!(!old.proxied);
    }

    #[test]
    fn a_mac_s_proxied_tab_loads_only_the_names_its_probe_proved() {
        let url = |raw: &str| Url::parse(raw).unwrap();
        for raw in [
            "http://localhost:5173/",
            "http://LOCALHOST.:5173/",
            "http://127.0.0.1:8000/",
        ] {
            assert!(!skips_proxy(&url(raw), true), "{raw}");
            assert!(!skips_proxy(&url(raw), false), "{raw}");
        }
        for raw in [
            "http://app.localhost:5173/",
            "http://[::1]:5173/",
            "http://127.0.0.2:5173/",
            "http://[::ffff:127.0.0.1]:5173/",
        ] {
            assert!(skips_proxy(&url(raw), true), "{raw}");
            // WebView2's `<-loopback>` covers each of them.
            assert!(!skips_proxy(&url(raw), false), "{raw}");
        }
        for raw in ["http://0.0.0.0:5173/", "http://[::]:5173/"] {
            assert!(skips_proxy(&url(raw), true), "{raw}");
            assert!(skips_proxy(&url(raw), false), "{raw}");
        }
        assert_eq!(PROXY_NAMES_ONLY, cfg!(target_os = "macos"));
        assert_eq!(PROBED_HOSTS, ["localhost", "127.0.0.1"]);
    }

    #[test]
    fn webview2_sends_only_loopback_to_the_listener() {
        let args = socks_browser_args(40123);
        assert!(args.contains("--proxy-server=socks5://127.0.0.1:40123"));
        assert!(args.contains("--proxy-bypass-list=*,<-loopback>,169.254.0.0/16,fe80::/10"));
        // wry's defaults stay, since these replace them.
        assert!(
            args.starts_with("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection ")
        );
        assert!(!args.contains("  "));
    }

    #[test]
    fn each_computer_gets_a_stable_profile_of_its_own() {
        let a = profile_id("computer:machine:abc");
        assert_eq!(a, profile_id("computer:machine:abc"));
        assert_ne!(a, profile_id("computer:machine:abd"));
        assert_ne!(a, [0u8; 16]);
        let folder = profile_folder("computer:machine:abc");
        assert_eq!(folder.len(), "remote-".len() + 16);
        assert!(folder.starts_with("remote-"));
        assert!(
            folder["remote-".len()..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
        );
        // Fixed across releases: a profile keeps its data after an update.
        assert_eq!(profile_folder(""), profile_folder(""));
        assert_eq!(profile_id("x"), {
            let input = b"rein-browser-proxy:x";
            let mut id = [0u8; 16];
            id[..8].copy_from_slice(&fnv1a(0xcbf2_9ce4_8422_2325, input).to_be_bytes());
            id[8..].copy_from_slice(&fnv1a(0x6c62_272e_07bb_0142, input).to_be_bytes());
            id
        });
        // FNV-1a's published value for "a".
        assert_eq!(fnv1a(0xcbf2_9ce4_8422_2325, b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn refuses_garbage() {
        assert_eq!(check("not a url", None), Err(Refused::Invalid));
        assert_eq!(check("", None), Err(Refused::Invalid));
        assert_eq!(check("http://", None), Err(Refused::Invalid));
    }

    #[test]
    fn tab_ids_and_labels() {
        assert!(valid_tab_id("t1"));
        assert!(valid_tab_id(&"a".repeat(32)));
        for bad in ["", "T1", "a-b", "../x", "a b", &"a".repeat(33)] {
            assert!(!valid_tab_id(bad), "{bad}");
        }
        assert_eq!(label("t1"), "browser-t1");
        assert_eq!(tab_of("browser-t1"), Some("t1"));
        assert_eq!(tab_of("main"), None);
        assert_eq!(tab_of("browser-"), None);
        assert_eq!(tab_of("browser-A"), None);
    }
}
