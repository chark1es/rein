//! Widgets agents make for the phone's home screen (ADR-260).
//!
//! A widget is a small, fixed set of text fields. It has no place for a
//! script, an image, a URL or an action: the phone draws the fields itself,
//! and a tap opens the thread that keeps the widget. The computer whose agent
//! made it stores it; connected apps read the list and follow it on the
//! `hosts` topic.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::PairScope;
use crate::ids::ThreadId;
use crate::ts::TS;

/// The most widgets one computer keeps.
pub const HOME_WIDGETS_MAX: usize = 12;
/// The most label and value rows one widget has.
pub const HOME_WIDGET_ROWS_MAX: usize = 5;
/// The longest title, in characters.
pub const HOME_WIDGET_TITLE_CHARS: usize = 40;
/// The longest large line, in characters.
pub const HOME_WIDGET_VALUE_CHARS: usize = 40;
/// The longest detail line, in characters.
pub const HOME_WIDGET_DETAIL_CHARS: usize = 120;
/// The longest row label or row value, in characters.
pub const HOME_WIDGET_ROW_CHARS: usize = 32;

/// One line of a widget: a label with its value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct HomeWidgetRow {
    /// What the value is.
    pub label: String,
    /// The value, as text.
    pub value: String,
}

/// One widget as the phone draws it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HomeWidget {
    /// The widget's id, unique across computers.
    pub id: String,
    /// What the widget is, and its name in the phone's list.
    pub title: String,
    /// The large line, such as a count or a state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub value: Option<String>,
    /// A smaller line under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub detail: Option<String>,
    /// A progress bar, in percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub progress: Option<u8>,
    /// Label and value lines, most important first.
    #[serde(default)]
    pub rows: Vec<HomeWidgetRow>,
    /// The thread that keeps the widget; a tap opens it.
    pub thread_id: ThreadId,
    /// When the content last changed.
    pub updated_at: DateTime<Utc>,
}

/// Every widget of one computer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HomeWidgetsView {
    /// Grows with each change, so an older list that arrives late is told
    /// from a newer one on the same connection.
    #[ts(type = "number")]
    pub revision: u64,
    /// The widgets, oldest first.
    pub widgets: Vec<HomeWidget>,
}

/// What an app asks about the widgets. Only agents write their content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HomeWidgetsRequest {
    /// Read the list.
    List,
    /// Remove one widget. One that is already gone is no error.
    Remove {
        /// The widget's id.
        id: String,
    },
}

impl HomeWidgetsRequest {
    /// The scope a paired device needs.
    pub fn required_scope(&self) -> PairScope {
        match self {
            Self::List => PairScope::View,
            Self::Remove { .. } => PairScope::Admin,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_widget_carries_text_and_nothing_it_was_not_given() {
        let widget = HomeWidget {
            id: "hw_1".into(),
            title: "Release".into(),
            value: Some("7 of 9".into()),
            detail: None,
            progress: None,
            rows: Vec::new(),
            thread_id: ThreadId::new("th_1"),
            updated_at: DateTime::UNIX_EPOCH,
        };
        let json = serde_json::to_value(&widget).expect("encode");
        assert_eq!(json["value"], "7 of 9");
        assert!(json.get("detail").is_none() && json.get("progress").is_none());
        assert_eq!(
            serde_json::from_value::<HomeWidget>(json).expect("decode"),
            widget
        );
    }

    #[test]
    fn reading_needs_view_and_removing_needs_admin() {
        assert_eq!(HomeWidgetsRequest::List.required_scope(), PairScope::View);
        assert_eq!(
            HomeWidgetsRequest::Remove { id: "hw_1".into() }.required_scope(),
            PairScope::Admin
        );
    }
}
