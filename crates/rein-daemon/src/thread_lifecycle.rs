//! Daemon side of ADR-056: the machine's auto-settle settings and the
//! one-time `lifecycle_v2` journal migration.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use rein_core::lifecycle::legacy::LegacyState;
use rein_core::{ThreadEvent, ThreadState, apply_all};
use rein_managed_policy::{ManagedPolicy, Section};
use rein_protocol::{ThreadLifecycleSettings, ThreadTab};
use tokio::sync::RwLock;

use crate::journal::ThreadMeta;
use crate::managed_policy::ManagedSettings;
use crate::threads::ManagerError;

/// Name of the one-time migration row in `daemon_migrations`.
pub const LIFECYCLE_V2: &str = "lifecycle_v2";

/// Persists the machine's auto-settle settings as JSON next to the other
/// daemon settings.
#[derive(Debug)]
pub struct ThreadLifecycleSettingsStore {
    path: Option<PathBuf>,
    value: RwLock<ThreadLifecycleSettings>,
    /// Each change of the Thread groups switch (ADR-145), for every
    /// connection to pass on.
    thread_groups: tokio::sync::broadcast::Sender<bool>,
    thread_moves: tokio::sync::broadcast::Sender<bool>,
    /// `suggest_next_prompt`, readable without waiting: a harness adapter
    /// asks it from its reader task (ADR-143).
    suggest_next_prompt: std::sync::atomic::AtomicBool,
    /// What an administrator set for this machine.
    managed: ManagedSettings,
    /// The file held something this daemon could not read in full: the next
    /// save copies it aside before it replaces it.
    keep_aside: std::sync::atomic::AtomicBool,
}

impl ThreadLifecycleSettingsStore {
    /// Loads the settings at `path`; a missing file means the defaults (7
    /// days, settle on merge, don't keep pull requests).
    ///
    /// A file that cannot be read, or holds a value that is not allowed, never
    /// means the defaults: the person may have chosen **Never**, and settling
    /// ends watches and guest links. What can still be read of it is kept, and
    /// nothing settles on its own unless it says so.
    pub async fn load(path: PathBuf) -> Self {
        Self::load_managed(path, &Arc::default())
            .await
            .expect("no policy to apply")
    }

    /// [`Self::load`] on a computer an administrator manages.
    pub async fn load_managed(path: PathBuf, policy: &Arc<ManagedPolicy>) -> Result<Self, String> {
        let managed = ManagedSettings::new(policy, Section::Threads);
        let stored = tokio::fs::read(&path).await;
        let (value, unread) = match &stored {
            Ok(bytes) => match serde_json::from_slice::<ThreadLifecycleSettings>(bytes) {
                Ok(settings) if settings.is_valid() => (settings, None),
                Ok(_) => (salvage(bytes), Some("a value is out of range".to_owned())),
                Err(error) => (salvage(bytes), Some(error.to_string())),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                (ThreadLifecycleSettings::default(), None)
            }
            Err(error) => (never_settling(), Some(error.to_string())),
        };
        if let Some(reason) = &unread {
            tracing::warn!(
                path = %path.display(),
                %reason,
                "the thread settings could not be read in full; threads settle on their own only where the file still says so"
            );
        }
        let saved = if unread.is_some() {
            Some(settling_as_chosen(stored.as_deref().unwrap_or_default()))
        } else {
            stored.ok()
        };
        let value = managed.effective(saved.as_deref(), with_stored_defaults(value, None))?;
        Ok(Self {
            path: Some(path),
            keep_aside: std::sync::atomic::AtomicBool::new(unread.is_some()),
            suggest_next_prompt: std::sync::atomic::AtomicBool::new(value.suggests_next_prompt()),
            value: RwLock::new(value),
            thread_groups: tokio::sync::broadcast::channel(8).0,
            thread_moves: tokio::sync::broadcast::channel(8).0,
            managed,
        })
    }

    /// Settings that live only in memory (tests).
    pub fn in_memory(value: ThreadLifecycleSettings) -> Self {
        Self {
            path: None,
            keep_aside: std::sync::atomic::AtomicBool::new(false),
            suggest_next_prompt: std::sync::atomic::AtomicBool::new(value.suggests_next_prompt()),
            value: RwLock::new(with_stored_defaults(value, None)),
            thread_groups: tokio::sync::broadcast::channel(8).0,
            thread_moves: tokio::sync::broadcast::channel(8).0,
            managed: ManagedSettings::new(&Arc::default(), Section::Threads),
        }
    }

    /// Whether Thread groups is on for this machine (ADR-145).
    pub async fn thread_groups(&self) -> bool {
        self.value.read().await.thread_groups == Some(true)
    }

    /// Every later change of the Thread groups switch.
    pub fn subscribe_thread_groups(&self) -> tokio::sync::broadcast::Receiver<bool> {
        self.thread_groups.subscribe()
    }

    /// The current settings.
    pub async fn get(&self) -> ThreadLifecycleSettings {
        self.value.read().await.clone()
    }

