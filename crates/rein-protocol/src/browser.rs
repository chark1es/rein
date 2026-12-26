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
//! of the tab. Running JavaScript needs a second permission
//! ([`BrowserAgentSettings::scripts`]), and an upload carries only files
//! already attached to the agent's own thread.

use crate::ids::AttachmentId;
use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// Largest screenshot a reply may carry, base64 included.
pub const MAX_BROWSER_IMAGE: usize = 4 * 1024 * 1024;

/// Largest page text a reply may carry.
pub const MAX_BROWSER_TEXT: usize = 64 * 1024;

/// The version of the browser operations this crate describes
/// ([`BrowserRequest::Host`]'s `version`). 1 is what an app that sends no
/// version understands; 2 and 3 add what [`BrowserOp::host_version`] says.
/// `page_actions` is offered beside it, not part of it: apps that know those
/// know no versions.
pub const BROWSER_HOST_VERSION: u32 = 3;

/// Most bytes one [`BrowserOp::Upload`] may put in a page, over all its files.
pub const MAX_BROWSER_UPLOAD: u64 = 8 * 1024 * 1024;

/// Most files one [`BrowserOp::Upload`] may name.
pub const MAX_BROWSER_UPLOAD_FILES: usize = 8;

/// The keys an app that offers `page_actions` and no version can press.
const PAGE_ACTION_KEYS: &[&str] = &[
    "Enter",
    "Escape",
    "Space",
    "ArrowUp",
    "ArrowDown",
    "ArrowLeft",
    "ArrowRight",
    "Home",
    "End",
    "PageUp",
    "PageDown",
];

/// Smallest and largest width or height of a [`BrowserOp::Resize`].
pub const BROWSER_VIEWPORT_SIDE: std::ops::RangeInclusive<u32> = 240..=2560;

/// Longest a [`BrowserOp::Wait`] may take, in milliseconds.
pub const MAX_BROWSER_WAIT_MS: u32 = 30_000;

/// Longest a recording runs, in seconds of what it shows.
pub const MAX_BROWSER_RECORDING_SECS: u32 = 300;

/// Largest video a recording makes, in bytes.
pub const MAX_BROWSER_RECORDING: u64 = 64 * 1024 * 1024;

/// The computer's agent browser setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BrowserAgentSettings {
    /// Whether agents get the `browser_*` tools. Off by default.
    pub agent_access: bool,
    /// Whether agents may also run JavaScript in their tabs
    /// ([`BrowserOp::Evaluate`]). Off by default, and off whenever
    /// `agent_access` is. An older daemon omits it.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub scripts: bool,
}

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BrowserButton {
    /// The main button.
    Left,
    /// The wheel button.
    Middle,
    /// The context menu button.
    Right,
}

/// A key held during a click or a key press.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BrowserModifier {
    /// Alt, or Option on a Mac.
    Alt,
    /// Control.
    Control,
    /// Command on a Mac, the Windows key elsewhere.
    Meta,
    /// Shift.
    Shift,
}

/// A viewport preset, at the sizes the Browser tab's own menu has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BrowserViewportPreset {
    /// Whatever room the panel gives the page.
    Fill,
    /// 390 × 844.
    Phone,
    /// 820 × 1180.
    Tablet,
    /// 1440 × 900.
    Desktop,
}

/// Which way round a viewport is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BrowserOrientation {
    /// Taller than wide.
    Portrait,
    /// Wider than tall.
    Landscape,
}

/// The color scheme a page is told the person prefers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BrowserAppearance {
    /// Follow the desktop.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

/// Where a scroll ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BrowserScrollTo {
    /// The start of the page or container.
    Top,
    /// Its end.
    Bottom,
}

