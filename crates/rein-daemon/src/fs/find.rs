//! Files by name, for the `@` picker, Cmd+P and the Files filter (ADR-256).
//!
//! One walk lists every file the repository does not ignore, however deep, and
//! the list answers each keystroke until it goes stale. The walk leaves out
//! what the workspace search leaves out, and what the watcher never reports
//! (`node_modules`, a Rust `target`), so while a workspace is watched every
//! file that appears in the list's scope is heard of.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rein_protocol::FsChangeKind;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::TryRecvError;
use unicode_normalization::UnicodeNormalization as _;

use super::watcher::{self, FsChange};
use super::{PickerRoot, relative_of, search};

/// Most files one workspace's list holds.
const MAX_FILES: usize = 200_000;

/// Workspaces whose list is kept, the most recently used last.
const MAX_LISTS: usize = 3;

/// How long a list is used when nothing is heard to have changed. A
/// workspace nobody watches is never heard of, so this bounds its age.
const UNCHANGED_FOR: Duration = Duration::from_secs(60);

/// How long after its walk a list is still used once files came or went, so
/// an agent that writes files all the time does not cost a walk per keystroke.
pub(super) const CHANGED_FOR: Duration = Duration::from_secs(2);

/// Most matches one answer holds.
const MAX_MATCHES: usize = 500;

/// Most bytes of paths one answer holds. It fits a paired session's frame even
/// when every character is escaped, which takes six bytes for one.
const MAX_MATCH_BYTES: usize = 64 * 1024;

/// Every file of one workspace, as workspace-relative paths.
#[derive(Clone, Debug, Default)]
pub(super) struct FileList {
    /// The paths one after another, each ended by a NUL, which no path holds.
    paths: String,
    /// The workspace has more files than [`MAX_FILES`].
    truncated: bool,
}

/// The answer to one query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundFiles {
    /// Workspace-relative paths, best match first.
    pub paths: Vec<String>,
    /// More files match, or the workspace has more than are listed.
    pub truncated: bool,
}

impl FileList {
    /// Lists `root`. Links are left out: they may lead outside it.
    #[cfg(test)]
    fn walk(root: &Path) -> Self {
        Self::walk_up_to(root, MAX_FILES)
    }

    #[cfg(test)]
    fn walk_up_to(root: &Path, max: usize) -> Self {
        Self::scan(root, max, |_| {}, || true).unwrap()
    }

    fn scan(
        root: &Path,
        max: usize,
        mut publish: impl FnMut(&Self),
        active: impl Fn() -> bool,
    ) -> Option<Self> {
        let walk = search::walker(root)
            .filter_entry(|entry| {
                entry
                    .path()
                    .parent()
                    .is_none_or(|parent| !watcher::ignored(parent, entry.file_name()))
            })
            .build();
        let mut list = Self::default();
        let mut files = 0;
        for (index, entry) in walk.enumerate() {
            if index % 256 == 0 && !active() {
                return None;
            }
            let Ok(entry) = entry else { continue };
            let Some(path) = entry.path().strip_prefix(root).ok().and_then(Path::to_str) else {
                continue;
            };
            if cfg!(unix) && path.contains('\\') {
                continue;
            }
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }
            if files >= max {
                list.truncated = true;
                break;
            }
            files += 1;
            list.paths.push_str(&relative_of(root, entry.path()));
            list.paths.push('\0');
            // Copy a few bounded prefixes, never the whole growing list on
            // every refresh or query.
            if matches!(files, 1 | 128 | 2048 | 16384) && list.paths.len() <= 2 * 1024 * 1024 {
                publish(&list);
            }
        }
        active().then_some(list)
    }

    /// The best matches for `query`, at most `limit`.
    #[cfg(test)]
    fn find(&self, query: &str, limit: usize) -> FoundFiles {
        self.find_while(query, limit, || true)
    }

    pub(super) fn find_while(
        &self,
        query: &str,
        limit: usize,
        active: impl Fn() -> bool,
    ) -> FoundFiles {
        let mut needle = String::new();
        fold(query.trim(), &mut needle);
        let mut lower = String::new();
        let mut scored: Vec<(i64, &str)> = self
            .paths
            .split_terminator('\0')
            .enumerate()
            .take_while(|(i, _)| i % 256 != 0 || active())
            .filter_map(|(_, path)| Some((score(&needle, path, &mut lower)?, path)))
            .collect();
        let order = |left: &(i64, &str), right: &(i64, &str)| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.len().cmp(&right.1.len()))
                .then_with(|| left.1.cmp(right.1))
        };
        let limit = limit.clamp(1, MAX_MATCHES);
        let mut truncated = self.truncated;
        if scored.len() > limit {
            // Only the shown ones need sorting; a short query matches nearly all.
            scored.select_nth_unstable_by(limit, order);
            scored.truncate(limit);
            truncated = true;
        }
        scored.sort_unstable_by(order);
        let mut bytes = 0;
        let mut paths = Vec::with_capacity(scored.len());
        for (_, path) in scored {
            bytes += path.len();
            if bytes > MAX_MATCH_BYTES {
                truncated = true;
                break;
            }
            paths.push(path.to_owned());
        }
        FoundFiles { paths, truncated }
    }
}

