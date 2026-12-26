//! An agent's `browser_*` calls on the computer's own browser (ADR-283).
//!
//! [`crate::browser_agent`] has already checked that the tab is one the
//! calling thread's agents opened. The same is checked again here, with the
//! rules a desktop app keeps: nothing but looking while the person has
//! control, and not even that in a profile, where they may be signing in.

use std::sync::Arc;
use std::time::Duration;

use rein_protocol::{
    BrowserActor, BrowserButton, BrowserCallError, BrowserCallResult, BrowserDialog, BrowserFile,
    BrowserOp, BrowserOrientation, BrowserTabStatus, BrowserViewportPreset, MAX_BROWSER_IMAGE,
    MAX_BROWSER_RECORDING_SECS, ThreadId,
};
use serde_json::{Value, json};

use super::tab::{FIRST_SIZE, PageError, Tab, TabState};
use super::{ServerBrowserService, ServerBrowserStreamEnd, Trouble};

/// How often a wait looks at the page.
const LOOK_AGAIN: Duration = Duration::from_millis(150);

/// For the page to take in what was done to it: a navigation or a dialog a
/// click leads to shows in the answer.
const SETTLE: Duration = Duration::from_millis(120);

/// A success, filled in as it goes.
#[derive(Default)]
struct Answer {
    tab: Option<String>,
    url: Option<String>,
    title: Option<String>,
    text: Option<String>,
    image: Option<String>,
    note: Option<String>,
    dialog: Option<BrowserDialog>,
    status: Option<BrowserTabStatus>,
    file: Option<BrowserFile>,
}

impl From<Answer> for BrowserCallResult {
    fn from(answer: Answer) -> Self {
        Self::Ok {
            tab: answer.tab,
            url: answer.url,
            title: answer.title.filter(|title| !title.is_empty()),
            text: answer.text,
            image_type: answer.image.is_some().then(|| "image/jpeg".to_owned()),
            image: answer.image,
            note: answer.note,
            dialog: answer.dialog.map(Box::new),
            status: answer.status.map(Box::new),
            file: answer.file.map(Box::new),
        }
    }
}

/// A refusal, on its way out of [`answer`].
struct Refused(BrowserCallError, String);

impl From<Trouble> for Refused {
    fn from(trouble: Trouble) -> Self {
        let code = match &trouble {
            Trouble::NoTab | Trouble::Page(PageError::Gone) => BrowserCallError::NoTab,
            Trouble::AgentHasControl => BrowserCallError::PersonHasControl,
            Trouble::Refused(_) => BrowserCallError::Refused,
            Trouble::Page(PageError::Stale) => BrowserCallError::StaleElement,
            Trouble::Page(PageError::Dialog) => BrowserCallError::DialogOpen,
            _ => BrowserCallError::Failed,
        };
        let words = match code {
            BrowserCallError::NoTab | BrowserCallError::StaleElement => String::new(),
            _ => trouble.words(),
        };
        Self(code, words)
    }
}

impl From<PageError> for Refused {
    fn from(error: PageError) -> Self {
        Trouble::Page(error).into()
    }
}

fn failed(words: impl Into<String>) -> Refused {
    Refused(BrowserCallError::Failed, words.into())
}

/// Answers one call to whoever waits for it.
pub(super) async fn serve(
    service: &Arc<ServerBrowserService>,
    call_id: u64,
    thread: &ThreadId,
    op: BrowserOp,
) {
    let opens = op.tab().is_none();
    let result = match answer(service, thread, op).await {
        Ok(answer) => answer.into(),
        Err(Refused(code, message)) => BrowserCallResult::Err { code, message },
    };
    let opened = match &result {
        BrowserCallResult::Ok { tab: Some(tab), .. } if opens => Some(tab.clone()),
        _ => None,
    };
    // Nobody waits any more: the agent never got this tab, so it closes.
    if !service.agents.reply(service.connection, call_id, result)
        && let Some(tab) = opened
    {
        service.close_where(ServerBrowserStreamEnd::TabClosed, |held| held.id == tab);
    }
}

