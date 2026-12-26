//! The commands and skills a harness offers, for the composer's `/` menu
//! (ADR-119).
//!
//! What a live session advertised (an ACP agent's `available_commands`) is
//! kept by the thread manager. Everything else comes from
//! [`rein_harness::Harness::list_commands`]: the harness's own command list
//! and the skill and command files it reads. Those reads start a short-lived
//! CLI probe, so a list is kept for a minute per harness and folder; a menu
//! opened again within that minute answers at once.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rein_harness::commands::CommandSet;
use rein_protocol::HarnessCommand;
use rein_protocol::HarnessKind;

use crate::harnesses::HarnessCatalog;

/// How long one read answers again without asking the harness.
const FRESH_FOR: Duration = Duration::from_secs(60);

/// Most cached lists; the oldest goes first.
const MAX_CACHED: usize = 64;

type Key = (HarnessKind, Option<PathBuf>);

/// Lists harness commands, with a short cache.
pub struct HarnessCommandService {
    catalog: Arc<dyn HarnessCatalog>,
    cache: Mutex<HashMap<Key, (Instant, CommandSet)>>,
}

impl HarnessCommandService {
    /// A service reading the harnesses in `catalog`.
    pub fn new(catalog: Arc<dyn HarnessCatalog>) -> Self {
        Self {
            catalog,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// What `harness` offers for a prompt in `workspace`.
    ///
    /// A harness that is not registered or not installed, or whose read
    /// fails, lists nothing: the menu never shows a command the harness did
    /// not name.
    pub async fn list(
        &self,
        harness: HarnessKind,
        workspace: Option<PathBuf>,
    ) -> Vec<HarnessCommand> {
        self.list_set(harness, workspace).await.commands
    }

    /// [`Self::list`] with whether the harness's own CLI has `/goal`
    /// (ADR-144), from the same read: the menu and a `/goal` the person
    /// sends always agree on who drives the goal.
    ///
    /// Claude Code does not have the project's commands and skills while the
    /// code is a stranger's (ADR-266), so they are not listed there.
    pub async fn list_set(&self, harness: HarnessKind, workspace: Option<PathBuf>) -> CommandSet {
        let workspace = workspace.filter(|folder| {
            harness != HarnessKind::ClaudeCode || !crate::worktrees::git::is_held(folder)
        });
        let key = (harness, workspace.clone());
        if let Some((at, set)) = self.lock().get(&key)
            && at.elapsed() < FRESH_FOR
        {
            return set.clone();
        }
        let Some(adapter) = self.catalog.get(harness) else {
            return CommandSet::default();
        };
        let detector = Arc::clone(&adapter);
        let install = tokio::task::spawn_blocking(move || detector.detect())
            .await
            .ok()
            .flatten();
        let Some(install) = install else {
            return CommandSet::default();
        };
        let set = match adapter
            .list_command_set(&install, workspace.as_deref())
            .await
        {
            Ok(set) => set,
            Err(error) => {
                tracing::debug!(%error, ?harness, "harness did not list its commands");
                CommandSet::default()
            }
        };
        let mut cache = self.lock();
        if cache.len() >= MAX_CACHED
            && !cache.contains_key(&key)
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(key, (Instant::now(), set.clone()));
        set
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Key, (Instant, CommandSet)>> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Joins what a session advertised with what the harness reads itself,
/// advertised first, keeping one entry per invocation.
pub fn combine(
    advertised: Option<Vec<HarnessCommand>>,
    listed: Vec<HarnessCommand>,
) -> Vec<HarnessCommand> {
    rein_harness::commands::merge(advertised.into_iter().chain(std::iter::once(listed)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::HarnessCommandKind;

    fn command(invocation: &str, kind: HarnessCommandKind) -> HarnessCommand {
        HarnessCommand {
            name: invocation[1..].to_owned(),
            kind,
            invocation: invocation.to_owned(),
            description: None,
            argument_hint: None,
        }
    }

    #[test]
    fn advertised_commands_come_first_without_duplicates() {
        let merged = combine(
            Some(vec![command("/plan", HarnessCommandKind::Command)]),
            vec![
                command("/notes", HarnessCommandKind::Skill),
                command("/plan", HarnessCommandKind::Command),
                command("/compact", HarnessCommandKind::Command),
            ],
        );
        let found: Vec<_> = merged.iter().map(|c| c.invocation.as_str()).collect();
        assert_eq!(found, ["/plan", "/compact", "/notes"]);
    }

    #[test]
    fn nothing_advertised_keeps_the_listed_order() {
        let merged = combine(None, vec![command("/compact", HarnessCommandKind::Command)]);
        assert_eq!(merged.len(), 1);
    }

    #[tokio::test]
    async fn an_unregistered_harness_lists_nothing() {
        let service =
            HarnessCommandService::new(Arc::new(crate::harnesses::StaticHarnessCatalog::new()));
        assert!(service.list(HarnessKind::ClaudeCode, None).await.is_empty());
    }
}
