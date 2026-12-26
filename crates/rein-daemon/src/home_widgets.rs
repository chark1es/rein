//! The phone's home-screen widgets that agents keep (ADR-276).
//!
//! The list lives in `<data_dir>/home-widgets.json` and reaches connected
//! apps through [`HomeWidgetStore::subscribe`]. The content is plain text of
//! a fixed shape, checked here, so whatever writes a widget meets the same
//! limits: nothing in one can run, load or open anything.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use rein_protocol::home_widgets::{
    HOME_WIDGET_DETAIL_CHARS, HOME_WIDGET_ROW_CHARS, HOME_WIDGET_ROWS_MAX, HOME_WIDGET_TITLE_CHARS,
    HOME_WIDGET_VALUE_CHARS, HOME_WIDGETS_MAX,
};
use rein_protocol::{HomeWidget, HomeWidgetRow, HomeWidgetsView, ThreadId};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

/// File inside the data directory.
const FILE: &str = "home-widgets.json";

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    widgets: Vec<HomeWidget>,
}

/// What a widget says, without its id, owner and time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct HomeWidgetContent {
    /// What the widget is.
    pub title: String,
    /// The large line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The smaller line under it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// A progress bar, in percent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    /// Label and value lines.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<HomeWidgetRow>,
}

impl From<&HomeWidget> for HomeWidgetContent {
    fn from(widget: &HomeWidget) -> Self {
        Self {
            title: widget.title.clone(),
            value: widget.value.clone(),
            detail: widget.detail.clone(),
            progress: widget.progress,
            rows: widget.rows.clone(),
        }
    }
}

impl HomeWidgetContent {
    /// Trims every line and refuses content the phone cannot show whole.
    ///
    /// # Errors
    /// A sentence that names the field and its limit.
    pub fn checked(self) -> Result<Self, String> {
        let optional = |name: &str, text: Option<String>, most: usize| {
            text.map(|text| line(name, &text, most)).transpose()
        };
        let content = Self {
            title: line("title", &self.title, HOME_WIDGET_TITLE_CHARS)?,
            value: optional("value", self.value, HOME_WIDGET_VALUE_CHARS)?,
            detail: optional("detail", self.detail, HOME_WIDGET_DETAIL_CHARS)?,
            progress: self.progress,
            rows: self
                .rows
                .iter()
                .map(|row| {
                    Ok(HomeWidgetRow {
                        label: line("a row's label", &row.label, HOME_WIDGET_ROW_CHARS)?,
                        value: line("a row's value", &row.value, HOME_WIDGET_ROW_CHARS)?,
                    })
                })
                .collect::<Result<_, String>>()?,
        };
        if content.progress.is_some_and(|percent| percent > 100) {
            return Err("progress must be 0 to 100".into());
        }
        if content.rows.len() > HOME_WIDGET_ROWS_MAX {
            return Err(format!("a widget has at most {HOME_WIDGET_ROWS_MAX} rows"));
        }
        if content.value.is_none()
            && content.detail.is_none()
            && content.progress.is_none()
            && content.rows.is_empty()
        {
            return Err("give the widget a value, a detail, progress or rows".into());
        }
        Ok(content)
    }
}

/// One line of text within `most` characters.
fn line(name: &str, text: &str, most: usize) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > most {
        return Err(format!("{name} must be 1 to {most} characters"));
    }
    if text.chars().any(char::is_control) {
        return Err(format!("{name} must be one line"));
    }
    Ok(text.to_owned())
}

/// Why a write changed nothing.
#[derive(Debug, PartialEq, Eq)]
pub enum HomeWidgetError {
    /// The content is not one a widget can hold.
    Invalid(String),
    /// The computer already keeps [`HOME_WIDGETS_MAX`].
    Full,
    /// There is no such widget, or it changed since it was read.
    Changed,
    /// The file could not be written.
    Save(String),
}

impl std::fmt::Display for HomeWidgetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) => formatter.write_str(reason),
            Self::Full => write!(
                formatter,
                "this computer already keeps {HOME_WIDGETS_MAX} widgets; remove or reuse one"
            ),
            Self::Changed => formatter.write_str("the widget changed or was removed meanwhile"),
            Self::Save(reason) => write!(formatter, "the widget could not be saved: {reason}"),
        }
    }
}

/// The computer's widgets, saved in `<data_dir>/home-widgets.json`.
pub struct HomeWidgetStore {
    path: PathBuf,
    view: Mutex<HomeWidgetsView>,
    changes: broadcast::Sender<HomeWidgetsView>,
}

