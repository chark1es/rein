//! The administrator's machine-wide policy file (docs/managed-deployments.md).
//!
//! One JSON file at a fixed path that only an administrator can write sets
//! defaults for some of rein's settings, locks the ones it says are locked,
//! limits which agents run, defines agents of its own and decides how rein
//! updates. `reind` and the desktop shell both read it, so both hold to the
//! same answer.
//!
//! No file means no policy, and nothing changes. A file that is there but
//! cannot be trusted, read or understood is an error, never "no policy": it
//! may hold a restriction this build would otherwise not enforce. For the
//! same reason unknown keys are refused.

mod feed;
mod file;
mod settings;

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Map, Value};

pub use feed::{UpdateFeed, is_stable};
pub use settings::Section;

/// The one version of the file this build reads.
const SCHEMA_VERSION: u32 = 1;

/// The largest policy file read. A real one is a few kilobytes.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Why a policy file was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyError(String);

impl PolicyError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for PolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PolicyError {}

/// How rein updates itself on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMode {
    /// The background check stays on. A person still chooses when to install.
    Auto,
    /// No background check. A person can still check and install.
    Manual,
    /// rein never checks, downloads or installs an update of itself.
    Off,
}

/// One setting the administrator manages.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedSetting {
    value: Value,
    /// `false` replaces rein's own default; `true` also refuses every change.
    locked: bool,
}

/// An agent the administrator defines on this computer.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ManagedInstance {
    /// Which driver runs it. Only `acp` has instances.
    pub driver: String,
    /// The instance id threads name.
    pub id: String,
    /// The name people see.
    pub name: String,
    /// Executable name or absolute path.
    pub command: String,
    /// Literal arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables. The file is readable by every user, so
    /// these are references (`op://`), never secrets.
    #[serde(default, deserialize_with = "quiet_env")]
    pub env: BTreeMap<String, String>,
    /// A fixed absolute folder; without one, the thread's own.
    #[serde(default)]
    pub working_directory: Option<String>,
}

// An ACP environment can contain references to private vault items.
impl fmt::Debug for ManagedInstance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManagedInstance")
            .field("driver", &self.driver)
            .field("id", &self.id)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// The program the administrator pinned for a built-in driver, which has one
/// configuration and so no instances.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedDriver {
    /// Absolute path of the executable. Never looked up and never expanded.
    pub path: String,
    /// Literal arguments, in front of rein's own.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables, never secrets: every user can read the
    /// file.
    #[serde(default, deserialize_with = "quiet_env")]
    pub env: BTreeMap<String, String>,
}

/// Without the environment's values: this ends up in logs.
impl fmt::Debug for ManagedDriver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManagedDriver")
            .field("path", &self.path)
            .field("args", &self.args)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Reads an environment without quoting a value it refuses, which the
/// deserializer's own error would.
fn quiet_env<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    use serde::de::Error;
    let Value::Object(entries) = Value::deserialize(deserializer)? else {
        return Err(D::Error::custom("env must be an object"));
    };
    entries
        .into_iter()
        .map(|(name, value)| match value {
            Value::String(value) => Ok((name, value)),
            _ => Err(D::Error::custom(format!("env `{name}` must be text"))),
        })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Providers {
    /// Only these drivers run. Absent allows every driver.
    #[serde(default)]
    allowed_drivers: Option<Vec<String>>,
    /// `false` leaves only the administrator's own instances.
    #[serde(default)]
    allow_user_instances: Option<bool>,
    #[serde(default)]
    instances: Vec<ManagedInstance>,
    /// The program each built-in driver runs. One left out finds its own.
    #[serde(default)]
    drivers: BTreeMap<String, ManagedDriver>,
}

/// Each key may be left out, but not all of them, and none may be `null`: an
/// empty value must not read as "no restriction".
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Updates {
    #[serde(default, deserialize_with = "present")]
    mode: Option<UpdateMode>,
    /// The only place rein's own releases come from.
    #[serde(default, deserialize_with = "present")]
    feed_url: Option<UpdateFeed>,
    /// `true` refuses every nightly and pre-release build.
    #[serde(default, deserialize_with = "present")]
    stable_only: Option<bool>,
}

