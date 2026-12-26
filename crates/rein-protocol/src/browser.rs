//! Agents using the built-in browser (ADR-148).
//!
//! The browser's pages live in the desktop app, not on the computer that runs
//! the agent. A desktop app that shows the browser offers to host agents'
//! tabs with [`BrowserRequest::Host`]; when an agent calls one of rein's
//! `browser_*` tools, the daemon sends [`crate::ServerFrame::BrowserCall`] to
//! the newest such connection (for a new tab) or the one that holds the tab,
//! and waits for its [`BrowserRequest::Reply`].
//!
//! Only while the computer's **Labs → Agent browser access** is on (off by
//! default) does the daemon list the tools at all. An agent acts only on tabs
//! it opened in its own thread, and not while the person has taken control
//! of the tab.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// Largest screenshot a reply may carry, base64 included.
pub const MAX_BROWSER_IMAGE: usize = 4 * 1024 * 1024;

/// Largest page text a reply may carry.
pub const MAX_BROWSER_TEXT: usize = 64 * 1024;

/// The computer's agent browser setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BrowserAgentSettings {
    /// Whether agents get the `browser_*` tools. Off by default.
    pub agent_access: bool,
}

/// What an agent asks a browser tab to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BrowserOp {
    /// Open a new tab for the thread on `url`.
    Open {
        /// The address; the thread's `localhost` is its computer's.
        url: String,
    },
    /// Load `url` in a tab the agent opened.
    Navigate {
        /// The tab.
        tab: String,
        /// The address.
        url: String,
    },
    /// The page's accessibility text, with `[ref=eN]` on what can be used.
    Snapshot {
        /// The tab.
        tab: String,
    },
    /// A picture of what the tab shows.
    Screenshot {
        /// The tab.
        tab: String,
    },
    /// Click an element from the latest snapshot.
    Click {
        /// The tab.
        tab: String,
        /// The element's `ref` from the snapshot.
        element: String,
    },
    /// Type into an element from the latest snapshot, replacing its text.
    Type {
        /// The tab.
        tab: String,
        /// The element's `ref` from the snapshot.
        element: String,
        /// The text.
        text: String,
        /// Press Enter afterwards.
        #[serde(default)]
        submit: bool,
    },
    /// Wait until the page shows some text, or no longer does. Only for an
    /// app that offered [`BrowserRequest::Host`]'s `page_actions`.
    WaitFor {
        /// The tab.
        tab: String,
        /// The text, whatever its case.
        text: String,
        /// Wait until it is gone instead.
        gone: bool,
        /// How long to wait, in milliseconds.
        timeout_ms: u32,
    },
    /// Press one key. Only for an app that offered `page_actions`.
    Press {
        /// The tab.
        tab: String,
        /// The key: `Enter`, `Escape`, `Space`, `ArrowUp`, `PageDown`, ...
        key: String,
        /// The element to press it on, a `ref` from the snapshot; the one
        /// with the keyboard when left out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        element: Option<String>,
    },
    /// Scroll an element into view, or by most of a screenful in a
    /// direction. Only for an app that offered `page_actions`.
    Scroll {
        /// The tab.
        tab: String,
        /// The element to bring into view, or whose surroundings scroll.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        element: Option<String>,
        /// Where to scroll.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        direction: Option<BrowserScroll>,
    },
    /// Close a tab the agent opened.
    Close {
        /// The tab.
        tab: String,
    },
}

/// Where a [`BrowserOp::Scroll`] goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BrowserScroll {
    /// Up most of a screenful.
    Up,
    /// Down most of a screenful.
    Down,
    /// Left most of a screenful.
    Left,
    /// Right most of a screenful.
    Right,
    /// To the top.
    Top,
    /// To the bottom.
    Bottom,
}

impl BrowserOp {
    /// The tab the call acts on, if it names one.
    pub fn tab(&self) -> Option<&str> {
        match self {
            Self::Open { .. } => None,
            Self::Navigate { tab, .. }
            | Self::Snapshot { tab }
            | Self::Screenshot { tab }
            | Self::Click { tab, .. }
            | Self::Type { tab, .. }
            | Self::WaitFor { tab, .. }
            | Self::Press { tab, .. }
            | Self::Scroll { tab, .. }
            | Self::Close { tab } => Some(tab),
        }
    }

    /// Whether only an app that offered [`BrowserRequest::Host`]'s
    /// `page_actions` answers it; an older one would leave the call waiting.
    pub fn is_page_action(&self) -> bool {
        matches!(
            self,
            Self::WaitFor { .. } | Self::Press { .. } | Self::Scroll { .. }
        )
    }
}

/// Why a browser call failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BrowserCallError {
    /// The tab is closed, or the agent did not open it in this thread.
    NoTab,
    /// The person has taken control of the tab.
    PersonHasControl,
    /// The address is not a web page a tab may open.
    Refused,
    /// The thread's `localhost` cannot be reached from the desktop app.
    Unreachable,
    /// The element from the snapshot is gone; take a new snapshot.
    StaleElement,
    /// Anything else.
    Failed,
}

