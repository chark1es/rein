//! One tab of the computer's own browser, and what can be done to its page
//! (ADR-283).
//!
//! Clicks, keys and drags are the browser's own input, not script events, so
//! a page cannot tell them from a person's hand. What a page's dialog holds up
//! gives way to the dialog: every action ends as soon as one opens.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rein_protocol::{
    BrowserActor, BrowserAppearance, BrowserButton, BrowserDialog, BrowserModifier, BrowserOp,
    BrowserScrollTo, ServerBrowserInput, ServerBrowserStreamEnd, ServerBrowserTab, ThreadId,
};
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};

use super::cdp::{Cdp, CdpError};
use super::keys;
use super::snapshot::{self, Refs};

/// The viewport of a new tab.
pub const FIRST_SIZE: (u32, u32) = (1280, 800);

/// Longest a page may take to load before its opener hears what it has.
const LOAD_WAIT: Duration = Duration::from_secs(20);

/// For a page to open its file picker after a click.
const CHOOSER_WAIT: Duration = Duration::from_secs(3);

/// Longest side of a still, in pixels.
const STILL_SIDE: u32 = 1280;

/// Longest a script may run, in milliseconds.
const SCRIPT_MS: u32 = 5_000;

const PAGE_JS: &str = include_str!("page.js");
const GUARD_JS: &str = include_str!("guard.js");

/// Why something could not be done to a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageError {
    /// The element is gone.
    Stale,
    /// A dialog holds the page.
    Dialog,
    /// The tab closed.
    Gone,
    /// Anything else, in words.
    Failed(String),
}

impl From<CdpError> for PageError {
    fn from(error: CdpError) -> Self {
        match error {
            CdpError::Closed => Self::Gone,
            other => Self::Failed(other.to_string()),
        }
    }
}

/// What a tab is and does now.
#[derive(Clone, Debug)]
pub struct TabState {
    /// The page's address.
    pub url: String,
    /// Its title.
    pub title: String,
    /// Whether it is loading.
    pub loading: bool,
    /// How many documents it has shown.
    pub documents: u64,
    /// The main frame's id.
    pub frame: String,
    /// Who may use it.
    pub control: BrowserActor,
    /// How many times control changed hands. What was made while this stayed
    /// the same was made under one of them alone.
    pub handovers: u64,
    /// Whether the person ever had control: they may have signed in.
    pub person_used: bool,
    /// The viewport.
    pub size: (u32, u32),
    /// The color scheme it was told to use.
    pub appearance: BrowserAppearance,
    /// The dialog it waits on.
    pub dialog: Option<BrowserDialog>,
    /// Why it does not show.
    pub problem: Option<String>,
    /// Whether it is being recorded.
    pub recording: bool,
    /// Set once, when it is over.
    pub ended: Option<ServerBrowserStreamEnd>,
}

/// Something a page asked the browser for, that rein answers instead.
#[derive(Clone, Debug)]
pub enum Signal {
    /// It opened a file picker for this input.
    Chooser {
        /// The input's node.
        node: i64,
        /// Whether it takes several files.
        multiple: bool,
    },
    /// A drag of its own began, with this data.
    Drag(Value),
}

/// The profile a tab belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
}

/// One JPEG still of the viewport.
#[derive(Debug, PartialEq, Eq)]
pub struct Shot(pub Vec<u8>);

