//! A browser on the computer itself (ADR-280).
//!
//! When no desktop app hosts agents' tabs ([`crate::browser`]), the daemon can
//! run a Chromium of its own: a new, headless process on a private pipe, with
//! a data folder rein made for it. It never attaches to a browser the person
//! runs, and never reads one's profile. Any app with terminal access watches a
//! tab as JPEG stills in [`crate::BinaryKind::BrowserFrame`] frames and can
//! open, drive and take over tabs.
//!
//! A tab is **private** (its cookies and storage live in memory and end with
//! it) or belongs to a **profile** a person made. A profile starts empty. The
//! only way a session gets into one is the person signing in, by hand, in a
//! tab of it: there is no request that imports, reads or exports cookies,
//! passwords or storage. What a person can set are [`ServerBrowserPrefs`],
//! none of which can sign anyone in.
//!
//! All of it is off until **Settings → Labs → Browser on this computer** is
//! turned on. Agents also need Agent browser access, and a profile of the
//! person's only when that profile says agents may use it.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::browser::{
    BrowserActor, BrowserAppearance, BrowserButton, BrowserDialog, BrowserModifier,
};
use crate::ids::ThreadId;
use crate::ts::TS;

/// Longest name of a profile, in characters.
pub const SERVER_BROWSER_NAME_MAX: usize = 40;

/// Most profiles one computer keeps.
pub const SERVER_BROWSER_PROFILES_MAX: usize = 12;

/// Most tabs the browser holds, over all threads.
pub const SERVER_BROWSER_TABS_MAX: usize = 12;

/// Longest text one [`ServerBrowserInput::Text`] may type, in characters.
pub const SERVER_BROWSER_TEXT_MAX: usize = 4_000;

/// What a person sets for a profile. Nothing here can carry a session: no
/// cookies, headers, passwords or storage.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ServerBrowserPrefs {
    /// The language pages are asked for, like `de-DE`; the computer's when
    /// left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub language: Option<String>,
    /// The time zone pages see, like `Europe/Berlin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub time_zone: Option<String>,
    /// The color scheme pages are told about.
    #[serde(default)]
    pub appearance: BrowserAppearance,
    /// Where the person's new tab in this profile starts: an http or https
    /// address without a user name or password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub home_page: Option<String>,
}

/// A profile a person made. It keeps its own cookies and storage in a folder
/// of its own on the computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ServerBrowserProfile {
    /// Its id. The daemon chooses it.
    pub id: String,
    /// The name to show.
    pub name: String,
    /// What the person set.
    pub prefs: ServerBrowserPrefs,
    /// Whether agents may open tabs in it, and so act on sites the person
    /// signed in to there. Off until the person turns it on.
    pub agents: bool,
    /// When it was made.
    pub created_at: DateTime<Utc>,
}

/// Whether the browser can run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ServerBrowserState {
    /// The switch is off. Nothing runs.
    Off,
    /// On, but no Chromium, Chrome or Edge was found.
    Missing,
    /// This operating system cannot host it (Windows, where the desktop app
    /// has a browser).
    Unsupported,
    /// On and ready.
    Ready,
}

/// One tab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ServerBrowserTab {
    /// Its id.
    pub id: String,
    /// The thread it is beside.
    pub thread_id: ThreadId,
    /// Who opened it.
    pub owner: BrowserActor,
    /// Who may use it now.
    pub control: BrowserActor,
    /// The profile's id; absent for a private tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub profile: Option<String>,
    /// The page's address.
    pub url: String,
    /// The page's title.
    pub title: String,
    /// Whether the page is still loading.
    pub loading: bool,
    /// The viewport's width in CSS pixels.
    pub width: u32,
    /// The viewport's height.
    pub height: u32,
    /// The dialog waiting for an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub dialog: Option<BrowserDialog>,
    /// Why the page does not show, in words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub problem: Option<String>,
    /// Whether an agent is recording it.
    pub recording: bool,
}

