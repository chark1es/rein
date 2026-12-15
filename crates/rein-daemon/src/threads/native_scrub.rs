//! The harness's own subagents' records, each text scrubbed once (ADR-157).
//!
//! A harness's tracker sends the whole task on every update: its title and
//! prompt ride along with each progress frame. Scrubbing that snapshot against
//! the mask live now would re-expose a value whose mask ended after the text
//! first came. So a text field is scrubbed when its raw value first appears or
//! changes. A later update carrying the same raw value keeps the scrubbed text
//! stored for it, with the mask live now applied on top, which can only
//! remove more.
//!
//! Only a keyed fingerprint of each raw value is kept, in daemon memory. The
//! raw text itself is never stored, journaled or exported.

use std::hash::BuildHasher;
use std::sync::LazyLock;

use rein_protocol::NativeSubagent;

use super::*;

/// How many tasks' fingerprints a thread keeps. Past it, finished tasks go
/// first, then the oldest.
const MAX_TASKS: usize = 512;

/// The process's key for fingerprints: random, never written anywhere.
static KEY: LazyLock<std::hash::RandomState> = LazyLock::new(std::hash::RandomState::new);

/// How many text fields a native record has. [`text_fields`] lists them.
const TEXTS: usize = 10;

/// Each task's scrubbed record and the fingerprints of the raw texts it was
/// made from.
#[derive(Default)]
pub(super) struct NativeScrubs {
    tasks: HashMap<String, Scrubbed>,
    /// Orders the tasks for eviction.
    next: u64,
}

struct Scrubbed {
    prints: [u64; TEXTS],
    shown: NativeSubagent,
    seen: u64,
}

impl NativeScrubs {
    /// The record to journal and send for the harness's `raw` update.
    ///
    /// Each text field equal to the one last scrubbed for this task keeps its
    /// stored scrubbed text; only a new or changed field is scrubbed afresh.
    /// `redact` then applies the mask live now to the whole record.
    pub(super) fn scrub(
        &mut self,
        mut raw: NativeSubagent,
        redact: impl FnOnce(NativeSubagent) -> NativeSubagent,
    ) -> NativeSubagent {
        let key = raw.task_id.clone();
        let mut prints = [0u64; TEXTS];
        for (print, text) in prints.iter_mut().zip(text_fields(&mut raw)) {
            *print = fingerprint(text.as_deref());
        }
        if let Some(prior) = self.tasks.get(&key) {
            let mut stored = prior.shown.clone();
            for ((now, then), (mut text, mut kept)) in prints.iter().zip(prior.prints.iter()).zip(
                text_fields(&mut raw)
                    .into_iter()
                    .zip(text_fields(&mut stored)),
            ) {
                if now == then {
                    text.set(kept.take());
                }
            }
        }
        let shown = redact(raw);
        if !self.tasks.contains_key(&key) && self.tasks.len() >= MAX_TASKS {
            self.evict();
        }
        self.next = self.next.wrapping_add(1);
        self.tasks.insert(
            key,
            Scrubbed {
                prints,
                shown: shown.clone(),
                seen: self.next,
            },
        );
        shown
    }

    /// Records that the task keyed by its raw `task_id` was stopped without a
    /// final update from the harness (its session ended). Its fingerprints and
    /// scrubbed text stay; it now counts as finished, so a full table drops
    /// it before a task that is still working.
    pub(super) fn stopped(&mut self, task_id: &str, record: &NativeSubagent) {
        if let Some(task) = self.tasks.get_mut(task_id) {
            task.shown.status = record.status;
            task.shown.finished_at = record.finished_at;
            task.shown.activity = None;
        }
    }

    /// Drops one task's fingerprints: the oldest finished one, or else the
    /// oldest.
    fn evict(&mut self) {
        let oldest = |terminal: bool| {
            self.tasks
                .iter()
                .filter(|(_, task)| !terminal || task.shown.status.is_terminal())
                .min_by_key(|(_, task)| task.seen)
                .map(|(key, _)| key.clone())
        };
        if let Some(key) = oldest(true).or_else(|| oldest(false)) {
            self.tasks.remove(&key);
        }
    }
}

/// A text field of a native record, required or optional.
enum Text<'a> {
    Required(&'a mut String),
    Optional(&'a mut Option<String>),
}

impl Text<'_> {
    fn as_deref(&self) -> Option<&str> {
        match self {
            Text::Required(text) => Some(text.as_str()),
            Text::Optional(text) => text.as_deref(),
        }
    }

    fn take(&mut self) -> Option<String> {
        match self {
            Text::Required(text) => Some(std::mem::take(*text)),
            Text::Optional(text) => text.take(),
        }
    }

    fn set(&mut self, value: Option<String>) {
        match self {
            Text::Required(text) => **text = value.unwrap_or_default(),
            Text::Optional(text) => **text = value,
        }
    }
}