/// A key that is there must hold a value.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Document {
    schema_version: u32,
    organization: String,
    #[serde(default)]
    support_url: Option<String>,
    #[serde(default)]
    settings: BTreeMap<String, ManagedSetting>,
    #[serde(default)]
    providers: Providers,
    #[serde(default)]
    updates: Option<Updates>,
}

/// The policy in force. The default is none: nothing is managed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ManagedPolicy {
    document: Option<Document>,
}

/// Where this platform's policy file is.
pub fn system_path() -> Result<PathBuf, PolicyError> {
    file::system_path()
}

impl ManagedPolicy {
    /// Reads this computer's policy file. A missing file is no policy.
    ///
    /// The path is fixed: an environment variable or a flag would let the
    /// person the policy applies to choose another file.
    pub fn load_system() -> Result<Self, PolicyError> {
        let path = file::system_path()?;
        match file::read_trusted(&path)? {
            None => Ok(Self::default()),
            Some(bytes) => Self::parse(&bytes)
                .map_err(|error| PolicyError::new(format!("{}: {error}", path.display()))),
        }
    }

    /// Reads and checks a policy document.
    pub fn parse(bytes: &[u8]) -> Result<Self, PolicyError> {
        let document: Document = serde_json::from_slice(bytes)
            .map_err(|error| PolicyError::new(format!("not a valid policy: {error}")))?;
        if document.schema_version != SCHEMA_VERSION {
            return Err(PolicyError::new(format!(
                "schemaVersion {} is not supported; this rein reads {SCHEMA_VERSION}",
                document.schema_version
            )));
        }
        let organization = document.organization.trim();
        if organization.is_empty()
            || organization.chars().count() > 100
            || organization.chars().any(char::is_control)
        {
            return Err(PolicyError::new(
                "organization must be 1 to 100 printable characters",
            ));
        }
        if let Some(url) = &document.support_url
            && !(url.starts_with("https://") && url.len() > "https://".len())
        {
            return Err(PolicyError::new("supportUrl must be an https URL"));
        }
        for (name, setting) in &document.settings {
            settings::check(name, &setting.value)?;
        }
        check_providers(&document.providers)?;
        if let Some(updates) = &document.updates
            && updates.mode.is_none()
            && updates.feed_url.is_none()
            && updates.stable_only.is_none()
        {
            return Err(PolicyError::new(
                "updates must set mode, feedUrl or stableOnly",
            ));
        }
        Ok(Self {
            document: Some(document),
        })
    }

    /// Whether an administrator manages this computer.
    pub fn is_managed(&self) -> bool {
        self.document.is_some()
    }

    /// Who manages this computer.
    pub fn organization(&self) -> Option<&str> {
        self.document
            .as_ref()
            .map(|document| document.organization.trim())
    }

    /// Where people can ask about the policy.
    pub fn support_url(&self) -> Option<&str> {
        self.document.as_ref()?.support_url.as_deref()
    }

    /// The names of the locked settings, sorted.
    pub fn locked_settings(&self) -> Vec<String> {
        self.document
            .iter()
            .flat_map(|document| &document.settings)
            .filter(|(_, setting)| setting.locked)
            .map(|(name, _)| name.clone())
            .collect()
    }

    fn managed(
        &self,
        section: Section,
    ) -> impl Iterator<Item = (&'static settings::Spec, &ManagedSetting)> {
        self.document
            .iter()
            .flat_map(|document| &document.settings)
            .filter_map(move |(name, setting)| {
                settings::spec(name)
                    .filter(|spec| spec.section == section)
                    .map(|spec| (spec, setting))
            })
    }

    /// Whether the policy names any setting of `section`.
    pub fn manages(&self, section: Section) -> bool {
        self.managed(section).next().is_some()
    }