    /// Whether **Suggest next prompt** is on (ADR-143). Never waits.
    pub fn suggest_next_prompt(&self) -> bool {
        self.suggest_next_prompt
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The current settings, read-locked until the guard drops.
    ///
    /// The auto-settle sweep holds it from its final decision through the
    /// append, so [`Self::set`] (which takes the write lock for its save)
    /// cannot return while a settle decided on the old value is still being
    /// written.
    pub async fn read(&self) -> tokio::sync::RwLockReadGuard<'_, ThreadLifecycleSettings> {
        self.value.read().await
    }

    /// Validates, saves and applies new settings.
    ///
    /// A save without snooze options or **Suggest next prompt** (a client
    /// from before they existed) keeps the stored values.
    pub async fn set(
        &self,
        settings: ThreadLifecycleSettings,
    ) -> Result<ThreadLifecycleSettings, ManagerError> {
        if !settings.is_valid() {
            return Err(ManagerError::InvalidRequest(
                "auto-settle days must be between 1 and 90, or Never, there may be at most \
                 8 snooze options, each 1 minute to 30 days or a time from 00:00 to 23:59, and \
                 the subagent limit must be between 1 and 50, or 0 for none"
                    .into(),
            ));
        }
        let mut value = self.value.write().await;
        let settings = with_stored_defaults(settings, Some(&value));
        self.store(&mut value, settings).await
    }

    /// Turns the Thread groups switch on or off (ADR-145) and leaves every
    /// other setting as it is stored, under the same write lock, so a device
    /// that read another computer's settings can never copy them here.
    pub async fn set_thread_groups(
        &self,
        enabled: bool,
    ) -> Result<ThreadLifecycleSettings, ManagerError> {
        let mut value = self.value.write().await;
        let settings = ThreadLifecycleSettings {
            thread_groups: Some(enabled),
            ..value.clone()
        };
        self.store(&mut value, settings).await
    }

    pub(crate) fn subscribe_thread_moves(&self) -> tokio::sync::broadcast::Receiver<bool> {
        self.thread_moves.subscribe()
    }

    pub(crate) async fn set_thread_moves(
        &self,
        enabled: bool,
    ) -> Result<ThreadLifecycleSettings, ManagerError> {
        let mut value = self.value.write().await;
        let settings = ThreadLifecycleSettings {
            thread_moves: Some(enabled),
            ..value.clone()
        };
        self.store(&mut value, settings).await
    }

    /// Saves `settings` over `value` (whose write lock the caller holds) and
    /// announces a change of the Thread groups switch. Every save comes
    /// through here, so this is where a locked setting is refused.
    async fn store(
        &self,
        value: &mut ThreadLifecycleSettings,
        settings: ThreadLifecycleSettings,
    ) -> Result<ThreadLifecycleSettings, ManagerError> {
        self.managed
            .authorize(&settings)
            .map_err(|error| match error.code {
                rein_protocol::ProtoErrorCode::Forbidden => ManagerError::Forbidden(error.message),
                _ => ManagerError::Internal(error.message),
            })?;
        let groups_changed = settings.thread_groups != value.thread_groups;
        if let Some(path) = &self.path {
            let bytes = self
                .managed
                .encode(path, &settings)
                .map_err(ManagerError::Internal)?;
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|error| ManagerError::Internal(error.to_string()))?;
            }
            if self
                .keep_aside
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                let mut aside = path.clone().into_os_string();
                aside.push(".corrupt");
                if let Err(error) = tokio::fs::copy(path, &aside).await {
                    tracing::warn!(path = %path.display(), %error, "the unreadable thread settings could not be kept aside");
                }
            }
            // The same save every small settings file uses: a unique temp
            // name, synced, renamed over the old file, and removed on error.
            let target = path.clone();
            tokio::task::spawn_blocking(move || {
                crate::text_generation::write_atomic(&target, &bytes)
            })
            .await
            .map_err(|error| ManagerError::Internal(error.to_string()))?
            .map_err(|error| {
                ManagerError::Internal(format!("could not save {}: {error}", path.display()))
            })?;
        }
        self.suggest_next_prompt.store(
            settings.suggests_next_prompt(),
            std::sync::atomic::Ordering::SeqCst,
        );
        if settings.thread_moves != value.thread_moves {
            let _ = self.thread_moves.send(settings.thread_moves == Some(true));
        }
        *value = settings.clone();
        if groups_changed {
            // No connection listening is not an error.
            let _ = self
                .thread_groups
                .send(settings.thread_groups == Some(true));
        }
        Ok(settings)
    }
}

/// The defaults with nothing settling on its own: what settings that cannot
/// be read stand for.
fn never_settling() -> ThreadLifecycleSettings {
    ThreadLifecycleSettings {
        auto_settle_after_days: None,
        settle_on_merge: false,
        ..ThreadLifecycleSettings::default()
    }
}

/// Every setting in `bytes` that can still be read and is allowed, over
/// [`never_settling`], so one bad value does not discard the others.
fn salvage(bytes: &[u8]) -> ThreadLifecycleSettings {
    let mut kept = never_settling();
    let Ok(serde_json::Value::Object(stored)) = serde_json::from_slice(bytes) else {
        return kept;
    };
    for (name, value) in stored {
        let Ok(serde_json::Value::Object(mut fields)) = serde_json::to_value(&kept) else {
            break;
        };
        fields.insert(name, value);
        if let Ok(next) = serde_json::from_value::<ThreadLifecycleSettings>(fields.into())
            && next.is_valid()
        {
            kept = next;
        }
    }
    kept
}

