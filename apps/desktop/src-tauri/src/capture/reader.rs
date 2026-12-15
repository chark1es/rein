//! How app text is read from a window's accessibility tree, as pure rules
//! over readers the platforms supply (ADR-154).
//!
//! Std only, so the tests run with fake readers and no window server. The
//! macOS (AX) and Windows (UI Automation) modules implement [`AxElement`] and
//! [`UiaElement`] over the OS objects and [`Window`] over the window the
//! picture was taken of; everything that decides *what* is read lives here.
//!
//! Two rules, both failing closed:
//!
//! - **Same window, before and after.** The window the text comes from must
//!   be, beyond doubt, the one in the picture: the same process, the same OS
//!   window, the same full title and frame, with no other window of that app
//!   bearing the same title. It is checked before the walk and again after
//!   it; any change, a missing or duplicate title, or a failed lookup drops
//!   all of the text ([`read_window_text`]).
//! - **Classify before reading.** Each element is classified before any of
//!   its strings is collected. A secure field, or an element whose
//!   classification failed or timed out, gives nothing, and neither does
//!   anything under it. A whole value is read only from a control positively
//!   identified as a short field; a document gives only what it shows.

// Linux has no app-text reader; macOS and Windows each use their own half.
#![allow(dead_code)]

use super::text::{AppText, TextCollector};

/// A lookup the OS could not answer: an error or a timeout. Never the same
/// as "the element has no such attribute".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failed;

/// One accessibility lookup: `Ok(Some)` found, `Ok(None)` the element does
/// not have it, `Err` the query failed or timed out.
pub type Lookup<T> = Result<Option<T>, Failed>;

/// What the walk may read of one element, decided before anything is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A password or secure field: nothing of it, or under it.
    Secure,
    /// Its classification failed, timed out or is missing, so it is not
    /// known to be safe: nothing of it, or under it.
    Unknown,
    /// A document (a text area, an editor, a terminal): its labels and only
    /// the text it shows, never the whole buffer.
    Document,
    /// A control positively identified as a short field (a one-line text
    /// field, a combo box): its labels and its value.
    Field,
    /// Any other element whose classification succeeded: its labels only.
    Other,
}

/// The walker's view of one element.
pub trait Node: Sized {
    fn kind(&self) -> Kind;
    /// Names, titles and descriptions; read only once `kind` allows it.
    fn labels(&self) -> Vec<String>;
    /// A [`Kind::Field`]'s whole value.
    fn value(&self) -> Option<String>;
    /// What a [`Kind::Document`] shows, at most `room` characters.
    fn visible(&self, room: usize) -> Vec<String>;
    /// At most `limit` children, in order.
    fn children(&self, limit: usize) -> Vec<Self>;
}

/// Walks `node` and what is under it into `collector`, classifying each
/// element before reading it.
pub fn walk<N: Node>(node: &N, depth: usize, collector: &mut TextCollector) {
    if !collector.visit() {
        return;
    }
    let kind = node.kind();
    if matches!(kind, Kind::Secure | Kind::Unknown) {
        // Nothing of it, and nothing under it: a secure field's children
        // are its label and its characters.
        return;
    }
    for label in node.labels() {
        collector.push(&label);
    }
    match kind {
        Kind::Document => {
            for shown in node.visible(collector.room()) {
                collector.push(&shown);
            }
        }
        Kind::Field => {
            if let Some(value) = node.value() {
                collector.push(&value);
            }
        }
        Kind::Other | Kind::Secure | Kind::Unknown => {}
    }
    if depth >= super::text::MAX_DEPTH || collector.done() {
        return;
    }
    for child in node.children(collector.nodes_left()) {
        if collector.done() {
            return;
        }
        walk(&child, depth + 1, collector);
    }
}

// ---------------------------------------------------------------------------
// macOS: the Accessibility API.

const AX_SECURE: &str = "AXSecureTextField";
const AX_TEXT_AREA: &str = "AXTextArea";
const AX_STATIC_TEXT: &str = "AXStaticText";
/// Roles whose value is a short field's contents.
const AX_FIELDS: [&str; 2] = ["AXTextField", "AXComboBox"];

