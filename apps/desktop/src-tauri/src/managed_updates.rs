//! How an administrator lets this app update (docs/managed-deployments.md).
//!
//! The same file `reind` enforces, read once per launch. With updates off the
//! updater starts disabled, so the background check, the buttons in Settings
//! and an update another rein asks for all stop at the one check they share.
//!
//! A feed the policy names replaces the build's own endpoint: the manifest,
//! every redirect and every download stay inside it, and nothing falls back.
//! The updater still checks each download against the app's own key.

use std::sync::OnceLock;

use rein_managed_policy::{ManagedPolicy, PolicyError, UpdateFeed};
use url::Url;

use crate::diagnostics;
use crate::update_machine::UpdateStatus;

/// What the policy says about updates.
#[derive(Clone, Debug, PartialEq)]
pub struct UpdateRules {
    /// Whether the app may update itself at all.
    pub allowed: bool,
    /// What the background check is held at; `None` leaves it to the person.
    pub auto_check: Option<bool>,
    /// Who decided, when the policy says anything about updates.
    managed_by: Option<String>,
    unreadable: bool,
    /// The policy itself, for its feed and the versions it allows.
    policy: ManagedPolicy,
}

/// The rules for this launch.
pub fn rules() -> &'static UpdateRules {
    static RULES: OnceLock<UpdateRules> = OnceLock::new();
    RULES.get_or_init(|| rules_from(ManagedPolicy::load_system()))
}

fn rules_from(policy: Result<ManagedPolicy, PolicyError>) -> UpdateRules {
    match policy {
        Ok(policy) => UpdateRules {
            allowed: policy.allows_updates(),
            auto_check: policy.background_checks(),
            managed_by: policy
                .update_mode()
                .and_then(|_| policy.organization().map(str::to_owned)),
            unreadable: false,
            policy,
        },
        // It may say "off", so nothing updates until it can be read.
        Err(error) => {
            diagnostics::warn(&format!("this computer's managed policy: {error}"));
            UpdateRules {
                allowed: false,
                auto_check: Some(false),
                managed_by: None,
                unreadable: true,
                policy: ManagedPolicy::default(),
            }
        }
    }
}

impl UpdateRules {
    /// `status` as the app starts with it under these rules.
    pub fn apply(&self, status: UpdateStatus) -> UpdateStatus {
        UpdateStatus {
            auto_check: self.auto_check.unwrap_or(status.auto_check),
            auto_check_locked: self.auto_check.is_some(),
            managed_by: self.managed_by.clone(),
            policy_unreadable: self.unreadable,
            ..status
        }
    }

    /// The only place this app's updates come from; `None` is the endpoint
    /// the build was made with.
    pub fn feed(&self) -> Option<&UpdateFeed> {
        self.policy.update_feed()
    }

    /// Why the app may not move to `version`, if it may not.
    pub fn version_refusal(&self, version: &str) -> Option<String> {
        (!self.policy.allows_version(version)).then(|| self.policy.prerelease_message(version))
    }

    /// Where the release `version`, offered at `offered`, is downloaded from.
    ///
    /// A mirrored manifest still links to where it was first published, so
    /// with a feed only the file's name is taken from it.
    pub fn download_url(&self, version: &str, offered: &Url) -> Result<Url, String> {
        let Some(feed) = self.feed() else {
            return Ok(offered.clone());
        };
        let file = offered
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|file| !file.is_empty())
            .ok_or_else(|| "the update feed's manifest names no file".to_owned())?;
        Url::parse(&feed.file_url(version, file))
            .ok()
            .filter(|url| feed.contains(url.as_str()))
            .ok_or_else(|| "the update feed's manifest names a file outside the feed".to_owned())
    }

    /// Why this app may not install the `reind` of `version` in a WSL
    /// distribution, if it may not. That install runs rein's public installer
    /// inside the distribution, which reads neither the feed nor this policy.
    pub fn wsl_install_refusal(&self, version: &str) -> Option<String> {
        if self.unreadable {
            return Some(
                "this computer's managed policy can't be read, so rein is not installed or \
                 updated in WSL"
                    .to_owned(),
            );
        }
        if self.feed().is_some() {
            return Some(format!(
                "{}, so this app doesn't download reind into WSL. Install or update it in the \
                 distribution yourself",
                self.policy.updates_message()
            ));
        }
        self.version_refusal(version)
    }
}

/// How many redirects inside a feed one request follows.
const FEED_REDIRECTS: usize = 10;