    /// Puts the policy over `loaded`, the settings a store read. `stored` is
    /// what its file holds: a default gives way to a value a person saved, a
    /// locked value does not.
    pub fn apply(
        &self,
        section: Section,
        stored: &Map<String, Value>,
        loaded: &mut Map<String, Value>,
    ) {
        for (spec, setting) in self.managed(section) {
            if setting.locked || !stored.contains_key(spec.key) {
                loaded.insert(spec.key.to_owned(), setting.value.clone());
                // A semantic name replaces the entire prefix. While a fixed
                // prefix is locked, keep the person's naming instructions
                // but expose only the fixed style to the generator and UI.
                if setting.locked
                    && spec.name == "worktrees.branchPrefix"
                    && let Some(Value::Object(naming)) = loaded.get_mut("naming")
                {
                    naming.insert("style".into(), Value::String("fixed".into()));
                }
            }
        }
    }

    /// Why `next` cannot be saved: the first locked setting it would change.
    pub fn refusal(&self, section: Section, next: &Map<String, Value>) -> Option<String> {
        self.managed(section)
            .find(|(spec, setting)| {
                setting.locked
                    && (next.get(spec.key).unwrap_or(&Value::Null) != &setting.value
                        || (spec.name == "worktrees.branchPrefix"
                            && next
                                .get("naming")
                                .and_then(|naming| naming.get("style"))
                                .is_some_and(|style| style != "fixed")))
            })
            .map(|(spec, _)| self.locked_message(spec.name))
    }

    /// What to write for `next`: the policy's own values stay out of the
    /// person's file, so a later policy, or none, is not mistaken for a
    /// choice they made. A value they saved before a lock is kept.
    pub fn to_store(
        &self,
        section: Section,
        stored: &Map<String, Value>,
        mut next: Map<String, Value>,
    ) -> Map<String, Value> {
        for (spec, setting) in self.managed(section) {
            if setting.locked
                && spec.name == "worktrees.branchPrefix"
                && let Some(Value::Object(naming)) = next.get_mut("naming")
            {
                // Saving a location or new naming instructions must not
                // replace a previously saved semantic style with the lock.
                match stored.get("naming").and_then(|old| old.get("style")) {
                    Some(style) if style == "semantic" => {
                        naming.insert("style".into(), style.clone());
                    }
                    _ => {
                        naming.remove("style");
                    }
                }
            }
            match stored.get(spec.key) {
                Some(value) if setting.locked => {
                    next.insert(spec.key.to_owned(), value.clone());
                }
                None if setting.locked || next.get(spec.key) == Some(&setting.value) => {
                    next.remove(spec.key);
                }
                _ => {}
            }
        }
        next
    }

    /// What every surface says when a locked setting refuses a change.
    pub fn locked_message(&self, name: &str) -> String {
        format!(
            "{} manages `{name}` on this computer, so it can't be changed",
            self.organization().unwrap_or("An administrator")
        )
    }

    /// Whether the driver with this name (`claude_code`, `acp`, …) may run.
    pub fn allows_driver(&self, driver: &str) -> bool {
        self.allowed_drivers()
            .is_none_or(|allowed| allowed.iter().any(|name| name == driver))
    }

    /// The only drivers that may run; `None` allows every one.
    pub fn allowed_drivers(&self) -> Option<&[String]> {
        self.document.as_ref()?.providers.allowed_drivers.as_deref()
    }

    /// Whether people may configure agent instances of their own.
    pub fn allows_user_instances(&self) -> bool {
        self.document
            .as_ref()
            .and_then(|document| document.providers.allow_user_instances)
            .unwrap_or(true)
    }

    /// The administrator's own agent instances.
    pub fn instances(&self) -> &[ManagedInstance] {
        self.document
            .as_ref()
            .map_or(&[], |document| document.providers.instances.as_slice())
    }

    /// The programs the administrator pinned, by built-in driver name.
    pub fn drivers(&self) -> impl Iterator<Item = (&str, &ManagedDriver)> {
        self.document
            .iter()
            .flat_map(|document| &document.providers.drivers)
            .map(|(name, driver)| (name.as_str(), driver))
    }

    /// How rein updates here; `None` leaves it to the person.
    pub fn update_mode(&self) -> Option<UpdateMode> {
        self.document
            .as_ref()?
            .updates
            .as_ref()
            .and_then(|updates| updates.mode)
    }