/// The browser as one connection sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ServerBrowserView {
    /// Grows with every change since the daemon started.
    #[ts(type = "number")]
    pub revision: u64,
    /// Whether it can run.
    pub state: ServerBrowserState,
    /// The program's file name (`chromium`), once found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub program: Option<String>,
    /// Whether `ffmpeg` was found, which recordings here need.
    pub recorder: bool,
    /// The profiles, oldest first. Empty for a connection with neither
    /// `control` nor `editable`.
    pub profiles: Vec<ServerBrowserProfile>,
    /// The tabs, oldest first. Empty for a connection without `control`: an
    /// address or a title can hold private words.
    pub tabs: Vec<ServerBrowserTab>,
    /// Whether this connection may watch and use tabs (`terminal`).
    pub control: bool,
    /// Whether it may change the switch and the profiles (`admin`).
    pub editable: bool,
}

/// Text on its way to a page. It may be a password, so its `Debug` never
/// shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TypedText(pub String);

impl fmt::Debug for TypedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TypedText(hidden)")
    }
}

/// One input from a person. Positions are fractions of the viewport, from
/// `0.0` (left, top) to `1.0`, so they do not depend on how large the still
/// is drawn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerBrowserInput {
    /// Move the pointer.
    Move {
        /// Across.
        x: f64,
        /// Down.
        y: f64,
    },
    /// Click.
    Click {
        /// Across.
        x: f64,
        /// Down.
        y: f64,
        /// The button.
        button: BrowserButton,
        /// Which click of a quick series this is, 1 to 3.
        count: u8,
        /// Keys held meanwhile.
        #[serde(default)]
        modifiers: Vec<BrowserModifier>,
    },
    /// Press at one point and let go at another.
    Drag {
        /// Start across.
        from_x: f64,
        /// Start down.
        from_y: f64,
        /// End across.
        to_x: f64,
        /// End down.
        to_y: f64,
    },
    /// Turn the wheel over a point.
    Scroll {
        /// Across.
        x: f64,
        /// Down.
        y: f64,
        /// CSS pixels to the right.
        dx: f64,
        /// CSS pixels down.
        dy: f64,
    },
    /// Type into what has the focus.
    Text {
        /// The text, at most [`SERVER_BROWSER_TEXT_MAX`] characters.
        #[ts(type = "string")]
        text: TypedText,
    },
    /// Press one key.
    Key {
        /// The key, as `KeyboardEvent.key` names it. Hidden like typed text.
        #[ts(type = "string")]
        key: TypedText,
        /// Keys held meanwhile.
        #[serde(default)]
        modifiers: Vec<BrowserModifier>,
    },
}

/// Why a tab's stills stopped coming.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ServerBrowserStreamEnd {
    /// The switch was turned off.
    TurnedOff,
    /// The tab closed.
    TabClosed,
    /// The browser stopped.
    BrowserGone,
}

/// One operation on the browser.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerBrowserRequest {
    /// Read it. Answered with [`crate::ResponseBody::ServerBrowser`], as is
    /// every request here that names no other answer.
    View,
    /// Turn it on or off. Off closes every tab.
    SetEnabled {
        /// The new setting.
        enabled: bool,
    },
    /// Make an empty profile.
    CreateProfile {
        /// Its name.
        name: String,
        /// What the person set.
        #[serde(default)]
        prefs: ServerBrowserPrefs,
    },
    /// Change a profile.
    UpdateProfile {
        /// The profile.
        id: String,
        /// Its name.
        name: String,
        /// Page settings. Language takes effect on the next browser launch.
        prefs: ServerBrowserPrefs,
        /// Whether agents may use it. Off closes their tabs in it.
        agents: bool,
    },
    /// Import only display preferences. A preview cannot grant agent access.
    ImportProfilePrefs {
        /// Profile selected by the person.
        id: String,
        /// Language, or the computer's default.
        language: Option<String>,
        /// Time zone, or the computer's default.
        time_zone: Option<String>,
        /// Requested color scheme.
        appearance: BrowserAppearance,
    },
    /// Close a profile's tabs and delete it with everything it kept.
    DeleteProfile {
        /// The profile.
        id: String,
    },
    /// Open a person's tab. Answered with
    /// [`crate::ResponseBody::ServerBrowserTab`].
    Open {
        /// The thread to show it beside.
        thread_id: ThreadId,
        /// The address; the profile's home page, or an empty page, when left
        /// out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        url: Option<String>,
        /// The profile's id; a private tab when left out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        profile: Option<String>,
    },
    /// Load an address. This and the requests below that act on a page need
    /// the person to have control of the tab.
    Navigate {
        /// The tab.
        tab: String,
        /// The address.
        url: String,
    },
    /// Go back or forward one page.
    Go {
        /// The tab.
        tab: String,
        /// Back instead of forward.
        back: bool,
    },
    /// Load the page again.
    Reload {
        /// The tab.
        tab: String,
    },
    /// Close a tab, an agent's too.
    Close {
        /// The tab.
        tab: String,
    },
    /// Take control of an agent's tab, or give it back.
    Control {
        /// The tab.
        tab: String,
        /// Take it.
        take: bool,
    },
    /// Set the viewport, within [`crate::BROWSER_VIEWPORT_SIDE`].
    Resize {
        /// The tab.
        tab: String,
        /// CSS pixels across.
        width: u32,
        /// CSS pixels down.
        height: u32,
    },
    /// Answer the dialog the page has open.
    Dialog {
        /// The tab.
        tab: String,
        /// OK, or Cancel.
        accept: bool,
        /// A prompt's text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        text: Option<String>,
    },
    /// Send one input. Answered with [`crate::ResponseBody::Ack`].
    Input {
        /// The tab.
        tab: String,
        /// The input.
        input: ServerBrowserInput,
    },
    /// Watch a tab. Answered with
    /// [`crate::ResponseBody::ServerBrowserWatch`]; stills follow as
    /// `browser_frame` binary frames until [`Self::Unwatch`], the end of the
    /// connection, or [`crate::ServerFrame::ServerBrowserStreamEnded`].
    Watch {
        /// The tab.
        tab: String,
    },
    /// Stop watching. Answered with [`crate::ResponseBody::Ack`].
    Unwatch {
        /// The stream id from `ServerBrowserWatch`.
        stream_id: u32,
    },
}