/// A file of the agent's thread that an upload puts in a page. The daemon
/// fills it in from the thread's own attachments; the app fetches the bytes
/// with `get_blob`. No path is ever carried.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BrowserFile {
    /// The attachment.
    pub id: AttachmentId,
    /// The name the page sees.
    pub name: String,
    /// Its media type.
    pub mime: String,
    /// Its size in bytes.
    #[ts(type = "number")]
    pub size: u64,
}

/// What kind of dialog a page opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BrowserDialogKind {
    /// `alert()`.
    Alert,
    /// `confirm()`.
    Confirm,
    /// `prompt()`.
    Prompt,
    /// The page asks before it is left.
    BeforeUnload,
}

/// A dialog that holds a page still until it is answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BrowserDialog {
    /// Its kind.
    pub kind: BrowserDialogKind,
    /// The page's words.
    pub message: String,
    /// What a prompt's field starts with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub default_text: Option<String>,
}

/// Who an agent's tab belongs to or is used by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BrowserActor {
    /// The thread's agent.
    Agent,
    /// The person at the desktop app.
    Person,
}

/// The state of an agent's tab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BrowserTabStatus {
    /// Who opened it. Always the agent: no other tab can be asked about.
    pub owner: BrowserActor,
    /// Who may use it now.
    pub control: BrowserActor,
    /// Whether its page is still loading.
    pub loading: bool,
    /// The preset, unless the size is a custom one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub preset: Option<BrowserViewportPreset>,
    /// The page's own width in CSS pixels, when the page could say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub width: Option<u32>,
    /// The page's own height in CSS pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub height: Option<u32>,
    /// The color scheme it was told to use.
    pub appearance: BrowserAppearance,
    /// The dialog waiting for an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub dialog: Option<BrowserDialog>,
    /// Why the page does not show, if it does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub problem: Option<String>,
    /// The storage profile the tab uses: `private` keeps nothing.
    pub profile: String,
    /// Whether scripts may run in this tab: the setting is on and the person
    /// never took control of it.
    pub scripts: bool,
    /// Whether the tab is being recorded. An app that cannot record omits it.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub recording: bool,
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
    /// Open a new tab in a profile of the computer's own browser (ADR-283).
    /// Never sent to a desktop app, which has no such profiles.
    OpenProfile {
        /// The address.
        url: String,
        /// The profile's id.
        profile: String,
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
        /// The button; the main one when left out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        button: Option<BrowserButton>,
        /// How many clicks in a row, 1 to 3; one when left out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        count: Option<u8>,
        /// Keys held meanwhile.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[ts(as = "Option<Vec<BrowserModifier>>", optional)]
        modifiers: Vec<BrowserModifier>,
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
    /// What state the tab is in.
    Status {
        /// The tab.
        tab: String,
    },
    /// Answer the dialog the page has open.
    Dialog {
        /// The tab.
        tab: String,
        /// OK (`true`) or Cancel.
        accept: bool,
        /// A prompt's text; its default when left out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        text: Option<String>,
    },
    /// Set the page's viewport: a preset, or a width and height, or only
    /// another orientation of what it has.
    Resize {
        /// The tab.
        tab: String,
        /// A preset.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        preset: Option<BrowserViewportPreset>,
        /// Which way round.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        orientation: Option<BrowserOrientation>,
        /// A custom width in CSS pixels, with `height`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        width: Option<u32>,
        /// A custom height.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        height: Option<u32>,
    },
    /// Set the color scheme the page is told about.
    Appearance {
        /// The tab.
        tab: String,
        /// The scheme.
        scheme: BrowserAppearance,
    },
    /// Move the pointer over an element.
    Hover {
        /// The tab.
        tab: String,
        /// The element's `ref` from the snapshot.
        element: String,
    },
    /// Drag one element onto another.
    Drag {
        /// The tab.
        tab: String,
        /// The `ref` of what is dragged.
        from: String,
        /// The `ref` of where it is dropped.
        to: String,
    },
    /// Choose options of a native dropdown.
    Select {
        /// The tab.
        tab: String,
        /// The `<select>`'s `ref` from the snapshot.
        element: String,
        /// Each option's value or label.
        values: Vec<String>,
    },
    /// Press one key.
    Press {
        /// The tab.
        tab: String,
        /// The element to focus first; what has the focus when left out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        element: Option<String>,
        /// The key, as `KeyboardEvent.key` names it. `Space` is the space bar
        /// too: apps and computers that know only `page_actions` call it that.
        key: String,
        /// Keys held meanwhile.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[ts(as = "Option<Vec<BrowserModifier>>", optional)]
        modifiers: Vec<BrowserModifier>,
    },
    /// Scroll the page or a container: by `dx` and `dy`, `to` one end, or in a
    /// `direction`.
    Scroll {
        /// The tab.
        tab: String,
        /// An element in the container to scroll; the page when left out.
        /// Alone, it is scrolled into view.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        element: Option<String>,
        /// CSS pixels to the right. A computer that knows only
        /// `page_actions` omits both distances.
        #[serde(default)]
        #[ts(as = "Option<i32>", optional)]
        dx: i32,
        /// CSS pixels down.
        #[serde(default)]
        #[ts(as = "Option<i32>", optional)]
        dy: i32,
        /// Go to one end instead.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        to: Option<BrowserScrollTo>,
        /// Go most of a screenful this way instead, or to one end, in what
        /// scrolls around the element or in the middle of the page. Only for
        /// an app that offered `page_actions`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        direction: Option<BrowserScroll>,
    },
    /// Put files in a file input, or in the one a button's picker is for.
    Upload {
        /// The tab.
        tab: String,
        /// The input's or button's `ref` from the snapshot.
        element: String,
        /// The files, which the daemon found on the calling thread.
        files: Vec<BrowserFile>,
    },
    /// Wait until every given condition holds.
    Wait {
        /// The tab.
        tab: String,
        /// A CSS selector that matches a visible element.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        selector: Option<String>,
        /// Text the page (or the selector's element) shows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        text: Option<String>,
        /// Part of the tab's address.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        url: Option<String>,
        /// Wait until the selector or text is gone instead.
        #[serde(default)]
        gone: bool,
        /// How long to wait.
        timeout_ms: u32,
    },
    /// Wait until the page shows some text, whatever its case, or no longer
    /// does. Only for an app that offered [`BrowserRequest::Host`]'s
    /// `page_actions`; [`BrowserOp::Wait`] has more conditions.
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
    /// Run JavaScript in the page. Only while
    /// [`BrowserAgentSettings::scripts`] is on.
    Evaluate {
        /// The tab.
        tab: String,
        /// A function body; what it returns is the answer.
        script: String,
    },
    /// Start recording what the tab shows. It stops by itself after
    /// [`MAX_BROWSER_RECORDING_SECS`], and leaves out the time the person has
    /// control.
    RecordStart {
        /// The tab.
        tab: String,
    },
    /// Stop recording. The answer's `file` is the video.
    RecordStop {
        /// The tab.
        tab: String,
    },
    /// Close a tab the agent opened.
    Close {
        /// The tab.
        tab: String,
    },
}

