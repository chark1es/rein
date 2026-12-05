//! Plain commit messages and pull request text written from the change itself.
//!
//! The git button asks for these when no model can write the text: generation
//! is off, the thread's agent is not one rein runs for text, or none is
//! installed. They are deterministic and say only what git says (which files
//! changed, which commits the branch has), so one click still commits and
//! opens a request with honest, if plain, words. Commit history is written in
//! English, like git's own messages.

/// How one path changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Added,
    Modified,
    Deleted,
}

impl Change {
    /// From the first letter of a `--name-status` record.
    pub(crate) fn from_status(status: u8) -> Self {
        match status {
            b'A' => Self::Added,
            b'D' => Self::Deleted,
            _ => Self::Modified,
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Self::Added => "Add",
            Self::Modified => "Update",
            Self::Deleted => "Delete",
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "updated",
            Self::Deleted => "deleted",
        }
    }
}

/// Longest subject line, as git tooling conventionally wraps it.
const SUBJECT_MAX: usize = 72;
/// Most files listed in a body.
const BODY_FILES: usize = 30;
/// Most commits listed in a pull request body.
const BODY_COMMITS: usize = 30;

/// The last path component, for a subject that names several files.
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// "a, b and c" for names that fit, else "a, b and N more files".
fn join_names(names: &[&str], prefix: &str) -> String {
    let total = names.len();
    // Try listing every name, then fewer, until the subject fits.
    for shown in (1..=total).rev() {
        let rest = total - shown;
        let mut text = String::from(prefix);
        for (index, name) in names.iter().take(shown).enumerate() {
            if index > 0 {
                let last = index == shown - 1 && rest == 0;
                text.push_str(if last { " and " } else { ", " });
            }
            text.push_str(name);
        }
        if rest > 0 {
            let noun = if rest == 1 { "file" } else { "files" };
            text.push_str(&format!(" and {rest} more {noun}"));
        }
        if text.chars().count() <= SUBJECT_MAX {
            return text;
        }
    }
    let noun = if total == 1 { "file" } else { "files" };
    let text = format!("{prefix}{total} {noun}");
    truncate(&text, SUBJECT_MAX)
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(limit.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// A commit message naming the changed files; `None` when nothing changed.
pub(crate) fn commit_message(changes: &[(Change, String)]) -> Option<String> {
    let (first_kind, first_path) = changes.first()?;
    let same_kind = changes.iter().all(|(kind, _)| kind == first_kind);
    let verb = if same_kind {
        first_kind.verb()
    } else {
        Change::Modified.verb()
    };
    let subject = if changes.len() == 1 {
        let whole = format!("{verb} {first_path}");
        if whole.chars().count() <= SUBJECT_MAX {
            whole
        } else {
            truncate(&format!("{verb} {}", file_name(first_path)), SUBJECT_MAX)
        }
    } else {
        let names: Vec<&str> = changes.iter().map(|(_, path)| file_name(path)).collect();
        join_names(&names, &format!("{verb} "))
    };
    if changes.len() == 1 {
        return Some(subject);
    }
    let mut body = String::new();
    for (kind, path) in changes.iter().take(BODY_FILES) {
        body.push_str(&format!("- {} {path}\n", kind.word()));
    }
    if changes.len() > BODY_FILES {
        body.push_str(&format!("- and {} more\n", changes.len() - BODY_FILES));
    }
    Some(format!("{subject}\n\n{}", body.trim_end()))
}

/// A pull request title and body from the branch's commits.
///
/// One commit: its subject is the title. Several: the thread's title, which
/// names the work the commits were made for, or the newest subject when the
/// thread has none. The body lists the commits (oldest first) and the diff
/// stat git printed.
pub(crate) fn pull_request(
    subjects_newest_first: &[String],
    diff_stat: &str,
    thread_title: &str,
) -> (String, String) {
    let subjects: Vec<&str> = subjects_newest_first
        .iter()
        .map(|subject| subject.trim())
        .filter(|subject| !subject.is_empty())
        .collect();
    let title = match subjects.as_slice() {
        [only] => (*only).to_owned(),
        [newest, ..] if thread_title.trim().is_empty() => (*newest).to_owned(),
        [] if thread_title.trim().is_empty() => "Update".to_owned(),
        _ => thread_title.trim().to_owned(),
    };
    let mut body = String::new();
    if subjects.len() > 1 {
        body.push_str("## Commits\n\n");
        for subject in subjects.iter().rev().take(BODY_COMMITS) {
            body.push_str(&format!("- {subject}\n"));
        }
        if subjects.len() > BODY_COMMITS {
            body.push_str(&format!("- and {} more\n", subjects.len() - BODY_COMMITS));
        }
    }
    let stat = diff_stat.trim();
    if !stat.is_empty() {
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str("## Changes\n\n```\n");
        body.push_str(stat);
        body.push_str("\n```\n");
    }
    (truncate(&title, 200), body.trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(items: &[(Change, &str)]) -> Vec<(Change, String)> {
        items
            .iter()
            .map(|(kind, path)| (*kind, (*path).to_owned()))
            .collect()
    }

    #[test]
    fn one_file_is_named_with_its_verb() {
        assert_eq!(
            commit_message(&changes(&[(Change::Modified, "src/widget.ts")])).as_deref(),
            Some("Update src/widget.ts")
        );
        assert_eq!(
            commit_message(&changes(&[(Change::Added, "docs/new.md")])).as_deref(),
            Some("Add docs/new.md")
        );
        assert_eq!(
            commit_message(&changes(&[(Change::Deleted, "old.txt")])).as_deref(),
            Some("Delete old.txt")
        );
    }

    #[test]
    fn several_files_share_a_verb_and_list_in_the_body() {
        let message = commit_message(&changes(&[
            (Change::Added, "src/a.ts"),
            (Change::Modified, "src/b.ts"),
            (Change::Deleted, "src/c.ts"),
        ]))
        .expect("a message");
        assert_eq!(
            message,
            "Update a.ts, b.ts and c.ts\n\n- added src/a.ts\n- updated src/b.ts\n- deleted src/c.ts"
        );
    }

    #[test]
    fn a_long_list_folds_into_a_count_within_the_subject_limit() {
        let paths: Vec<String> = (0..40).map(|i| format!("src/module_{i:02}.rs")).collect();
        let items: Vec<(Change, String)> =
            paths.iter().map(|p| (Change::Added, p.clone())).collect();
        let message = commit_message(&items).expect("a message");
        let subject = message.lines().next().unwrap();
        assert!(subject.starts_with("Add module_00.rs, "), "{subject}");
        assert!(subject.ends_with("more files"), "{subject}");
        assert!(subject.chars().count() <= SUBJECT_MAX);
        assert!(message.contains("- and 10 more"));
    }

    #[test]
    fn nothing_changed_is_no_message() {
        assert_eq!(commit_message(&[]), None);
    }

    #[test]
    fn a_single_commit_titles_the_pull_request() {
        let (title, body) = pull_request(
            &["Fix the login redirect".into()],
            " src/login.ts | 4 ++--\n 1 file changed",
            "Login bug",
        );
        assert_eq!(title, "Fix the login redirect");
        assert!(body.contains("## Changes"));
        assert!(!body.contains("## Commits"));
    }

    #[test]
    fn several_commits_use_the_thread_title_and_list_oldest_first() {
        let (title, body) = pull_request(&["Second".into(), "First".into()], "", "Add the widget");
        assert_eq!(title, "Add the widget");
        assert_eq!(body, "## Commits\n\n- First\n- Second");
        let (untitled, _) = pull_request(&["Second".into(), "First".into()], "", "  ");
        assert_eq!(untitled, "Second");
    }
}
