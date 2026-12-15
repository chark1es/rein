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
//!
//! The walk keeps to its deadline: children are fetched and classified one
//! at a time, as the walk reaches them, and the deadline is checked between
//! native calls, so a long list of slow elements stops the walk when the
//! wait for it ends ([`walk`]). One walk runs at a time per platform
//! ([`OneWalk`]).

// Linux has no app-text reader; macOS and Windows each use their own half.
#![allow(dead_code)]

use std::cell::OnceCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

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

/// The walker's view of one element. Making one asks the OS nothing more;
/// each method below is its own native call or calls, made only when the
/// walk gets there.
///
/// `kind` and `labels` make several calls each and ask `collector` between
/// them whether the walk may go on ([`TextCollector::alive`]); `visible`
/// stops its calls at `deadline`.
pub trait Node: Sized {
    /// Classifies the element (asked once by the walk). A classification
    /// cut short by the deadline is [`Kind::Unknown`].
    fn kind(&self, collector: &mut TextCollector) -> Kind;
    /// Names, titles and descriptions; read only once `kind` allows it.
    fn labels(&self, collector: &mut TextCollector) -> Vec<String>;
    /// A [`Kind::Field`]'s whole value.
    fn value(&self) -> Option<String>;
    /// What a [`Kind::Document`] shows, at most `room` characters, asking
    /// nothing more once `deadline` passed.
    fn visible(&self, room: usize, deadline: Instant) -> Vec<String>;
    /// The first child; None when there is none or it could not be read.
    fn first_child(&self) -> Option<Self>;
    /// The child after `previous`, which is child `index - 1`; None at the
    /// end or when it could not be read.
    fn next_child(&self, previous: &Self, index: usize) -> Option<Self>;
}

/// Walks `node` and what is under it into `collector`, classifying each
/// element before reading it. Each child is fetched and classified only when
/// the walk reaches it, and the deadline is checked before every native
/// call, so nothing is asked of the app once the wait for the text is over.
pub fn walk<N: Node>(node: &N, depth: usize, collector: &mut TextCollector) {
    if !collector.visit() {
        return;
    }
    let kind = node.kind(collector);
    if matches!(kind, Kind::Secure | Kind::Unknown) {
        // Nothing of it, and nothing under it: a secure field's children
        // are its label and its characters.
        return;
    }
    if !collector.alive() {
        return;
    }
    for label in node.labels(collector) {
        collector.push(&label);
    }
    match kind {
        Kind::Document if collector.alive() => {
            for shown in node.visible(collector.room(), collector.deadline()) {
                collector.push(&shown);
            }
        }
        Kind::Field if collector.alive() => {
            if let Some(value) = node.value() {
                collector.push(&value);
            }
        }
        _ => {}
    }
    if depth >= super::text::MAX_DEPTH || !collector.alive() {
        return;
    }
    let mut index = 0;
    let mut child = node.first_child();
    while let Some(current) = child {
        walk(&current, depth + 1, collector);
        if !collector.alive() {
            return;
        }
        index += 1;
        child = node.next_child(&current, index);
    }
}

/// At most one app-text walk at a time, per platform: a capture that comes
/// while the last one's walk is still running (a slow app past its wait)
/// reads no app text rather than start a second walk beside it.
pub struct OneWalk(AtomicBool);

/// The running walk's hold on its [`OneWalk`]; the next may start once it
/// is dropped (the walk ended, however it ended).
pub struct Walking(&'static OneWalk);

impl OneWalk {
    pub const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// The hold for a new walk, or None while another is running.
    pub fn begin(&'static self) -> Option<Walking> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Walking(self))
    }
}

impl Drop for Walking {
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::Release);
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
    /// `AXStringForRange` over `AXVisibleCharacterRange`; asks nothing
    /// more once `deadline` passed.
    fn visible_string(&self, deadline: Instant) -> Option<String>;
    /// Child `index` alone (`AXUIElementCopyAttributeValues` for one value),
    /// never the whole list; None past the end or on a failure.
    fn child(&self, index: usize) -> Option<Self>;
}

/// An [`AxElement`] as the walker sees it, classified once, when the walk
/// first asks.
pub struct Ax<E> {
    element: E,
    classified: OnceCell<(Lookup<String>, Kind)>,
}