/// Whether the agent may do `op` while the tab is as `now` says.
fn may(op: &BrowserOp, now: &TabState, in_profile: bool) -> Result<(), Refused> {
    if now.control == BrowserActor::Person {
        let allowed = match op {
            BrowserOp::Status { .. } | BrowserOp::Close { .. } => true,
            // Looking on is fine in a tab that is nobody's account.
            BrowserOp::Snapshot { .. }
            | BrowserOp::Screenshot { .. }
            | BrowserOp::Wait { .. }
            | BrowserOp::WaitFor { .. } => !in_profile,
            // The video so far has nothing of the person's in it.
            BrowserOp::RecordStop { .. } => true,
            _ => false,
        };
        if !allowed {
            return Err(Refused(BrowserCallError::PersonHasControl, String::new()));
        }
    }
    if let Some(dialog) = &now.dialog
        && !matches!(
            op,
            BrowserOp::Status { .. }
                | BrowserOp::Dialog { .. }
                | BrowserOp::Close { .. }
                | BrowserOp::RecordStop { .. }
        )
    {
        return Err(Refused(
            BrowserCallError::DialogOpen,
            format!("{:?}", dialog.message),
        ));
    }
    Ok(())
}

/// The agent's own tab, if it may do `op` in it now.
fn own(
    service: &ServerBrowserService,
    thread: &ThreadId,
    op: &BrowserOp,
) -> Result<Arc<Tab>, Refused> {
    let tab = service.tab(op.tab().unwrap_or_default())?;
    if tab.owner != BrowserActor::Agent || tab.thread != *thread {
        return Err(Trouble::NoTab.into());
    }
    may(op, &tab.now(), tab.profile.is_some())?;
    Ok(tab)
}

/// Whether what was read of `tab` may be given out: control had changed hands
/// `handovers` times when the reading began. In a profile the person may have
/// signed in since, even if they already gave the tab back.
fn may_tell(
    service: &ServerBrowserService,
    thread: &ThreadId,
    op: &BrowserOp,
    tab: &Tab,
    handovers: u64,
) -> Result<(), Refused> {
    own(service, thread, op)?;
    if tab.profile.is_some() && tab.now().handovers != handovers {
        return Err(Refused(BrowserCallError::PersonHasControl, String::new()));
    }
    Ok(())
}

/// Whether even the address is the person's: they may be signing in.
fn hidden(tab: &Tab, now: &TabState) -> bool {
    tab.profile.is_some() && now.control == BrowserActor::Person
}

/// Where the tab is and its title, with a dialog it may have opened. The
/// person may have taken it while the agent's action ended.
fn landed(tab: &Tab, note: Option<String>) -> Answer {
    let now = tab.now();
    let shown = !hidden(tab, &now);
    Answer {
        tab: Some(tab.id.clone()),
        url: shown.then_some(now.url),
        title: shown.then_some(now.title),
        note,
        dialog: now.dialog.filter(|_| shown),
        ..Answer::default()
    }
}

/// [`landed`], without the title.
fn acted(tab: &Tab, note: Option<String>) -> Answer {
    Answer {
        title: None,
        ..landed(tab, note)
    }
}

/// An action's end. A dialog it opened is part of the answer, not a failure.
async fn done(tab: &Tab, result: Result<Option<String>, PageError>) -> Result<Answer, Refused> {
    let note = match result {
        Ok(note) => note,
        Err(PageError::Dialog) => None,
        Err(error) => return Err(error.into()),
    };
    tokio::time::sleep(SETTLE).await;
    Ok(acted(tab, note))
}

/// What `page.js` or `guard.js` says it could not do, in words.
fn page_words(answer: &Value) -> String {
    let words = match answer["error"].as_str().unwrap_or_default() {
        "file_input" => "that is a file input; use browser_upload",
        "disabled" => "that element is disabled",
        "not_editable" => "that element takes no text",
        "not_select" => "that element is not a native dropdown; click it and its options instead",
        "one_option" => "that dropdown takes one option",
        "no_option" => {
            return format!(
                "no option {}; it has {}",
                answer["missing"], answer["options"]
            );
        }
        "bad_selector" => "that is not a CSS selector the page understands",
        "promise" => "the script answered with a promise; it must finish at once",
        "not_guarded" => {
            "this page's cookies and storage cannot be kept from a script, so none runs"
        }
        "threw" => {
            let message = answer["message"].as_str().unwrap_or_default();
            return format!("the script threw: {message}");
        }
        _ => "the page did not answer",
    };
    words.to_owned()
}

fn checked(answer: Value) -> Result<Value, Refused> {
    if answer["ok"] == true {
        Ok(answer)
    } else {
        Err(failed(page_words(&answer)))
    }
}

