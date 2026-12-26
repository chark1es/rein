//! What this computer is, how loaded it is, and the few preferences an agent
//! may change. For another computer, what it is and how loaded it says it is:
//! its preferences are read and changed only there.
//!
//! The preferences are named one by one, so a new setting is out of reach
//! until someone adds it here. Folders, permissions, switches that let work
//! start or travel on its own, and accounts are left to the person.

use std::sync::Arc;
use std::time::Duration;

use rein_mcp::provider::ToolError;
use rein_mcp::types::CallToolResult;
use rein_protocol::{
    LoadLevel, MachineAppearance, MachineCapacity, MachineColor, ThreadFilter,
    ThreadLifecycleSettings,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::{AgentToolsProvider, structured};
use super::EnvironmentServices;
use crate::computer_name;
use crate::host_load::levels::{Sample, cpu_grade, disk_grade, memory_grade, worst_volume};
use crate::host_load::system::SystemReader;
use crate::host_load::{ProjectVolumes, VolumeSource};
use crate::subagents::RemoteLoad;
use crate::subagents::wire::RemoteMachineLoad;

/// The longest branch prefix, in characters.
pub(super) const MAX_PREFIX_CHARS: usize = 60;
/// The most days a thread may stay quiet before it settles.
pub(super) const MAX_SETTLE_DAYS: u8 = 90;

/// How long one reading may take: a stuck network volume can block it.
const SAMPLE_WAIT: Duration = Duration::from_secs(10);

const MIB: u64 = 1024 * 1024;

/// One read of settings and the write based on it at a time, so two calls do
/// not undo each other's fields.
static SAVING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadArgs {
    machine: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChangeArgs {
    name: Option<String>,
    color: Option<String>,
    branch_prefix: Option<String>,
    auto_settle_after_days: Option<u8>,
    settle_on_merge: Option<bool>,
    keep_pull_requests: Option<bool>,
}

/// A change whose every field was checked before any is saved.
#[derive(Debug, PartialEq)]
struct Change {
    /// `Some(None)` names the computer after its host.
    name: Option<Option<String>>,
    color: Option<Option<MachineColor>>,
    branch_prefix: Option<String>,
    /// `Some(None)` is never.
    settle_days: Option<Option<u8>>,
    settle_on_merge: Option<bool>,
    keep_pull_requests: Option<bool>,
}

impl ChangeArgs {
    fn check(self) -> Result<Change, ToolError> {
        if self == Self::default() {
            return Err(ToolError::invalid("pass at least one preference to change"));
        }
        let name = self
            .name
            .map(|name| rein_protocol::normalize_computer_name(&name))
            .transpose()
            .map_err(|error| ToolError::invalid(error.to_string()))?;
        let color = self
            .color
            .map(|color| match color.as_str() {
                "none" => Ok(None),
                _ => serde_json::from_value(json!(color)).map(Some),
            })
            .transpose()
            .map_err(|_| {
                ToolError::invalid("color is none, graphite, teal, moss, violet, rose or copper")
            })?;
        if self
            .branch_prefix
            .as_ref()
            .is_some_and(|prefix| prefix.chars().count() > MAX_PREFIX_CHARS)
        {
            return Err(ToolError::invalid(format!(
                "branch_prefix is at most {MAX_PREFIX_CHARS} characters"
            )));
        }
        let settle_days = match self.auto_settle_after_days {
            None => None,
            Some(0) => Some(None),
            Some(days) if days <= MAX_SETTLE_DAYS => Some(Some(days)),
            Some(_) => {
                return Err(ToolError::invalid(format!(
                    "auto_settle_after_days is 0 (never) to {MAX_SETTLE_DAYS}"
                )));
            }
        };
        Ok(Change {
            name,
            color,
            branch_prefix: self.branch_prefix,
            settle_days,
            settle_on_merge: self.settle_on_merge,
            keep_pull_requests: self.keep_pull_requests,
        })
    }
}

impl Change {
    fn touches_threads(&self) -> bool {
        self.settle_days.is_some()
            || self.settle_on_merge.is_some()
            || self.keep_pull_requests.is_some()
    }

    /// `settings` with this change, every other field as it was.
    fn onto(&self, mut settings: ThreadLifecycleSettings) -> ThreadLifecycleSettings {
        if let Some(days) = self.settle_days {
            settings.auto_settle_after_days = days;
        }
        if let Some(on) = self.settle_on_merge {
            settings.settle_on_merge = on;
        }
        if let Some(on) = self.keep_pull_requests {
            settings.keep_pull_requests = on;
        }
        settings
    }
}

/// One reading, graded as rein's own load warnings grade it. It is a single
/// look: the warnings also wait for a shortage to last.
fn pressure(sample: &Sample) -> Value {
    let disk = worst_volume(LoadLevel::None, sample).map(|(_, volume)| volume);
    let round = |value: f64| (value * 100.0).round() / 100.0;
    json!({
        "memory": {
            "level": memory_grade(LoadLevel::None, sample),
            "available_mib": sample.memory_available.map(|bytes| bytes / MIB),
            "total_mib": sample.memory_total.map(|bytes| bytes / MIB),
        },
        "disk": {
            "level": disk_grade(LoadLevel::None, sample),
            "free_mib": disk.map(|volume| volume.free / MIB),
            "total_mib": disk.map(|volume| volume.total / MIB),
        },
        "cpu": {
            "level": cpu_grade(LoadLevel::None, sample),
            "load_per_core": sample.load_per_core.map(round),
        },
    })
}

fn round(value: f32) -> f64 {
    (f64::from(value) * 100.0).round() / 100.0
}

/// What another computer said about its load, in the shape a local reading
/// has. A stale or missing sample gives no level, so it is never taken for a
/// free computer.
pub(super) fn remote_load(load: &RemoteMachineLoad) -> Value {
    let fresh = load.capacity.filter(|capacity| !capacity.is_stale());
    json!({
        "running_threads": load.running_threads,
        "worst": fresh.map(|capacity| capacity.worst()),
        "stale": load.capacity.is_some() && fresh.is_none(),
        "read_seconds_ago": load.capacity.map(|capacity| capacity.age_ms / 1000),
        "cpus": load.capacity.and_then(|capacity| capacity.cpu_cores).map(round),
        "pressure": fresh.map(|capacity| json!({
            "memory": {
                "level": capacity.memory,
                "available_mib": capacity.memory_available_bytes.map(|bytes| bytes / MIB),
                "total_mib": capacity.memory_total_bytes.map(|bytes| bytes / MIB),
            },
            "disk": {"level": capacity.disk},
            "cpu": {
                "level": capacity.cpu,
                "load_per_core": capacity.cpu_load_per_core.map(round),
                "free_cores": capacity.free_cores().map(round),
            },
        })),
    })
}

/// A load in a few words: "has room for more work, 12.0 GiB and 6.5 cores free".
pub(super) fn load_words(capacity: Option<MachineCapacity>) -> String {
    let Some(capacity) = capacity.filter(|capacity| !capacity.is_stale()) else {
        return "its load is not known now".to_owned();
    };
    let state = match capacity.worst() {
        LoadLevel::None => "has room for more work",
        LoadLevel::Elevated => "is getting short of resources",
        LoadLevel::Severe => "is nearly out of resources",
    };
    let free: Vec<String> = [
        capacity
            .memory_available_bytes
            .map(|bytes| format!("{:.1} GiB", bytes as f64 / (1024 * MIB) as f64)),
        capacity
            .free_cores()
            .map(|cores| format!("{cores:.1} cores")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if free.is_empty() {
        state.to_owned()
    } else {
        format!("{state}, {} free", free.join(" and "))
    }
}

/// `environment_read` for another computer.
fn remote_answer(found: &RemoteLoad) -> CallToolResult {
    let mut value = remote_load(&found.load);
    value["machine"] = json!(found.host);
    value["name"] = json!(found.name);
    value["this_computer"] = json!(false);
    value["platform"] = json!(found.load.platform);
    value["arch"] = json!(found.load.arch);
    structured(
        format!(
            "{} ({}, {}): {}. Threads running: {}.",
            found.name,
            found.load.platform,
            found.load.arch,
            load_words(found.load.capacity),
            found.load.running_threads,
        ),
        value,
    )
}

/// The worst level of the three; `None` when nothing could be read.
fn worst(sample: &Sample) -> Option<LoadLevel> {
    [
        memory_grade(LoadLevel::None, sample),
        disk_grade(LoadLevel::None, sample),
        cpu_grade(LoadLevel::None, sample),
    ]
    .into_iter()
    .flatten()
    .max()
}

impl AgentToolsProvider {
    async fn environment_preferences(&self, services: &EnvironmentServices) -> Value {
        let threads = self.manager.thread_lifecycle_settings().await;
        json!({
            "name": services.hosts.computer_name(),
            "name_is_custom": services.hosts.custom_computer_name().is_some(),
            "color": services.appearance.get().color,
            "branch_prefix": services.worktree_settings.get().branch_prefix,
            "auto_settle_after_days": threads.auto_settle_after_days.unwrap_or(0),
            "settle_on_merge": threads.settle_on_merge,
            "keep_pull_requests": threads.keep_pull_requests,
        })
    }

    /// This computer's load as a row of `machines_list` has it, read now.
    pub(super) async fn environment_own_load(&self, services: &EnvironmentServices) -> Value {
        let sample = self.environment_sample(services).await;
        json!({
            "running_threads": self.environment_running().await,
            "worst": sample.as_ref().and_then(worst),
            "stale": false,
            "read_seconds_ago": sample.as_ref().map(|_| 0),
            "cpus": sample.as_ref().and_then(|sample| sample.cores),
            "pressure": sample.as_ref().map(pressure),
        })
    }

    async fn environment_running(&self) -> usize {
        self.manager
            .list_threads(&ThreadFilter {
                host: Some(self.host.clone()),
                include_snoozed: true,
                include_children: true,
                include_side_chats: true,
                ..ThreadFilter::default()
            })
            .await
            .iter()
            .filter(|thread| thread.active_turn_id.is_some())
            .count()
    }

    /// `environment_read`: this computer, or the one `machine` names.
    pub(super) async fn environment_read(
        &self,
        services: &EnvironmentServices,
        args: ReadArgs,
    ) -> Result<CallToolResult, ToolError> {
        let Some(machine) = args.machine else {
            return self.environment_host(services).await;
        };
        let machine = machine.trim();
        if machine.is_empty() {
            return Err(ToolError::invalid("machine is an id or name, or left out"));
        }
        if machine == self.host.as_str() {
            return self.environment_host(services).await;
        }
        let Some(subagents) = &self.subagents else {
            return Err(ToolError::tool(
                "Other computers cannot be read from this one",
            ));
        };
        if subagents
            .is_this_computer(machine)
            .map_err(|error| ToolError::invalid(error.to_string()))?
        {
            return self.environment_host(services).await;
        }
        subagents
            .remote_machine_load(machine)
            .await
            .map(|found| remote_answer(&found))
            .map_err(|error| ToolError::tool(error.to_string()))
    }

    async fn environment_sample(&self, services: &EnvironmentServices) -> Option<Sample> {
        let paths = match &self.projects {
            Some(projects) => {
                ProjectVolumes {
                    data_dir: services.data_dir.clone(),
                    projects: Arc::clone(projects),
                }
                .paths()
                .await
            }
            None => vec![services.data_dir.clone()],
        };
        let read = tokio::task::spawn_blocking(move || SystemReader::default().sample(&paths));
        tokio::time::timeout(SAMPLE_WAIT, read).await.ok()?.ok()
    }

    async fn environment_host(
        &self,
        services: &EnvironmentServices,
    ) -> Result<CallToolResult, ToolError> {
        let sample = self.environment_sample(services).await;
        let running = self.environment_running().await;
        let summary = services
            .hosts
            .summaries()
            .into_iter()
            .find(|summary| services.hosts.is_local(&summary.host_id));
        let name = services.hosts.computer_name();
        let platform = summary
            .as_ref()
            .map_or(std::env::consts::OS, |summary| summary.platform.as_str());
        let cpus = std::thread::available_parallelism()
            .ok()
            .map(std::num::NonZero::get);
        let level = sample.as_ref().and_then(worst);
        let text = format!(
            "{name} ({platform}, {}). {} Threads running: {running}.",
            std::env::consts::ARCH,
            match level {
                None => "Its load could not be read.",
                Some(LoadLevel::None) => "It has room for more work.",
                Some(LoadLevel::Elevated) => "It is getting short of resources.",
                Some(LoadLevel::Severe) =>
                    "It is nearly out of resources: do not start heavy work here.",
            }
        );
        Ok(structured(
            text,
            json!({
                "machine": self.host,
                "name": name,
                "this_computer": true,
                "platform": platform,
                "arch": std::env::consts::ARCH,
                "cpus": cpus,
                "harnesses": summary.as_ref().map(|summary| &summary.harnesses),
                "harnesses_still_detecting": summary
                    .as_ref()
                    .is_some_and(|summary| summary.harnesses_detecting),
                "running_threads": running,
                "pressure": sample.as_ref().map(pressure),
                "worst": level,
                "preferences": self.environment_preferences(services).await,
            }),
        ))
    }

    pub(super) async fn environment_change(
        &self,
        services: &EnvironmentServices,
        args: ChangeArgs,
    ) -> Result<CallToolResult, ToolError> {
        let change = args.check()?;
        let _saving = SAVING.lock().await;
        // The prefix goes first: it is the one check only its store can make,
        // so a refusal leaves everything else as it was.
        let mut saved: Vec<&str> = Vec::new();
        if let Some(prefix) = change.branch_prefix.clone() {
            let store = Arc::clone(&services.worktree_settings);
            blocking(move || {
                let mut settings = store.get();
                settings.branch_prefix = prefix;
                store.set(settings).map(|_| ())
            })
            .await
            .map_err(|error| not_saved("branch_prefix", &saved, &error))?;
            saved.push("branch_prefix");
        }
        if change.touches_threads() {
            let settings = change.onto(self.manager.thread_lifecycle_settings().await);
            self.manager
                .set_thread_lifecycle_settings(settings)
                .await
                .map_err(|error| not_saved("the settle preferences", &saved, &error.to_string()))?;
            saved.push("the settle preferences");
        }
        if let Some(color) = change.color {
            let store = Arc::clone(&services.appearance);
            blocking(move || store.set(MachineAppearance { color }).map(|_| ()))
                .await
                .map_err(|error| not_saved("color", &saved, &error))?;
            saved.push("color");
        }
        if let Some(name) = change.name {
            // The file `reind name` writes: the daemon's name keeper reads it
            // within two seconds and gives rein-connect the new name.
            let data_dir = services.data_dir.clone();
            let hosts = Arc::clone(&services.hosts);
            blocking(move || {
                let stored = computer_name::rename_on_disk(&data_dir, name)
                    .map_err(|error| error.to_string())?;
                // Connected apps hear it now rather than at that read.
                hosts.set_computer_name(stored.name);
                Ok(())
            })
            .await
            .map_err(|error| not_saved("name", &saved, &error))?;
            saved.push("name");
        }
        Ok(structured(
            format!("Saved {}.", saved.join(", ")),
            json!({"preferences": self.environment_preferences(services).await}),
        ))
    }
}

async fn blocking(
    work: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(error.to_string()))
}

fn not_saved(what: &str, saved: &[&str], error: &str) -> ToolError {
    let before = if saved.is_empty() {
        "Nothing was changed.".to_owned()
    } else {
        format!("Already saved: {}.", saved.join(", "))
    };
    ToolError::tool(format!("could not save {what}: {error}. {before}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_load::levels::Volume;

    const GIB: u64 = 1024 * MIB;

    fn check(args: Value) -> Result<Change, ToolError> {
        serde_json::from_value::<ChangeArgs>(args)
            .map_err(|error| ToolError::invalid(error.to_string()))?
            .check()
    }

    #[test]
    fn only_the_named_preferences_can_be_changed() {
        for refused in [
            json!({}),
            json!({"thread_moves": true}),
            json!({"continue_after_restart": true}),
            json!({"location": "/tmp"}),
            json!({"color": "red"}),
            json!({"auto_settle_after_days": 91}),
            json!({"auto_settle_after_days": -1}),
            json!({"name": "two\nlines"}),
            json!({"branch_prefix": "x".repeat(MAX_PREFIX_CHARS + 1)}),
        ] {
            assert!(check(refused.clone()).is_err(), "{refused}");
        }
    }

    #[test]
    fn none_never_and_empty_clear_a_preference() {
        let change = check(json!({"color": "none", "auto_settle_after_days": 0, "name": " "}))
            .expect("change");
        assert_eq!(change.color, Some(None));
        assert_eq!(change.settle_days, Some(None));
        assert_eq!(change.name, Some(None));
        assert_eq!(change.branch_prefix, None);
    }

    #[test]
    fn a_settle_change_keeps_every_other_thread_setting() {
        let before = ThreadLifecycleSettings {
            continue_after_restart: false,
            thread_moves: Some(true),
            ..ThreadLifecycleSettings::default()
        };
        let after = check(json!({"auto_settle_after_days": 3}))
            .expect("change")
            .onto(before.clone());
        assert_eq!(after.auto_settle_after_days, Some(3));
        assert_eq!(
            ThreadLifecycleSettings {
                auto_settle_after_days: before.auto_settle_after_days,
                ..after
            },
            before
        );
    }

    #[test]
    fn another_computers_load_has_totals_and_no_level_once_it_is_old() {
        let capacity = MachineCapacity {
            age_ms: 2_500,
            memory_available_bytes: Some(12 * GIB),
            memory_total_bytes: Some(32 * GIB),
            cpu_cores: Some(8.0),
            cpu_load_per_core: Some(0.25),
            ..MachineCapacity::default()
        };
        let load = |capacity| RemoteMachineLoad {
            platform: "linux".into(),
            arch: "aarch64".into(),
            running_threads: 2,
            capacity,
        };
        let value = remote_load(&load(Some(capacity)));
        assert_eq!(value["worst"], "none");
        assert_eq!(value["read_seconds_ago"], 2);
        assert_eq!(value["pressure"]["memory"]["available_mib"], 12 * 1024);
        assert_eq!(value["pressure"]["cpu"]["free_cores"], 6.0);
        assert_eq!(
            load_words(Some(capacity)),
            "has room for more work, 12.0 GiB and 6.0 cores free"
        );

        let old = MachineCapacity {
            age_ms: rein_protocol::CAPACITY_STALE_MS + 1,
            ..capacity
        };
        for unknown in [Some(old), None] {
            let value = remote_load(&load(unknown));
            assert!(value["worst"].is_null(), "{value}");
            assert!(value["pressure"].is_null(), "{value}");
            assert_eq!(value["stale"], unknown.is_some());
            assert_eq!(load_words(unknown), "its load is not known now");
        }
    }

    #[test]
    fn pressure_says_what_is_short_and_what_could_not_be_read() {
        let sample = Sample {
            memory_available: Some(64 * MIB),
            memory_total: Some(16 * GIB),
            volumes: vec![Volume {
                free: 900 * GIB,
                total: 1_000 * GIB,
            }],
            ..Sample::default()
        };
        let value = pressure(&sample);
        assert_eq!(value["memory"]["level"], "severe");
        assert_eq!(value["memory"]["available_mib"], 64);
        assert_eq!(value["disk"]["level"], "none");
        assert!(value["cpu"]["level"].is_null(), "{value}");
        assert_eq!(worst(&sample), Some(LoadLevel::Severe));
        assert_eq!(worst(&Sample::default()), None);
    }
}