impl<E: AxElement> Ax<E> {
    pub fn new(element: E) -> Self {
        Self {
            element,
            classified: OnceCell::new(),
        }
    }

    fn classify(&self, collector: &mut TextCollector) -> (Lookup<String>, Kind) {
        let role = self.element.role();
        // The subrole is asked only once the role is known, and only
        // while the walk may go on.
        let kind = match &role {
            Ok(Some(_)) if collector.alive() => classify_ax(&role, &self.element.subrole()),
            _ => Kind::Unknown,
        };
        (role, kind)
    }
}

impl<E: AxElement> Node for Ax<E> {
    fn kind(&self, collector: &mut TextCollector) -> Kind {
        if let Some((_, kind)) = self.classified.get() {
            return *kind;
        }
        let classified = self.classify(collector);
        self.classified.get_or_init(|| classified).1
    }

    fn labels(&self, collector: &mut TextCollector) -> Vec<String> {
        let mut labels = Vec::new();
        for name in ["AXTitle", "AXDescription"] {
            if !collector.alive() {
                return labels;
            }
            labels.extend(self.element.string(name));
        }
        // Static text has no title: its value is its label, as a UI
        // Automation element's name is.
        let is_static =
            matches!(self.classified.get(), Some((Ok(Some(role)), _)) if role == AX_STATIC_TEXT);
        if is_static && collector.alive() {
            labels.extend(self.element.string("AXValue"));
        }
        labels
    }

    fn value(&self) -> Option<String> {
        self.element.string("AXValue")
    }

    fn visible(&self, _room: usize, deadline: Instant) -> Vec<String> {
        self.element.visible_string(deadline).into_iter().collect()
    }

    fn first_child(&self) -> Option<Self> {
        self.element.child(0).map(Ax::new)
    }

    fn next_child(&self, _previous: &Self, index: usize) -> Option<Self> {
        self.element.child(index).map(Ax::new)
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
    /// TextPattern's visible ranges, at most `room` characters each; asks
    /// nothing more once `deadline` passed.
    fn visible_ranges(&self, room: usize, deadline: Instant) -> Vec<String>;
    /// The first child (`GetFirstChildElement`); None when there is none or
    /// on a failure.
    fn first_child(&self) -> Option<Self>;
    /// The next sibling (`GetNextSiblingElement`); None at the end or on a
    /// failure.
    fn next_sibling(&self) -> Option<Self>;
}

/// A [`UiaElement`] as the walker sees it, classified when the walk asks.
pub struct Uia<E> {
    element: E,
}

impl<E: UiaElement> Uia<E> {
    pub fn new(element: E) -> Self {
        Self { element }
    }
}

impl<E: UiaElement> Node for Uia<E> {
    fn kind(&self, collector: &mut TextCollector) -> Kind {
        // Asked in order and only as far as needed: a password field is not
        // asked anything else, and nothing is asked once the walk is over.
        let password = self.element.is_password();
        if password != Ok(Some(false)) {
            return classify_uia(&password, &Ok(None), &Ok(None));
        }
        if !collector.alive() {
            return Kind::Unknown;
        }
        let document = self.element.has_text_pattern();
        if document != Ok(None) {
            return classify_uia(&password, &document, &Ok(None));
        }
        if !collector.alive() {
            return Kind::Unknown;
        }
        classify_uia(&password, &document, &self.element.control_type())
    }

    fn labels(&self, _collector: &mut TextCollector) -> Vec<String> {
        self.element.name().into_iter().collect()
    }

    fn value(&self) -> Option<String> {
        self.element.value()
    }

    fn visible(&self, room: usize, deadline: Instant) -> Vec<String> {
        self.element.visible_ranges(room, deadline)
    }

    fn first_child(&self) -> Option<Self> {
        self.element.first_child().map(Uia::new)
    }