/// Classifies an AX element from its role and subrole lookups.
pub fn classify_ax(role: &Lookup<String>, subrole: &Lookup<String>) -> Kind {
    let (Ok(Some(role)), Ok(subrole)) = (role, subrole) else {
        // No role, or a failed role or subrole lookup: the element could be
        // a secure field.
        return Kind::Unknown;
    };
    if role == AX_SECURE || subrole.as_deref() == Some(AX_SECURE) {
        Kind::Secure
    } else if role == AX_TEXT_AREA {
        Kind::Document
    } else if AX_FIELDS.contains(&role.as_str()) {
        Kind::Field
    } else {
        Kind::Other
    }
}

/// What the macOS module reads of one AX element.
pub trait AxElement: Sized {
    fn role(&self) -> Lookup<String>;
    fn subrole(&self) -> Lookup<String>;
    /// A string attribute (`AXTitle`, `AXDescription`, `AXValue`); a failed
    /// lookup is `None`.
    fn string(&self, attribute: &str) -> Option<String>;
    /// `AXStringForRange` over `AXVisibleCharacterRange`.
    fn visible_string(&self) -> Option<String>;
    /// At most `limit` children, in order.
    fn children(&self, limit: usize) -> Vec<Self>;
}

/// An [`AxElement`] as the walker sees it, classified once.
pub struct Ax<E> {
    element: E,
    role: Lookup<String>,
    kind: Kind,
}

impl<E: AxElement> Ax<E> {
    pub fn new(element: E) -> Self {
        let role = element.role();
        // The subrole is asked only once the role is known.
        let kind = match &role {
            Ok(Some(_)) => classify_ax(&role, &element.subrole()),
            _ => Kind::Unknown,
        };
        Self {
            element,
            role,
            kind,
        }
    }
}

impl<E: AxElement> Node for Ax<E> {
    fn kind(&self) -> Kind {
        self.kind
    }

    fn labels(&self) -> Vec<String> {
        let mut labels: Vec<String> = ["AXTitle", "AXDescription"]
            .into_iter()
            .filter_map(|name| self.element.string(name))
            .collect();
        // Static text has no title: its value is its label, as a UI
        // Automation element's name is.
        if matches!(&self.role, Ok(Some(role)) if role == AX_STATIC_TEXT) {
            labels.extend(self.element.string("AXValue"));
        }
        labels
    }

    fn value(&self) -> Option<String> {
        self.element.string("AXValue")
    }

    fn visible(&self, _room: usize) -> Vec<String> {
        self.element.visible_string().into_iter().collect()
    }