/// The file in `bytes`, which could not be read in full, as a policy sees it:
/// what settles threads counts as chosen, so an administrator's default never
/// replaces a **Never** that was lost. A locked value still applies.
fn settling_as_chosen(bytes: &[u8]) -> Vec<u8> {
    let mut stored: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(bytes).unwrap_or_default();
    for name in ["auto_settle_after_days", "settle_on_merge"] {
        stored.entry(name).or_insert(serde_json::Value::Null);
    }
    serde_json::Value::Object(stored).to_string().into_bytes()
}

/// `settings` with what it left out filled in: its snooze options and
/// **Suggest next prompt** are the ones it carries, else `previous`'s, else
/// the defaults (T3's snooze options; suggestions on), and so is keeping the
/// computer awake (ADR-262; on) and the subagent limit
/// (ADR-273; none), and the Thread groups
/// switch is its own, else `previous`'s, else off (ADR-145). A stored file
/// from before any of them has none, and so does a save from an older client.
fn with_stored_defaults(
    mut settings: ThreadLifecycleSettings,
    previous: Option<&ThreadLifecycleSettings>,
) -> ThreadLifecycleSettings {
    if settings.snooze_presets.is_none() {
        settings.snooze_presets = Some(
            previous
                .map(ThreadLifecycleSettings::snooze_presets_or_default)
                .unwrap_or_else(rein_protocol::default_snooze_presets),
        );
    }
    if settings.suggest_next_prompt.is_none() {
        settings.suggest_next_prompt = Some(
            previous
                .map(ThreadLifecycleSettings::suggests_next_prompt)
                .unwrap_or(true),
        );
    }
    if settings.keep_awake.is_none() {
        settings.keep_awake = Some(previous.is_none_or(ThreadLifecycleSettings::keeps_awake));
    }
    if settings.max_active_subagents.is_none() {
        settings.max_active_subagents =
            Some(previous.and_then(|s| s.max_active_subagents).unwrap_or(0));
    }
    if settings.thread_moves.is_none() {
        settings.thread_moves = Some(previous.and_then(|s| s.thread_moves) == Some(true));
    }
    if settings.thread_groups.is_none() {
        settings.thread_groups =
            Some(previous.and_then(|previous| previous.thread_groups) == Some(true));
    }
    settings
}

