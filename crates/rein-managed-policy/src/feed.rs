//! Where rein's own releases come from on a managed computer, and which of
//! them count as stable.
//!
//! A feed is a plain copy of the files a GitHub release publishes, under the
//! paths GitHub uses, so `reind` and the desktop app read the same folder and
//! an administrator can mirror it with any file server:
//!
//! - `<feed>/latest/download/latest.json` names the newest version;
//! - `<feed>/download/v<version>/<file>` holds that release's files.
//!
//! The feed only says where the bytes are. They are still checked against the
//! signing key compiled into rein, so a feed cannot install anything else.

use std::net::Ipv4Addr;

use serde::Deserialize;

use crate::PolicyError;

/// The only place rein's own releases come from on this computer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct UpdateFeed {
    /// In the form a parsed URL prints, without a trailing slash, so
    /// [`Self::contains`] can compare text.
    base: String,
}

impl TryFrom<String> for UpdateFeed {
    type Error = PolicyError;

    fn try_from(value: String) -> Result<Self, PolicyError> {
        Self::parse(&value)
    }
}

impl UpdateFeed {
    /// Reads `updates.feedUrl`. The file is readable by everyone, so an
    /// address that could carry a secret (a user name, a query) is refused.
    fn parse(value: &str) -> Result<Self, PolicyError> {
        let refused = || {
            PolicyError::new(
                "updates.feedUrl must be an https address such as \
                 https://updates.example.com/rein, without a user name, query or fragment",
            )
        };
        let rest = value.strip_prefix("https://").ok_or_else(refused)?;
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let (authority, path) = match rest.split_once('/') {
            Some((authority, path)) => (authority, Some(path)),
            None => (rest, None),
        };
        let authority = authority.to_ascii_lowercase();
        if !is_authority(&authority) || !path.is_none_or(|path| path.split('/').all(is_segment)) {
            return Err(refused());
        }
        // Only from an authority already known to have one port at most.
        let authority = authority.strip_suffix(":443").unwrap_or(&authority);
        Ok(Self {
            base: match path {
                Some(path) => format!("https://{authority}/{path}"),
                None => format!("https://{authority}"),
            },
        })
    }

    /// A feed at any address, for a test's plain-HTTP server. Nothing read
    /// from a policy file gets here.
    #[doc(hidden)]
    pub fn for_tests(base: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_owned(),
        }
    }

    /// The feed's address, without a trailing slash.
    pub fn as_str(&self) -> &str {
        &self.base
    }

    /// The manifest that names the newest release.
    pub fn manifest_url(&self) -> String {
        format!("{}/latest/download/latest.json", self.base)
    }

    /// One file of the release `version`.
    pub fn file_url(&self, version: &str, file: &str) -> String {
        format!("{}/download/v{version}/{file}", self.base)
    }

    /// Whether `url`, as a parsed URL prints, is inside the feed. A redirect
    /// anywhere else is refused.
    pub fn contains(&self, url: &str) -> bool {
        url.strip_prefix(&self.base)
            .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// A lowercase host name or IPv4 address a URL parser leaves exactly as it
/// is, with an optional port.
fn is_authority(authority: &str) -> bool {
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let label = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    host.split('.').all(label)
        && (!ends_in_number(host) || host.parse::<Ipv4Addr>().is_ok())
        && port.is_none_or(|port| {
            !port.starts_with('0')
                && port.bytes().all(|byte| byte.is_ascii_digit())
                && port.parse::<u16>().is_ok()
        })
}

/// Whether a URL parser reads `host` as an IPv4 address, because its last part
/// is a decimal, octal or hexadecimal number. It rewrites `127.1` or
/// `0x7f000001` to four decimal numbers, the only form [`Ipv4Addr`] reads.
fn ends_in_number(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or(host);
    match last.strip_prefix("0x") {
        Some(hex) => hex.bytes().all(|byte| byte.is_ascii_hexdigit()),
        None => !last.is_empty() && last.bytes().all(|byte| byte.is_ascii_digit()),
    }
}

/// A path part a URL parser leaves exactly as it is.
fn is_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
}