/// One tab.
pub struct Tab {
    /// Its id in rein.
    pub id: String,
    /// The thread it is beside.
    pub thread: ThreadId,
    /// Who opened it.
    pub owner: BrowserActor,
    /// Its profile; none for a private tab.
    pub profile: Option<Named>,
    /// The browser's own id for it.
    pub target: String,
    /// The private storage that ends with it.
    pub context: Option<String>,
    cdp: Arc<Cdp>,
    session: String,
    state: watch::Sender<TabState>,
    refs: Mutex<Refs>,
    shots: watch::Sender<Option<Arc<Shot>>>,
    looking: Mutex<usize>,
    signals: broadcast::Sender<Signal>,
    /// One action at a time: two agents' calls, or an agent's and its own
    /// next one, never interleave their keys.
    pub acting: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a new tab is made of.
pub struct NewTab {
    /// Its id in rein.
    pub id: String,
    /// The thread it is beside.
    pub thread: ThreadId,
    /// Who opened it.
    pub owner: BrowserActor,
    /// Its profile.
    pub profile: Option<Named>,
    /// The browser's own id for it.
    pub target: String,
    /// Its private storage.
    pub context: Option<String>,
    /// The session its commands go to.
    pub session: String,
    /// The color scheme it starts with.
    pub appearance: BrowserAppearance,
}

impl Tab {
    /// A tab on `cdp`, before its first page.
    pub fn new(cdp: Arc<Cdp>, new: NewTab) -> Arc<Self> {
        let state = TabState {
            url: "about:blank".into(),
            title: String::new(),
            loading: false,
            documents: 0,
            frame: new.target.clone(),
            control: new.owner,
            handovers: 0,
            person_used: new.owner == BrowserActor::Person,
            size: FIRST_SIZE,
            appearance: new.appearance,
            dialog: None,
            problem: None,
            recording: false,
            ended: None,
        };
        Arc::new(Self {
            id: new.id,
            thread: new.thread,
            owner: new.owner,
            profile: new.profile,
            target: new.target,
            context: new.context,
            cdp,
            session: new.session,
            state: watch::channel(state).0,
            refs: Mutex::default(),
            shots: watch::channel(None).0,
            looking: Mutex::new(0),
            signals: broadcast::channel(8).0,
            acting: tokio::sync::Mutex::default(),
        })
    }

    /// The session its commands go to.
    pub fn session(&self) -> &str {
        &self.session
    }

    /// What it is now.
    pub fn now(&self) -> TabState {
        self.state.borrow().clone()
    }

    /// Changes what it is.
    pub fn change(&self, change: impl FnOnce(&mut TabState)) {
        self.state.send_modify(change);
    }

    /// Gives control to `actor`, who may have it already.
    pub fn hand_to(&self, actor: BrowserActor) {
        self.change(|state| {
            if state.control != actor {
                state.control = actor;
                state.handovers += 1;
            }
            state.person_used |= actor == BrowserActor::Person;
        });
    }

    /// Whether it closed.
    fn over(&self) -> bool {
        self.state.borrow().ended.is_some()
    }

    /// Follows what it is.
    pub fn follow(&self) -> watch::Receiver<TabState> {
        self.state.subscribe()
    }

    /// A new document shows: refs from the last one mean nothing.
    pub fn forget_refs(&self) {
        lock(&self.refs).clear();
    }

    /// The node a snapshot's ref stands for.
    pub fn node(&self, reference: &str) -> Result<i64, PageError> {
        lock(&self.refs).node(reference).ok_or(PageError::Stale)
    }

    /// Tells an action that waits for it what the page asked for.
    pub fn signal(&self, signal: Signal) {
        let _ = self.signals.send(signal);
    }

    /// The tab as the protocol carries it.
    pub fn view(&self) -> ServerBrowserTab {
        let now = self.now();
        ServerBrowserTab {
            id: self.id.clone(),
            thread_id: self.thread.clone(),
            owner: self.owner,
            control: now.control,
            profile: self.profile.as_ref().map(|profile| profile.id.clone()),
            url: now.url,
            title: now.title,
            loading: now.loading,
            width: now.size.0,
            height: now.size.1,
            dialog: now.dialog,
            problem: now.problem,
            recording: now.recording,
        }
    }

    // Stills.