/// Follows a redirect only while it stays inside `feed`: a feed that sends the
/// request elsewhere would make that place an update source nobody approved.
pub fn within_feed(feed: UpdateFeed) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() > FEED_REDIRECTS {
            attempt.error("the update feed redirected too many times")
        } else if feed.contains(attempt.url().as_str()) {
            attempt.follow()
        } else {
            attempt.error("the update feed redirected outside itself")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update_machine;

    fn rules(updates: &str) -> UpdateRules {
        rules_from(ManagedPolicy::parse(
            format!(r#"{{"schemaVersion": 1, "organization": "Example Corp"{updates}}}"#)
                .as_bytes(),
        ))
    }

    fn started(rules: &UpdateRules) -> UpdateStatus {
        rules.apply(update_machine::initial("1.0.0".into(), rules.allowed, true))
    }

    #[test]
    fn without_a_policy_for_updates_the_app_starts_as_before() {
        let before = update_machine::initial("1.0.0".into(), true, true);
        assert_eq!(started(&rules_from(Ok(ManagedPolicy::default()))), before);
        assert_eq!(started(&rules("")), before);
    }

    #[test]
    fn off_disables_the_updater_and_says_who_decided() {
        let status = started(&rules(r#", "updates": {"mode": "off"}"#));
        assert!(!status.enabled);
        assert!(!status.auto_check);
        assert_eq!(status.managed_by.as_deref(), Some("Example Corp"));
    }

    #[test]
    fn manual_only_holds_the_background_check_off() {
        let status = started(&rules(r#", "updates": {"mode": "manual"}"#));
        assert!(status.enabled);
        assert!(!status.auto_check);
        assert!(status.auto_check_locked);
    }

    #[test]
    fn a_policy_that_cannot_be_read_stops_updates() {
        let status = started(&rules(r#", "updates": {"mode": "sometimes"}"#));
        assert!(!status.enabled);
        assert!(status.policy_unreadable);
    }

    const FEED: &str = r#", "updates": {"feedUrl": "https://updates.example.com/rein"}"#;

    #[test]
    fn a_feed_or_the_stable_rule_alone_leaves_the_switch_to_the_person() {
        let before = update_machine::initial("1.0.0".into(), true, true);
        assert_eq!(started(&rules(FEED)), before);
        let stable = rules(r#", "updates": {"stableOnly": true}"#);
        assert_eq!(started(&stable), before);
        assert_eq!(stable.feed(), None);
    }

    #[test]
    fn a_feed_that_cannot_be_used_stops_updates_instead_of_using_the_builds_own() {
        let rules = rules(r#", "updates": {"feedUrl": "http://updates.example.com/rein"}"#);
        assert!(!rules.allowed);
        assert!(started(&rules).policy_unreadable);
    }

    #[test]
    fn a_download_comes_from_the_feed_whatever_the_manifest_links_to() {
        let published = |url: &str| Url::parse(url).unwrap();
        let github = published(
            "https://github.com/chark1es/rein/releases/download/v1.1.0/rein_1.1.0_amd64.AppImage",
        );
        assert_eq!(
            rules(FEED).download_url("1.1.0", &github).unwrap().as_str(),
            "https://updates.example.com/rein/download/v1.1.0/rein_1.1.0_amd64.AppImage"
        );
        assert!(
            rules(FEED)
                .download_url("1.1.0", &published("https://github.com/"))
                .is_err()
        );
        assert_eq!(rules("").download_url("1.1.0", &github).unwrap(), github);
    }

    #[test]
    fn stable_only_refuses_a_pre_release_and_names_who_decided() {
        let stable = rules(r#", "updates": {"stableOnly": true}"#);
        assert_eq!(stable.version_refusal("1.1.0"), None);
        let refused = stable.version_refusal("1.1.0-rc.1").unwrap();
        assert!(refused.contains("Example Corp"), "{refused}");
        assert_eq!(rules("").version_refusal("1.1.0-rc.1"), None);
    }

    #[test]
    fn the_public_installer_is_not_a_way_around_the_policy_in_wsl() {
        assert!(rules(FEED).wsl_install_refusal("1.0.0").is_some());
        let stable = rules(r#", "updates": {"stableOnly": true}"#);
        assert_eq!(stable.wsl_install_refusal("1.0.0"), None);
        assert!(stable.wsl_install_refusal("1.0.0-rc.1").is_some());
        let unreadable = rules(r#", "updates": {"mode": "sometimes"}"#);
        assert!(unreadable.wsl_install_refusal("1.0.0").is_some());
        for unchanged in ["", r#", "updates": {"mode": "off"}"#] {
            assert_eq!(rules(unchanged).wsl_install_refusal("1.0.0-rc.1"), None);
        }
    }
}