/// Whether `version` is a stable release: `X.Y.Z`, with or without build
/// metadata. A nightly, a beta, a release candidate and anything that is not
/// a version are not.
pub fn is_stable(version: &str) -> bool {
    let core = version.split_once('+').map_or(version, |(core, _)| core);
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ManagedPolicy, UpdateMode};

    fn updates(updates: &str) -> Result<ManagedPolicy, PolicyError> {
        ManagedPolicy::parse(
            format!(
                r#"{{"schemaVersion": 1, "organization": "Example Corp", "updates": {updates}}}"#
            )
            .as_bytes(),
        )
    }

    #[test]
    fn a_feed_is_laid_out_like_github_releases() {
        let feed = UpdateFeed::parse("https://Updates.Example.com:443/rein/").unwrap();
        assert_eq!(feed.as_str(), "https://updates.example.com/rein");
        assert_eq!(
            feed.manifest_url(),
            "https://updates.example.com/rein/latest/download/latest.json"
        );
        assert_eq!(
            feed.file_url("3.0.0", "SHA256SUMS"),
            "https://updates.example.com/rein/download/v3.0.0/SHA256SUMS"
        );
        let root = UpdateFeed::parse("https://updates.example.com:8443").unwrap();
        assert_eq!(
            root.manifest_url(),
            "https://updates.example.com:8443/latest/download/latest.json"
        );
    }

    #[test]
    fn only_addresses_under_the_feed_are_inside_it() {
        let feed = UpdateFeed::parse("https://updates.example.com/rein").unwrap();
        assert!(feed.contains(&feed.manifest_url()));
        for outside in [
            "https://updates.example.com/rein",
            "https://updates.example.com/rein-other/latest.json",
            "https://updates.example.com/other/latest.json",
            "https://updates.example.com.evil.example/rein/latest.json",
            "http://updates.example.com/rein/latest.json",
            "https://github.com/chark1es/rein/releases/latest/download/latest.json",
        ] {
            assert!(!feed.contains(outside), "{outside}");
        }
    }

    #[test]
    fn an_unusable_feed_is_an_error_and_never_no_feed() {
        for feed in [
            r#""""#,
            r#""http://updates.example.com/rein""#,
            r#""updates.example.com/rein""#,
            r#""https://""#,
            r#""https:///rein""#,
            r#""https://user:secret@updates.example.com/rein""#,
            r#""https://updates.example.com/rein?token=secret""#,
            r##""https://updates.example.com/rein#main""##,
            r#""https://updates.example.com/../rein""#,
            r#""https://updates.example.com/%2e%2e/rein""#,
            r#""https://updates.example.com//rein""#,
            r#""https://updates.example.com/{{target}}""#,
            r#""https://updates.example.com:0/rein""#,
            r#""https://updates.example.com:+80/rein""#,
            r#"" https://updates.example.com/rein""#,
            "null",
            "[]",
        ] {
            let error = updates(&format!(r#"{{"mode": "auto", "feedUrl": {feed}}}"#));
            assert!(error.is_err(), "{feed}");
        }
    }

    #[test]
    fn a_feed_has_one_port_at_most() {
        for feed in [
            "https://updates.example.com:443:443/rein",
            "https://updates.example.com:8443:443/rein",
            "https://updates.example.com:443:8443/rein",
            "https://updates.example.com::443/rein",
            "https://updates.example.com:/rein",
            "https://updates.example.com:0443/rein",
            "https://updates.example.com:65536/rein",
            "https://:443/rein",
        ] {
            assert!(UpdateFeed::parse(feed).is_err(), "{feed}");
        }
    }

    #[test]
    fn a_numeric_host_is_a_plain_ipv4_address() {
        for (feed, base) in [
            ("https://192.0.2.10/rein", "https://192.0.2.10/rein"),
            ("https://192.0.2.10:443/rein", "https://192.0.2.10/rein"),
            ("https://192.0.2.10:8443", "https://192.0.2.10:8443"),
            // Names, because their last part is not a number.
            ("https://10.example.com", "https://10.example.com"),
            ("https://0x7f.example.com", "https://0x7f.example.com"),
            ("https://3com", "https://3com"),
            ("https://mirror.0xyz", "https://mirror.0xyz"),
            ("https://mirror", "https://mirror"),
        ] {
            assert_eq!(UpdateFeed::parse(feed).unwrap().as_str(), base, "{feed}");
        }
        for host in [
            "127.1",
            "127.0.1",
            "2130706433",
            "0",
            "0x7f000001",
            "0X7F000001",
            "0x",
            "0x7f.0.0.1",
            "127.0.0.0x1",
            "0177.0.0.1",
            "127.0.0.01",
            "256.0.0.1",
            "192.0.2.256",
            "192.0.2.10.1",
            "192.0.2.10.",
            "example.1",
            "example.0x1",
        ] {
            for port in ["", ":443", ":8443"] {
                let feed = format!("https://{host}{port}/rein");
                assert!(UpdateFeed::parse(&feed).is_err(), "{feed}");
            }
        }
    }

    #[test]
    fn a_feed_and_the_stable_rule_leave_the_mode_alone() {
        let both =
            updates(r#"{"feedUrl": "https://updates.example.com/rein", "stableOnly": true}"#)
                .unwrap();
        assert_eq!(both.update_mode(), None);
        assert!(both.allows_updates());
        assert_eq!(both.background_checks(), None);
        assert_eq!(
            both.update_feed().map(UpdateFeed::as_str),
            Some("https://updates.example.com/rein")
        );
        assert!(both.stable_only());

        let mode = updates(r#"{"mode": "manual"}"#).unwrap();
        assert_eq!(mode.update_mode(), Some(UpdateMode::Manual));
        assert_eq!(mode.update_feed(), None);
        assert!(!mode.stable_only());

        for nothing in ["{}", r#"{"mode": null}"#, r#"{"stableOnly": null}"#] {
            assert!(updates(nothing).is_err(), "{nothing}");
        }
    }

    #[test]
    fn stable_only_refuses_every_pre_release() {
        let stable = updates(r#"{"stableOnly": true}"#).unwrap();
        for version in ["3.0.0", "3.0.0+build.7"] {
            assert!(stable.allows_version(version), "{version}");
        }
        for version in [
            "3.0.0-rc.1",
            "3.0.0-nightly.20261226",
            "3.0.0-beta+build",
            "nightly",
            "3.0",
            "",
        ] {
            assert!(!stable.allows_version(version), "{version}");
            assert!(ManagedPolicy::default().allows_version(version));
        }
        let message = stable.prerelease_message("3.0.0-rc.1");
        assert!(message.contains("Example Corp") && message.contains("3.0.0-rc.1"));
    }
}
