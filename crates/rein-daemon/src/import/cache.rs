//! Reuse transcript previews across the picker, named lookup and batch start.
//! Always resolve folders, claims, names and ownership again. The actual
//! import reads the full transcript with its own budget.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use super::{Candidate, Peek, SkipReason};

const MAX_ENTRIES: usize = 4_096;
const MAX_ENTRY_BYTES: usize = 4_096;

#[derive(Clone, Default)]
pub(super) struct HeadCache(Arc<Mutex<Entries>>);

#[derive(Default)]
struct Entries {
    // Candidate includes source, path, size and modification time.
    previews: HashMap<Candidate, Peek>,
    oldest: VecDeque<Candidate>,
    #[cfg(test)]
    reads: usize,
}

impl HeadCache {
    pub(super) fn preview(
        &self,
        file: &Candidate,
        read: impl FnOnce() -> Result<Peek, SkipReason>,
    ) -> Result<Peek, SkipReason> {
        {
            let entries = self.0.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(head) = entries.previews.get(file) {
                return Ok(head.clone());
            }
        }
        #[cfg(test)]
        {
            self.0.lock().unwrap().reads += 1;
        }
        // Never keep a transient read failure, or hold a lock over I/O.
        let head = read()?;
        let bytes = file.path.as_os_str().len() * 2
            + head.cwd.as_os_str().len()
            + head.session_id.as_ref().map_or(0, String::len)
            + head.first_prompt.as_ref().map_or(0, String::len);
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
                entries.previews.insert(file.clone(), head.clone());
            }
        }
        Ok(head)
    }

    pub(super) fn names(&self, file: &Candidate, id: &str) -> bool {
        let entries = self.0.lock().unwrap_or_else(|p| p.into_inner());
        entries
            .previews
            .get(file)
            .is_some_and(|head| head.session_id.as_deref() == Some(id))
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