fn preset_size(preset: BrowserViewportPreset) -> (u32, u32) {
    match preset {
        // There is no panel to fill here: the size a tab starts with.
        BrowserViewportPreset::Fill => FIRST_SIZE,
        BrowserViewportPreset::Phone => (390, 844),
        BrowserViewportPreset::Tablet => (820, 1180),
        BrowserViewportPreset::Desktop => (1440, 900),
    }
}

fn preset_of(size: (u32, u32)) -> Option<BrowserViewportPreset> {
    [
        BrowserViewportPreset::Fill,
        BrowserViewportPreset::Phone,
        BrowserViewportPreset::Tablet,
        BrowserViewportPreset::Desktop,
    ]
    .into_iter()
    .find(|preset| preset_size(*preset) == size)
}

/// The size a resize asks for, from the size the tab has.
fn resized(
    now: (u32, u32),
    preset: Option<BrowserViewportPreset>,
    orientation: Option<BrowserOrientation>,
    custom: Option<(u32, u32)>,
) -> (u32, u32) {
    let (width, height) = custom.unwrap_or_else(|| preset.map_or(now, preset_size));
    let (short, long) = (width.min(height), width.max(height));
    match orientation {
        Some(BrowserOrientation::Portrait) => (short, long),
        Some(BrowserOrientation::Landscape) => (long, short),
        None => (width, height),
    }
}

async fn open(
    service: &Arc<ServerBrowserService>,
    thread: &ThreadId,
    profile: Option<&str>,
    url: &str,
) -> Result<Answer, Refused> {
    let (tab, url) = service
        .open(thread, BrowserActor::Agent, profile, Some(url))
        .await?;
    let loaded = tab.load(url.as_deref().unwrap_or("about:blank")).await;
    let now = tab.now();
    let trouble = match loaded {
        Ok(()) | Err(PageError::Dialog) => now.problem.map(failed),
        Err(error) => Some(error.into()),
    };
    // A page that did not open leaves nothing behind.
    if let Some(trouble) = trouble {
        service.close_where(ServerBrowserStreamEnd::TabClosed, |held| held.id == tab.id);
        return Err(trouble);
    }
    let mut answer = landed(&tab, None);
    answer.note = Some(match &tab.profile {
        Some(profile) => format!(
            "in the browser on this computer, profile {:?}: sites the person signed in to there know them, so act only as they asked",
            profile.name
        ),
        None => "in the browser on this computer, in a private tab".to_owned(),
    });
    Ok(answer)
}

async fn wait(
    service: &ServerBrowserService,
    thread: &ThreadId,
    op: &BrowserOp,
) -> Result<Answer, Refused> {
    // `wait_for` is the short form: text alone, whatever its case.
    let short = matches!(op, BrowserOp::WaitFor { .. });
    let (selector, text, url, gone, timeout_ms) = match op {
        BrowserOp::Wait {
            selector,
            text,
            url,
            gone,
            timeout_ms,
            ..
        } => (
            selector.as_deref(),
            text.as_deref(),
            url.as_deref(),
            *gone,
            *timeout_ms,
        ),
        BrowserOp::WaitFor {
            text,
            gone,
            timeout_ms,
            ..
        } => (None, Some(text.as_str()), None, *gone, *timeout_ms),
        _ => return Err(failed("not a wait")),
    };
    let until = tokio::time::Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    let args = json!({"selector": selector, "text": text, "any_case": short});
    let looks = selector.is_some() || text.is_some();
    loop {
        // Asked again each time: it may be closed or taken over meanwhile.
        let tab = own(service, thread, op)?;
        let handovers = tab.now().handovers;
        let there = url.is_none_or(|part| tab.now().url.contains(part));
        let holds = if looks {
            match tab.run("check", args.clone(), None).await {
                Ok(answer) if answer["error"].is_string() => {
                    return Err(failed(page_words(&answer)));
                }
                // A page still loading shows nothing yet, which is not "gone".
                Ok(answer) => answer["met"] == !gone && !(short && gone && tab.now().loading),
                // Between two documents nothing answers yet.
                Err(PageError::Failed(_)) => false,
                Err(error) => return Err(error.into()),
            }
        } else {
            true
        };
        if there && holds {
            may_tell(service, thread, op, &tab, handovers)?;
            return Ok(acted(&tab, Some("the condition holds".into())));
        }
        if tokio::time::Instant::now() >= until {
            may_tell(service, thread, op, &tab, handovers)?;
            return Err(Refused(
                BrowserCallError::TimedOut,
                format!("after {timeout_ms} ms at {}", tab.now().url),
            ));
        }
        tokio::time::sleep(LOOK_AGAIN).await;
    }
}