    /// Follows the tab's stills until the guard is dropped.
    pub fn look(self: &Arc<Self>) -> (Looking, watch::Receiver<Option<Arc<Shot>>>) {
        let mut looking = lock(&self.looking);
        *looking += 1;
        if *looking == 1 {
            self.tell(
                "Page.startScreencast",
                json!({
                    "format": "jpeg", "quality": 65, "maxWidth": STILL_SIDE,
                    "maxHeight": STILL_SIDE, "everyNthFrame": 2,
                }),
            );
        }
        (Looking(Arc::clone(self)), self.shots.subscribe())
    }

    /// Whether anybody follows the stills.
    pub fn looked_at(&self) -> bool {
        *lock(&self.looking) > 0
    }

    /// The browser sent a still, and gets the credit for the next.
    pub fn still(&self, jpeg: Vec<u8>, ack: &Value) {
        self.tell("Page.screencastFrameAck", json!({"sessionId": ack}));
        if self.looked_at() {
            self.shots.send_replace(Some(Arc::new(Shot(jpeg))));
        }
    }

    /// Closes the page in the browser, with the private storage it had.
    pub fn shut(&self) {
        self.cdp
            .tell(None, "Target.closeTarget", json!({"targetId": self.target}));
        if let Some(context) = &self.context {
            self.cdp.tell(
                None,
                "Target.disposeBrowserContext",
                json!({"browserContextId": context}),
            );
        }
    }

    // Commands.

    /// Sends a command whose answer nobody needs.
    pub fn tell(&self, method: &str, params: Value) {
        self.cdp.tell(Some(&self.session), method, params);
    }

    /// Sends a command and waits for its answer, or for a dialog to open. A
    /// tab that closed takes none, and an answer that comes as it closes is
    /// not given out.
    async fn act(&self, method: &str, params: Value) -> Result<Value, PageError> {
        if self.over() {
            return Err(PageError::Gone);
        }
        let answer = self.cdp.call(Some(&self.session), method, params);
        let mut state = self.follow();
        let answer = tokio::select! {
            biased;
            answer = answer => answer?,
            held = held_up(&mut state) => return Err(held),
        };
        if self.over() {
            return Err(PageError::Gone);
        }
        Ok(answer)
    }

