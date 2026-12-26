//! Asking before a quit stops running agents (ADR-261).
//!
//! Quitting stops the daemon this shell started and every agent it runs, and
//! ⌘Q sits beside ⌘W, which only puts the window away. So a quit a person
//! asks for (⌘Q, Ctrl+Q, the tray's Quit, Settings) first reads how many
//! turns run. None, or no answer in time: it quits at once, as before.
//! Otherwise the view asks, and:
//!
//! - **Keep running** puts the window where closing it does;
//! - asking to quit again while the question is open quits: a person who
//!   means it needs no mouse. A held key repeats and is not asking again;
//! - a page that does not show the question in time (it crashed, or has not
//!   loaded) cannot hold the quit: rein quits.
//!
//! Nothing else asks: a system logout, a restart into an update and the
//! updater's own exits do not come through here. Neither does a daemon this
//! shell did not start, which goes on without it.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::daemon::DaemonState;
use crate::diagnostics;
use crate::lifecycle::Quitting;

/// The view's event that asks the question.
pub const EVENT_QUIT_QUESTION: &str = "rein://quit-question";

/// How long the daemon may take to say how many turns run.
const TURNS_TIMEOUT: Duration = Duration::from_millis(300);

/// How long the view may take to show the question.
const SHOW_TIMEOUT: Duration = Duration::from_secs(3);

/// Requests closer together than this are one held key: longer than the
/// usual delay before a key starts to repeat.
const REPEAT_GAP: Duration = Duration::from_millis(700);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// No quit is being asked about.
    #[default]
    Idle,
    /// Reading how many turns run.
    Checking,
    /// The view was asked; `shown` once it said the question is on screen.
    Asking { shown: bool },
    /// It quits.
    Decided,
}

/// What a request to quit does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Read the running turns, then [`QuitPrompt::on_turns`].
    Check,
    /// Quit now.
    Quit,
    /// Nothing: a held key, or the check is still running.
    Ignore,
}

/// The view's answer to the question.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    /// The question is on screen.
    Shown,
    /// Keep running, and put the window away.
    Keep,
    /// The question was dismissed: nothing changes.
    Cancel,
    Quit,
}

#[derive(Default)]
struct Inner {
    phase: Phase,
    last_request: Option<Instant>,
}

/// Where the question stands; one at a time.
#[derive(Default)]
pub struct QuitPrompt(Mutex<Inner>);

impl QuitPrompt {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A person asked to quit at `now`.
    pub fn on_request(&self, now: Instant) -> Step {
        let mut inner = self.lock();
        let held = inner
            .last_request
            .replace(now)
            .is_some_and(|last| now.saturating_duration_since(last) < REPEAT_GAP);
        match inner.phase {
            Phase::Idle => {
                inner.phase = Phase::Checking;
                Step::Check
            }
            Phase::Asking { .. } if !held => {
                inner.phase = Phase::Decided;
                Step::Quit
            }
            Phase::Checking | Phase::Asking { .. } => Step::Ignore,
            Phase::Decided => Step::Quit,
        }
    }

    /// The check found `turns` running. Whether to ask; otherwise it quits.
    pub fn on_turns(&self, turns: u64) -> bool {
        let mut inner = self.lock();
        let ask = turns > 0;
        inner.phase = if ask {
            Phase::Asking { shown: false }
        } else {
            Phase::Decided
        };
        ask
    }

    /// The time to show the question is up. Whether it never showed, so the
    /// app quits.
    pub fn on_show_timeout(&self) -> bool {
        let mut inner = self.lock();
        let unseen = inner.phase == Phase::Asking { shown: false };
        if unseen {
            inner.phase = Phase::Decided;
        }
        unseen
    }

    /// The view answered. Whether the answer counts: only while the question
    /// is open.
    pub fn on_answer(&self, answer: Answer) -> bool {
        let mut inner = self.lock();
        if !matches!(inner.phase, Phase::Asking { .. }) {
            return false;
        }
        inner.phase = match answer {
            Answer::Shown => Phase::Asking { shown: true },
            Answer::Keep | Answer::Cancel => Phase::Idle,
            Answer::Quit => Phase::Decided,
        };
        true
    }
}

/// What the view's question says.
#[derive(Clone, Copy, Debug, Serialize)]
struct QuitQuestion {
    turns: u64,
}