/// The `direction` of a [`BrowserOp::Scroll`].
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
            Self::Open { .. } | Self::OpenProfile { .. } => None,
            Self::Navigate { tab, .. }
            | Self::Snapshot { tab }
            | Self::Screenshot { tab }
            | Self::Click { tab, .. }
            | Self::Type { tab, .. }
            | Self::Status { tab }
            | Self::Dialog { tab, .. }
            | Self::Resize { tab, .. }
            | Self::Appearance { tab, .. }
            | Self::Hover { tab, .. }
            | Self::Drag { tab, .. }
            | Self::Select { tab, .. }
            | Self::Press { tab, .. }
            | Self::Scroll { tab, .. }
            | Self::Upload { tab, .. }
            | Self::Wait { tab, .. }
            | Self::WaitFor { tab, .. }
            | Self::Evaluate { tab, .. }
            | Self::RecordStart { tab }
            | Self::RecordStop { tab }
            | Self::Close { tab } => Some(tab),
        }
    }

    /// The host version an app needs to do this. An older app would not
    /// answer a new operation at all, and would do a plain left click for a
    /// right one, so the daemon never sends it either. [`u32::MAX`] is what no
    /// version covers: only an app that offers `page_actions` does it.
    pub fn host_version(&self) -> u32 {
        match self {
            Self::Click {
                button,
                count,
                modifiers,
                ..
            } => {
                let plain = matches!(button, None | Some(BrowserButton::Left))
                    && matches!(count, None | Some(1))
                    && modifiers.is_empty();
                if plain { 1 } else { 2 }
            }
            Self::WaitFor { .. }
            | Self::Scroll {
                direction: Some(_), ..
            } => u32::MAX,
            Self::Open { .. }
            | Self::Navigate { .. }
            | Self::Snapshot { .. }
            | Self::Screenshot { .. }
            | Self::Type { .. }
            | Self::Close { .. } => 1,
            Self::Status { .. }
            | Self::Dialog { .. }
            | Self::Resize { .. }
            | Self::Appearance { .. }
            | Self::Hover { .. }
            | Self::Drag { .. }
            | Self::Select { .. }
            | Self::Press { .. }
            | Self::Scroll { .. }
            | Self::Upload { .. }
            | Self::Wait { .. }
            | Self::Evaluate { .. } => 2,
            Self::OpenProfile { .. } | Self::RecordStart { .. } | Self::RecordStop { .. } => 3,
        }
    }

    /// The operation as an app that made this offer to host understands it, or
    /// nothing when it would not answer, or would do something else. An app
    /// may know `page_actions` and no version: it gets a key, a scroll or a
    /// wait in the shape it has for them.
    pub fn for_host(self, version: u32, page_actions: bool) -> Option<Self> {
        if self.host_version() <= version.max(1) {
            return Some(self);
        }
        if page_actions {
            self.page_action()
        } else {
            None
        }
    }

    /// The operation as one of the `page_actions`, if it is one.
    fn page_action(self) -> Option<Self> {
        match self {
            Self::Press {
                tab,
                element,
                key,
                modifiers,
            } => {
                let key = if key == " " { "Space".to_owned() } else { key };
                let known = modifiers.is_empty() && PAGE_ACTION_KEYS.contains(&key.as_str());
                known.then_some(Self::Press {
                    tab,
                    element,
                    key,
                    modifiers,
                })
            }
            Self::Scroll {
                tab,
                element,
                dx: 0,
                dy: 0,
                to,
                direction,
            } => Some(Self::Scroll {
                tab,
                element,
                dx: 0,
                dy: 0,
                to: None,
                direction: direction.or(to.map(|to| match to {
                    BrowserScrollTo::Top => BrowserScroll::Top,
                    BrowserScrollTo::Bottom => BrowserScroll::Bottom,
                })),
            }),
            Self::Wait {
                tab,
                selector: None,
                text: Some(text),
                url: None,
                gone,
                timeout_ms,
            } => Some(Self::WaitFor {
                tab,
                text,
                gone,
                timeout_ms,
            }),
            wait @ Self::WaitFor { .. } => Some(wait),
            _ => None,
        }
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
    /// A dialog holds the page still; answer it first.
    DialogOpen,
    /// A wait's condition did not come true in time.
    TimedOut,
    /// Scripts are not permitted here.
    NotAllowed,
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
        /// The app's words about what happened, for the agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        note: Option<String>,
        /// The dialog the page opened meanwhile, which now waits.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        dialog: Option<Box<BrowserDialog>>,
        /// The tab's state, for `status`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        status: Option<Box<BrowserTabStatus>>,
        /// The video a recording made. The app has already put it in the
        /// computer's file store; the daemon attaches it to the thread.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        file: Option<Box<BrowserFile>>,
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
    /// Let agents run JavaScript in their tabs, or stop them. Refused while
    /// agent access is off, which also turns this off.
    SetAgentScripts {
        /// The new setting.
        enabled: bool,
    },
    /// This connection hosts agents' browser tabs (`true`) or stops
    /// (`false`). Answered with [`crate::ResponseBody::Ack`].
    Host {
        /// Whether it hosts.
        enabled: bool,
        /// The [`BROWSER_HOST_VERSION`] the app was made for. An app that
        /// leaves it out does version 1's operations only.
        #[serde(default)]
        #[ts(as = "Option<u32>", optional)]
        version: u32,
        /// Whether it answers `wait_for`, `press` and `scroll` with a
        /// `direction` (ADR-259), whatever its version. An older app omits it
        /// (`false`).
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
            Self::SetAgentAccess { .. } | Self::SetAgentScripts { .. } => Admin,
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
            BrowserRequest::SetAgentScripts { enabled: true }.required_scope(),
            PairScope::Admin
        );
        assert_eq!(
            BrowserRequest::Host {
                enabled: true,
                version: BROWSER_HOST_VERSION,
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
        assert_eq!(op.host_version(), 1);
        let press: BrowserOp = serde_json::from_value(
            serde_json::json!({"op": "press", "tab": "abc", "key": "Escape"}),
        )
        .unwrap();
        assert!(press.clone().for_host(1, true).is_some());
        assert!(press.clone().for_host(1, false).is_none());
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
                version: 0,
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

    fn click(button: Option<BrowserButton>, count: Option<u8>) -> BrowserOp {
        BrowserOp::Click {
            tab: "abc".into(),
            element: "e1".into(),
            button,
            count,
            modifiers: Vec::new(),
        }
    }

    /// A plain click is what an older app always got; anything else needs an
    /// app that reads the new fields.
    #[test]
    fn a_plain_click_keeps_its_old_shape_and_others_need_a_newer_app() {
        let plain = click(None, None);
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            serde_json::json!({"op": "click", "tab": "abc", "element": "e1"})
        );
        assert_eq!(plain.host_version(), 1);
        assert_eq!(click(Some(BrowserButton::Left), Some(1)).host_version(), 1);
        assert_eq!(click(Some(BrowserButton::Right), None).host_version(), 2);
        assert_eq!(click(None, Some(2)).host_version(), 2);
        let shifted = BrowserOp::Click {
            tab: "abc".into(),
            element: "e1".into(),
            button: None,
            count: None,
            modifiers: vec![BrowserModifier::Shift],
        };
        assert_eq!(shifted.host_version(), 2);
        assert_eq!(
            serde_json::to_value(&shifted).unwrap()["modifiers"],
            serde_json::json!(["shift"])
        );
    }

    /// Recording and profiles are never asked of an app that would not know.
    #[test]
    fn recording_and_profiles_need_the_third_version() {
        for (op, tab) in [
            (
                BrowserOp::OpenProfile {
                    url: "https://example.com".into(),
                    profile: "p1".into(),
                },
                None,
            ),
            (BrowserOp::RecordStart { tab: "a".into() }, Some("a")),
            (BrowserOp::RecordStop { tab: "a".into() }, Some("a")),
        ] {
            assert_eq!((op.host_version(), op.tab()), (3, tab));
        }
    }

    /// An app that offers `page_actions` and no version gets what it knows,
    /// in its own shape, and nothing it would do wrong.
    #[test]
    fn a_page_actions_app_gets_only_what_it_knows() {
        let press = |key: &str, modifiers: Vec<BrowserModifier>| BrowserOp::Press {
            tab: "a".into(),
            element: None,
            key: key.into(),
            modifiers,
        };
        assert_eq!(
            press(" ", Vec::new()).for_host(0, true),
            Some(press("Space", Vec::new()))
        );
        assert_eq!(press("x", Vec::new()).for_host(0, true), None);
        let shifted = press("Enter", vec![BrowserModifier::Shift]);
        assert_eq!(shifted.clone().for_host(0, true), None);
        assert_eq!(shifted.clone().for_host(2, false), Some(shifted));

        let scroll = |dy, to, direction| BrowserOp::Scroll {
            tab: "a".into(),
            element: None,
            dx: 0,
            dy,
            to,
            direction,
        };
        let down = scroll(0, None, Some(BrowserScroll::Down));
        assert_eq!(down.clone().for_host(3, false), None);
        assert_eq!(down.clone().for_host(3, true), Some(down));
        assert_eq!(scroll(40, None, None).for_host(0, true), None);
        assert_eq!(
            scroll(0, Some(BrowserScrollTo::Bottom), None).for_host(0, true),
            Some(scroll(0, None, Some(BrowserScroll::Bottom)))
        );

        let wait = |selector: Option<&str>| BrowserOp::Wait {
            tab: "a".into(),
            selector: selector.map(str::to_owned),
            text: Some("Saved".into()),
            url: None,
            gone: false,
            timeout_ms: 5000,
        };
        let wait_for = BrowserOp::WaitFor {
            tab: "a".into(),
            text: "Saved".into(),
            gone: false,
            timeout_ms: 5000,
        };
        assert_eq!(wait(None).for_host(0, true), Some(wait_for.clone()));
        assert_eq!(wait(None).for_host(3, true), Some(wait(None)));
        assert_eq!(wait(Some("main")).for_host(0, true), None);
        assert_eq!(wait_for.for_host(3, false), None);
        assert_eq!(
            BrowserOp::Status { tab: "a".into() }.for_host(0, true),
            None
        );
    }

    #[test]
    fn older_peers_messages_still_parse() {
        // An app from before versions.
        let host: BrowserRequest =
            serde_json::from_value(serde_json::json!({"type": "host", "enabled": true})).unwrap();
        assert_eq!(
            host,
            BrowserRequest::Host {
                enabled: true,
                version: 0,
                page_actions: false
            }
        );
        // A daemon from before scripts.
        let settings: BrowserAgentSettings =
            serde_json::from_value(serde_json::json!({"agent_access": true})).unwrap();
        assert!(settings.agent_access && !settings.scripts);
        // A computer that knows only the page actions leaves the distances out.
        let scroll: BrowserOp = serde_json::from_value(
            serde_json::json!({"op": "scroll", "tab": "abc", "direction": "down"}),
        )
        .unwrap();
        assert!(matches!(
            scroll,
            BrowserOp::Scroll {
                dx: 0,
                dy: 0,
                to: None,
                direction: Some(BrowserScroll::Down),
                ..
            }
        ));
    }

    #[test]
    fn new_wire_shapes() {
        let wait: BrowserOp = serde_json::from_value(serde_json::json!({
            "op": "wait", "tab": "abc", "text": "Saved", "timeout_ms": 5000
        }))
        .unwrap();
        assert_eq!(
            wait,
            BrowserOp::Wait {
                tab: "abc".into(),
                selector: None,
                text: Some("Saved".into()),
                url: None,
                gone: false,
                timeout_ms: 5000
            }
        );
        assert_eq!((wait.tab(), wait.host_version()), (Some("abc"), 2));
        let ok: BrowserCallResult = serde_json::from_value(serde_json::json!({
            "result": "ok",
            "tab": "abc",
            "dialog": {"kind": "before_unload", "message": "Leave?"},
        }))
        .unwrap();
        assert!(matches!(
            ok,
            BrowserCallResult::Ok { dialog: Some(ref dialog), .. }
                if dialog.kind == BrowserDialogKind::BeforeUnload && dialog.default_text.is_none()
        ));
    }
}