    fn children(&self, limit: usize) -> Vec<Self> {
        self.element
            .children(limit)
            .into_iter()
            .map(Ax::new)
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Windows: UI Automation.

/// `UIA_ComboBoxControlTypeId`.
pub const UIA_COMBO_BOX: i32 = 50_003;
/// `UIA_EditControlTypeId`.
pub const UIA_EDIT: i32 = 50_004;

/// Classifies a UI Automation element. `document` is whether it has a
/// TextPattern.
pub fn classify_uia(password: &Lookup<bool>, document: &Lookup<()>, control: &Lookup<i32>) -> Kind {
    match password {
        Ok(Some(false)) => {}
        Ok(Some(true)) => return Kind::Secure,
        // Every element answers IsPassword; no answer is not "no".
        Ok(None) | Err(Failed) => return Kind::Unknown,
    }
    match document {
        Ok(Some(())) => return Kind::Document,
        Ok(None) => {}
        // A TextPattern query that failed or timed out says nothing about
        // how long the value is: an editor can expose its whole buffer
        // through ValuePattern too.
        Err(Failed) => return Kind::Unknown,
    }
    match control {
        Ok(Some(UIA_EDIT | UIA_COMBO_BOX)) => Kind::Field,
        Ok(Some(_)) => Kind::Other,
        Ok(None) | Err(Failed) => Kind::Unknown,
    }
}

/// What the Windows module reads of one UI Automation element.
pub trait UiaElement: Sized {
    fn is_password(&self) -> Lookup<bool>;
    /// Whether the element has a TextPattern.
    fn has_text_pattern(&self) -> Lookup<()>;
    fn control_type(&self) -> Lookup<i32>;
    fn name(&self) -> Option<String>;
    /// ValuePattern's value.
    fn value(&self) -> Option<String>;
    /// TextPattern's visible ranges, at most `room` characters each.
    fn visible_ranges(&self, room: usize) -> Vec<String>;
    /// At most `limit` children, in order.
    fn children(&self, limit: usize) -> Vec<Self>;
}

/// A [`UiaElement`] as the walker sees it, classified once.
pub struct Uia<E> {
    element: E,
    kind: Kind,
}

impl<E: UiaElement> Uia<E> {
    pub fn new(element: E) -> Self {
        // Asked in order and only as far as needed: a password field is not
        // asked anything else.
        let password = element.is_password();
        let kind = if password != Ok(Some(false)) {
            classify_uia(&password, &Ok(None), &Ok(None))
        } else {
            let document = element.has_text_pattern();
            if document != Ok(None) {
                classify_uia(&password, &document, &Ok(None))
            } else {
                classify_uia(&password, &document, &element.control_type())
            }
        };
        Self { element, kind }
    }
}

impl<E: UiaElement> Node for Uia<E> {
    fn kind(&self) -> Kind {
        self.kind
    }

    fn labels(&self) -> Vec<String> {
        self.element.name().into_iter().collect()
    }

    fn value(&self) -> Option<String> {
        self.element.value()
    }

    fn visible(&self, room: usize) -> Vec<String> {
        self.element.visible_ranges(room)
    }

    fn children(&self, limit: usize) -> Vec<Self> {
        self.element
            .children(limit)
            .into_iter()
            .map(Uia::new)
            .collect()
    }
}

// ---------------------------------------------------------------------------
// The window the text comes from.

/// Who a window is, as far as app text is concerned.
#[derive(Clone, Debug, PartialEq)]
pub struct Identity {
    pub pid: i64,
    /// The OS window: a Quartz window number or an HWND.
    pub window: u64,
    /// The full title, normalized ([`normalize_title`]) but never shortened.
    pub title: Option<String>,
    pub frame: Option<super::select::Bounds>,
}

/// What a check of the window found now.
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub identity: Identity,
    /// Other windows of the same app with the same title.
    pub same_title: usize,
}

/// A title for comparing: hidden characters gone and runs of whitespace
/// collapsed, never shortened (two tabs can share a long prefix). None when
/// nothing is left.
pub fn normalize_title(raw: &str) -> Option<String> {
    let mut out = String::new();
    for word in raw
        .split(|c: char| c.is_whitespace())
        .map(|word| {
            word.chars()
                .filter(|c| !super::text::is_hidden(*c))
                .collect::<String>()
        })
        .filter(|word| !word.is_empty())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&word);
    }
    (!out.is_empty()).then_some(out)
}

/// Whether text read from the window `seen` describes may sit beside the
/// picture of `captured`: the same process, OS window, full title and frame,
/// a title that is present, and no other window of the app with that title.
pub fn same_window(captured: &Identity, seen: &Observation) -> bool {
    let (Some(title), Some(frame)) = (captured.title.as_deref(), captured.frame) else {
        return false;
    };
    let now = &seen.identity;
    seen.same_title == 0
        && now.pid == captured.pid
        && now.window == captured.window
        && now.title.as_deref() == Some(title)
        && now.frame.is_some_and(|seen| seen.same_as(&frame))
}

/// The window a walk reads, as the platform module exposes it.
pub trait Window {
    type Node: Node;
    /// The window's identity now; None when any part of it could not be
    /// read.
    fn observe(&self) -> Option<Observation>;
    fn root(&self) -> Option<Self::Node>;
}

/// Why app text was left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unread {
    /// The window is not, beyond doubt, the one in the picture, or it
    /// changed while its text was read.
    OtherWindow,
    /// The tree could not be reached.
    Failed,
}