/// The desktop app's answer to a [`crate::ServerFrame::BrowserCall`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum BrowserCallResult {
    /// It worked.
    Ok {
        /// The tab acted on (a new tab's id for `open`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        tab: Option<String>,
        /// The page's address afterwards.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        url: Option<String>,
        /// The page's title afterwards.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        title: Option<String>,
        /// A snapshot's text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        text: Option<String>,
        /// A screenshot, base64 PNG or JPEG.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        image: Option<String>,
        /// The image's media type.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        image_type: Option<String>,
    },
    /// It did not.
    Err {
        /// Why.
        code: BrowserCallError,
        /// The app's words, for the agent.
        message: String,
    },
}

/// One browser operation from a client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserRequest {
    /// Read the agent browser setting. Answered with
    /// [`crate::ResponseBody::BrowserSettings`].
    GetSettings,
    /// Turn agent browser access on or off. Off drops every host and fails
    /// every call waiting for one.
    SetAgentAccess {
        /// The new setting.
        enabled: bool,
    },
    /// This connection hosts agents' browser tabs (`true`) or stops
    /// (`false`). Answered with [`crate::ResponseBody::Ack`].
    Host {
        /// Whether it hosts.
        enabled: bool,
        /// Whether it answers `wait_for`, `press` and `scroll` (ADR-259). An
        /// older app omits it (`false`) and is never sent them.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        page_actions: bool,
    },
    /// The answer to a [`crate::ServerFrame::BrowserCall`] this connection
    /// received. Answered with [`crate::ResponseBody::Ack`].
    Reply {
        /// The call's id.
        #[ts(type = "number")]
        call_id: u64,
        /// The result.
        result: BrowserCallResult,
    },
    /// An agent's tab this connection hosts was closed without the agent
    /// (the person closed it, or its page failed to open), so the thread
    /// may open another. Answered with [`crate::ResponseBody::Ack`].
    TabClosed {
        /// The tab's id.
        tab: String,
    },
}

impl BrowserRequest {
    /// The pairing scope a remote device needs to send this request.
    ///
    /// Reading the setting is a read. Hosting gives the computer's agents a
    /// browser on this device, and only a device that may already run
    /// commands on the computer may offer one.
    pub fn required_scope(&self) -> crate::connect::PairScope {
        use crate::connect::PairScope::{Admin, Terminal, View};
        match self {
            Self::GetSettings => View,
            Self::SetAgentAccess { .. } => Admin,
            Self::Host { .. } | Self::Reply { .. } | Self::TabClosed { .. } => Terminal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::PairScope;

    #[test]
    fn scopes() {
        assert_eq!(
            BrowserRequest::GetSettings.required_scope(),
            PairScope::View
        );
        assert_eq!(
            BrowserRequest::SetAgentAccess { enabled: true }.required_scope(),
            PairScope::Admin
        );
        assert_eq!(
            BrowserRequest::Host {
                enabled: true,
                page_actions: true
            }
            .required_scope(),
            PairScope::Terminal
        );
        assert_eq!(
            BrowserRequest::TabClosed { tab: "t1".into() }.required_scope(),
            PairScope::Terminal
        );
    }

    #[test]
    fn wire_shapes() {
        let op = BrowserOp::Type {
            tab: "abc".into(),
            element: "e3".into(),
            text: "hi".into(),
            submit: false,
        };
        assert_eq!(
            serde_json::to_value(&op).unwrap(),
            serde_json::json!({"op": "type", "tab": "abc", "element": "e3", "text": "hi", "submit": false})
        );
        assert_eq!(op.tab(), Some("abc"));
        assert!(!op.is_page_action());
        let press: BrowserOp = serde_json::from_value(
            serde_json::json!({"op": "press", "tab": "abc", "key": "Escape"}),
        )
        .unwrap();
        assert!(press.is_page_action());
        assert_eq!(
            serde_json::to_value(&press).unwrap(),
            serde_json::json!({"op": "press", "tab": "abc", "key": "Escape"})
        );
        // An app from before the page actions offers none.
        let host: BrowserRequest =
            serde_json::from_value(serde_json::json!({"type": "host", "enabled": true})).unwrap();
        assert_eq!(
            host,
            BrowserRequest::Host {
                enabled: true,
                page_actions: false
            }
        );
        let ok: BrowserCallResult =
            serde_json::from_value(serde_json::json!({"result": "ok", "tab": "t1"})).unwrap();
        assert!(matches!(ok, BrowserCallResult::Ok { tab: Some(ref t), .. } if t == "t1"));
        let err: BrowserCallResult = serde_json::from_value(
            serde_json::json!({"result": "err", "code": "person_has_control", "message": "x"}),
        )
        .unwrap();
        assert!(matches!(
            err,
            BrowserCallResult::Err {
                code: BrowserCallError::PersonHasControl,
                ..
            }
        ));
    }
}