impl HomeWidgetStore {
    /// Opens `<data_dir>/home-widgets.json`. An unreadable file reads as no
    /// widgets, with a warning: it must never stop the daemon from starting.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE);
        let saved = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, path = %path.display(), "ignoring unreadable home widgets");
                Saved::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "could not read home widgets");
                Saved::default()
            }
        };
        Self {
            path,
            view: Mutex::new(HomeWidgetsView {
                revision: 1,
                widgets: saved.widgets,
            }),
            changes: broadcast::channel(8).0,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HomeWidgetsView> {
        self.view.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every widget now.
    pub fn view(&self) -> HomeWidgetsView {
        self.lock().clone()
    }

    /// One widget now.
    pub fn get(&self, id: &str) -> Option<HomeWidget> {
        self.lock()
            .widgets
            .iter()
            .find(|widget| widget.id == id)
            .cloned()
    }

    /// Whether another widget can be made.
    pub fn is_full(&self) -> bool {
        self.lock().widgets.len() >= HOME_WIDGETS_MAX
    }

    /// Adds a widget that `thread` keeps.
    ///
    /// # Errors
    /// Content a widget cannot hold, a full list or a failed write.
    pub fn create(
        &self,
        thread: ThreadId,
        content: HomeWidgetContent,
    ) -> Result<HomeWidget, HomeWidgetError> {
        let content = content.checked().map_err(HomeWidgetError::Invalid)?;
        let widget = widget(
            format!("hw_{}", uuid::Uuid::now_v7().simple()),
            thread,
            content,
        );
        self.change(|widgets| {
            if widgets.len() >= HOME_WIDGETS_MAX {
                return Err(HomeWidgetError::Full);
            }
            widgets.push(widget.clone());
            Ok(())
        })?;
        Ok(widget)
    }

    /// Replaces what `before` says, if it is still what is kept, and gives
    /// it to `thread`. The same content keeps its time and tells nobody.
    ///
    /// # Errors
    /// Content a widget cannot hold, a widget that changed since `before`
    /// was read, or a failed write.
    pub fn update(
        &self,
        before: &HomeWidget,
        thread: ThreadId,
        content: HomeWidgetContent,
    ) -> Result<HomeWidget, HomeWidgetError> {
        let content = content.checked().map_err(HomeWidgetError::Invalid)?;
        if before.thread_id == thread && HomeWidgetContent::from(before) == content {
            return match self.get(&before.id) {
                Some(now) if now == *before => Ok(now),
                _ => Err(HomeWidgetError::Changed),
            };
        }
        let after = widget(before.id.clone(), thread, content);
        self.change(|widgets| {
            let kept = widgets
                .iter_mut()
                .find(|widget| *widget == before)
                .ok_or(HomeWidgetError::Changed)?;
            *kept = after.clone();
            Ok(())
        })?;
        Ok(after)
    }

    /// Removes a widget; `false` when it was already gone.
    ///
    /// # Errors
    /// Why the file could not be written; the widget then stays.
    pub fn remove(&self, id: &str) -> Result<bool, HomeWidgetError> {
        if self.get(id).is_none() {
            return Ok(false);
        }
        self.change(|widgets| {
            widgets.retain(|widget| widget.id != id);
            Ok(())
        })?;
        Ok(true)
    }

    /// Changes the list on disk first, then in memory, then tells every
    /// connected app.
    fn change(
        &self,
        edit: impl FnOnce(&mut Vec<HomeWidget>) -> Result<(), HomeWidgetError>,
    ) -> Result<(), HomeWidgetError> {
        let mut view = self.lock();
        let mut saved = Saved {
            widgets: view.widgets.clone(),
        };
        edit(&mut saved.widgets)?;
        let bytes = serde_json::to_vec_pretty(&saved)
            .map_err(|error| HomeWidgetError::Save(error.to_string()))?;
        crate::rewind::write_atomic(&self.path, &bytes).map_err(HomeWidgetError::Save)?;
        view.widgets = saved.widgets;
        view.revision += 1;
        // Sent under the lock, so revisions leave in order. No subscriber
        // (no app connected) is fine.
        let _ = self.changes.send(view.clone());
        Ok(())
    }

    /// The whole list after each later change.
    pub fn subscribe(&self) -> broadcast::Receiver<HomeWidgetsView> {
        self.changes.subscribe()
    }
}

fn widget(id: String, thread_id: ThreadId, content: HomeWidgetContent) -> HomeWidget {
    HomeWidget {
        id,
        title: content.title,
        value: content.value,
        detail: content.detail,
        progress: content.progress,
        rows: content.rows,
        thread_id,
        updated_at: chrono::Utc::now(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(title: &str) -> HomeWidgetContent {
        HomeWidgetContent {
            title: title.into(),
            value: Some("7 of 9".into()),
            ..HomeWidgetContent::default()
        }
    }

    #[test]
    fn widgets_survive_a_restart_and_a_bad_file_reads_as_none() {
        let dir = tempfile::tempdir().expect("dir");
        let store = HomeWidgetStore::open(dir.path());
        let made = store
            .create(ThreadId::new("th_1"), content("Release"))
            .expect("create");
        assert_eq!(
            HomeWidgetStore::open(dir.path()).view().widgets,
            std::slice::from_ref(&made)
        );
        assert!(store.remove(&made.id).expect("remove"));
        assert!(!store.remove(&made.id).expect("already gone"));
        assert!(HomeWidgetStore::open(dir.path()).view().widgets.is_empty());
        std::fs::write(dir.path().join(FILE), "{").expect("write");
        assert!(HomeWidgetStore::open(dir.path()).view().widgets.is_empty());
    }

    #[test]
    fn each_change_is_told_once_with_a_newer_revision() {
        let dir = tempfile::tempdir().expect("dir");
        let store = HomeWidgetStore::open(dir.path());
        let mut changes = store.subscribe();
        let thread = ThreadId::new("th_1");
        let made = store
            .create(thread.clone(), content("Release"))
            .expect("create");
        // The same words again are not news.
        let same = store
            .update(&made, thread.clone(), content("Release"))
            .expect("same");
        assert_eq!(same, made);
        store
            .update(&made, thread, content("Release 2"))
            .expect("update");
        let first = changes.try_recv().expect("created");
        let second = changes.try_recv().expect("updated");
        assert!(second.revision > first.revision);
        assert_eq!(second.widgets[0].title, "Release 2");
        assert!(changes.try_recv().is_err());
    }

    #[test]
    fn an_update_of_a_widget_that_changed_meanwhile_is_refused() {
        let dir = tempfile::tempdir().expect("dir");
        let store = HomeWidgetStore::open(dir.path());
        let thread = ThreadId::new("th_1");
        let read = store
            .create(thread.clone(), content("Release"))
            .expect("create");
        store
            .update(&read, thread.clone(), content("Newer"))
            .expect("update");
        for late in ["Older", "Release"] {
            assert_eq!(
                store.update(&read, thread.clone(), content(late)),
                Err(HomeWidgetError::Changed)
            );
        }
        assert_eq!(store.view().widgets[0].title, "Newer");
    }

    #[test]
    fn content_the_phone_cannot_show_whole_is_refused() {
        let row = |label: &str| HomeWidgetRow {
            label: label.into(),
            value: "ok".into(),
        };
        let bad = [
            content(""),
            content(&"x".repeat(HOME_WIDGET_TITLE_CHARS + 1)),
            content("two\nlines"),
            HomeWidgetContent {
                title: "Nothing in it".into(),
                ..HomeWidgetContent::default()
            },
            HomeWidgetContent {
                progress: Some(101),
                ..content("Too far")
            },
            HomeWidgetContent {
                rows: vec![row("a"); HOME_WIDGET_ROWS_MAX + 1],
                ..content("Too many rows")
            },
            HomeWidgetContent {
                rows: vec![row(" ")],
                ..content("Blank label")
            },
        ];
        for content in bad {
            assert!(content.clone().checked().is_err(), "{content:?}");
        }
        // Characters are counted, not bytes.
        assert!(
            content(&"é".repeat(HOME_WIDGET_TITLE_CHARS))
                .checked()
                .is_ok()
        );
    }

    #[test]
    fn a_full_list_takes_no_more() {
        let dir = tempfile::tempdir().expect("dir");
        let store = HomeWidgetStore::open(dir.path());
        for _ in 0..HOME_WIDGETS_MAX {
            store
                .create(ThreadId::new("th_1"), content("One"))
                .expect("create");
        }
        assert!(store.is_full());
        assert_eq!(
            store.create(ThreadId::new("th_1"), content("One more")),
            Err(HomeWidgetError::Full)
        );
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        // The data directory is a file, so nothing can be saved in it.
        let blocked = dir.path().join("not-a-directory");
        std::fs::write(&blocked, "x").expect("write");
        let store = HomeWidgetStore::open(&blocked);
        assert!(matches!(
            store.create(ThreadId::new("th_1"), content("Release")),
            Err(HomeWidgetError::Save(_))
        ));
        assert!(store.view().widgets.is_empty());
    }
}