fn status(service: &ServerBrowserService, tab: &Tab) -> Answer {
    let now = tab.now();
    let hidden = hidden(tab, &now);
    let status = BrowserTabStatus {
        owner: tab.owner,
        control: now.control,
        loading: now.loading,
        preset: preset_of(now.size),
        width: Some(now.size.0),
        height: Some(now.size.1),
        appearance: now.appearance,
        dialog: now.dialog.filter(|_| !hidden),
        problem: now.problem,
        profile: match &tab.profile {
            Some(profile) => profile.name.clone(),
            None => "private".into(),
        },
        scripts: service.agents.scripts() && tab.profile.is_none() && !now.person_used,
        recording: now.recording,
    };
    Answer {
        tab: Some(tab.id.clone()),
        url: (!hidden).then_some(now.url),
        title: (!hidden).then_some(now.title),
        status: Some(status),
        ..Answer::default()
    }
}

/// Does what one call asks.
async fn answer(
    service: &Arc<ServerBrowserService>,
    thread: &ThreadId,
    op: BrowserOp,
) -> Result<Answer, Refused> {
    match &op {
        BrowserOp::Open { url } => return open(service, thread, None, url).await,
        BrowserOp::OpenProfile { url, profile } => {
            return open(service, thread, Some(profile), url).await;
        }
        BrowserOp::Wait { .. } | BrowserOp::WaitFor { .. } => {
            return wait(service, thread, &op).await;
        }
        // These never wait for an action under way.
        BrowserOp::Status { .. } => {
            let tab = own(service, thread, &op)?;
            return Ok(status(service, &tab));
        }
        BrowserOp::Close { .. } => {
            let tab = own(service, thread, &op)?;
            service.close_where(ServerBrowserStreamEnd::TabClosed, |held| held.id == tab.id);
            return Ok(Answer {
                tab: Some(tab.id.clone()),
                ..Answer::default()
            });
        }
        BrowserOp::Dialog { accept, text, .. } => {
            let tab = own(service, thread, &op)?;
            if tab.now().dialog.is_none() {
                return Err(failed("the page has no dialog open"));
            }
            tab.answer(*accept, text.as_deref()).await?;
            let note = if *accept { "accepted" } else { "cancelled" };
            return done(&tab, Ok(Some(note.into()))).await;
        }
        _ => {}
    }
    let tab = own(service, thread, &op)?;
    let _turn = tab.acting.lock().await;
    // The person may have taken it while this waited its turn.
    own(service, thread, &op)?;
    let handovers = tab.now().handovers;
    match &op {
        BrowserOp::Navigate { url, .. } => {
            let url = service.address(url, thread, tab.owner).await;
            tab.load(&url.map_err(Trouble::from)?).await?;
            let now = tab.now();
            if let Some(problem) = now.problem {
                return Err(failed(problem));
            }
            Ok(landed(&tab, None))
        }
        BrowserOp::Snapshot { .. } => {
            let (mut text, more) = tab.snapshot().await?;
            if more {
                text.push_str("\n- (the page goes on)");
            }
            may_tell(service, thread, &op, &tab, handovers)?;
            let mut answer = landed(&tab, None);
            answer.text = Some(text);
            Ok(answer)
        }
        BrowserOp::Screenshot { .. } => {
            let image = tab.screenshot().await?;
            // The person took over while it was made: it may show their
            // sign-in.
            may_tell(service, thread, &op, &tab, handovers)?;
            if image.len() > MAX_BROWSER_IMAGE {
                return Err(failed("the picture is too large; use a smaller viewport"));
            }
            Ok(Answer {
                image: Some(image),
                ..Answer::default()
            })
        }
        BrowserOp::Click {
            element,
            button,
            count,
            modifiers,
            ..
        } => {
            let node = tab.node(element)?;
            let button = button.unwrap_or(BrowserButton::Left);
            let clicked = tab.click(node, button, count.unwrap_or(1), modifiers).await;
            done(&tab, clicked.map(|()| None)).await
        }
        BrowserOp::Type {
            element,
            text,
            submit,
            ..
        } => {
            let node = tab.node(element)?;
            let filled = match tab.fill(node, text).await {
                // A dropdown takes the option its text names.
                Ok(answer) if answer["error"] == "is_select" => {
                    let option = json!({"values": [text]});
                    let chosen = tab.run("select", option, Some(node)).await;
                    if *submit && chosen.as_ref().is_ok_and(|answer| answer["ok"] == true) {
                        tab.focus(node).await?;
                    }
                    chosen
                }
                filled => filled,
            };
            match filled {
                Ok(answer) => checked(answer)?,
                Err(error) => return done(&tab, Err(error)).await,
            };
            let sent = if *submit {
                tab.press("Enter", &[]).await
            } else {
                Ok(())
            };
            done(&tab, sent.map(|()| None)).await
        }
        BrowserOp::Press {
            element,
            key,
            modifiers,
            ..
        } => {
            if let Some(element) = element {
                tab.focus(tab.node(element)?).await?;
            }
            let pressed = tab.press(key, modifiers).await;
            done(&tab, pressed.map(|()| None)).await
        }
        BrowserOp::Hover { element, .. } => {
            let hovered = tab.hover(tab.node(element)?).await;
            done(&tab, hovered.map(|()| None)).await
        }
        BrowserOp::Drag { from, to, .. } => {
            let dragged = tab.drag(tab.node(from)?, tab.node(to)?).await;
            done(&tab, dragged.map(|()| None)).await
        }
        BrowserOp::Select {
            element, values, ..
        } => {
            let node = tab.node(element)?;
            let chosen = tab
                .run("select", json!({"values": values}), Some(node))
                .await;
            let note = match chosen {
                Ok(answer) => Ok(Some(format!("chosen: {}", checked(answer)?["selected"]))),
                Err(error) => Err(error),
            };
            done(&tab, note).await
        }
        BrowserOp::Scroll { .. } => {
            let answer = checked(tab.scroll(&op).await?)?;
            let mut note = format!("scrolled to {} of {} down", answer["y"], answer["maxY"]);
            if !answer["x"].is_null() {
                note.push_str(&format!(", {} of {} across", answer["x"], answer["maxX"]));
            }
            done(&tab, Ok(Some(note))).await
        }
        BrowserOp::Upload { element, files, .. } => {
            let node = tab.node(element)?;
            let paths = service.stage(&tab, files).await?;
            let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
            let uploaded = tab.upload(node, &paths).await;
            let note = format!("uploaded: {}", names.join(", "));
            done(&tab, uploaded.map(|()| Some(note))).await
        }
        BrowserOp::Resize {
            preset,
            orientation,
            width,
            height,
            ..
        } => {
            let (width, height) =
                resized(tab.now().size, *preset, *orientation, width.zip(*height));
            let sized = tab.resize(width, height).await;
            let note = format!("the page is now {width} × {height}");
            done(&tab, sized.map(|()| Some(note))).await
        }
        BrowserOp::Appearance { scheme, .. } => {
            tab.set_appearance(*scheme);
            done(&tab, Ok(None)).await
        }
        BrowserOp::Evaluate { script, .. } => {
            let not_allowed =
                |words: &str| Err(Refused(BrowserCallError::NotAllowed, words.into()));
            if !service.agents.scripts() {
                return not_allowed("the computer does not permit scripts");
            }
            if tab.profile.is_some() {
                return not_allowed("scripts run in private tabs only; open one without a profile");
            }
            if tab.now().person_used {
                return not_allowed("the person has used this tab; open a new one for scripts");
            }
            let answer = match tab.evaluate(script).await {
                Ok(answer) => checked(answer)?,
                Err(error) => return done(&tab, Err(error)).await,
            };
            let mut text = answer["text"].as_str().unwrap_or_default().to_owned();
            if answer["truncated"] == true {
                text.push_str("\n(cut)");
            }
            let mut result = acted(&tab, None);
            result.text = Some(text);
            Ok(result)
        }
        BrowserOp::RecordStart { .. } => {
            service.record(&tab).await.map_err(failed)?;
            Ok(acted(
                &tab,
                Some(format!(
                    "recording; stop it with browser_record_stop. It ends by itself after {} minutes",
                    MAX_BROWSER_RECORDING_SECS / 60
                )),
            ))
        }
        BrowserOp::RecordStop { .. } => {
            let (file, seconds) = service.recorded(&tab).await.map_err(failed)?;
            Ok(Answer {
                tab: Some(tab.id.clone()),
                note: Some(format!("recorded {seconds} seconds")),
                file: Some(file),
                ..Answer::default()
            })
        }
        BrowserOp::Open { .. }
        | BrowserOp::OpenProfile { .. }
        | BrowserOp::Wait { .. }
        | BrowserOp::WaitFor { .. }
        | BrowserOp::Status { .. }
        | BrowserOp::Close { .. }
        | BrowserOp::Dialog { .. } => Err(failed("answered above")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::{BrowserAppearance, BrowserDialogKind};

    fn state(control: BrowserActor) -> TabState {
        TabState {
            url: "https://example.com/?code=1".into(),
            title: "Sign in".into(),
            loading: false,
            documents: 1,
            frame: "f".into(),
            control,
            handovers: 0,
            person_used: control == BrowserActor::Person,
            size: FIRST_SIZE,
            appearance: BrowserAppearance::System,
            dialog: None,
            problem: None,
            recording: false,
            ended: None,
        }
    }

    fn click() -> BrowserOp {
        BrowserOp::Click {
            tab: "t".into(),
            element: "e1".into(),
            button: None,
            count: None,
            modifiers: Vec::new(),
        }
    }

    /// While a person signs in to a profile an agent gets no look at it; in
    /// a private tab it may look, as in the desktop app, but not act.
    #[test]
    fn while_the_person_has_control_an_agent_does_not_act_nor_watch_a_sign_in() {
        let persons = state(BrowserActor::Person);
        let shot = BrowserOp::Screenshot { tab: "t".into() };
        let read = BrowserOp::Snapshot { tab: "t".into() };
        for op in [&shot, &read] {
            assert!(may(op, &persons, false).is_ok());
            assert!(matches!(
                may(op, &persons, true),
                Err(Refused(BrowserCallError::PersonHasControl, _))
            ));
            assert!(may(op, &state(BrowserActor::Agent), true).is_ok());
        }
        for in_profile in [false, true] {
            assert!(may(&click(), &persons, in_profile).is_err());
            assert!(may(&BrowserOp::Close { tab: "t".into() }, &persons, in_profile).is_ok());
            assert!(
                may(
                    &BrowserOp::RecordStart { tab: "t".into() },
                    &persons,
                    in_profile
                )
                .is_err()
            );
        }
    }

    #[test]
    fn a_dialog_stops_everything_but_its_answer() {
        let mut held = state(BrowserActor::Agent);
        held.dialog = Some(BrowserDialog {
            kind: BrowserDialogKind::Confirm,
            message: "Sure?".into(),
            default_text: None,
        });
        assert!(matches!(
            may(&click(), &held, false),
            Err(Refused(BrowserCallError::DialogOpen, words)) if words.contains("Sure?")
        ));
        let answer = BrowserOp::Dialog {
            tab: "t".into(),
            accept: true,
            text: None,
        };
        assert!(may(&answer, &held, false).is_ok());
    }

    #[test]
    fn sizes_turn_and_presets_are_named() {
        use BrowserOrientation::{Landscape, Portrait};
        use BrowserViewportPreset::Phone;
        assert_eq!(resized(FIRST_SIZE, Some(Phone), None, None), (390, 844));
        assert_eq!(
            resized(FIRST_SIZE, Some(Phone), Some(Landscape), None),
            (844, 390)
        );
        assert_eq!(resized(FIRST_SIZE, None, Some(Portrait), None), (800, 1280));
        assert_eq!(
            resized(FIRST_SIZE, None, None, Some((500, 300))),
            (500, 300)
        );
        assert_eq!(preset_of((390, 844)), Some(Phone));
        assert_eq!(preset_of((391, 844)), None);
    }

    #[test]
    fn a_page_s_refusal_reads_as_words() {
        let words = page_words(&json!({
            "error": "no_option", "missing": "XL", "options": ["S", "M"]
        }));
        assert_eq!(words, "no option \"XL\"; it has [\"S\",\"M\"]");
        assert!(checked(json!({"ok": true})).is_ok());
        assert!(checked(Value::Null).is_err());
    }
}
