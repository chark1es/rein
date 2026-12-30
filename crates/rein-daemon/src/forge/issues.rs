//! Filing issues, and the saved filters the Issues page and agents list with.
//!
//! A saved filter names no project or account: it is a filter and an optional
//! search text under a name the person chose, kept in the daemon's data
//! folder so every device that uses this computer sees the same ones.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use rein_forge::ForgeError;
use rein_protocol::{ForgeIssue, ForgeIssueFilter, ForgeRepoRef, NewIssue, SavedIssueFilter};
use serde_json::json;

use super::{ForgeService, ForgeServiceError};

/// A provider cursor only continues the list it came from. Include the
/// account and destination actually queried, even on an empty page. An
/// older bare cursor has no such evidence and needs a fresh first page.
pub(crate) struct IssuePageCursor(String);

impl IssuePageCursor {
    pub(crate) fn new(
        project_id: &str,
        from: &impl serde::Serialize,
        filter: ForgeIssueFilter,
        query: Option<&str>,
    ) -> Result<Self, ForgeServiceError> {
        let list = serde_json::to_vec(&(project_id, from, filter, query))?;
        Ok(Self(format!("{}:", blake3::hash(&list).to_hex())))
    }

    pub(crate) fn read<'a>(&self, cursor: Option<&'a str>) -> Result<Option<&'a str>, ForgeError> {
        cursor
            .map(|cursor| {
                cursor.strip_prefix(self.0.as_str()).ok_or_else(|| {
                    ForgeError::Conflict(
                        "The issue list changed. Refresh it before loading more.".into(),
                    )
                })
            })
            .transpose()
    }

    pub(crate) fn next(&self, cursor: Option<String>) -> Option<String> {
        cursor.map(|cursor| format!("{}{cursor}", self.0))
    }
}

/// File holding the saved issue filters.
const FILTERS_FILE: &str = "issue-filters.json";
/// Most filters one computer keeps.
const MAX_FILTERS: usize = 50;
/// Longest filter name and search text, in characters.
const MAX_NAME: usize = 60;
const MAX_QUERY: usize = 500;

impl ForgeService {
    /// Files an issue and records it in the audit file. The caller has
    /// checked that a project on this computer owns the repository.
    pub async fn create_issue(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        issue: &NewIssue,
    ) -> Result<ForgeIssue, ForgeServiceError> {
        let (account, created) = self
            .with_client(account_id, repo, |client| async move {
                client.create_issue(repo, issue).await
            })
            .await?;
        self.audit.record(
            "issue.created",
            &account,
            repo,
            created.summary.number,
            json!({
                "chars": issue.body.len(),
                "labels": issue.labels.len(),
                "assignees": issue.assignees.len(),
            }),
        );
        Ok(created)
    }

    /// The saved issue filters.
    pub fn issue_filters(&self) -> &IssueFilterStore {
        &self.issue_filters
    }
}

/// The computer's saved issue filters, in name order.
pub struct IssueFilterStore {
    path: PathBuf,
    /// The filters, or why the file could not be read; see [`Self::open`].
    filters: Mutex<Result<Vec<SavedIssueFilter>, String>>,
}

impl IssueFilterStore {
    /// Reads the filters under `data_dir`.
    ///
    /// A file that cannot be read never stops the daemon. It is kept as it
    /// is: listing and saving report the reason instead of replacing the
    /// person's filters with an empty list.
    pub(super) fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(FILTERS_FILE);
        let filters = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| format!("read {}: {error}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(format!("read {}: {error}", path.display())),
        };
        if let Err(error) = &filters {
            tracing::warn!(%error, "the saved issue filters could not be read");
        }
        Self {
            path,
            filters: Mutex::new(filters),
        }
    }

    /// Every filter, in name order.
    pub fn list(&self) -> Result<Vec<SavedIssueFilter>, ForgeServiceError> {
        self.filters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .map_err(ForgeServiceError::Local)
    }

    /// The filter a name means, without regard to case.
    pub fn named(&self, name: &str) -> Result<Option<SavedIssueFilter>, ForgeServiceError> {
        let wanted = name.trim().to_lowercase();
        Ok(self
            .list()?
            .into_iter()
            .find(|saved| saved.name.to_lowercase() == wanted))
    }

    /// Adds a filter, or replaces the one `filter_id` names.
    pub fn save(
        &self,
        filter_id: Option<&str>,
        name: &str,
        filter: ForgeIssueFilter,
        query: Option<&str>,
    ) -> Result<Vec<SavedIssueFilter>, ForgeServiceError> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME {
            return Err(invalid(format!(
                "a filter name has 1 to {MAX_NAME} characters"
            )));
        }
        let query = query.map(str::trim).filter(|query| !query.is_empty());
        if query.is_some_and(|query| query.chars().count() > MAX_QUERY) {
            return Err(invalid(format!(
                "a filter's search text has at most {MAX_QUERY} characters"
            )));
        }
        self.change(|filters| {
            let lower = name.to_lowercase();
            if filters.iter().any(|saved| {
                Some(saved.id.as_str()) != filter_id && saved.name.to_lowercase() == lower
            }) {
                return Err(
                    ForgeError::Conflict(format!("a filter called {name} already exists")).into(),
                );
            }
            let saved = SavedIssueFilter {
                id: match filter_id {
                    Some(id) => id.to_owned(),
                    None => format!("flt_{}", uuid::Uuid::now_v7().simple()),
                },
                name: name.to_owned(),
                filter,
                query: query.map(ToOwned::to_owned),
            };
            match filter_id {
                Some(id) => {
                    let known = filters
                        .iter_mut()
                        .find(|known| known.id == id)
                        .ok_or_else(|| missing(id))?;
                    *known = saved;
                }
                None if filters.len() >= MAX_FILTERS => {
                    return Err(invalid(format!(
                        "this computer already has {MAX_FILTERS} filters; delete one first"
                    )));
                }
                None => filters.push(saved),
            }
            filters.sort_by_key(|saved| saved.name.to_lowercase());
            Ok(())
        })
    }

    /// Deletes one filter.
    pub fn delete(&self, filter_id: &str) -> Result<Vec<SavedIssueFilter>, ForgeServiceError> {
        self.change(|filters| {
            let before = filters.len();
            filters.retain(|saved| saved.id != filter_id);
            if filters.len() == before {
                return Err(missing(filter_id));
            }
            Ok(())
        })
    }

    /// Applies a change to a copy, writes it, and only then answers with it:
    /// a filter the file does not hold must not look saved.
    fn change(
        &self,
        change: impl FnOnce(&mut Vec<SavedIssueFilter>) -> Result<(), ForgeServiceError>,
    ) -> Result<Vec<SavedIssueFilter>, ForgeServiceError> {
        let mut current = self.filters.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = current.clone().map_err(ForgeServiceError::Local)?;
        change(&mut next)?;
        let write = || -> std::io::Result<()> {
            let bytes = serde_json::to_vec_pretty(&next).map_err(std::io::Error::other)?;
            let temporary = self.path.with_extension("json.tmp");
            std::fs::write(&temporary, bytes)?;
            std::fs::rename(&temporary, &self.path)
        };
        write().map_err(|error| {
            ForgeServiceError::Local(format!("save {}: {error}", self.path.display()))
        })?;
        *current = Ok(next.clone());
        Ok(next)
    }
}

