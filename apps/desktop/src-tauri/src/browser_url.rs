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
//! The module is pure (std plus `url`), so its rules are unit-tested without a
//! webview.

// Linux has no browser tabs; the rules are still compiled there for the tests.
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]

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
}

impl Refused {
    /// The code the view maps to words.
    pub fn code(self) -> &'static str {
        match self {
            Refused::Invalid => "invalid",
            Refused::Scheme => "scheme",
            Refused::AppOrigin => "app_origin",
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

/// [`check`] for an already parsed URL (a page's own navigation).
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