    /// Sets up a new page before anything loads in it. `resume` lets it start.
    pub async fn prepare(&self, time_zone: Option<&str>) -> Result<(), PageError> {
        let (width, height) = self.now().size;
        let mut waits = vec![
            self.cdp.call(Some(&self.session), "Page.enable", json!({})),
            self.cdp.call(
                Some(&self.session),
                "Fetch.enable",
                json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}),
            ),
        ];
        for (method, params) in [
            (
                "Target.setAutoAttach",
                json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}),
            ),
            (
                "Page.setInterceptFileChooserDialog",
                json!({"enabled": true}),
            ),
            (
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled": true}),
            ),
            (
                "Emulation.setDeviceMetricsOverride",
                json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": false}),
            ),
        ] {
            waits.push(self.cdp.call(Some(&self.session), method, params));
        }
        if let Some(zone) = time_zone {
            waits.push(self.cdp.call(
                Some(&self.session),
                "Emulation.setTimezoneOverride",
                json!({"timezoneId": zone}),
            ));
        }
        self.tell_appearance(self.now().appearance);
        self.tell("Runtime.runIfWaitingForDebugger", json!({}));
        for wait in waits {
            // A tab whose rules are not in force shows nothing.
            wait.await?;
        }
        Ok(())
    }

    /// Loads `url`, which the caller has checked, and waits for the page.
    pub async fn load(&self, url: &str) -> Result<(), PageError> {
        let before = self.now().documents;
        self.change(|state| {
            state.loading = true;
            state.problem = None;
        });
        let answer = match self.act("Page.navigate", json!({"url": url})).await {
            // It still loads: the caller hears what the tab has.
            Err(PageError::Failed(words)) if words == CdpError::TimedOut.to_string() => {
                return Ok(());
            }
            answer => answer?,
        };
        if let Some(error) = answer["errorText"]
            .as_str()
            .filter(|error| !error.is_empty())
        {
            self.change(|state| {
                state.loading = false;
                // A refusal of rein's own already said why.
                if state.problem.is_none() {
                    state.problem = Some(format!("the page did not open ({error})"));
                }
            });
            return Ok(());
        }
        if answer["loaderId"].as_str().is_none() {
            // The same document, at another place in it.
            self.change(|state| state.loading = false);
            return Ok(());
        }
        self.loaded(before).await;
        if self.over() {
            return Err(PageError::Gone);
        }
        Ok(())
    }

    /// Waits until a document after the first `before` ones has loaded, or
    /// something else ends the wait.
    async fn loaded(&self, before: u64) {
        let mut state = self.follow();
        let done = state.wait_for(|state| {
            state.ended.is_some()
                || state.dialog.is_some()
                || state.problem.is_some()
                || (!state.loading && state.documents > before)
        });
        let _ = tokio::time::timeout(LOAD_WAIT, done).await;
    }

    /// Goes back or forward one page. `false` when there is none.
    pub async fn go(&self, back: bool) -> Result<bool, PageError> {
        let history = self.act("Page.getNavigationHistory", json!({})).await?;
        let at = history["currentIndex"].as_u64().unwrap_or(0) as usize;
        let to = if back {
            at.checked_sub(1)
        } else {
            at.checked_add(1)
        };
        let entry = to.and_then(|to| history["entries"].get(to));
        let Some(id) = entry.and_then(|entry| entry["id"].as_i64()) else {
            return Ok(false);
        };
        self.act("Page.navigateToHistoryEntry", json!({"entryId": id}))
            .await?;
        Ok(true)
    }

    /// Loads the page again.
    pub async fn reload(&self) -> Result<(), PageError> {
        self.change(|state| state.problem = None);
        self.act("Page.reload", json!({})).await?;
        Ok(())
    }

    /// The page as text, and whether it goes on.
    pub async fn snapshot(&self) -> Result<(String, bool), PageError> {
        let document = self.now().documents;
        let tree = self.act("Accessibility.getFullAXTree", json!({})).await?;
        let nodes = tree["nodes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let mut refs = lock(&self.refs);
        // A page that loaded meanwhile is not the one this tree is of.
        if self.now().documents != document {
            return Err(PageError::Failed(
                "the page changed while it was read; try again".into(),
            ));
        }
        Ok(snapshot::render(nodes, &mut refs))
    }

    /// The viewport as a base64 JPEG.
    pub async fn screenshot(&self) -> Result<String, PageError> {
        let answer = self
            .act(
                "Page.captureScreenshot",
                json!({"format": "jpeg", "quality": 80}),
            )
            .await?;
        match answer["data"].as_str() {
            Some(data) if !data.is_empty() => Ok(data.to_owned()),
            _ => Err(PageError::Failed("the page could not be captured".into())),
        }
    }

    /// A picture both asked for and answered while control had changed hands
    /// `handovers` times. A still of the screencast cannot say that of itself:
    /// it may have been made well before it arrived.
    pub async fn picture(&self, handovers: u64) -> Option<Arc<Shot>> {
        if self.now().handovers != handovers {
            return None;
        }
        let data = self.screenshot().await.ok()?;
        if self.now().handovers != handovers {
            return None;
        }
        let jpeg = STANDARD.decode(data).ok()?;
        Some(Arc::new(Shot(jpeg)))
    }

    /// Calls `page.js` in a world of rein's own, on `node` if there is one.
    pub async fn run(
        &self,
        what: &str,
        args: Value,
        node: Option<i64>,
    ) -> Result<Value, PageError> {
        let world = self
            .act(
                "Page.createIsolatedWorld",
                json!({"frameId": self.now().frame, "worldName": "rein"}),
            )
            .await?;
        let world = &world["executionContextId"];
        let mut call = json!({
            "functionDeclaration": PAGE_JS,
            "arguments": [{"value": what}, {"value": args}],
            "returnByValue": true,
        });
        match node {
            Some(node) => {
                let found = self
                    .act(
                        "DOM.resolveNode",
                        json!({"backendNodeId": node, "executionContextId": world}),
                    )
                    .await
                    .map_err(stale)?;
                call["objectId"] = found["object"]["objectId"].clone();
            }
            None => call["executionContextId"] = world.clone(),
        }
        let answer = self.act("Runtime.callFunctionOn", call).await?;
        if !answer["exceptionDetails"].is_null() {
            return Err(PageError::Failed("the page did not answer".into()));
        }
        Ok(answer["result"]["value"].clone())
    }

    /// Runs an agent's script, a function body, under the guard. The caller
    /// has checked that this tab may.
    pub async fn evaluate(&self, script: &str) -> Result<Value, PageError> {
        let answer = self
            .act(
                "Runtime.evaluate",
                json!({
                    "expression": format!("({GUARD_JS})(function(){{\n{script}\n}})"),
                    "returnByValue": true, "timeout": SCRIPT_MS, "userGesture": false,
                }),
            )
            .await?;
        if !answer["exceptionDetails"].is_null() {
            return Err(PageError::Failed(
                "the script did not run; check its syntax, and that it ends within 5 seconds"
                    .into(),
            ));
        }
        Ok(answer["result"]["value"].clone())
    }

    // Input.

    /// Scrolls `node` into view and returns the middle of it.
    async fn middle(&self, node: i64) -> Result<(f64, f64), PageError> {
        self.act("DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": node}))
            .await
            .map_err(stale)?;
        let quads = self
            .act("DOM.getContentQuads", json!({"backendNodeId": node}))
            .await
            .map_err(stale)?;
        quads["quads"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(middle_of)
            .ok_or_else(|| PageError::Failed("that element has no place on the page".into()))
    }

    async fn mouse(&self, event: Value) -> Result<(), PageError> {
        self.act("Input.dispatchMouseEvent", event).await?;
        Ok(())
    }

    async fn move_to(&self, (x, y): (f64, f64)) -> Result<(), PageError> {
        self.mouse(json!({"type": "mouseMoved", "x": x, "y": y}))
            .await
    }

    /// One press and release, the `nth` of a quick series.
    async fn press_at(
        &self,
        (x, y): (f64, f64),
        button: BrowserButton,
        nth: u8,
        modifiers: &[BrowserModifier],
    ) -> Result<(), PageError> {
        let (name, bit) = keys::button(button);
        let held = keys::modifier_bits(modifiers);
        for (kind, buttons) in [("mousePressed", bit), ("mouseReleased", 0)] {
            self.mouse(json!({
                "type": kind, "x": x, "y": y, "button": name, "buttons": buttons,
                "clickCount": nth, "modifiers": held,
            }))
            .await?;
        }
        Ok(())
    }

    /// Clicks the middle of `node`.
    pub async fn click(
        &self,
        node: i64,
        button: BrowserButton,
        count: u8,
        modifiers: &[BrowserModifier],
    ) -> Result<(), PageError> {
        let at = self.middle(node).await?;
        self.move_to(at).await?;
        for nth in 1..=count.clamp(1, 3) {
            self.press_at(at, button, nth, modifiers).await?;
        }
        Ok(())
    }

    /// Moves the pointer over `node`.
    pub async fn hover(&self, node: i64) -> Result<(), PageError> {
        let at = self.middle(node).await?;
        self.move_to(at).await
    }

    /// Presses one key.
    pub async fn press(&self, key: &str, modifiers: &[BrowserModifier]) -> Result<(), PageError> {
        let Some(events) = keys::press(key, modifiers) else {
            return Err(PageError::Failed("the browser has no such key".into()));
        };
        for event in events {
            self.act("Input.dispatchKeyEvent", event).await?;
        }
        Ok(())
    }

    /// Focuses `node` for a key press.
    pub async fn focus(&self, node: i64) -> Result<(), PageError> {
        self.act("DOM.focus", json!({"backendNodeId": node}))
            .await
            .map_err(stale)?;
        Ok(())
    }

    /// Replaces a field's text.
    pub async fn fill(&self, node: i64, text: &str) -> Result<Value, PageError> {
        let field = self.run("field", json!({}), Some(node)).await?;
        if field["ok"] != true {
            return Ok(field);
        }
        if !text.is_empty() {
            self.insert(text).await?;
        } else if field["empty"] != true {
            self.press("Backspace", &[]).await?;
        }
        Ok(field)
    }

    async fn insert(&self, text: &str) -> Result<(), PageError> {
        self.act("Input.insertText", json!({"text": text})).await?;
        Ok(())
    }

    /// Drags `from` onto `to`.
    pub async fn drag(&self, from: i64, to: i64) -> Result<(), PageError> {
        // Where it lands is read first: finding it may scroll the page.
        self.middle(to).await?;
        let start = self.middle(from).await?;
        let quads = self
            .act("DOM.getContentQuads", json!({"backendNodeId": to}))
            .await
            .map_err(stale)?;
        let end = quads["quads"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(middle_of)
            .ok_or_else(|| PageError::Failed("there is no place to drop it".into()))?;
        self.drag_between(start, end).await
    }

    async fn drag_between(&self, start: (f64, f64), end: (f64, f64)) -> Result<(), PageError> {
        self.act("Input.setInterceptDrags", json!({"enabled": true}))
            .await?;
        let mut signals = self.signals.subscribe();
        let dragged = self.drag_steps(start, end, &mut signals).await;
        self.tell("Input.setInterceptDrags", json!({"enabled": false}));
        dragged
    }

    async fn drag_steps(
        &self,
        start: (f64, f64),
        end: (f64, f64),
        signals: &mut broadcast::Receiver<Signal>,
    ) -> Result<(), PageError> {
        let held = |kind: &str, (x, y): (f64, f64), buttons: u8| {
            json!({
                "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons,
                "clickCount": 1,
            })
        };
        self.move_to(start).await?;
        self.mouse(held("mousePressed", start, 1)).await?;
        // A page sees a drag as steps, not as a jump.
        for step in 1..=5 {
            let part = f64::from(step) / 5.0;
            let at = (
                start.0 + (end.0 - start.0) * part,
                start.1 + (end.1 - start.1) * part,
            );
            self.mouse(held("mouseMoved", at, 1)).await?;
        }
        // An element with a drag of its own: the browser hands its data over
        // and the drop is made with it.
        let data = loop {
            match signals.try_recv() {
                Ok(Signal::Drag(data)) => break Some(data),
                Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => break None,
            }
        };
        if let Some(data) = data {
            for kind in ["dragEnter", "dragOver", "drop"] {
                self.act(
                    "Input.dispatchDragEvent",
                    json!({"type": kind, "x": end.0, "y": end.1, "data": data}),
                )
                .await?;
            }
        }
        self.mouse(held("mouseReleased", end, 0)).await
    }

    /// Puts files in `node`, or in the input it opens a picker for.
    pub async fn upload(&self, node: i64, files: &[String]) -> Result<(), PageError> {
        let found = self
            .act("DOM.describeNode", json!({"backendNodeId": node}))
            .await
            .map_err(stale)?;
        let (input, multiple) = match file_input(&found["node"]) {
            Some(multiple) => (node, multiple),
            None => {
                let mut signals = self.signals.subscribe();
                self.click(node, BrowserButton::Left, 1, &[]).await?;
                let opened = async {
                    loop {
                        match signals.recv().await {
                            Ok(Signal::Chooser { node, multiple }) => {
                                return Some((node, multiple));
                            }
                            Err(broadcast::error::RecvError::Closed) => return None,
                            _ => {}
                        }
                    }
                };
                tokio::time::timeout(CHOOSER_WAIT, opened)
                    .await
                    .ok()
                    .flatten()
                    .ok_or_else(|| {
                        PageError::Failed(
                            "that element is no file input and opened no file picker".into(),
                        )
                    })?
            }
        };
        if files.len() > 1 && !multiple {
            return Err(PageError::Failed("that input takes one file".into()));
        }
        self.act(
            "DOM.setFileInputFiles",
            json!({"backendNodeId": input, "files": files}),
        )
        .await
        .map_err(stale)?;
        Ok(())
    }

    /// Answers the dialog.
    pub async fn answer(&self, accept: bool, text: Option<&str>) -> Result<(), PageError> {
        let mut params = json!({"accept": accept});
        if let Some(text) = text {
            params["promptText"] = json!(text);
        }
        // Not `act`: the dialog this answers would end the wait.
        self.cdp
            .call(Some(&self.session), "Page.handleJavaScriptDialog", params)
            .await?;
        self.change(|state| state.dialog = None);
        Ok(())
    }

    /// Sets the viewport.
    pub async fn resize(&self, width: u32, height: u32) -> Result<(), PageError> {
        self.act(
            "Emulation.setDeviceMetricsOverride",
            json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": false}),
        )
        .await?;
        self.change(|state| state.size = (width, height));
        Ok(())
    }

    fn tell_appearance(&self, scheme: BrowserAppearance) {
        let value = match scheme {
            BrowserAppearance::System => "",
            BrowserAppearance::Light => "light",
            BrowserAppearance::Dark => "dark",
        };
        self.tell(
            "Emulation.setEmulatedMedia",
            json!({"features": [{"name": "prefers-color-scheme", "value": value}]}),
        );
    }

    /// Sets the color scheme the page is told about.
    pub fn set_appearance(&self, scheme: BrowserAppearance) {
        self.tell_appearance(scheme);
        self.change(|state| state.appearance = scheme);
    }

    /// Does what the person did to the still they see.
    pub async fn person(&self, input: ServerBrowserInput) -> Result<(), PageError> {
        let (width, height) = self.now().size;
        let at = |x: f64, y: f64| -> Result<(f64, f64), PageError> {
            if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
                return Err(PageError::Failed("that point is outside the page".into()));
            }
            Ok((x * f64::from(width), y * f64::from(height)))
        };
        match input {
            ServerBrowserInput::Move { x, y } => self.move_to(at(x, y)?).await,
            ServerBrowserInput::Click {
                x,
                y,
                button,
                count,
                modifiers,
            } => {
                let point = at(x, y)?;
                self.move_to(point).await?;
                self.press_at(point, button, count.clamp(1, 3), &modifiers)
                    .await
            }
            ServerBrowserInput::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
            } => {
                self.drag_between(at(from_x, from_y)?, at(to_x, to_y)?)
                    .await
            }
            ServerBrowserInput::Scroll { x, y, dx, dy } => {
                let (x, y) = at(x, y)?;
                let turn = |by: f64| {
                    if by.is_finite() {
                        by.clamp(-5_000.0, 5_000.0)
                    } else {
                        0.0
                    }
                };
                self.mouse(json!({
                    "type": "mouseWheel", "x": x, "y": y, "deltaX": turn(dx), "deltaY": turn(dy),
                }))
                .await
            }
            ServerBrowserInput::Text { text } => self.insert(&text.0).await,
            ServerBrowserInput::Key { key, modifiers } => self.press(&key.0, &modifiers).await,
        }
    }

    /// `browser_scroll`.
    pub async fn scroll(&self, op: &BrowserOp) -> Result<Value, PageError> {
        let BrowserOp::Scroll {
            element,
            dx,
            dy,
            to,
            direction,
            ..
        } = op
        else {
            return Err(PageError::Failed("not a scroll".into()));
        };
        let node = element.as_deref().map(|e| self.node(e)).transpose()?;
        let to = to.map(|to| match to {
            BrowserScrollTo::Top => "top",
            BrowserScrollTo::Bottom => "bottom",
        });
        let args = json!({"dx": dx, "dy": dy, "to": to, "direction": direction});
        self.run("scroll", args, node).await
    }
}