/// A person asked to quit: quits, or asks first when agents run.
pub fn request(app: &AppHandle) {
    // A quit under way or an update's handoff has its own rules.
    if app.state::<Quitting>().is_set() {
        app.exit(0);
        return;
    }
    match app.state::<QuitPrompt>().on_request(Instant::now()) {
        Step::Ignore => {}
        Step::Quit => app.exit(0),
        Step::Check => {
            // Off the main thread: the daemon can take a moment to answer.
            let handle = app.clone();
            let spawned = std::thread::Builder::new()
                .name("rein-quit-check".to_owned())
                .spawn(move || check(&handle));
            if spawned.is_err() {
                app.state::<QuitPrompt>().on_turns(0);
                app.exit(0);
            }
        }
    }
}

fn check(app: &AppHandle) {
    let turns = app.state::<DaemonState>().sidecar_turns(TURNS_TIMEOUT);
    let prompt = app.state::<QuitPrompt>();
    if !prompt.on_turns(turns) {
        app.exit(0);
        return;
    }
    diagnostics::info(&format!("asking before quitting: {turns} turn(s) run"));
    crate::tray::show_main(app);
    let asked = app.emit_to(
        tauri::EventTarget::webview(crate::main_view::MAIN),
        EVENT_QUIT_QUESTION,
        QuitQuestion { turns },
    );
    if asked.is_ok() {
        std::thread::sleep(SHOW_TIMEOUT);
    }
    if prompt.on_show_timeout() {
        diagnostics::warn("the window did not ask about running agents; quitting");
        app.exit(0);
    }
}

/// The view's answer to `rein://quit-question`.
#[tauri::command]
pub fn shell_quit_answer(app: AppHandle, answer: Answer) {
    if !app.state::<QuitPrompt>().on_answer(answer) {
        return;
    }
    match answer {
        Answer::Shown | Answer::Cancel => {}
        // The close button's own way: the tray, the Dock or the taskbar.
        Answer::Keep => {
            if let Some(window) = crate::main_view::window(&app) {
                let _ = window.close();
            }
        }
        Answer::Quit => app.exit(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LATER: Duration = Duration::from_secs(2);

    fn asking() -> (QuitPrompt, Instant) {
        let prompt = QuitPrompt::default();
        let start = Instant::now();
        assert_eq!(prompt.on_request(start), Step::Check);
        assert!(prompt.on_turns(2));
        (prompt, start)
    }

    #[test]
    fn an_idle_computer_quits_without_a_question() {
        let prompt = QuitPrompt::default();
        let start = Instant::now();
        assert_eq!(prompt.on_request(start), Step::Check);
        assert_eq!(prompt.on_request(start + LATER), Step::Ignore);
        assert!(!prompt.on_turns(0));
        // An exit put off meanwhile (an update's handoff) needs no question.
        assert_eq!(prompt.on_request(start + LATER * 2), Step::Quit);
    }

    #[test]
    fn asking_to_quit_again_quits_but_a_held_key_does_not() {
        let (prompt, start) = asking();
        let mut at = start;
        for _ in 0..40 {
            at += Duration::from_millis(80);
            assert_eq!(prompt.on_request(at), Step::Ignore);
        }
        assert_eq!(prompt.on_request(at + LATER), Step::Quit);
        assert!(!prompt.on_show_timeout(), "already quitting");
    }

    #[test]
    fn a_page_that_never_shows_the_question_cannot_hold_the_quit() {
        let (prompt, _) = asking();
        assert!(prompt.on_show_timeout());

        let (prompt, _) = asking();
        assert!(prompt.on_answer(Answer::Shown));
        assert!(!prompt.on_show_timeout());
    }

    #[test]
    fn keeping_it_running_asks_again_next_time() {
        for answer in [Answer::Keep, Answer::Cancel] {
            let (prompt, start) = asking();
            assert!(prompt.on_answer(Answer::Shown));
            assert!(prompt.on_answer(answer));
            assert!(!prompt.on_show_timeout());
            // A click that arrives twice does nothing more.
            assert!(!prompt.on_answer(Answer::Quit));
            assert_eq!(prompt.on_request(start + LATER), Step::Check);
        }
    }

    #[test]
    fn the_view_s_quit_quits() {
        let (prompt, start) = asking();
        assert!(prompt.on_answer(Answer::Quit));
        assert_eq!(prompt.on_request(start + LATER), Step::Quit);
    }
}
