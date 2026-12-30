//! The supervisor changes records under one lock. Index only the records
//! borrowed for a change, before the next holder can consult an index.
use std::collections::{BTreeSet, HashMap};
use std::ops::Deref;

use rein_protocol::ThreadId;
use tokio::sync::{Mutex, MutexGuard};

use super::Record;

#[derive(Default)]
pub(super) struct Book(Mutex<Records>);

impl Book {
    pub(super) async fn lock(&self) -> MutexGuard<'_, Records> {
        let mut records = self.0.lock().await;
        records.refresh();
        records
    }
}

#[derive(Default)]
pub(super) struct Records {
    all: HashMap<String, Record>,
    pub(super) quarantined: HashMap<String, Option<rein_protocol::HostId>>,
    // None if neither the parent column nor the payload could be read.
    pub(super) unknown_requests: BTreeSet<Option<ThreadId>>,
    pub(super) reserved_requests: BTreeSet<(Option<ThreadId>, String)>,
    changed: BTreeSet<String>,
    parents: HashMap<ThreadId, BTreeSet<String>>,
    holders: HashMap<ThreadId, BTreeSet<String>>,
    pending: BTreeSet<String>,
    ticks: u32,
    generation: u64,
    pub(super) dirty: std::collections::BTreeMap<String, u64>,
}

// Deliberately no DerefMut. Every mutable borrow must go through get_mut.
impl Deref for Records {
    type Target = HashMap<String, Record>;

    fn deref(&self) -> &Self::Target {
        &self.all
    }
}

impl Records {
    fn index(&mut self, id: &str) {
        let record = &self.all[id];
        self.parents
            .entry(record.view.parent_thread_id.clone())
            .or_default()
            .insert(id.to_owned());
        if let Some(child) = &record.view.child_thread_id {
            self.holders
                .entry(child.clone())
                .or_default()
                .insert(id.to_owned());
        }
        if !record.view.is_terminal() || record.wake_owed {
            self.pending.insert(id.to_owned());
        }
    }

    fn forget(&mut self, id: &str) {
        let Some(record) = self.all.get(id) else {
            return;
        };
        for (map, key) in [
            (&mut self.parents, Some(&record.view.parent_thread_id)),
            (&mut self.holders, record.view.child_thread_id.as_ref()),
        ] {
            if let Some(key) = key
                && let Some(ids) = map.get_mut(key)
            {
                ids.remove(id);
                if ids.is_empty() {
                    map.remove(key);
                }
            }
        }
        self.pending.remove(id);
    }

    fn refresh(&mut self) {
        for id in std::mem::take(&mut self.changed) {
            self.index(&id);
        }
    }

    pub(super) fn reconcile_if_due(&mut self) {
        self.ticks = (self.ticks + 1) % 120;
        if self.ticks == 0 {
            self.parents.clear();
            self.holders.clear();
            self.pending.clear();
            self.changed.extend(self.all.keys().cloned());
            self.refresh();
        }
    }

    fn mark_dirty(&mut self, id: &str) {
        self.generation = self.generation.wrapping_add(1);
        self.dirty.insert(id.to_owned(), self.generation);
    }

    pub(super) fn committed(&mut self, id: &str, generation: u64) {
        if self.dirty.get(id) == Some(&generation) {
            self.dirty.remove(id);
        }
    }

    pub(super) fn get_mut(&mut self, id: &str) -> Option<&mut Record> {
        if !self.all.contains_key(id) {
            return None;
        }
        self.mark_dirty(id);
        if self.changed.insert(id.to_owned()) {
            self.forget(id);
        }
        self.all.get_mut(id)
    }

    pub(super) fn insert(&mut self, id: String, record: Record) -> Option<Record> {
        let previous = self.remove(&id);
        self.mark_dirty(&id);
        self.changed.insert(id.clone());
        self.all.insert(id, record);
        previous
    }

    pub(super) fn remove(&mut self, id: &str) -> Option<Record> {
        self.forget(id);
        self.dirty.remove(id);
        self.changed.remove(id);
        self.all.remove(id)
    }

    pub(super) fn pending(&self) -> impl Iterator<Item = (&String, &Record)> {
        self.pending.iter().map(|id| (id, &self.all[id]))
    }

    pub(super) fn children(&self, parent: &ThreadId) -> impl Iterator<Item = &Record> {
        self.parents
            .get(parent)
            .into_iter()
            .flatten()
            .map(|id| &self.all[id])
    }

    pub(super) fn holders(&self, child: &ThreadId) -> impl Iterator<Item = &Record> {
        self.holders
            .get(child)
            .into_iter()
            .flatten()
            .map(|id| &self.all[id])
    }
}