/// Resolves when a dialog opens or the tab ends.
async fn held_up(state: &mut watch::Receiver<TabState>) -> PageError {
    let gone = match state
        .wait_for(|state| state.dialog.is_some() || state.ended.is_some())
        .await
    {
        Ok(state) => state.ended.is_some(),
        Err(_) => true,
    };
    if gone {
        PageError::Gone
    } else {
        PageError::Dialog
    }
}

/// The browser's refusal of a node: it is gone, or it cannot be used.
fn stale(error: PageError) -> PageError {
    match error {
        PageError::Failed(words)
            if words.contains("No node") || words.contains("Could not find node") =>
        {
            PageError::Stale
        }
        PageError::Failed(words) if words.contains("layout object") => {
            PageError::Failed("that element is not shown".into())
        }
        other => other,
    }
}

/// The middle of a quad, unless it has no area.
fn middle_of(quad: &Value) -> Option<(f64, f64)> {
    let points: Vec<f64> = quad.as_array()?.iter().filter_map(Value::as_f64).collect();
    let points: &[f64; 8] = points.as_slice().try_into().ok()?;
    let (mut x, mut y, mut area) = (0.0, 0.0, 0.0);
    for i in 0..4 {
        let next = (i + 1) % 4;
        x += points[i * 2];
        y += points[i * 2 + 1];
        area += points[i * 2] * points[next * 2 + 1] - points[next * 2] * points[i * 2 + 1];
    }
    (area.abs() / 2.0 >= 0.5).then_some((x / 4.0, y / 4.0))
}