impl ServerBrowserRequest {
    /// The pairing scope a remote device needs to send this request.
    ///
    /// A tab runs on the computer, can reach its network, and may show a site
    /// the person is signed in to, so watching or using one needs what a
    /// terminal needs. The switch and the profiles are the computer's.
    pub fn required_scope(&self) -> crate::connect::PairScope {
        use crate::connect::PairScope::{Admin, Terminal, View};
        match self {
            Self::View => View,
            Self::SetEnabled { .. }
            | Self::CreateProfile { .. }
            | Self::UpdateProfile { .. }
            | Self::ImportProfilePrefs { .. }
            | Self::DeleteProfile { .. } => Admin,
            Self::Open { .. }
            | Self::Navigate { .. }
            | Self::Go { .. }
            | Self::Reload { .. }
            | Self::Close { .. }
            | Self::Control { .. }
            | Self::Resize { .. }
            | Self::Dialog { .. }
            | Self::Input { .. }
            | Self::Watch { .. }
            | Self::Unwatch { .. } => Terminal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::PairScope;

    #[test]
    fn scopes() {
        assert_eq!(ServerBrowserRequest::View.required_scope(), PairScope::View);
        assert_eq!(
            ServerBrowserRequest::Watch { tab: "t".into() }.required_scope(),
            PairScope::Terminal
        );
        assert_eq!(
            ServerBrowserRequest::CreateProfile {
                name: "Work".into(),
                prefs: ServerBrowserPrefs::default(),
            }
            .required_scope(),
            PairScope::Admin
        );
    }

    /// A profile's settings take only what is named: a cookie, a header or
    /// a password sent along is refused, not ignored.
    #[test]
    fn a_profile_s_settings_cannot_carry_a_session() {
        for extra in ["cookies", "headers", "password", "storage"] {
            let sent = serde_json::json!({"language": "de-DE", extra: "x"});
            assert!(
                serde_json::from_value::<ServerBrowserPrefs>(sent).is_err(),
                "{extra}"
            );
        }
        let sent = serde_json::json!({"language": "de-DE", "appearance": "dark"});
        let prefs: ServerBrowserPrefs = serde_json::from_value(sent).unwrap();
        assert_eq!(prefs.appearance, BrowserAppearance::Dark);
    }

    #[test]
    fn what_a_person_types_never_reaches_a_debug_line() {
        let request = ServerBrowserRequest::Input {
            tab: "t1".into(),
            input: ServerBrowserInput::Text {
                text: TypedText("hunter2".into()),
            },
        };
        assert!(!format!("{request:?}").contains("hunter2"));
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "type": "input", "tab": "t1", "input": {"type": "text", "text": "hunter2"}
            })
        );
    }
}