    /// The only place rein's own releases may come from; `None` is the one
    /// this build was made with.
    pub fn update_feed(&self) -> Option<&UpdateFeed> {
        self.document.as_ref()?.updates.as_ref()?.feed_url.as_ref()
    }

    /// Whether nightly and pre-release builds are refused.
    pub fn stable_only(&self) -> bool {
        self.document
            .as_ref()
            .and_then(|document| document.updates.as_ref())
            .and_then(|updates| updates.stable_only)
            .unwrap_or(false)
    }

    /// Whether rein may move to `version` here.
    pub fn allows_version(&self, version: &str) -> bool {
        !self.stable_only() || is_stable(version)
    }

    /// What every surface says when [`Self::allows_version`] refuses.
    pub fn prerelease_message(&self, version: &str) -> String {
        format!(
            "{} allows only stable releases of rein on this computer, and {version:?} is not one",
            self.organization().unwrap_or("An administrator")
        )
    }

    /// Whether rein may check for and install updates of itself at all.
    pub fn allows_updates(&self) -> bool {
        self.update_mode() != Some(UpdateMode::Off)
    }

    /// What the background-check switch is held at; `None` leaves it free.
    pub fn background_checks(&self) -> Option<bool> {
        self.update_mode().map(|mode| mode == UpdateMode::Auto)
    }

    /// What every surface says when the policy stops an update.
    pub fn updates_message(&self) -> String {
        format!(
            "{} manages rein updates on this computer",
            self.organization().unwrap_or("An administrator")
        )
    }
}

fn check_providers(providers: &Providers) -> Result<(), PolicyError> {
    if let Some(allowed) = &providers.allowed_drivers
        && allowed.is_empty()
    {
        return Err(PolicyError::new(
            "providers.allowedDrivers must name at least one driver",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for instance in &providers.instances {
        if instance.driver != "acp" {
            return Err(PolicyError::new(format!(
                "providers.instances: `{}` has driver `{}`; only `acp` has instances, and a \
                 built-in agent's program goes in providers.drivers",
                instance.id, instance.driver
            )));
        }
        if !seen.insert(instance.id.as_str()) {
            return Err(PolicyError::new(format!(
                "providers.instances: the id `{}` is used twice",
                instance.id
            )));
        }
    }
    if !providers.instances.is_empty()
        && providers
            .allowed_drivers
            .as_ref()
            .is_some_and(|allowed| !allowed.iter().any(|name| name == "acp"))
    {
        return Err(PolicyError::new(
            "providers.instances needs `acp` in providers.allowedDrivers",
        ));
    }
    for (name, driver) in &providers.drivers {
        check_driver(name, driver)
            .map_err(|error| PolicyError::new(format!("providers.drivers.{name}: {error}")))?;
        if providers
            .allowed_drivers
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(name))
        {
            return Err(PolicyError::new(format!(
                "providers.drivers.{name} needs `{name}` in providers.allowedDrivers"
            )));
        }
    }
    Ok(())
}

/// Refuses a pinned program that could not start as written. The reason names
/// a variable, never its value.
fn check_driver(name: &str, driver: &ManagedDriver) -> Result<(), String> {
    if name == "acp" {
        return Err("define an ACP agent in providers.instances".into());
    }
    if !std::path::Path::new(&driver.path).is_absolute() {
        return Err("path must be absolute".into());
    }
    if driver.path.contains('\0') || driver.args.iter().any(|arg| arg.contains('\0')) {
        return Err("path and args must not contain a NUL character".into());
    }
    for (name, value) in &driver.env {
        if name.is_empty() || name.contains(['=', '\0']) {
            return Err("env has a name that is empty or has `=` in it".into());
        }
        if value.contains('\0') {
            return Err(format!("env `{name}` must not contain a NUL character"));
        }
        // Handing the CLI the reference itself would look like a bad key.
        if value.trim_start().starts_with("op://") {
            return Err(format!(
                "env `{name}` is a 1Password reference, which only ACP agents read"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