/// Whether a described node is a file input, and if so whether it takes
/// several files.
fn file_input(node: &Value) -> Option<bool> {
    if !node["nodeName"].as_str()?.eq_ignore_ascii_case("input") {
        return None;
    }
    let attributes: Vec<&str> = node["attributes"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let pairs = || attributes.chunks_exact(2);
    pairs()
        .any(|pair| pair[0] == "type" && pair[1].eq_ignore_ascii_case("file"))
        .then(|| pairs().any(|pair| pair[0] == "multiple"))
}

/// Holds the tab's stills coming.
pub struct Looking(Arc<Tab>);

impl Drop for Looking {
    fn drop(&mut self) {
        let mut looking = lock(&self.0.looking);
        *looking = looking.saturating_sub(1);
        if *looking == 0 {
            self.0.tell("Page.stopScreencast", json!({}));
            // Whoever looks next starts with what the page shows then.
            self.0.shots.send_replace(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_middle_of_a_quad_and_none_of_a_flat_one() {
        let quad = json!([10.0, 20.0, 30.0, 20.0, 30.0, 40.0, 10.0, 40.0]);
        assert_eq!(middle_of(&quad), Some((20.0, 30.0)));
        assert_eq!(middle_of(&json!([1, 1, 5, 1, 5, 1, 1, 1])), None);
        assert_eq!(middle_of(&json!([1, 2, 3])), None);
    }

    #[test]
    fn a_file_input_is_told_from_other_fields() {
        let node = |attributes: Value| json!({"nodeName": "INPUT", "attributes": attributes});
        assert_eq!(file_input(&node(json!(["type", "file"]))), Some(false));
        assert_eq!(
            file_input(&node(json!(["multiple", "", "type", "FILE"]))),
            Some(true)
        );
        assert_eq!(
            file_input(&node(json!(["type", "text", "name", "file"]))),
            None
        );
        assert_eq!(
            file_input(&json!({"nodeName": "BUTTON", "attributes": []})),
            None
        );
    }

    #[test]
    fn a_missing_node_reads_as_stale() {
        let failed = |words: &str| stale(PageError::Failed(words.into()));
        assert_eq!(failed("No node with given id found"), PageError::Stale);
        assert_eq!(
            failed("Node does not have a layout object"),
            PageError::Failed("that element is not shown".into())
        );
        assert_eq!(stale(PageError::Dialog), PageError::Dialog);
    }
}
