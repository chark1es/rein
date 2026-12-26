//! Agents reading and changing how the rein app looks.
//!
//! The theme and what the sidebar shows are kept by each app, on its own
//! device, not by the daemon. A connected app offers its own with
//! [`AppAppearanceRequest::Host`]; when an agent calls `appearance_read` or
//! `appearance_update`, the daemon sends
//! [`crate::ServerFrame::AppAppearanceCall`] to one such app and waits for
//! its [`AppAppearanceRequest::Reply`].
//!
//! Everything here is a closed choice, a switch, a name or a `#rrggbb`
//! colour. No style sheet, address or code can travel in either direction:
//! custom CSS stays the person's own, and the view only says whether it is on.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// The version of these operations ([`AppAppearanceRequest::Host`]'s
/// `version`).
pub const APP_APPEARANCE_VERSION: u32 = 1;

/// Longest name of a theme, in characters.
pub const MAX_APP_THEME_NAME: usize = 60;

/// Which half of a theme shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AppColorScheme {
    /// As the device's system is set.
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

/// A theme of the app (ADR-150).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AppTheme {
    /// The default.
    Quiet,
    /// Warmer paper and charcoal.
    Paper,
    /// Higher contrast.
    Contrast,
    /// Untinted greys.
    Graphite,
    /// The person's own theme.
    Custom,
}

/// The four colours one mode of a person's own theme is made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AppThemeColors {
    /// The page, as `#rrggbb`.
    pub bg: String,
    /// The sidebar, as `#rrggbb`.
    pub side: String,
    /// Text, as `#rrggbb`.
    pub fg: String,
    /// The accent, as `#rrggbb`.
    pub accent: String,
}

/// A person's own theme.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AppCustomTheme {
    /// Its name; may be empty.
    pub name: String,
    /// The light half.
    pub light: AppThemeColors,
    /// The dark half.
    pub dark: AppThemeColors,
}

/// One half of a theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AppThemeMode {
    /// The light half.
    Light,
    /// The dark half.
    Dark,
}

/// What the sidebar's thread list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AppSidebar {
    /// A row names its project.
    pub project: bool,
    /// A row names its branch.
    pub branch: bool,
    /// A row shows its pull request.
    pub pull_request: bool,
    /// A row shows its provider.
    pub provider: bool,
    /// Working threads fold into a section of their own.
    pub working_section: bool,
    /// Active threads are grouped into a folder per project, which also
    /// leaves out the Working section.
    pub group_by_project: bool,
}

/// The parts of [`AppSidebar`] to change; the rest stay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AppSidebarChange {
    /// [`AppSidebar::project`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub project: Option<bool>,
    /// [`AppSidebar::branch`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub branch: Option<bool>,
    /// [`AppSidebar::pull_request`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub pull_request: Option<bool>,
    /// [`AppSidebar::provider`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub provider: Option<bool>,
    /// [`AppSidebar::working_section`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub working_section: Option<bool>,
    /// [`AppSidebar::group_by_project`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub group_by_project: Option<bool>,
}

/// How an app looks, as saved on its device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AppAppearanceView {
    /// Light, dark or the system's.
    pub scheme: AppColorScheme,
    /// The theme chosen.
    pub theme: AppTheme,
    /// The person's own theme, chosen or not.
    #[serde(default)]
    pub custom_theme: Option<AppCustomTheme>,
    /// The title bar takes a trace of the open thread's computer colour.
    pub titlebar_tint: bool,
    /// The person's own CSS is on, so the app may not look as this says.
    pub custom_css_on: bool,
    /// The app was opened in safe mode: it shows Quiet until it is next
    /// opened normally, whatever is saved.
    pub safe_mode: bool,
    /// What the sidebar shows.
    pub sidebar: AppSidebar,
    /// The halves of the person's own theme in which some text falls short
    /// of its contrast floor, as the theme editor would warn.
    #[serde(default)]
    pub low_contrast: Vec<AppThemeMode>,
}