/// Writes `text` to `out` in lowercase and without accents, so a name typed
/// plainly, or composed another way than on disk, still matches.
fn fold(text: &str, out: &mut String) {
    out.clear();
    if text.is_ascii() {
        out.push_str(text);
        out.make_ascii_lowercase();
    } else {
        out.extend(
            text.nfd()
                .filter(|mark| !('\u{300}'..='\u{36f}').contains(mark))
                .flat_map(char::to_lowercase),
        );
    }
}

/// How well a folded `needle` matches `path`, or `None` when its characters
/// are not all there in order. `lower` is scratch space.
///
/// A port of `fuzzyScore` in `apps/ui/src/lib/composerMenu.ts`, which ranks
/// the answer again for the text on screen; keep the two alike, so the files
/// the client would put first are among those it is sent.
fn score(needle: &str, path: &str, lower: &mut String) -> Option<i64> {
    if needle.is_empty() {
        return Some(0);
    }
    fold(path, lower);
    let bytes = lower.as_bytes();
    let starts_part =
        |at: usize| at == 0 || matches!(bytes[at - 1], b'/' | b'\\' | b'.' | b'-' | b'_');
    let basename = lower.rfind('/').map_or(0, |at| at + 1);

    if let Some(exact) = lower.find(needle) {
        let mut score = 1_000 - exact as i64;
        if starts_part(exact) {
            score += 120;
        }
        if exact >= basename {
            score += 80;
        }
        if exact + needle.len() == lower.len() {
            score += 40;
        }
        return Some(score);
    }

    let mut score: i64 = 0;
    let mut run: i64 = 0;
    let mut first = None;
    let mut last = 0;
    let mut cursor = 0;
    for wanted in needle.chars() {
        let at = cursor + lower[cursor..].find(wanted)?;
        run = if first.is_some() && at == cursor {
            run + 1
        } else {
            0
        };
        first.get_or_insert(at);
        score += 10 + run.min(6) * 4;
        if starts_part(at) {
            score += 30;
        }
        if at == basename {
            score += 24;
        }
        last = at;
        cursor = at + wanted.len_utf8();
    }
    // A compact match beats one scattered across the whole path.
    let spread = last as i64 - first.unwrap_or(0) as i64 - needle.len() as i64;
    Some(score - (spread.max(0) * 2).min(60))
}

/// One kept list and what has been heard of its workspace since the walk began.
struct Kept {
    root: PickerRoot,
    partial: bool,
    list: Arc<FileList>,
    /// When the walk ended: a walk can take longer than a list is used for.
    walked: Instant,
    changes: broadcast::Receiver<FsChange>,
    changed: bool,
}