/// Reads `window`'s text when, before and after the walk, it is the window
/// whose picture was taken. A change in between drops everything read.
pub fn read_window_text<W: Window>(
    captured: &Identity,
    window: &W,
    mut collector: TextCollector,
) -> Result<AppText, Unread> {
    let holds = || {
        window
            .observe()
            .is_some_and(|seen| same_window(captured, &seen))
    };
    if !holds() {
        return Err(Unread::OtherWindow);
    }
    let root = window.root().ok_or(Unread::Failed)?;
    walk(&root, 0, &mut collector);
    if !holds() {
        return Err(Unread::OtherWindow);
    }
    Ok(collector.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::select::Bounds;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    fn collector() -> TextCollector {
        TextCollector::new(10_000, 1_000, Instant::now() + Duration::from_secs(60))
    }

    /// Every string a fake handed out, so a test can see what was read at
    /// all, not only what was kept.
    type Reads = Rc<RefCell<Vec<String>>>;

    #[derive(Clone)]
    struct FakeAx {
        role: Lookup<String>,
        subrole: Lookup<String>,
        title: Option<String>,
        value: Option<String>,
        visible: Option<String>,
        children: Vec<FakeAx>,
        reads: Reads,
    }

    impl FakeAx {
        fn new(reads: &Reads, role: Lookup<&str>) -> Self {
            Self {
                role: role.map(|role| role.map(str::to_owned)),
                subrole: Ok(None),
                title: None,
                value: None,
                visible: None,
                children: Vec::new(),
                reads: reads.clone(),
            }
        }
        fn title(mut self, title: &str) -> Self {
            self.title = Some(title.to_owned());
            self
        }
        fn value(mut self, value: &str) -> Self {
            self.value = Some(value.to_owned());
            self
        }
        fn child(mut self, child: FakeAx) -> Self {
            self.children.push(child);
            self
        }
        fn read(&self, value: &Option<String>) -> Option<String> {
            if let Some(value) = value {
                self.reads.borrow_mut().push(value.clone());
            }
            value.clone()
        }
    }

    impl AxElement for FakeAx {
        fn role(&self) -> Lookup<String> {
            self.role.clone()
        }
        fn subrole(&self) -> Lookup<String> {
            self.subrole.clone()
        }
        fn string(&self, attribute: &str) -> Option<String> {
            match attribute {
                "AXTitle" => self.read(&self.title),
                "AXValue" => self.read(&self.value),
                _ => None,
            }
        }
        fn visible_string(&self) -> Option<String> {
            self.read(&self.visible)
        }
        fn children(&self, limit: usize) -> Vec<Self> {
            self.children.iter().take(limit).cloned().collect()
        }
    }

    fn walk_ax(root: FakeAx) -> String {
        let mut collector = collector();
        walk(&Ax::new(root), 0, &mut collector);
        collector.finish().text
    }

    #[test]
    fn a_failed_ax_role_lookup_reads_nothing_of_the_element_or_under_it() {
        let reads = Reads::default();
        let root = FakeAx::new(&reads, Ok(Some("AXWindow")))
            .title("Notes")
            .child(
                FakeAx::new(&reads, Err(Failed))
                    .title("Password")
                    .value("hunter2")
                    .child(FakeAx::new(&reads, Ok(Some("AXStaticText"))).value("inner")),
            )
            .child(FakeAx::new(&reads, Ok(None)).value("no role"));
        assert_eq!(walk_ax(root), "Notes");
        assert_eq!(*reads.borrow(), vec!["Notes".to_owned()]);
    }

    #[test]
    fn a_failed_ax_subrole_lookup_is_not_a_plain_field() {
        let reads = Reads::default();
        let mut field = FakeAx::new(&reads, Ok(Some("AXTextField"))).value("hunter2");
        field.subrole = Err(Failed);
        let root = FakeAx::new(&reads, Ok(Some("AXWindow"))).child(field);
        assert_eq!(walk_ax(root), "");
        assert!(reads.borrow().is_empty());
    }

    #[test]
    fn an_ax_secure_field_with_labelled_children_gives_nothing() {
        let reads = Reads::default();
        let mut by_subrole = FakeAx::new(&reads, Ok(Some("AXTextField")))
            .title("Password")
            .value("hunter2")
            .child(FakeAx::new(&reads, Ok(Some("AXStaticText"))).value("Password label"));
        by_subrole.subrole = Ok(Some(AX_SECURE.to_owned()));
        let by_role = FakeAx::new(&reads, Ok(Some(AX_SECURE)))
            .title("PIN")
            .child(FakeAx::new(&reads, Ok(Some("AXButton"))).title("Show PIN"));
        let root = FakeAx::new(&reads, Ok(Some("AXWindow")))
            .title("Sign in")
            .child(by_subrole)
            .child(by_role);
        assert_eq!(walk_ax(root), "Sign in");
        assert_eq!(*reads.borrow(), vec!["Sign in".to_owned()]);
    }

    #[test]
    fn ax_whole_values_come_only_from_fields_and_documents_give_what_shows() {
        let reads = Reads::default();
        let mut area = FakeAx::new(&reads, Ok(Some(AX_TEXT_AREA))).value("whole buffer");
        area.visible = Some("shown lines".to_owned());
        let root = FakeAx::new(&reads, Ok(Some("AXWindow")))
            .child(FakeAx::new(&reads, Ok(Some("AXTextField"))).value("search"))
            .child(FakeAx::new(&reads, Ok(Some("AXSlider"))).value("42"))
            .child(FakeAx::new(&reads, Ok(Some("AXStaticText"))).value("Hello"))
            .child(area);
        assert_eq!(walk_ax(root), "search\nHello\nshown lines");
        assert!(!reads.borrow().contains(&"whole buffer".to_owned()));
        assert!(!reads.borrow().contains(&"42".to_owned()));
    }

    #[derive(Clone)]
    struct FakeUia {
        password: Lookup<bool>,
        text_pattern: Lookup<()>,
        control: Lookup<i32>,
        name: Option<String>,
        value: Option<String>,
        visible: Vec<String>,
        children: Vec<FakeUia>,
        reads: Reads,
    }

    impl FakeUia {
        fn new(reads: &Reads, control: i32) -> Self {
            Self {
                password: Ok(Some(false)),
                text_pattern: Ok(None),
                control: Ok(Some(control)),
                name: None,
                value: None,
                visible: Vec::new(),
                children: Vec::new(),
                reads: reads.clone(),
            }
        }
        fn name(mut self, name: &str) -> Self {
            self.name = Some(name.to_owned());
            self
        }
        fn value(mut self, value: &str) -> Self {
            self.value = Some(value.to_owned());
            self
        }
        fn child(mut self, child: FakeUia) -> Self {
            self.children.push(child);
            self
        }
        fn read(&self, value: &Option<String>) -> Option<String> {
            if let Some(value) = value {
                self.reads.borrow_mut().push(value.clone());
            }
            value.clone()
        }
    }

    impl UiaElement for FakeUia {
        fn is_password(&self) -> Lookup<bool> {
            self.password
        }
        fn has_text_pattern(&self) -> Lookup<()> {
            self.text_pattern
        }
        fn control_type(&self) -> Lookup<i32> {
            self.control
        }
        fn name(&self) -> Option<String> {
            self.read(&self.name)
        }
        fn value(&self) -> Option<String> {
            self.read(&self.value)
        }
        fn visible_ranges(&self, _room: usize) -> Vec<String> {
            self.reads.borrow_mut().extend(self.visible.clone());
            self.visible.clone()
        }
        fn children(&self, limit: usize) -> Vec<Self> {
            self.children.iter().take(limit).cloned().collect()
        }
    }

    const WINDOW: i32 = 50_032;
    const TEXT: i32 = 50_020;

    fn walk_uia(root: FakeUia) -> String {
        let mut collector = collector();
        walk(&Uia::new(root), 0, &mut collector);
        collector.finish().text
    }

    #[test]
    fn a_text_pattern_timeout_never_falls_back_to_the_whole_value() {
        let reads = Reads::default();
        let mut editor = FakeUia::new(&reads, UIA_EDIT)
            .name("Editor")
            .value("the whole buffer, scrollback and all");
        editor.text_pattern = Err(Failed);
        let root = FakeUia::new(&reads, WINDOW).name("Code").child(editor);
        assert_eq!(walk_uia(root), "Code");
        assert_eq!(*reads.borrow(), vec!["Code".to_owned()]);
    }

    #[test]
    fn a_uia_password_field_and_its_children_give_nothing() {
        let reads = Reads::default();
        let mut secret = FakeUia::new(&reads, UIA_EDIT)
            .name("Password")
            .value("hunter2")
            .child(FakeUia::new(&reads, TEXT).name("Password hint: dog"));
        secret.password = Ok(Some(true));
        let mut unsure = FakeUia::new(&reads, UIA_EDIT)
            .name("PIN")
            .value("1234")
            .child(FakeUia::new(&reads, TEXT).name("PIN hint"));
        unsure.password = Err(Failed);
        let root = FakeUia::new(&reads, WINDOW)
            .name("Sign in")
            .child(secret)
            .child(unsure);
        assert_eq!(walk_uia(root), "Sign in");
        assert_eq!(*reads.borrow(), vec!["Sign in".to_owned()]);
    }

    #[test]
    fn a_failed_uia_control_type_is_not_a_field() {
        let reads = Reads::default();
        let mut odd = FakeUia::new(&reads, UIA_EDIT).name("Odd").value("value");
        odd.control = Err(Failed);
        let root = FakeUia::new(&reads, WINDOW).child(odd);
        assert_eq!(walk_uia(root), "");
        assert!(reads.borrow().is_empty());
    }

    #[test]
    fn uia_documents_give_what_shows_and_only_fields_give_values() {
        let reads = Reads::default();
        let mut document = FakeUia::new(&reads, UIA_EDIT).value("whole document");
        document.text_pattern = Ok(Some(()));
        document.visible = vec!["visible line".to_owned()];
        let root = FakeUia::new(&reads, WINDOW)
            .child(
                FakeUia::new(&reads, UIA_EDIT)
                    .name("To")
                    .value("ann@example.com"),
            )
            .child(FakeUia::new(&reads, 50_015).name("Volume").value("80"))
            .child(document);
        assert_eq!(walk_uia(root), "To\nann@example.com\nVolume\nvisible line");
        assert!(!reads.borrow().contains(&"whole document".to_owned()));
        assert!(!reads.borrow().contains(&"80".to_owned()));
    }

    // -- The window -------------------------------------------------------

    fn frame() -> Bounds {
        Bounds {
            x: 0.0,
            y: 25.0,
            width: 1200.0,
            height: 800.0,
        }
    }

    fn identity(title: Option<&str>) -> Identity {
        Identity {
            pid: 7,
            window: 42,
            title: title.map(str::to_owned),
            frame: Some(frame()),
        }
    }

    /// A window whose title can change while its tree is walked: a tab
    /// switch in the middle of the walk.
    struct FakeWindow {
        seen: RefCell<Vec<Option<Observation>>>,
        tree: FakeUia,
        observed: Cell<usize>,
    }

    impl FakeWindow {
        fn new(seen: Vec<Option<Observation>>, tree: FakeUia) -> Self {
            Self {
                seen: RefCell::new(seen),
                tree,
                observed: Cell::new(0),
            }
        }
    }

    impl Window for FakeWindow {
        type Node = Uia<FakeUia>;
        fn observe(&self) -> Option<Observation> {
            self.observed.set(self.observed.get() + 1);
            self.seen.borrow_mut().remove(0)
        }
        fn root(&self) -> Option<Self::Node> {
            Some(Uia::new(self.tree.clone()))
        }
    }

    fn seen(title: Option<&str>) -> Option<Observation> {
        Some(Observation {
            identity: identity(title),
            same_title: 0,
        })
    }

    fn tree(reads: &Reads) -> FakeUia {
        FakeUia::new(reads, WINDOW)
            .name("Inbox")
            .child(FakeUia::new(reads, TEXT).name("Private message"))
    }

    #[test]
    fn text_from_the_same_window_before_and_after_is_kept() {
        let reads = Reads::default();
        let window = FakeWindow::new(
            vec![seen(Some("Mail — Inbox")), seen(Some("Mail — Inbox"))],
            tree(&reads),
        );
        let text = read_window_text(&identity(Some("Mail — Inbox")), &window, collector()).unwrap();
        assert_eq!(text.text, "Inbox\nPrivate message");
        assert_eq!(window.observed.get(), 2);
    }

    #[test]
    fn a_tab_switch_during_the_walk_drops_the_text() {
        let reads = Reads::default();
        // The title matched before the walk and changed by the end of it.
        let window = FakeWindow::new(
            vec![seen(Some("Mail — Inbox")), seen(Some("Bank — Statement"))],
            tree(&reads),
        );
        assert_eq!(
            read_window_text(&identity(Some("Mail — Inbox")), &window, collector()),
            Err(Unread::OtherWindow)
        );
        // A switch before the walk (while the picture encoded) reads nothing.
        let reads = Reads::default();
        let window = FakeWindow::new(vec![seen(Some("Bank — Statement"))], tree(&reads));
        assert_eq!(
            read_window_text(&identity(Some("Mail — Inbox")), &window, collector()),
            Err(Unread::OtherWindow)
        );
        assert!(reads.borrow().is_empty());
        // The after-check failing to read counts as a change.
        let window = FakeWindow::new(vec![seen(Some("Mail — Inbox")), None], tree(&reads));
        assert_eq!(
            read_window_text(&identity(Some("Mail — Inbox")), &window, collector()),
            Err(Unread::OtherWindow)
        );
    }

    #[test]
    fn duplicate_or_absent_titles_drop_the_text() {
        let reads = Reads::default();
        let twin = Some(Observation {
            identity: identity(Some("Untitled")),
            same_title: 1,
        });
        let window = FakeWindow::new(vec![twin.clone(), twin], tree(&reads));
        assert_eq!(
            read_window_text(&identity(Some("Untitled")), &window, collector()),
            Err(Unread::OtherWindow)
        );
        let window = FakeWindow::new(vec![seen(None), seen(None)], tree(&reads));
        assert_eq!(
            read_window_text(&identity(None), &window, collector()),
            Err(Unread::OtherWindow)
        );
        assert!(reads.borrow().is_empty());
    }

    #[test]
    fn the_same_window_means_the_same_process_window_title_and_frame() {
        let captured = identity(Some("Docs"));
        let ok = Observation {
            identity: captured.clone(),
            same_title: 0,
        };
        assert!(same_window(&captured, &ok));
        let mut other = ok.clone();
        other.identity.pid = 8;
        assert!(!same_window(&captured, &other));
        let mut other = ok.clone();
        other.identity.window = 43;
        assert!(!same_window(&captured, &other));
        let mut other = ok.clone();
        other.identity.frame = None;
        assert!(!same_window(&captured, &other));
        let mut other = ok.clone();
        other.identity.frame = Some(Bounds { x: 40.0, ..frame() });
        assert!(!same_window(&captured, &other));
        // The full title, not a 200-character label: two tabs can share a
        // long prefix.
        let long = "x".repeat(300);
        let captured = identity(Some(&format!("{long} one")));
        let mut other = Observation {
            identity: captured.clone(),
            same_title: 0,
        };
        other.identity.title = Some(format!("{long} two"));
        assert!(!same_window(&captured, &other));
    }

    #[test]
    fn titles_are_normalized_but_never_shortened() {
        assert_eq!(
            normalize_title("  Mail \u{200B}—\n Inbox ").as_deref(),
            Some("Mail — Inbox")
        );
        assert_eq!(normalize_title(" \u{202E} "), None);
        assert_eq!(normalize_title(&"y".repeat(500)).unwrap().len(), 500);
    }
}