/// What to change; whatever is left out stays.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AppAppearanceChange {
    /// Light, dark or the system's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scheme: Option<AppColorScheme>,
    /// The theme to choose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub theme: Option<AppTheme>,
    /// Replaces the person's own theme and chooses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub custom_theme: Option<AppCustomTheme>,
    /// Tint the title bar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub titlebar_tint: Option<bool>,
    /// What the sidebar shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sidebar: Option<AppSidebarChange>,
}

/// One operation for the app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AppAppearanceOp {
    /// Say how it looks.
    Read,
    /// Change how it looks.
    Update {
        /// What to change.
        change: Box<AppAppearanceChange>,
        /// Only work out the result: save and show nothing.
        preview: bool,
    },
}

/// The app's answer to a [`crate::ServerFrame::AppAppearanceCall`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum AppAppearanceResult {
    /// It worked.
    Ok {
        /// How it looks now, or would look after a preview.
        view: Box<AppAppearanceView>,
        /// How it looked before an update.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        previous: Option<Box<AppAppearanceView>>,
    },
    /// It did not, and nothing changed.
    Err {
        /// The app's words, for the agent.
        message: String,
    },
}

/// One request from an app about its appearance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AppAppearanceRequest {
    /// This app answers appearance calls. Sent after every hello, and again
    /// when its window comes to the front. Answered with
    /// [`crate::ResponseBody::Ack`].
    Host {
        /// The person is looking at this app now: a call that names no app
        /// goes to the one that said so last.
        active: bool,
        /// The [`APP_APPEARANCE_VERSION`] the app was made for.
        version: u32,
    },
    /// The answer to a [`crate::ServerFrame::AppAppearanceCall`] this
    /// connection received. Answered with [`crate::ResponseBody::Ack`].
    Reply {
        /// The call's id.
        #[ts(type = "number")]
        call_id: u64,
        /// The result.
        result: AppAppearanceResult,
    },
}

impl AppAppearanceRequest {
    /// The pairing scope a remote device needs to send this request.
    ///
    /// A reply is read by an agent, like a message, so it needs the scope
    /// that may send one.
    pub fn required_scope(&self) -> crate::connect::PairScope {
        crate::connect::PairScope::Approve
    }
}

/// Whether `color` is a plain `#rrggbb` colour, the only form a theme takes.
pub fn is_hex_color(color: &str) -> bool {
    color
        .strip_prefix('#')
        .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_update_carries_only_what_changes() {
        let op = AppAppearanceOp::Update {
            change: Box::new(AppAppearanceChange {
                theme: Some(AppTheme::Contrast),
                sidebar: Some(AppSidebarChange {
                    pull_request: Some(false),
                    ..AppSidebarChange::default()
                }),
                ..AppAppearanceChange::default()
            }),
            preview: false,
        };
        let value = serde_json::to_value(&op).unwrap();
        assert_eq!(
            value,
            json!({
                "op": "update",
                "change": {"theme": "contrast", "sidebar": {"pull_request": false}},
                "preview": false
            })
        );
        assert_eq!(
            serde_json::from_value::<AppAppearanceOp>(value).unwrap(),
            op
        );
    }

    #[test]
    fn only_plain_hex_is_a_colour() {
        assert!(is_hex_color("#0aF9c3"));
        for bad in [
            "",
            "#fff",
            "#12345",
            "#1234567",
            "112233",
            "#12345g",
            "red",
            "#11223é",
            "url(x)",
            "#112233;}",
        ] {
            assert!(!is_hex_color(bad), "{bad}");
        }
    }

    #[test]
    fn hosting_and_replying_need_the_scope_of_a_message() {
        use crate::connect::PairScope::Approve;
        let host = AppAppearanceRequest::Host {
            active: true,
            version: APP_APPEARANCE_VERSION,
        };
        assert_eq!(host.required_scope(), Approve);
        let reply = AppAppearanceRequest::Reply {
            call_id: 1,
            result: AppAppearanceResult::Err {
                message: "no".into(),
            },
        };
        assert_eq!(reply.required_scope(), Approve);
    }
}