impl Kept {
    fn usable(&mut self) -> bool {
        loop {
            match self.changes.try_recv() {
                Ok(change) => {
                    self.changed |= change.workspace == self.root.path
                        && change.change != FsChangeKind::Modified;
                }
                // Something was missed; it may have been here.
                Err(TryRecvError::Lagged(_)) => self.changed = true,
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
        let limit = if self.changed {
            CHANGED_FOR
        } else {
            UNCHANGED_FOR
        };
        self.walked.elapsed() < limit
    }
}

/// The lists of the last few workspaces somebody looked for a file in.
#[derive(Default)]
pub(super) struct FileLists {
    kept: Mutex<Vec<Kept>>,
}

impl FileLists {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Kept>> {
        self.kept
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The kept list of `root`, unless it is stale.
    pub(super) fn get(&self, root: &PickerRoot) -> Option<Arc<FileList>> {
        let mut kept = self.lock();
        let at = kept.iter().position(|entry| &entry.root == root)?;
        let mut entry = kept.remove(at);
        if entry.partial || !entry.usable() {
            kept.push(entry);
            return None;
        }
        let list = Arc::clone(&entry.list);
        kept.push(entry);
        Some(list)
    }

    pub(super) fn expire(&self, now: Instant) {
        self.lock()
            .retain(|entry| now.saturating_duration_since(entry.walked) < UNCHANGED_FOR);
    }

    pub(super) fn preview(&self, root: &PickerRoot) -> Arc<FileList> {
        self.lock()
            .iter()
            .find(|entry| &entry.root == root)
            .map(|entry| entry.list.clone())
            .unwrap_or_default()
    }

    pub(super) fn walk(
        &self,
        root: &PickerRoot,
        changes: broadcast::Receiver<FsChange>,
        active: impl Fn() -> bool,
    ) -> Option<Arc<FileList>> {
        let list = FileList::scan(
            &root.path,
            MAX_FILES,
            |prefix| {
                if root.check().is_ok() && active() {
                    self.store(root, changes.resubscribe(), prefix.clone(), true);
                }
            },
            &active,
        )?;
        root.check().ok()?;
        active().then(|| self.store(root, changes, list, false))
    }

    fn store(
        &self,
        root: &PickerRoot,
        changes: broadcast::Receiver<FsChange>,
        list: FileList,
        partial: bool,
    ) -> Arc<FileList> {
        let list = Arc::new(list);
        let walked = Instant::now();
        let mut kept = self.lock();
        if partial
            && let Some(previous) = kept
                .iter()
                .find(|entry| &entry.root == root && !entry.partial)
        {
            return previous.list.clone();
        }
        kept.retain(|entry| &entry.root != root);
        if kept.len() >= MAX_LISTS {
            kept.remove(0);
        }
        kept.push(Kept {
            root: root.clone(),
            partial,
            list: Arc::clone(&list),
            walked,
            changes,
            changed: false,
        });
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    }

    fn list(paths: &[&str]) -> FileList {
        FileList {
            paths: paths.iter().map(|path| format!("{path}\0")).collect(),
            truncated: false,
        }
    }

    #[test]
    fn a_deep_file_is_found_among_thousands_and_ignored_ones_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "out/\n").unwrap();
        for index in 0..5_000 {
            write(root, &format!("many/{}/file{index}.txt", index % 50));
        }
        let deep = "a/b/c/d/e/f/g/h/i/j/k/l/Invoice.java";
        write(root, deep);
        write(root, "out/Invoice.java");
        write(root, "node_modules/pkg/Invoice.java");
        write(root, ".git/Invoice.java");
        write(root, ".config/Invoice.toml");
        let found = FileList::walk(root).find("invoice", 50);
        assert_eq!(found.paths, vec![".config/Invoice.toml", deep]);
        assert!(!found.truncated);
    }

    #[cfg(unix)]
    #[test]
    fn a_backslash_in_the_workspace_is_not_part_of_the_relative_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(r"a\b");
        write(&root, "src/main.rs");
        write(&root, r"src/bad\name.rs");
        assert_eq!(FileList::walk(&root).find("", 20).paths, ["src/main.rs"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_workspace_is_neither_listed_nor_followed() {
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "secret.txt");
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "mine.txt");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("folder")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            dir.path().join("link.txt"),
        )
        .unwrap();
        let found = FileList::walk(dir.path()).find("", 50);
        assert_eq!(found.paths, vec!["mine.txt"]);
    }

