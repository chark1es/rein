//! Reuse transcript previews across the picker, named lookup and batch start.
//! Always resolve folders, claims, names and ownership again. The actual
//! import reads the full transcript with its own budget.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use super::{Candidate, Peek, SkipReason};

const MAX_ENTRIES: usize = 4_096;
pub(super) const MAX_ENTRY_BYTES: usize = 4_096;

#[derive(Clone, Default)]
pub(super) struct HeadCache(Arc<Mutex<Entries>>);

#[derive(Default)]
struct Entries {
    // Candidate includes source, path, size and modification time.
    previews: HashMap<Candidate, Result<Peek, SkipReason>>,
    // A hint for the next full scan, independent of preview eviction.
    // Never reorder the candidates themselves: newest copies must win.
    resume: Option<(u64, bool)>,
    oldest: VecDeque<Candidate>,
    #[cfg(test)]
    reads: usize,
}

impl HeadCache {
    pub(super) fn search_start(&self, candidates: &[Candidate]) -> usize {
        let resume = self.0.lock().unwrap_or_else(|p| p.into_inner()).resume;
        let Some((key, after)) = resume else {
            return 0;
        };
        candidates
            .iter()
            .position(|file| super::revision(file) == key)
            .map(|index| index + usize::from(after))
            .filter(|index| *index < candidates.len())
            .unwrap_or(0)
    }

    pub(super) fn resume_search(&self, next: Option<(u64, bool)>) {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).resume = next;
    }

    pub(super) fn preview(
        &self,
        file: &Candidate,
        budget: &super::Budget,
        read: impl FnOnce() -> Result<Peek, SkipReason>,
    ) -> Result<Peek, SkipReason> {
        let cached = {
            let entries = self.0.lock().unwrap_or_else(|p| p.into_inner());
            entries.previews.get(file).cloned()
        };
        if let Some(result) = cached {
            let head = result?;
            // With no usable folder the first miss doubles as cwd.
            if !head.missing.iter().any(|path| path.is_dir())
                && (head.missing.first() == Some(&head.cwd) || head.cwd.is_dir())
            {
                return Ok(head);
            }
            self.forget(file);
        }
        #[cfg(test)]
        {
            self.0.lock().unwrap().reads += 1;
        }
        // Never keep a transient read failure, or hold a lock over I/O.
        let result = read();
        if budget.deferred.get() {
            return result;
        }
        let mut bytes = file.path.as_os_str().len() * 2;
        match &result {
            Ok(head) => {
                bytes += head.cwd.as_os_str().len()
                    + head
                        .missing
                        .iter()
                        .map(|p| size_of_val(p) + p.as_os_str().len())
                        .sum::<usize>()
                    + head.session_id.as_ref().map_or(0, String::len)
                    + head.first_prompt.as_ref().map_or(0, String::len);
            }
            // We reached EOF without any path. Only a change to the
            // transcript can supply one, so don't read the whole file again.
            Err(SkipReason::NoWorkingDirectory) => {}
            Err(_) => return result,
        }
        if bytes <= MAX_ENTRY_BYTES
            && std::fs::metadata(&file.path).is_ok_and(|meta| {
                meta.len() == file.size
                    && meta
                        .modified()
                        .ok()
                        .map(chrono::DateTime::<chrono::Utc>::from)
                        == Some(file.mtime)
            })
        {
            let mut entries = self.0.lock().unwrap_or_else(|p| p.into_inner());
            if !entries.previews.contains_key(file) {
                if entries.oldest.len() == MAX_ENTRIES
                    && let Some(old) = entries.oldest.pop_front()
                {
                    entries.previews.remove(&old);
                }
                entries.oldest.push_back(file.clone());
                entries.previews.insert(file.clone(), result.clone());
            }
        }
        result
    }

    pub(super) fn forget(&self, file: &Candidate) {
        let mut entries = self.0.lock().unwrap_or_else(|p| p.into_inner());
        entries.previews.remove(file);
        entries.oldest.retain(|entry| entry != file);
    }

    #[cfg(test)]
    pub(super) fn reads(&self) -> usize {
        self.0.lock().unwrap().reads
    }
}
