//! Windows-to-WSL path translation (ADR-179).
//!
//! Translates Windows paths handed from the desktop (folder picker, drag and
//! drop) into Linux paths inside WSL:
//! - `\\wsl$\Distro\foo\bar` and `\\wsl.localhost\Distro\foo\bar` -> `/foo/bar`
//! - `C:\Users\alice\repo` and `C:/Users/alice/repo` -> `/mnt/c/Users/alice/repo`
//! - Already-Linux paths (`/home/alice`, `~/code`) pass through unchanged.

use super::parse::is_valid_distro_name;

/// A parsed `\\wsl$\<distro>\...` or `\\wsl.localhost\<distro>\...` UNC path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WslUncPath {
    pub distro: String,
    pub linux_path: String,
}

const UNC_PREFIXES: [&str; 2] = ["\\\\wsl.localhost\\", "\\\\wsl$\\"];

/// Parses a WSL UNC path (`\\wsl$\Distro\...` or `\\wsl.localhost\Distro\...`,
/// with either slash direction).
pub fn parse_wsl_unc_path(input: &str) -> Option<WslUncPath> {
    let normalized = input.trim_start().replace('/', "\\");
    let lower = normalized.to_ascii_lowercase();
    let prefix = UNC_PREFIXES
        .iter()
        .find(|candidate| lower.starts_with(**candidate))?;
    let rest = &normalized[prefix.len()..];
    let mut parts = rest.split('\\').filter(|segment| !segment.is_empty());
    let distro = parts.next()?;
    if !is_valid_distro_name(distro) {
        return None;
    }
    let tail: Vec<&str> = parts.collect();
    let linux_path = if tail.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", tail.join("/"))
    };
    Some(WslUncPath {
        distro: distro.to_owned(),
        linux_path,
    })
}

/// Converts a Windows drive path (`C:\foo\bar` or `C:/foo/bar`) into a WSL
/// mount path (`/mnt/c/foo/bar`).
pub fn windows_drive_to_wsl_path(input: &str, mount_root: &str) -> Option<String> {
    let trimmed = input.trim_start();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    // `C:foo` without a slash is drive-relative on Windows; require end-of-string
    // or a separator so we never misinterpret URL schemes or `foo:bar`.
    if bytes.len() > 2 && bytes[2] != b'\\' && bytes[2] != b'/' {
        return None;
    }
    let drive = (bytes[0] as char).to_ascii_lowercase();
    let root = mount_root.trim_end_matches('/');
    let rest = if bytes.len() > 2 {
        trimmed[2..].replace('\\', "/")
    } else {
        String::new()
    };
    let clean_rest = rest.trim_start_matches('/');
    if clean_rest.is_empty() {
        Some(format!("{root}/{drive}"))
    } else {
        Some(format!("{root}/{drive}/{clean_rest}"))
    }
}

/// Translates a Windows path into a Linux path for `target_distro` (or any
/// distro when `target_distro` is `None`). Returns `input` unchanged if it is
/// already a Linux path or a UNC path targeting a different distribution.
pub fn translate_windows_path_for_wsl(input: &str, target_distro: Option<&str>) -> String {
    if let Some(unc) = parse_wsl_unc_path(input) {
        let matches_target = target_distro
            .map(|distro| distro.eq_ignore_ascii_case(&unc.distro))
            .unwrap_or(true);
        if matches_target {
            return unc.linux_path;
        }
        return input.to_owned();
    }
    if let Some(mounted) = windows_drive_to_wsl_path(input, "/mnt") {
        return mounted;
    }
    input.to_owned()
}

/// Whether `input` looks like a Windows path (drive letter or WSL UNC) that
/// should be translated before sending to a Linux/WSL daemon.
#[cfg_attr(not(test), allow(dead_code))]
pub fn is_windows_path(input: &str) -> bool {
    parse_wsl_unc_path(input).is_some() || windows_drive_to_wsl_path(input, "/mnt").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_drive_letter_paths() {
        assert_eq!(
            translate_windows_path_for_wsl(r"C:\Users\alice\repo", Some("Ubuntu")),
            "/mnt/c/Users/alice/repo"
        );
        assert_eq!(
            translate_windows_path_for_wsl("d:/Work/My App", None),
            "/mnt/d/Work/My App"
        );
        assert_eq!(translate_windows_path_for_wsl(r"C:\", None), "/mnt/c");
        assert_eq!(translate_windows_path_for_wsl("C:", None), "/mnt/c");
        assert_eq!(
            windows_drive_to_wsl_path(r"C:\src", "/c-root"),
            Some("/c-root/c/src".into())
        );
    }

    #[test]
    fn translates_wsl_unc_paths() {
        assert_eq!(
            translate_windows_path_for_wsl(
                r"\\wsl.localhost\Ubuntu-24.04\home\alice\code",
                Some("ubuntu-24.04")
            ),
            "/home/alice/code"
        );
        assert_eq!(
            translate_windows_path_for_wsl(r"\\wsl$\Debian\srv\app", Some("Debian")),
            "/srv/app"
        );
        assert_eq!(
            translate_windows_path_for_wsl(r"\\wsl.localhost\Debian", Some("Debian")),
            "/"
        );
        assert_eq!(
            translate_windows_path_for_wsl("//wsl$/Debian/etc/hosts", None),
            "/etc/hosts"
        );
        // A UNC path for another distro is not silently rewritten for this one.
        assert_eq!(
            translate_windows_path_for_wsl(r"\\wsl$\Ubuntu\home\alice", Some("Debian")),
            r"\\wsl$\Ubuntu\home\alice"
        );
    }

    #[test]
    fn preserves_linux_paths_and_non_paths() {
        assert_eq!(
            translate_windows_path_for_wsl("/home/alice/repo", Some("Debian")),
            "/home/alice/repo"
        );
        assert_eq!(
            translate_windows_path_for_wsl("~/code/rein", Some("Debian")),
            "~/code/rein"
        );
        assert!(!is_windows_path("/home/alice"));
        assert!(!is_windows_path("https://example.com"));
        assert!(is_windows_path(r"C:\foo"));
        assert!(is_windows_path(r"\\wsl.localhost\Debian\home"));
    }
}