    #[test]
    fn a_list_past_its_cap_says_so() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..5 {
            write(dir.path(), &format!("f{index}"));
        }
        assert!(FileList::walk_up_to(dir.path(), 4).find("f", 50).truncated);
        assert!(!FileList::walk_up_to(dir.path(), 5).find("f", 50).truncated);
    }

    /// The order `rankFilePaths` gives the same files (`composerMenu.test.ts`).
    #[test]
    fn files_rank_as_the_picker_ranks_them() {
        let files = list(&[
            "docs/ux.md",
            "src/utils/extra.tsx",
            "README.md",
            "apps/readme/index.ts",
            "apps/ui/src/components/Composer.tsx",
        ]);
        assert_eq!(files.find("ux", 9).paths[0], "docs/ux.md");
        assert_eq!(files.find("readme", 9).paths[0], "README.md");
        assert_eq!(
            files.find(" SRC/comp ", 9).paths,
            vec!["apps/ui/src/components/Composer.tsx"]
        );
        assert!(files.find("zzzz", 9).paths.is_empty());
        // Nothing typed: the shortest paths.
        let first = files.find("", 1);
        assert_eq!(first.paths, vec!["README.md"]);
        assert!(first.truncated);
    }

    #[test]
    fn case_and_accents_do_not_matter() {
        let files = list(&["İçerik/Straẞe.md", "é/ü.txt"]);
        assert_eq!(files.find("STRAẞE", 9).paths, vec!["İçerik/Straẞe.md"]);
        assert_eq!(files.find("éü", 9).paths, vec!["é/ü.txt"]);
        // macOS keeps names decomposed; a keyboard types them composed.
        let files = list(&["re\u{301}sume\u{301}.md"]);
        for query in ["résumé", "resume"] {
            assert_eq!(files.find(query, 9).paths.len(), 1, "{query}");
        }
    }

    #[test]
    fn an_answer_is_bounded_in_bytes() {
        let long = "d/".repeat(2_000);
        let paths: Vec<String> = (0..200).map(|index| format!("{long}{index}")).collect();
        let files = list(&paths.iter().map(String::as_str).collect::<Vec<_>>());
        let found = files.find("", 200);
        assert!(found.truncated);
        assert!(found.paths.iter().map(String::len).sum::<usize>() <= MAX_MATCH_BYTES);
        assert!(!found.paths.is_empty());
    }

    #[test]
    fn cold_prefixes_and_previous_snapshots_are_never_final_answers() {
        let dir = tempfile::tempdir().unwrap();
        let root = PickerRoot::open(dir.path().to_owned()).unwrap();
        let lists = FileLists::default();
        let (events, _) = broadcast::channel(8);
        lists.store(&root, events.subscribe(), list(&["early"]), true);
        assert!(lists.get(&root).is_none());
        assert_eq!(lists.preview(&root).find("early", 1).paths, ["early"]);
        lists.store(&root, events.subscribe(), list(&["early", "late"]), false);
        lists.lock()[0].changed = true;
        lists.lock()[0].walked = Instant::now().checked_sub(CHANGED_FOR).unwrap();
        assert!(lists.get(&root).is_none());
        lists.store(&root, events.subscribe(), list(&["new"]), true);
        assert_eq!(lists.preview(&root).find("late", 1).paths, ["late"]);
        lists.store(&root, events.subscribe(), list(&["new"]), false);
        assert!(lists.get(&root).unwrap().find("late", 1).paths.is_empty());
    }

    #[test]
    fn a_kept_list_goes_stale_once_files_come_or_go() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = dir.path().canonicalize().unwrap();
        let root = canonical.as_path();
        write(root, "a.txt");
        let (sender, _) = broadcast::channel(8);
        let lists = FileLists::default();
        let key = PickerRoot::open(root.canonicalize().unwrap()).unwrap();
        lists.walk(&key, sender.subscribe(), || true).unwrap();
        let change = |workspace: &Path, change| FsChange {
            workspace: workspace.to_path_buf(),
            path: "a.txt".into(),
            change,
        };
        let age = |by: Duration| {
            lists.lock()[0].walked = Instant::now().checked_sub(by).expect("an earlier time");
        };
        age(CHANGED_FOR);
        assert!(lists.get(&key).is_some(), "nothing changed");
        sender.send(change(root, FsChangeKind::Modified)).unwrap();
        sender
            .send(change(Path::new("/elsewhere"), FsChangeKind::Created))
            .unwrap();
        assert!(lists.get(&key).is_some(), "no file came or went here");
        sender.send(change(root, FsChangeKind::Created)).unwrap();
        assert!(lists.get(&key).is_none(), "a new file");

        lists.walk(&key, sender.subscribe(), || true).unwrap();
        sender.send(change(root, FsChangeKind::Deleted)).unwrap();
        assert!(lists.get(&key).is_some(), "a walk this recent is reused");
    }

    /// Whoever waited for a slow walk uses its list, although a file came
    /// meanwhile; the change still counts once the list is that old.
    #[test]
    fn a_walk_slower_than_its_list_lives_is_not_walked_again_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (sender, _) = broadcast::channel(8);
        let lists = FileLists::default();
        let key = PickerRoot::open(root.canonicalize().unwrap()).unwrap();
        lists.store(
            &key,
            sender.subscribe(),
            {
                sender
                    .send(FsChange {
                        workspace: key.path.clone(),
                        path: "new.txt".into(),
                        change: FsChangeKind::Created,
                    })
                    .unwrap();
                std::thread::sleep(CHANGED_FOR + Duration::from_millis(100));
                list(&["a.txt"])
            },
            false,
        );
        assert!(lists.get(&key).is_some(), "the walk only just ended");
        lists.lock()[0].walked = Instant::now().checked_sub(CHANGED_FOR).unwrap();
        assert!(lists.get(&key).is_none(), "the new file is not in it");
    }
}