fn invalid(message: String) -> ForgeServiceError {
    ForgeError::InvalidRequest(message).into()
}

fn missing(filter_id: &str) -> ForgeServiceError {
    ForgeError::NotFound(format!("there is no saved filter {filter_id}")).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(filters: &[SavedIssueFilter]) -> Vec<&str> {
        filters.iter().map(|saved| saved.name.as_str()).collect()
    }

    #[test]
    fn a_saved_filter_survives_a_restart_and_is_found_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let store = IssueFilterStore::open(dir.path());
        assert!(store.list().unwrap().is_empty());
        store
            .save(None, " Triage ", ForgeIssueFilter::Open, Some("  "))
            .unwrap();
        store
            .save(
                None,
                "crashes",
                ForgeIssueFilter::Assigned,
                Some(" label:crash "),
            )
            .unwrap();

        let reopened = IssueFilterStore::open(dir.path());
        let filters = reopened.list().unwrap();
        assert_eq!(names(&filters), vec!["crashes", "Triage"]);
        // Blank search text is no search text.
        assert_eq!(filters[1].query, None);
        let found = reopened.named("CRASHES").unwrap().unwrap();
        assert_eq!(found.filter, ForgeIssueFilter::Assigned);
        assert_eq!(found.query.as_deref(), Some("label:crash"));
        assert!(reopened.named("other").unwrap().is_none());
    }

    #[test]
    fn a_name_belongs_to_one_filter_but_the_filter_can_keep_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = IssueFilterStore::open(dir.path());
        let mine = store
            .save(None, "Mine", ForgeIssueFilter::Assigned, None)
            .unwrap()
            .remove(0);
        let taken = store
            .save(None, "mine", ForgeIssueFilter::Open, None)
            .unwrap_err();
        assert!(taken.to_string().contains("already exists"), "{taken}");

        // Changing a filter keeps its id and may keep its name.
        let changed = store
            .save(
                Some(&mine.id),
                "Mine",
                ForgeIssueFilter::Created,
                Some("ui"),
            )
            .unwrap();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].id, mine.id);
        assert_eq!(changed[0].filter, ForgeIssueFilter::Created);

        assert!(store.delete(&mine.id).unwrap().is_empty());
        assert!(store.delete(&mine.id).is_err());
        assert!(
            store
                .save(Some(&mine.id), "Mine", ForgeIssueFilter::Open, None)
                .is_err(),
            "a deleted filter is not brought back by an edit"
        );
    }

    #[test]
    fn names_queries_and_the_number_of_filters_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let store = IssueFilterStore::open(dir.path());
        let save =
            |name: &str, query: Option<&str>| store.save(None, name, ForgeIssueFilter::Open, query);
        assert!(save("  ", None).is_err());
        assert!(save(&"n".repeat(MAX_NAME + 1), None).is_err());
        assert!(save("long", Some(&"q".repeat(MAX_QUERY + 1))).is_err());
        for index in 0..MAX_FILTERS {
            save(&format!("filter {index}"), None).unwrap();
        }
        assert!(save("one too many", None).is_err());
        assert_eq!(store.list().unwrap().len(), MAX_FILTERS);
    }

    #[test]
    fn a_damaged_file_is_reported_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILTERS_FILE);
        std::fs::write(&path, "{ not json").unwrap();
        let store = IssueFilterStore::open(dir.path());
        assert!(store.list().is_err());
        assert!(
            store
                .save(None, "Mine", ForgeIssueFilter::Open, None)
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
    }

    /// A filter the file cannot hold must not look saved.
    #[test]
    fn a_failed_write_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = IssueFilterStore::open(dir.path());
        // A folder where the temporary file goes makes the write fail.
        std::fs::create_dir(dir.path().join("issue-filters.json.tmp")).unwrap();
        assert!(
            store
                .save(None, "Mine", ForgeIssueFilter::Open, None)
                .is_err()
        );
        assert!(store.list().unwrap().is_empty());
    }
}
