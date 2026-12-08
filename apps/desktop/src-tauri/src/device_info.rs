//! What this computer is called, for rein-connect's device list (ADR-100).
//!
//! The view used to name the desktop app after its WebView's browser engine
//! ("rein · Edge" on Windows, where the shell runs on WebView2). The shell
//! knows better: the computer's host name, the same name its daemon gives
//! its machine, and the operating system it was built for.

use serde::Serialize;

/// The name and platform the app registers its connect device with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeviceInfo {
    /// The computer's host name, or `None` when it has none worth showing.
    pub name: Option<String>,
    /// `windows`, `macos` or `linux`.
    pub platform: &'static str,
}

/// This computer's name and platform.
pub fn current() -> DeviceInfo {
    DeviceInfo {
        name: raw_host_name().as_deref().and_then(clean_host_name),
        platform: platform(),
    }
}

fn platform() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

#[cfg(windows)]
fn raw_host_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

#[cfg(unix)]
fn raw_host_name() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is valid for its whole length, and gethostname
    // writes at most that many bytes.
    let status = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if status != 0 {
        return None;
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    String::from_utf8(buffer[..end].to_vec()).ok()
}

#[cfg(not(any(windows, unix)))]
fn raw_host_name() -> Option<String> {
    None
}

/// The host name as a person knows it: without its domain (`.local` on a
/// Mac, a company domain elsewhere), and nothing when it is empty or a
/// placeholder.
pub fn clean_host_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    let name = name.split('.').next().unwrap_or(name).trim();
    if name.is_empty() || name.eq_ignore_ascii_case("localhost") {
        return None;
    }
    Some(name.chars().take(64).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_name_loses_its_domain() {
        assert_eq!(
            clean_host_name("DAPHOKINGPC").as_deref(),
            Some("DAPHOKINGPC")
        );
        assert_eq!(
            clean_host_name("Charless-MacBook-Pro.local\n").as_deref(),
            Some("Charless-MacBook-Pro")
        );
        assert_eq!(
            clean_host_name("build-7.corp.example").as_deref(),
            Some("build-7")
        );
    }

    #[test]
    fn an_empty_or_placeholder_name_is_none() {
        assert_eq!(clean_host_name(""), None);
        assert_eq!(clean_host_name("  "), None);
        assert_eq!(clean_host_name("localhost"), None);
        assert_eq!(clean_host_name(".local"), None);
    }

    #[test]
    fn this_computer_reports_its_platform() {
        let info = current();
        assert!(["windows", "macos", "linux"].contains(&info.platform));
    }
}