/// The events the `lifecycle_v2` migration appends to one thread.
///
/// Before ADR-056 nothing about settlement was stored. This replays the log
/// through the old predicate ([`LegacyState`]) as of `anchor`, the
/// migration's first attempt, and writes down what the person saw then:
///
/// - a thread the old 24-hour rule or an acknowledgement had settled gets a
///   stored `settled` event dated to its old last activity, so it does not
///   come back to Active;
/// - an old Working pin that was still in effect, and still is, becomes a
///   durable pin (ADR-056 records this as T3 behaviour);
/// - everything else (old Done threads) is already Active under the new
///   replay, and unread exactly when its last turn was never acknowledged.
///
/// The first attempt runs with `anchor == now`. When another thread's append
/// fails the marker stays unset and the migration runs again at a later
/// start, still anchored to the first attempt: only events at or before the
/// anchor feed the old rule, so days of idling or a snooze set since cannot
/// change its answer. A thread the old rule had settled is settled only if
/// what happened after the anchor (a new turn, a reopen) would not have
/// brought it back anyway.
///
/// A thread whose log already holds an ADR-056 placement is left alone. Only
/// this daemon writes those events, so the thread was migrated already or
/// placed under the new rules (an un-settle, a durable pin, a per-thread
/// auto-settle choice), and the old predicate, which cannot read them, must
/// not overrule it. A visit is not a placement and does not count.
///
/// Running it twice appends nothing the second time.
pub fn lifecycle_v2_events(
    meta: &ThreadMeta,
    domain: &[ThreadEvent],
    anchor: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Vec<ThreadEvent> {
    if domain
        .iter()
        .any(|event| event.is_lifecycle_v2() && !matches!(event, ThreadEvent::Visited { .. }))
    {
        return Vec::new();
    }
    let (before, after): (Vec<ThreadEvent>, Vec<ThreadEvent>) = domain
        .iter()
        .cloned()
        .partition(|event| event.at() <= anchor);
    let mut legacy = LegacyState::replay(meta.created_at, &before);
    let ran_a_turn = before
        .iter()
        .any(|event| matches!(event, ThreadEvent::TurnStarted { .. }));
    // The old restore placed an import or a fork that never ran in Done with
    // its hand down; that placement was never journaled.
    if (meta.imported.is_some() || meta.forked_from.is_some()) && !ran_a_turn {
        legacy.place_imported();
    }
    let state = apply_all(ThreadState::new(meta.created_at), domain);
    let mut events = Vec::new();
    if legacy.pinned() && state.pinned() && state.legacy_pin {
        events.push(ThreadEvent::Pinned {
            order_key: None,
            at: now,
        });
    }
    if legacy.tab_for(anchor) == ThreadTab::Settled && !state.is_settled() {
        let settled = ThreadEvent::Settled {
            settled_at: legacy.last_activity,
            auto: true,
            migrated: true,
            at: now,
        };
        // Had the first attempt stored the settle, would it still stand?
        let replayed: Vec<ThreadEvent> = before
            .into_iter()
            .chain(std::iter::once(settled.clone()))
            .chain(after)
            .collect();
        if apply_all(ThreadState::new(meta.created_at), &replayed).is_settled() {
            events.push(settled);
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::{HarnessKind, HostId, SettledOverride, ThreadId, TurnStatus};

    #[tokio::test]
    async fn thread_moves_are_opt_in_and_survive_an_older_save() {
        let store = ThreadLifecycleSettingsStore::in_memory(Default::default());
        let mut events = store.subscribe_thread_moves();
        assert_eq!(store.get().await.thread_moves, Some(false));
        store.set_thread_moves(true).await.unwrap();
        assert!(events.recv().await.unwrap());
        store
            .set(ThreadLifecycleSettings {
                thread_moves: None,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(store.get().await.thread_moves, Some(true));
    }

    #[tokio::test]
    async fn settings_save_twice_over_an_existing_file_and_leave_no_temp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("thread-lifecycle.json");
        let store = ThreadLifecycleSettingsStore::load(path.clone()).await;
        let first = ThreadLifecycleSettings {
            auto_settle_after_days: Some(3),
            ..ThreadLifecycleSettings::default()
        };
        store.set(first).await.expect("first save");
        let second = ThreadLifecycleSettings {
            auto_settle_after_days: None,
            keep_pull_requests: true,
            ..ThreadLifecycleSettings::default()
        };
        store
            .set(second.clone())
            .await
            .expect("save over the existing file");
        assert_eq!(store.get().await, second);
        assert_eq!(
            ThreadLifecycleSettingsStore::load(path.clone())
                .await
                .get()
                .await,
            second,
            "the second save is what a restart reads"
        );
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().expect("parent"))
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name())
            .filter(|name| name != "thread-lifecycle.json")
            .collect();
        assert!(leftovers.is_empty(), "no temp files: {leftovers:?}");
    }

    #[tokio::test]
    async fn only_a_missing_settings_file_means_the_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = ThreadLifecycleSettingsStore::load(dir.path().join("missing.json")).await;
        assert_eq!(missing.get().await.auto_settle_after_days, Some(7));
        assert!(missing.get().await.settle_on_merge);

        let garbage = dir.path().join("garbage.json");
        std::fs::write(&garbage, b"\0\0{").expect("garbage");
        let out_of_range = dir.path().join("range.json");
        std::fs::write(&out_of_range, br#"{"auto_settle_after_days":200}"#).expect("range");
        // Reading a directory is an I/O error, not a missing file.
        let unreadable = dir.path().join("directory.json");
        std::fs::create_dir(&unreadable).expect("directory");
        for path in [garbage, out_of_range, unreadable] {
            let loaded = ThreadLifecycleSettingsStore::load(path.clone())
                .await
                .get()
                .await;
            assert_eq!(loaded.auto_settle_after_days, None, "{}", path.display());
            assert!(!loaded.settle_on_merge, "{}", path.display());
        }
    }

    #[tokio::test]
    async fn one_bad_setting_keeps_the_others_and_the_file_is_kept_aside() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("thread-lifecycle.json");
        let stored = br#"{"auto_settle_after_days":3,"settle_on_merge":true,"continue_after_restart":false,"snooze_presets":[{"kind":"after","minutes":0}]}"#;
        std::fs::write(&path, stored).expect("file");
        let store = ThreadLifecycleSettingsStore::load(path.clone()).await;
        let loaded = store.get().await;
        assert_eq!(loaded.auto_settle_after_days, Some(3));
        assert!(loaded.settle_on_merge);
        assert!(!loaded.continue_after_restart);
        assert_eq!(
            loaded.snooze_presets,
            Some(rein_protocol::default_snooze_presets()),
            "only the bad options fall back"
        );

        let aside = dir.path().join("thread-lifecycle.json.corrupt");
        assert!(!aside.exists(), "nothing replaced the file yet");
        store.set_thread_groups(true).await.expect("save");
        assert_eq!(std::fs::read(&aside).expect("kept aside"), stored);
        // The next save has a good file to replace and leaves the copy alone.
        store.set_thread_groups(false).await.expect("save again");
        assert_eq!(std::fs::read(&aside).expect("still there"), stored);
    }

    #[tokio::test]
    async fn snooze_options_round_trip_and_survive_a_save_without_them() {
        use rein_protocol::{SnoozePresetDay, SnoozePresetSetting};
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("thread-lifecycle.json");
        // A file written before snooze options existed reads as T3's defaults.
        std::fs::write(&path, br#"{"auto_settle_after_days":5}"#).expect("old file");
        let store = ThreadLifecycleSettingsStore::load(path.clone()).await;
        let loaded = store.get().await;
        assert_eq!(loaded.auto_settle_after_days, Some(5));
        assert_eq!(
            loaded.snooze_presets,
            Some(rein_protocol::default_snooze_presets())
        );

        let custom = vec![
            SnoozePresetSetting::After { minutes: 30 },
            SnoozePresetSetting::At {
                day: SnoozePresetDay::Friday,
                time: "21:00".into(),
            },
        ];
        let saved = store
            .set(ThreadLifecycleSettings {
                snooze_presets: Some(custom.clone()),
                ..loaded.clone()
            })
            .await
            .expect("save options");
        assert_eq!(saved.snooze_presets.as_deref(), Some(custom.as_slice()));

        // An older client saves without the field; the stored options stay.
        let older: ThreadLifecycleSettings =
            serde_json::from_value(serde_json::json!({ "auto_settle_after_days": 9 }))
                .expect("older client's settings");
        assert_eq!(older.snooze_presets, None);
        let kept = store.set(older).await.expect("older save");
        assert_eq!(kept.auto_settle_after_days, Some(9));
        assert_eq!(kept.snooze_presets.as_deref(), Some(custom.as_slice()));
        let reread = ThreadLifecycleSettingsStore::load(path).await.get().await;
        assert_eq!(reread, kept, "a restart reads the kept options");

        // An empty list is a real choice (menus offer only Custom).
        let empty = store
            .set(ThreadLifecycleSettings {
                snooze_presets: Some(Vec::new()),
                ..kept
            })
            .await
            .expect("empty list");
        assert_eq!(empty.snooze_presets, Some(Vec::new()));
    }

    #[tokio::test]
    async fn invalid_snooze_options_are_refused() {
        use rein_protocol::{SnoozePresetDay, SnoozePresetSetting};
        let store = ThreadLifecycleSettingsStore::in_memory(ThreadLifecycleSettings::default());
        let at = |time: &str| SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time: time.into(),
        };
        for presets in [
            vec![SnoozePresetSetting::After { minutes: 0 }],
            vec![SnoozePresetSetting::After {
                minutes: rein_protocol::MAX_SNOOZE_PRESET_MINUTES + 1,
            }],
            vec![at("24:00")],
            vec![at("9:00")],
            vec![at("09:60")],
            vec![at("ab:cd")],
            vec![SnoozePresetSetting::After { minutes: 60 }; 9],
        ] {
            let refused = store
                .set(ThreadLifecycleSettings {
                    snooze_presets: Some(presets.clone()),
                    ..ThreadLifecycleSettings::default()
                })
                .await;
            assert!(refused.is_err(), "{presets:?}");
        }
        assert_eq!(
            store.get().await,
            ThreadLifecycleSettings::default(),
            "a refused save changes nothing"
        );
        for presets in [
            vec![at("00:00"), at("23:59")],
            vec![SnoozePresetSetting::After {
                minutes: rein_protocol::MAX_SNOOZE_PRESET_MINUTES,
            }],
            vec![SnoozePresetSetting::After { minutes: 60 }; 8],
        ] {
            store
                .set(ThreadLifecycleSettings {
                    snooze_presets: Some(presets.clone()),
                    ..ThreadLifecycleSettings::default()
                })
                .await
                .unwrap_or_else(|error| panic!("{presets:?}: {error}"));
        }
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000 + seconds, 0).unwrap()
    }

    const DAY: i64 = 24 * 3600;

    fn meta() -> ThreadMeta {
        ThreadMeta::for_tests(
            ThreadId::new("th_migrate"),
            HostId::new("host_local"),
            HarnessKind::Codex,
            at(0),
        )
    }

    fn finished(start: i64, end: i64) -> Vec<ThreadEvent> {
        vec![
            ThreadEvent::TurnQueued { at: at(start) },
            ThreadEvent::TurnStarted { at: at(start) },
            ThreadEvent::TurnCompleted {
                status: TurnStatus::Completed,
                at: at(end),
            },
        ]
    }

    fn migrated(domain: &[ThreadEvent], now: DateTime<Utc>) -> ThreadState {
        let mut all = domain.to_vec();
        all.extend(lifecycle_v2_events(&meta(), domain, now, now));
        apply_all(ThreadState::new(at(0)), &all)
    }

    #[test]
    fn a_thread_the_24_hour_rule_settled_stays_settled() {
        let domain = finished(1, 2);
        let state = migrated(&domain, at(3 * DAY));
        assert!(state.is_settled());
        assert_eq!(state.settled_at, Some(at(2)));
        // A recent one stays Active and unread.
        let recent = migrated(&domain, at(100));
        assert!(!recent.is_settled());
        assert!(rein_core::is_unread(&recent));
    }

    #[test]
    fn an_acknowledged_thread_stays_settled_and_read() {
        let mut domain = finished(1, 2);
        domain.push(ThreadEvent::Acknowledge { at: at(3) });
        let state = migrated(&domain, at(100));
        assert!(state.is_settled());
        assert!(!rein_core::is_unread(&state));
    }

    #[test]
    fn manual_moves_and_reopen_migrate_to_their_new_meaning() {
        let mut settled = finished(1, 2);
        settled.push(ThreadEvent::ManualMove {
            tab: ThreadTab::Settled,
            pinned: false,
            at: at(3),
        });
        assert!(lifecycle_v2_events(&meta(), &settled, at(100), at(100)).is_empty());
        assert!(migrated(&settled, at(100)).is_settled());

        let mut done = settled.clone();
        done.push(ThreadEvent::ManualMove {
            tab: ThreadTab::Done,
            pinned: false,
            at: at(4),
        });
        let state = migrated(&done, at(100));
        assert!(!state.is_settled(), "a manual Done stays Active");

        let mut reopened = finished(1, 2);
        reopened.push(ThreadEvent::Acknowledge { at: at(3) });
        reopened.push(ThreadEvent::Reopen { at: at(4) });
        let state = migrated(&reopened, at(100));
        assert!(!state.is_settled());
    }

    #[test]
    fn a_legacy_pin_in_effect_becomes_durable() {
        let mut domain = finished(1, 2);
        domain.push(ThreadEvent::ManualMove {
            tab: ThreadTab::Working,
            pinned: true,
            at: at(3),
        });
        let events = lifecycle_v2_events(&meta(), &domain, at(30 * DAY), at(30 * DAY));
        assert!(matches!(events.as_slice(), [ThreadEvent::Pinned { .. }]));
        let mut all = domain.clone();
        all.extend(events);
        all.extend(finished(30 * DAY, 30 * DAY + 1));
        let state = apply_all(ThreadState::new(at(0)), &all);
        assert_eq!(state.pinned_at, Some(at(3)), "the next turn keeps the pin");

        // An old pin the next turn already ended is not revived.
        let mut ended = domain;
        ended.extend(finished(10, 11));
        assert!(lifecycle_v2_events(&meta(), &ended, at(100), at(100)).is_empty());
    }

    #[test]
    fn an_old_import_lands_active_not_unread() {
        let mut imported = meta();
        imported.imported = Some(crate::journal::ImportedOrigin::for_tests());
        let events = lifecycle_v2_events(&imported, &[], at(30 * DAY), at(30 * DAY));
        assert!(
            events.is_empty(),
            "the old placement was Done, which is Active"
        );
        let state = apply_all(ThreadState::new(at(0)), &events);
        assert!(!rein_core::is_unread(&state));
    }

    #[test]
    fn the_migration_is_idempotent() {
        let mut domain = finished(1, 2);
        domain.push(ThreadEvent::ManualMove {
            tab: ThreadTab::Working,
            pinned: true,
            at: at(3),
        });
        let first = lifecycle_v2_events(&meta(), &domain, at(100), at(100));
        assert!(!first.is_empty());
        domain.extend(first);
        assert!(lifecycle_v2_events(&meta(), &domain, at(100), at(200)).is_empty());
    }

    /// The migration runs again at the next start when another thread's
    /// append failed. Whatever this daemon recorded for the thread since the
    /// first run must survive that re-run, even though the old 24-hour rule
    /// would still call the thread settled.
    #[test]
    fn a_rerun_keeps_what_was_placed_under_the_new_rules() {
        let later = at(30 * DAY);

        // Settled by the first run, then brought back by the person.
        let mut unsettled = finished(1, 2);
        let first = lifecycle_v2_events(&meta(), &unsettled, at(3 * DAY), at(3 * DAY));
        assert!(matches!(first.as_slice(), [ThreadEvent::Settled { .. }]));
        unsettled.extend(first);
        unsettled.push(ThreadEvent::Unsettled {
            restore: false,
            restore_unsettled_at: None,
            at: at(4 * DAY),
        });
        assert!(lifecycle_v2_events(&meta(), &unsettled, at(3 * DAY), later).is_empty());
        let state = migrated(&unsettled, later);
        assert!(!state.is_settled(), "the un-settle stands");
        assert_eq!(state.settled_override, Some(SettledOverride::Active));

        // Pinned by the person under the new rules: re-settling would drop
        // the pin.
        let mut pinned = finished(1, 2);
        pinned.push(ThreadEvent::Pinned {
            order_key: Some("a0".into()),
            at: at(3),
        });
        assert!(lifecycle_v2_events(&meta(), &pinned, at(2), later).is_empty());
        assert!(migrated(&pinned, later).pinned());

        // Auto-settle set to Never for this thread.
        let mut never = finished(1, 2);
        never.push(ThreadEvent::AutoSettleSet {
            enabled: false,
            at: at(3),
        });
        assert!(lifecycle_v2_events(&meta(), &never, at(2), later).is_empty());
        let state = migrated(&never, later);
        assert!(!state.is_settled());
        assert_eq!(state.auto_settle_disabled_at, Some(at(3)));
    }

    fn is_migrated_settle(events: &[ThreadEvent]) -> bool {
        matches!(events, [ThreadEvent::Settled { migrated: true, .. }])
    }

    /// A re-run judges the old rule at the first attempt, not at its own
    /// start: a thread that was Active at the upgrade stays Active however
    /// long it idled before the re-run.
    #[test]
    fn a_rerun_does_not_settle_a_thread_that_was_active_at_the_anchor() {
        let domain = finished(1, 2);
        let anchor = at(100);
        let later = at(30 * DAY);
        assert!(lifecycle_v2_events(&meta(), &domain, anchor, later).is_empty());
        let mut all = domain.clone();
        all.extend(lifecycle_v2_events(&meta(), &domain, anchor, later));
        assert!(!apply_all(ThreadState::new(at(0)), &all).is_settled());
        // The same thread judged at its own start would have been settled.
        assert!(is_migrated_settle(&lifecycle_v2_events(
            &meta(),
            &domain,
            later,
            later
        )));
    }

    /// A snooze the person set after the upgrade was never seen by the old
    /// rule, so it cannot change what a re-run decides.
    #[test]
    fn a_snooze_after_the_anchor_does_not_change_a_rerun() {
        let later = at(30 * DAY);
        let snooze = |at_time, until| ThreadEvent::Snooze {
            until: Some(until),
            at: at_time,
        };

        // Settled at the anchor; a long snooze set since still settles.
        let anchor = at(3 * DAY);
        let plain = finished(1, 2);
        let mut snoozed = plain.clone();
        snoozed.push(snooze(at(4 * DAY), at(90 * DAY)));
        assert!(is_migrated_settle(&lifecycle_v2_events(
            &meta(),
            &plain,
            anchor,
            later
        )));
        assert!(is_migrated_settle(&lifecycle_v2_events(
            &meta(),
            &snoozed,
            anchor,
            later
        )));

        // Active at the anchor; a short snooze set since, long expired by the
        // re-run, does not settle it either.
        let anchor = at(100);
        let mut expired = plain.clone();
        expired.push(snooze(at(200), at(300)));
        assert!(lifecycle_v2_events(&meta(), &plain, anchor, later).is_empty());
        assert!(lifecycle_v2_events(&meta(), &expired, anchor, later).is_empty());
    }

    /// A visit cannot place a thread, and the old rule ignores it, so a log
    /// that ends in one is still migrated.
    #[test]
    fn a_thread_ending_in_a_visit_is_still_migrated_on_a_rerun() {
        let anchor = at(3 * DAY);
        let later = at(30 * DAY);
        let mut domain = finished(1, 2);
        domain.push(ThreadEvent::Visited { at: at(4 * DAY) });
        let events = lifecycle_v2_events(&meta(), &domain, anchor, later);
        assert!(is_migrated_settle(&events));
        domain.extend(events);
        let state = apply_all(ThreadState::new(at(0)), &domain);
        assert!(state.is_settled());
        assert_eq!(state.settled_at, Some(at(2)));
    }

    /// Work after the anchor would have brought back a thread the first
    /// attempt settled, so the re-run does not settle it behind that work.
    #[test]
    fn a_rerun_does_not_settle_a_thread_that_worked_after_the_anchor() {
        let anchor = at(3 * DAY);
        let mut domain = finished(1, 2);
        domain.extend(finished(4 * DAY, 4 * DAY + 1));
        assert!(lifecycle_v2_events(&meta(), &domain, anchor, at(4 * DAY + 100)).is_empty());

        let mut reopened = finished(1, 2);
        reopened.push(ThreadEvent::Reopen { at: at(4 * DAY) });
        assert!(lifecycle_v2_events(&meta(), &reopened, anchor, at(30 * DAY)).is_empty());
    }

    /// ADR-145: the Thread groups switch is off by default, a save from a
    /// client that predates it keeps it, and every change is announced.
    #[tokio::test]
    async fn the_thread_groups_switch_survives_older_saves_and_is_announced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thread-lifecycle.json");
        let store = ThreadLifecycleSettingsStore::load(path.clone()).await;
        assert!(!store.thread_groups().await, "off by default");
        let mut changes = store.subscribe_thread_groups();
        let on = ThreadLifecycleSettings {
            thread_groups: Some(true),
            ..ThreadLifecycleSettings::default()
        };
        store.set(on).await.unwrap();
        assert!(changes.try_recv().unwrap(), "turning it on is announced");
        // An older client's save carries no switch: it stays on.
        let older = ThreadLifecycleSettings {
            auto_settle_after_days: Some(3),
            thread_groups: None,
            ..ThreadLifecycleSettings::default()
        };
        let saved = store.set(older).await.unwrap();
        assert_eq!(saved.thread_groups, Some(true));
        assert!(
            changes.try_recv().is_err(),
            "nothing changed, nothing announced"
        );
        // A file from before the switch reads as off.
        tokio::fs::write(
            &path,
            br#"{"auto_settle_after_days":7,"settle_on_merge":true,"keep_pull_requests":false}"#,
        )
        .await
        .unwrap();
        let reloaded = ThreadLifecycleSettingsStore::load(path.clone()).await;
        assert_eq!(reloaded.get().await.thread_groups, Some(false));
        // And the saved value reloads.
        store
            .set(ThreadLifecycleSettings {
                thread_groups: Some(true),
                ..ThreadLifecycleSettings::default()
            })
            .await
            .unwrap();
        assert!(
            ThreadLifecycleSettingsStore::load(path)
                .await
                .thread_groups()
                .await
        );
    }

    #[tokio::test]
    async fn settings_persist_and_reject_out_of_range_days() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thread-lifecycle.json");
        let store = ThreadLifecycleSettingsStore::load(path.clone()).await;
        assert_eq!(store.get().await, ThreadLifecycleSettings::default());
        let never = ThreadLifecycleSettings {
            auto_settle_after_days: None,
            settle_on_merge: false,
            keep_pull_requests: true,
            snooze_presets: Some(rein_protocol::default_snooze_presets()),
            continue_after_restart: true,
            thread_groups: Some(false),
            thread_moves: Some(false),
            suggest_next_prompt: Some(false),
            keep_awake: Some(false),
            max_active_subagents: Some(3),
        };
        store.set(never.clone()).await.unwrap();
        assert!(
            store
                .set(ThreadLifecycleSettings {
                    auto_settle_after_days: Some(91),
                    ..never.clone()
                })
                .await
                .is_err()
        );
        let reloaded = ThreadLifecycleSettingsStore::load(path).await;
        assert_eq!(reloaded.get().await, never);
        // The switch adapters read without waiting follows the saved value.
        assert!(!store.suggest_next_prompt());
        assert!(!reloaded.suggest_next_prompt());
    }

    /// A settings file written before suggested prompts (ADR-143) turns them on.
    #[tokio::test]
    async fn an_older_settings_file_suggests_next_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thread-lifecycle.json");
        std::fs::write(
            &path,
            br#"{"auto_settle_after_days":7,"settle_on_merge":true,"keep_pull_requests":false}"#,
        )
        .unwrap();
        let store = ThreadLifecycleSettingsStore::load(path).await;
        assert_eq!(store.get().await.suggest_next_prompt, Some(true));
        assert!(store.suggest_next_prompt());
    }

    /// Keeping the computer awake (ADR-262) is on until the person turns it
    /// off, and a client that predates it never turns it back on.
    #[tokio::test]
    async fn an_older_save_keeps_the_computer_free_to_sleep() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thread-lifecycle.json");
        let older =
            r#"{"auto_settle_after_days":14,"settle_on_merge":true,"keep_pull_requests":false}"#;
        std::fs::write(&path, older).unwrap();
        let store = ThreadLifecycleSettingsStore::load(path.clone()).await;
        assert_eq!(store.get().await.keep_awake, Some(true));
        store
            .set(ThreadLifecycleSettings {
                keep_awake: Some(false),
                ..store.get().await
            })
            .await
            .unwrap();
        let legacy: ThreadLifecycleSettings = serde_json::from_str(older).unwrap();
        assert_eq!(legacy.keep_awake, None);
        assert_eq!(store.set(legacy).await.unwrap().keep_awake, Some(false));
        let reloaded = ThreadLifecycleSettingsStore::load(path).await;
        assert!(!reloaded.get().await.keeps_awake());
    }

    /// The subagent limit (ADR-273) is none until the person sets one, and a
    /// client that predates it never takes it away.
    #[tokio::test]
    async fn an_older_save_keeps_the_subagent_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thread-lifecycle.json");
        let older =
            r#"{"auto_settle_after_days":14,"settle_on_merge":true,"keep_pull_requests":false}"#;
        std::fs::write(&path, older).unwrap();
        let store = ThreadLifecycleSettingsStore::load(path.clone()).await;
        assert_eq!(store.get().await.max_active_subagents, Some(0));
        assert_eq!(store.get().await.active_subagent_limit(), None);
        let limited = |limit| ThreadLifecycleSettings {
            max_active_subagents: Some(limit),
            ..ThreadLifecycleSettings::default()
        };
        store.set(limited(2)).await.unwrap();
        assert!(store.set(limited(51)).await.is_err());
        let legacy: ThreadLifecycleSettings = serde_json::from_str(older).unwrap();
        assert_eq!(legacy.max_active_subagents, None);
        store.set(legacy).await.unwrap();
        let reloaded = ThreadLifecycleSettingsStore::load(path).await;
        assert_eq!(reloaded.get().await.active_subagent_limit(), Some(2));
        // Only a save that says so ends it.
        store.set(limited(0)).await.unwrap();
        assert_eq!(store.get().await.active_subagent_limit(), None);
    }

    /// A save from a client that predates **Suggest next prompt** leaves it
    /// out; that keeps what the person chose instead of turning it back on.
    #[tokio::test]
    async fn a_legacy_save_keeps_suggestions_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thread-lifecycle.json");
        let store = ThreadLifecycleSettingsStore::load(path.clone()).await;
        let off = ThreadLifecycleSettings {
            suggest_next_prompt: Some(false),
            ..store.get().await
        };
        store.set(off).await.unwrap();

        let legacy: ThreadLifecycleSettings = serde_json::from_str(
            r#"{"auto_settle_after_days":14,"settle_on_merge":true,"keep_pull_requests":false}"#,
        )
        .unwrap();
        assert_eq!(legacy.suggest_next_prompt, None);
        let saved = store.set(legacy).await.unwrap();
        assert_eq!(saved.auto_settle_after_days, Some(14));
        assert_eq!(saved.suggest_next_prompt, Some(false));
        assert!(!store.suggest_next_prompt());
        let reloaded = ThreadLifecycleSettingsStore::load(path).await;
        assert_eq!(reloaded.get().await.suggest_next_prompt, Some(false));
        assert!(!reloaded.suggest_next_prompt());
    }
}