/// Every text field of a native record, in a fixed order. The record is
/// destructured in full, so a new field does not compile until it is sorted
/// here as text or not.
fn text_fields(subagent: &mut NativeSubagent) -> [Text<'_>; TEXTS] {
    let NativeSubagent {
        task_id,
        tool_call_id,
        title,
        prompt,
        agent_type,
        model,
        status: _,
        background: _,
        depth: _,
        parent_task_id,
        started_at: _,
        finished_at: _,
        activity,
        tool_uses: _,
        tokens: _,
        summary,
        harness: _,
        session_id,
    } = subagent;
    [
        Text::Required(task_id),
        Text::Required(title),
        Text::Optional(tool_call_id),
        Text::Optional(prompt),
        Text::Optional(agent_type),
        Text::Optional(model),
        Text::Optional(parent_task_id),
        Text::Optional(activity),
        Text::Optional(summary),
        Text::Optional(session_id),
    ]
}

fn fingerprint(text: Option<&str>) -> u64 {
    KEY.hash_one(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(title: &str, activity: Option<&str>) -> NativeSubagent {
        NativeSubagent {
            task_id: "t1".into(),
            tool_call_id: None,
            title: title.into(),
            prompt: Some(format!("prompt: {title}")),
            agent_type: None,
            model: None,
            status: rein_protocol::NativeSubagentStatus::Running,
            background: true,
            depth: 1,
            parent_task_id: None,
            started_at: Utc::now(),
            finished_at: None,
            activity: activity.map(str::to_owned),
            tool_uses: 0,
            tokens: 0,
            summary: None,
            harness: None,
            session_id: None,
        }
    }

    fn mask(word: &'static str) -> impl FnOnce(NativeSubagent) -> NativeSubagent {
        move |mut subagent| {
            for text in text_fields(&mut subagent) {
                let mut text = text;
                let value = text.take().map(|value| value.replace(word, "[redacted]"));
                text.set(value);
            }
            subagent
        }
    }

    #[test]
    fn an_unchanged_text_keeps_the_copy_scrubbed_when_it_came() {
        let mut scrubs = NativeScrubs::default();
        let first = scrubs.scrub(task("use hunter2", None), mask("hunter2"));
        assert_eq!(first.title, "use [redacted]");

        // The mask ended; a progress update repeats the title and prompt.
        let later = scrubs.scrub(task("use hunter2", Some("checking status")), |s| s);
        assert_eq!(later.title, "use [redacted]");
        assert_eq!(later.prompt.as_deref(), Some("prompt: use [redacted]"));
        assert_eq!(later.activity.as_deref(), Some("checking status"));

        // A changed field is scrubbed against the mask live now.
        let changed = scrubs.scrub(task("use other", Some("checking status")), |s| s);
        assert_eq!(changed.title, "use other");
    }

    #[test]
    fn a_kept_text_still_takes_the_mask_live_now() {
        let mut scrubs = NativeScrubs::default();
        scrubs.scrub(task("use a and b", None), mask("a and"));
        let later = scrubs.scrub(task("use a and b", None), mask("b"));
        assert_eq!(later.title, "use [redacted] [redacted]");
    }

    #[test]
    fn full_tables_drop_a_finished_task_first() {
        let mut scrubs = NativeScrubs::default();
        for n in 0..MAX_TASKS {
            let mut raw = task("x", None);
            raw.task_id = format!("t{n}");
            if n == 7 {
                raw.status = rein_protocol::NativeSubagentStatus::Completed;
            }
            scrubs.scrub(raw, |s| s);
        }
        let mut raw = task("x", None);
        raw.task_id = "new".into();
        scrubs.scrub(raw, |s| s);
        assert_eq!(scrubs.tasks.len(), MAX_TASKS);
        assert!(!scrubs.tasks.contains_key("t7"));
        assert!(scrubs.tasks.contains_key("t0"));
    }

    #[test]
    fn a_task_stopped_with_its_session_counts_as_finished_and_keeps_its_text() {
        let mut scrubs = NativeScrubs::default();
        for n in 0..MAX_TASKS {
            let mut raw = task("x", None);
            raw.task_id = format!("t{n}");
            if n == 7 {
                raw.title = "use hunter2".into();
                scrubs.scrub(raw, mask("hunter2"));
            } else {
                scrubs.scrub(raw, |s| s);
            }
        }
        // t9 finishes normally, later than t7 was last seen.
        let mut done = task("x", None);
        done.task_id = "t9".into();
        done.status = rein_protocol::NativeSubagentStatus::Completed;
        scrubs.scrub(done, |s| s);

        // t7's session ends: it is stopped without a final update.
        let mut stopped = scrubs.tasks["t7"].shown.clone();
        stopped.status = rein_protocol::NativeSubagentStatus::Stopped;
        stopped.finished_at = Some(Utc::now());
        scrubs.stopped("t7", &stopped);
        assert_eq!(scrubs.tasks["t7"].shown.title, "use [redacted]");
        assert!(scrubs.tasks["t7"].shown.status.is_terminal());

        // A full table drops the oldest finished task, t7, before t9.
        let mut raw = task("x", None);
        raw.task_id = "new".into();
        scrubs.scrub(raw, |s| s);
        assert!(!scrubs.tasks.contains_key("t7"));
        assert!(scrubs.tasks.contains_key("t9"));
    }
}