    fn next_child(&self, previous: &Self, _index: usize) -> Option<Self> {
        previous.element.next_sibling().map(Uia::new)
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

/// How many of the app's other windows bear `title`, from their titles as
/// the OS listed them. None when the list could not be read, or one of its
/// titles could not: an unavailable list is a failed observation, never "no
/// duplicates". With no title there is nothing to compare (and
/// [`same_window`] refuses a window without one).
pub fn same_title_count(title: Option<&str>, others: Lookup<Vec<Lookup<String>>>) -> Option<usize> {
    let Some(title) = title else {
        return Some(0);
    };
    let mut found = 0;
    for other in others.ok()?? {
        if other.ok()?.as_deref().and_then(normalize_title).as_deref() == Some(title) {
            found += 1;
        }
    }
    Some(found)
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
        fn with_child(mut self, child: FakeAx) -> Self {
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
        fn visible_string(&self, _deadline: Instant) -> Option<String> {
            self.read(&self.visible)
        }
        fn child(&self, index: usize) -> Option<Self> {
            self.children.get(index).cloned()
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
            .with_child(
                FakeAx::new(&reads, Err(Failed))
                    .title("Password")
                    .value("hunter2")
                    .with_child(FakeAx::new(&reads, Ok(Some("AXStaticText"))).value("inner")),
            )
            .with_child(FakeAx::new(&reads, Ok(None)).value("no role"));
        assert_eq!(walk_ax(root), "Notes");
        assert_eq!(*reads.borrow(), vec!["Notes".to_owned()]);
    }

    #[test]
    fn a_failed_ax_subrole_lookup_is_not_a_plain_field() {
        let reads = Reads::default();
        let mut field = FakeAx::new(&reads, Ok(Some("AXTextField"))).value("hunter2");
        field.subrole = Err(Failed);
        let root = FakeAx::new(&reads, Ok(Some("AXWindow"))).with_child(field);
        assert_eq!(walk_ax(root), "");
        assert!(reads.borrow().is_empty());
    }

    #[test]
    fn an_ax_secure_field_with_labelled_children_gives_nothing() {
        let reads = Reads::default();
        let mut by_subrole = FakeAx::new(&reads, Ok(Some("AXTextField")))
            .title("Password")
            .value("hunter2")
            .with_child(FakeAx::new(&reads, Ok(Some("AXStaticText"))).value("Password label"));
        by_subrole.subrole = Ok(Some(AX_SECURE.to_owned()));
        let by_role = FakeAx::new(&reads, Ok(Some(AX_SECURE)))
            .title("PIN")
            .with_child(FakeAx::new(&reads, Ok(Some("AXButton"))).title("Show PIN"));
        let root = FakeAx::new(&reads, Ok(Some("AXWindow")))
            .title("Sign in")
            .with_child(by_subrole)
            .with_child(by_role);
        assert_eq!(walk_ax(root), "Sign in");
        assert_eq!(*reads.borrow(), vec!["Sign in".to_owned()]);
    }

    #[test]
    fn ax_whole_values_come_only_from_fields_and_documents_give_what_shows() {
        let reads = Reads::default();
        let mut area = FakeAx::new(&reads, Ok(Some(AX_TEXT_AREA))).value("whole buffer");
        area.visible = Some("shown lines".to_owned());
        let root = FakeAx::new(&reads, Ok(Some("AXWindow")))
            .with_child(FakeAx::new(&reads, Ok(Some("AXTextField"))).value("search"))
            .with_child(FakeAx::new(&reads, Ok(Some("AXSlider"))).value("42"))
            .with_child(FakeAx::new(&reads, Ok(Some("AXStaticText"))).value("Hello"))
            .with_child(area);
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
        /// Its parent's children and its place among them, once fetched.
        siblings: Option<(Rc<Vec<FakeUia>>, usize)>,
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
                siblings: None,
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
        fn with_child(mut self, child: FakeUia) -> Self {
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
        fn visible_ranges(&self, _room: usize, _deadline: Instant) -> Vec<String> {
            self.reads.borrow_mut().extend(self.visible.clone());
            self.visible.clone()
        }
        fn first_child(&self) -> Option<Self> {
            let all = Rc::new(self.children.clone());
            let mut first = all.first()?.clone();
            first.siblings = Some((all, 0));
            Some(first)
        }
        fn next_sibling(&self) -> Option<Self> {
            let (all, at) = self.siblings.as_ref()?;
            let mut next = all.get(at + 1)?.clone();
            next.siblings = Some((all.clone(), at + 1));
            Some(next)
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
        let root = FakeUia::new(&reads, WINDOW).name("Code").with_child(editor);
        assert_eq!(walk_uia(root), "Code");
        assert_eq!(*reads.borrow(), vec!["Code".to_owned()]);
    }

    #[test]
    fn a_uia_password_field_and_its_children_give_nothing() {
        let reads = Reads::default();
        let mut secret = FakeUia::new(&reads, UIA_EDIT)
            .name("Password")
            .value("hunter2")
            .with_child(FakeUia::new(&reads, TEXT).name("Password hint: dog"));
        secret.password = Ok(Some(true));
        let mut unsure = FakeUia::new(&reads, UIA_EDIT)
            .name("PIN")
            .value("1234")
            .with_child(FakeUia::new(&reads, TEXT).name("PIN hint"));
        unsure.password = Err(Failed);
        let root = FakeUia::new(&reads, WINDOW)
            .name("Sign in")
            .with_child(secret)
            .with_child(unsure);
        assert_eq!(walk_uia(root), "Sign in");
        assert_eq!(*reads.borrow(), vec!["Sign in".to_owned()]);
    }

    #[test]
    fn a_failed_uia_control_type_is_not_a_field() {
        let reads = Reads::default();
        let mut odd = FakeUia::new(&reads, UIA_EDIT).name("Odd").value("value");
        odd.control = Err(Failed);
        let root = FakeUia::new(&reads, WINDOW).with_child(odd);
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
            .with_child(
                FakeUia::new(&reads, UIA_EDIT)
                    .name("To")
                    .value("ann@example.com"),
            )
            .with_child(FakeUia::new(&reads, 50_015).name("Volume").value("80"))
            .with_child(document);
        assert_eq!(walk_uia(root), "To\nann@example.com\nVolume\nvisible line");
        assert!(!reads.borrow().contains(&"whole document".to_owned()));
        assert!(!reads.borrow().contains(&"80".to_owned()));
    }

    // -- The deadline -------------------------------------------------------

    /// Every native call a fake reader got, in order.
    type Calls = Rc<RefCell<Vec<String>>>;

    /// A deadline the first child's first call uses up.
    const BUDGET: Duration = Duration::from_millis(30);
    const SLOW: Duration = Duration::from_millis(80);

    /// An AX element that records each call; `slow` sleeps through the
    /// budget on its role lookup.
    #[derive(Clone)]
    struct CountingAx {
        name: String,
        role: &'static str,
        slow: bool,
        children: usize,
        calls: Calls,
    }

    impl CountingAx {
        fn note(&self, call: &str) {
            self.calls
                .borrow_mut()
                .push(format!("{}:{call}", self.name));
        }
    }

    impl AxElement for CountingAx {
        fn role(&self) -> Lookup<String> {
            self.note("role");
            if self.slow {
                std::thread::sleep(SLOW);
            }
            Ok(Some(self.role.to_owned()))
        }
        fn subrole(&self) -> Lookup<String> {
            self.note("subrole");
            Ok(None)
        }
        fn string(&self, attribute: &str) -> Option<String> {
            self.note(attribute);
            Some(format!("{} {attribute}", self.name))
        }
        fn visible_string(&self, _deadline: Instant) -> Option<String> {
            self.note("visible");
            None
        }
        fn child(&self, index: usize) -> Option<Self> {
            self.note(&format!("child {index}"));
            (index < self.children).then(|| CountingAx {
                name: format!("{}.{index}", self.name),
                role: "AXStaticText",
                slow: self.name == "root" && index == 0,
                children: 0,
                calls: self.calls.clone(),
            })
        }
    }

    #[test]
    fn an_ax_walk_asks_nothing_more_once_the_first_child_used_up_the_budget() {
        let calls = Calls::default();
        let root = CountingAx {
            name: "root".to_owned(),
            role: "AXWindow",
            slow: false,
            children: 5_000,
            calls: calls.clone(),
        };
        let mut collector = TextCollector::new(10_000, 10_000, Instant::now() + BUDGET);
        walk(&Ax::new(root), 0, &mut collector);
        let text = collector.finish();
        assert!(text.timed_out);
        let calls = calls.borrow();
        let slow = calls.iter().position(|call| call == "root.0:role").unwrap();
        // Nothing after the call that ran past the deadline: not its subrole
        // or labels, no sibling fetched, none classified.
        assert_eq!(calls.len(), slow + 1, "calls after the deadline: {calls:?}");
        assert_eq!(
            calls.iter().filter(|call| call.contains("child")).count(),
            1
        );
    }

    /// A UI Automation element that records each call; the first child
    /// sleeps through the budget on its password lookup.
    #[derive(Clone)]
    struct CountingUia {
        name: String,
        index: usize,
        slow: bool,
        siblings: usize,
        children: usize,
        calls: Calls,
    }

    impl CountingUia {
        fn note(&self, call: &str) {
            self.calls
                .borrow_mut()
                .push(format!("{}:{call}", self.name));
        }
        fn sibling(&self, index: usize) -> Self {
            CountingUia {
                name: format!("child {index}"),
                index,
                slow: index == 0,
                siblings: self.children.max(self.siblings),
                children: 0,
                calls: self.calls.clone(),
            }
        }
    }

    impl UiaElement for CountingUia {
        fn is_password(&self) -> Lookup<bool> {
            self.note("password");
            if self.slow {
                std::thread::sleep(SLOW);
            }
            Ok(Some(false))
        }
        fn has_text_pattern(&self) -> Lookup<()> {
            self.note("text pattern");
            Ok(None)
        }
        fn control_type(&self) -> Lookup<i32> {
            self.note("control type");
            Ok(Some(TEXT))
        }
        fn name(&self) -> Option<String> {
            self.note("name");
            Some(self.name.clone())
        }
        fn value(&self) -> Option<String> {
            self.note("value");
            None
        }
        fn visible_ranges(&self, _room: usize, _deadline: Instant) -> Vec<String> {
            self.note("visible");
            Vec::new()
        }
        fn first_child(&self) -> Option<Self> {
            self.note("first child");
            (self.children > 0).then(|| self.sibling(0))
        }
        fn next_sibling(&self) -> Option<Self> {
            self.note("next sibling");
            (self.index + 1 < self.siblings).then(|| self.sibling(self.index + 1))
        }
    }

    #[test]
    fn a_uia_walk_asks_nothing_more_once_the_first_child_used_up_the_budget() {
        let calls = Calls::default();
        let root = CountingUia {
            name: "root".to_owned(),
            index: 0,
            slow: false,
            siblings: 1,
            children: 5_000,
            calls: calls.clone(),
        };
        let mut collector = TextCollector::new(10_000, 10_000, Instant::now() + BUDGET);
        walk(&Uia::new(root), 0, &mut collector);
        assert!(collector.finish().timed_out);
        let calls = calls.borrow();
        let slow = calls
            .iter()
            .position(|call| call == "child 0:password")
            .unwrap();
        assert_eq!(calls.len(), slow + 1, "calls after the deadline: {calls:?}");
        assert!(!calls.iter().any(|call| call.contains("next sibling")));
    }

    #[test]
    fn only_one_walk_runs_at_a_time() {
        static ONE: OneWalk = OneWalk::new();
        let first = ONE.begin().expect("the first walk starts");
        // A second capture while the first walk still runs reads no text.
        assert!(ONE.begin().is_none());
        assert!(ONE.begin().is_none());
        drop(first);
        // Once it ended, however it ended, the next one may start.
        let again = ONE.begin();
        assert!(again.is_some());
        drop(again);
        let moved = ONE.begin().unwrap();
        std::thread::spawn(move || drop(moved)).join().unwrap();
        assert!(ONE.begin().is_some());
    }

    #[test]
    fn an_unavailable_window_list_is_a_failed_observation_not_no_duplicates() {
        let title = Some("Mail — Inbox");
        // Read, and no other window bears the title.
        assert_eq!(same_title_count(title, Ok(Some(Vec::new()))), Some(0));
        assert_eq!(
            same_title_count(
                title,
                Ok(Some(vec![Ok(Some("Notes".to_owned())), Ok(None)]))
            ),
            Some(0)
        );
        assert_eq!(
            same_title_count(
                title,
                Ok(Some(vec![Ok(Some(" Mail \u{200B}— Inbox".to_owned()))]))
            ),
            Some(1)
        );
        // Not read: the list failed, is missing, or one title failed.
        assert_eq!(same_title_count(title, Err(Failed)), None);
        assert_eq!(same_title_count(title, Ok(None)), None);
        assert_eq!(
            same_title_count(title, Ok(Some(vec![Ok(None), Err(Failed)]))),
            None
        );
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
            .with_child(FakeUia::new(reads, TEXT).name("Private message"))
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
