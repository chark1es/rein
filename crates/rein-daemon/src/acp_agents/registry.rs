//! Finding and installing agents from the public ACP registry.
//!
//! The registry is a JSON list anyone can be added to, so an entry is only a
//! claim about a program. Nothing is downloaded or run because of reading it.
//! An install takes two requests from an admin device. The first works out the
//! exact source, commands and launch line and keeps them under a one-use name.
//! The second names that kept plan, and rein carries it out and nothing else:
//! an index that changes in between changes nothing.
//!
//! An update's plan already holds what the agent keeps of its configuration.
//! If that configuration changes before the install ends, the plan no longer
//! says what would be started, so it is refused.
//!
//! Each install has its own folder, `acp-registry/<id>/<version>-<tag>`, so an
//! update never replaces files a running session uses. Folders no agent uses
//! any more are removed the next time the daemon starts.

mod archive;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use rein_harness::acp_providers::{
    REGISTRY_DIR, provider_for_registry, registry_install_of, registry_version_dir_of,
};
use rein_harness::setup::{InstallCommand, run_install};
use rein_protocol::{
    AcpAgent, AcpAgentSpec, AcpRegistryAgent, AcpRegistryKind, AcpRegistryPlan, AcpWorkingDir,
    ProtoError, ProtoErrorCode,
};
use serde::Deserialize;
use serde_json::Value;

use super::{AcpAgentService, StoredAgent, invalid, lock, validated};

const INDEX_URL: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
const MAX_INDEX_BYTES: usize = 4 * 1024 * 1024;
const MAX_AGENTS: usize = 1_000;
/// How long a read index answers another request.
const INDEX_FRESH: Duration = Duration::from_secs(5 * 60);
const INDEX_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a plan can be confirmed, and how many wait at once.
const PLAN_LIFE: Duration = Duration::from_secs(30 * 60);
const MAX_PLANS: usize = 16;
/// The longest a whole install may take.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// In an install's folder until it finished; a folder that still has it when
/// the daemon starts was cut short.
const UNFINISHED: &str = ".rein-installing";
/// How much of an installer's output an error quotes.
const ERROR_LINES: usize = 6;

/// The registry's state for one daemon.
pub(super) struct AcpRegistry {
    root: PathBuf,
    http: OnceLock<reqwest::Client>,
    index: tokio::sync::Mutex<Option<(Instant, Vec<Entry>)>>,
    plans: Mutex<HashMap<String, Plan>>,
    /// One install at a time.
    installing: tokio::sync::Mutex<()>,
}

#[derive(Deserialize)]
struct Index {
    agents: Vec<Value>,
}

/// One agent as the registry lists it. An entry that does not read as this is
/// left out; the rest of the list stands.
#[derive(Clone, Debug, Deserialize)]
struct Entry {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    authors: Vec<String>,
    #[serde(default)]
    license: String,
    #[serde(default)]
    website: Option<String>,
    #[serde(default)]
    repository: Option<String>,
    distribution: Distribution,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Distribution {
    #[serde(default)]
    binary: BTreeMap<String, Target>,
    #[serde(default)]
    npx: Option<Package>,
    #[serde(default)]
    uvx: Option<Package>,
}

#[derive(Clone, Debug, Deserialize)]
struct Target {
    archive: String,
    cmd: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Package {
    package: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

/// What an install downloads.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    /// A program, or an archive with it at `program`.
    Download {
        url: String,
        sha256: Option<String>,
        program: PathBuf,
    },
    /// An npm package at an exact version.
    Npm { name: String, version: String },
    /// A Python package at an exact version.
    Python { name: String, version: String },
}

/// A confirmed install is exactly this.
///
/// It has no `Debug`: the variables an update keeps can be credentials.
#[derive(Clone)]
struct Plan {
    made: Instant,
    registry_id: String,
    /// The revision of the configured agent this updates. `None` adds one.
    updates: Option<u64>,
    source: Source,
    commands: Vec<InstallCommand>,
    directory: PathBuf,
    /// The whole configuration to save, except for the program an install
    /// puts in place.
    agent: AcpAgentSpec,
    /// The part of the agent's variables that comes from the registry entry
    /// and rein, not from the configuration this updates.
    defaults: BTreeMap<String, String>,
}

impl Plan {
    /// Refuses a plan made for another configuration than `agents` has now.
    fn still_applies(&self, agents: &[StoredAgent]) -> Result<(), ProtoError> {
        let same = match self.updates {
            // Every add and edit takes a new revision.
            Some(revision) => agents.iter().any(|agent| agent.revision == revision),
            None => !agents.iter().any(|agent| {
                agent.spec.id == self.agent.id
                    || registry_install_of(&agent.spec) == Some(self.registry_id.as_str())
            }),
        };
        if same {
            Ok(())
        } else {
            Err(ProtoError::new(
                ProtoErrorCode::Conflict,
                "this computer's agents changed after this install was reviewed",
                "Open the agent again, check what it installs, and confirm that.",
            ))
        }
    }
}

/// The kind of host an entry has to run on.
#[derive(Clone, Copy, Debug)]
struct Host {
    os: &'static str,
    arch: &'static str,
    /// A Linux without glibc.
    musl: bool,
}

impl Host {
    fn current() -> Self {
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            other => other,
        };
        Self {
            os,
            arch: std::env::consts::ARCH,
            musl: os == "linux" && musl_only(),
        }
    }

    /// The registry's names for this host, best first.
    fn targets(self) -> Vec<String> {
        let plain = format!("{}-{}", self.os, self.arch);
        if self.musl {
            vec![format!("{plain}-musl"), plain]
        } else {
            vec![plain]
        }
    }

    fn windows(self) -> bool {
        self.os == "windows"
    }
}

/// Whether this Linux has musl's loader and not glibc's. rein's own build says
/// nothing about it: the daemon ships as a static program for both.
fn musl_only() -> bool {
    let has = |start: &str| {
        ["/lib", "/lib64"].iter().any(|dir| {
            std::fs::read_dir(dir).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|entry| entry.file_name().to_string_lossy().starts_with(start))
            })
        })
    };
    has("ld-musl-") && !has("ld-linux")
}

impl AcpRegistry {
    /// Opens the installs under `data_dir` and clears what an interrupted
    /// install and earlier updates left. Reads no network.
    pub(super) fn open(data_dir: &Path, agents: &[AcpAgentSpec]) -> Self {
        let root = data_dir.join(REGISTRY_DIR);
        sweep(&root, agents);
        Self {
            root,
            http: OnceLock::new(),
            index: tokio::sync::Mutex::new(None),
            plans: Mutex::new(HashMap::new()),
            installing: tokio::sync::Mutex::new(()),
        }
    }

    fn http(&self) -> Result<reqwest::Client, ProtoError> {
        if let Some(http) = self.http.get() {
            return Ok(http.clone());
        }
        let http = reqwest::Client::builder()
            .user_agent(format!("reind/{}", crate::version()))
            // Redirects included.
            .https_only(true)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(|error| failed(format!("could not start a download: {error}")))?;
        Ok(self.http.get_or_init(|| http).clone())
    }

    /// The index, read again when it is old or `refresh` asks.
    async fn entries(&self, refresh: bool) -> Result<Vec<Entry>, ProtoError> {
        let mut index = self.index.lock().await;
        if !refresh
            && let Some((read, entries)) = index.as_ref()
            && read.elapsed() < INDEX_FRESH
        {
            return Ok(entries.clone());
        }
        let body = tokio::time::timeout(INDEX_TIMEOUT, self.read_index())
            .await
            .map_err(|_| unreachable_index("it did not answer in time"))??;
        let entries = parse_index(&body)?;
        *index = Some((Instant::now(), entries.clone()));
        Ok(entries)
    }

    async fn read_index(&self) -> Result<Vec<u8>, ProtoError> {
        let mut response = self
            .http()?
            .get(INDEX_URL)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| unreachable_index(&error.without_url().to_string()))?;
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| unreachable_index(&error.without_url().to_string()))?
        {
            if body.len() + chunk.len() > MAX_INDEX_BYTES {
                return Err(unreachable_index("the list is larger than rein reads"));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Keeps a plan to be confirmed, forgetting old ones.
    fn keep(&self, name: String, plan: Plan) {
        let mut plans = lock(&self.plans);
        plans.retain(|_, kept| kept.made.elapsed() < PLAN_LIFE);
        while plans.len() >= MAX_PLANS {
            let Some(oldest) = plans
                .iter()
                .min_by_key(|(_, kept)| kept.made)
                .map(|(name, _)| name.clone())
            else {
                break;
            };
            plans.remove(&oldest);
        }
        plans.insert(name, plan);
    }

    /// Takes the plan a person confirmed. It can be used once.
    fn take(&self, name: &str) -> Result<Plan, ProtoError> {
        lock(&self.plans)
            .remove(name)
            .filter(|plan| plan.made.elapsed() < PLAN_LIFE)
            .ok_or_else(|| {
                ProtoError::new(
                    ProtoErrorCode::Conflict,
                    "this install is no longer waiting to be confirmed",
                    "Open the agent again, check what it installs, and confirm that.",
                )
            })
    }
}

impl AcpAgentService {
    fn specs(&self) -> Vec<AcpAgentSpec> {
        lock(&self.agents)
            .iter()
            .map(|agent| agent.spec.clone())
            .collect()
    }

    /// Refuses before a download what [`Self::add`] would refuse after it.
    fn may_install(&self) -> Result<(), ProtoError> {
        if crate::managed_policy::providers::allows_user_agents(&self.policy) {
            Ok(())
        } else {
            Err(self.refused("ACP agents"))
        }
    }

    /// The registry's agents, by name, as they apply to this host.
    pub async fn registry_agents(
        &self,
        refresh: bool,
    ) -> Result<Vec<AcpRegistryAgent>, ProtoError> {
        let entries = self.registry.entries(refresh).await?;
        let specs = self.specs();
        let host = Host::current();
        let mut agents: Vec<AcpRegistryAgent> = entries
            .iter()
            .map(|entry| listed(entry, host, &specs))
            .collect();
        agents.sort_by_key(|agent| agent.name.to_lowercase());
        Ok(agents)
    }

    /// Works out exactly what installing `registry_id` would do, and keeps it
    /// to be confirmed. Downloads nothing but the index.
    pub async fn plan_registry_install(
        &self,
        registry_id: &str,
    ) -> Result<AcpRegistryPlan, ProtoError> {
        self.may_install()?;
        let entries = self.registry.entries(false).await?;
        let entry = entries
            .iter()
            .find(|entry| entry.id == registry_id)
            .ok_or_else(|| {
                ProtoError::plain(
                    ProtoErrorCode::NotFound,
                    format!("the ACP registry has no agent `{registry_id}`"),
                )
            })?;
        let host = Host::current();
        let tag = uuid::Uuid::now_v7().simple().to_string();
        let agents = lock(&self.agents).clone();
        let (plan, wire) = plan(entry, host, &agents, &self.registry.root, &tag)?;
        if let Some(tool) = plan
            .commands
            .first()
            .map(|command| command.program.as_str())
            .filter(|tool| !on_path(tool))
        {
            let tool = tool.trim_end_matches(".cmd").to_owned();
            return Err(ProtoError::new(
                ProtoErrorCode::Unsupported,
                format!("installing {} needs `{tool}` on this computer", entry.name),
                format!("Install {tool}, then try again."),
            ));
        }
        self.registry.keep(wire.confirmation.clone(), plan);
        Ok(wire)
    }

    /// Carries out the plan named by `confirmation` and adds the agent, or
    /// updates the one rein installed from the same entry.
    pub async fn install_from_registry(&self, confirmation: &str) -> Result<AcpAgent, ProtoError> {
        self.may_install()?;
        let Ok(_one) = self.registry.installing.try_lock() else {
            return Err(ProtoError::new(
                ProtoErrorCode::Conflict,
                "another agent is being installed on this computer",
                "Try again when it has finished.",
            ));
        };
        let plan = self.registry.take(confirmation)?;
        // Before the download too, so a stale plan fetches nothing.
        plan.still_applies(&lock(&self.agents))?;
        let http = self.registry.http()?;
        create_folder(&plan.directory)?;
        let done = match tokio::time::timeout(INSTALL_TIMEOUT, carry_out(&plan, &http)).await {
            Ok(Ok(launch)) => self.adopt(&plan, launch),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(failed("the install took longer than 20 minutes")),
        };
        if done.is_err() {
            // Made by this install, and no agent names it.
            remove_folder(&plan.directory);
        } else if let Err(error) = std::fs::remove_file(plan.directory.join(UNFINISHED)) {
            // Left in place, the next start would take the install for one
            // that was cut short.
            tracing::warn!(%error, "could not mark an ACP agent's install as finished");
        }
        done
    }

    /// Saves the planned configuration, now that its program is in place.
    fn adopt(&self, plan: &Plan, launch: Launch) -> Result<AcpAgent, ProtoError> {
        let mut agent = plan.agent.clone();
        agent.command = launch.command;
        let mut args = launch.args;
        args.append(&mut agent.args);
        agent.args = args;
        let defaults = plan.defaults.clone();
        // Checked under the lock that saves, so no edit falls in between.
        let check = |agents: &[StoredAgent]| {
            crate::server::check_effect()?;
            plan.still_applies(agents)
        };
        if plan.updates.is_some() {
            self.replace(&plan.agent.id, agent, Some(defaults), check)
        } else {
            self.insert(agent, defaults, check)
        }
    }
}

/// The program an install put in place, and the arguments before its own.
#[derive(Debug, PartialEq, Eq)]
struct Launch {
    command: String,
    args: Vec<String>,
}

fn failed(message: impl Into<String>) -> ProtoError {
    ProtoError::plain(ProtoErrorCode::Internal, message)
}

fn unreachable_index(reason: &str) -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Internal,
        format!("the ACP registry could not be read: {reason}"),
        "Check this computer's connection and try again.",
    )
}

fn parse_index(body: &[u8]) -> Result<Vec<Entry>, ProtoError> {
    let index: Index = serde_json::from_slice(body)
        .map_err(|_| unreachable_index("the list is not in a form rein knows"))?;
    let mut seen = HashSet::new();
    Ok(index
        .agents
        .into_iter()
        .take(MAX_AGENTS)
        .filter_map(|agent| serde_json::from_value::<Entry>(agent).ok())
        .filter(|entry| is_slug(&entry.id) && is_version(&entry.version))
        .filter(|entry| seen.insert(entry.id.clone()))
        .collect())
}

/// An id that is also a safe folder name.
fn is_slug(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
}

/// A version that is also a safe folder name and argument.
fn is_version(version: &str) -> bool {
    (1..=64).contains(&version.len())
        && version.starts_with(|first: char| first.is_ascii_alphanumeric())
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-+_".contains(&byte))
}

/// Only a web page is offered as a link.
fn https(url: &str) -> bool {
    url.starts_with("https://") && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn listed(entry: &Entry, host: Host, specs: &[AcpAgentSpec]) -> AcpRegistryAgent {
    let installed = specs
        .iter()
        .find(|spec| registry_install_of(spec) == Some(entry.id.as_str()));
    AcpRegistryAgent {
        id: entry.id.clone(),
        name: entry.name.clone(),
        version: entry.version.clone(),
        description: entry.description.clone(),
        authors: entry.authors.clone(),
        license: entry.license.clone(),
        url: [&entry.website, &entry.repository]
            .into_iter()
            .flatten()
            .find(|url| https(url))
            .cloned(),
        kind: source(entry, host).ok().map(|(source, _, _)| kind(&source)),
        installed_as: installed.map(|spec| spec.id.clone()),
        installed_version: installed
            .and_then(registry_version_dir_of)
            .and_then(|dir| dir.rsplit_once('-'))
            .map(|(version, _)| version.to_owned()),
    }
}

fn kind(source: &Source) -> AcpRegistryKind {
    match source {
        Source::Download { .. } => AcpRegistryKind::Binary,
        Source::Npm { .. } => AcpRegistryKind::Npm,
        Source::Python { .. } => AcpRegistryKind::Python,
    }
}

type LaunchSpec = (Source, Vec<String>, BTreeMap<String, String>);

/// The distribution this host uses, with its arguments and variables: the
/// publisher's own program first, then npm, then Python.
fn source(entry: &Entry, host: Host) -> Result<LaunchSpec, String> {
    let mut reason = "it is not published for this kind of computer".to_owned();
    let target = host
        .targets()
        .iter()
        .find_map(|name| entry.distribution.binary.get(name));
    if let Some(target) = target {
        match download(target, host) {
            Ok(source) => return Ok((source, target.args.clone(), target.env.clone())),
            Err(why) => reason = why,
        }
    }
    if let Some(package) = &entry.distribution.npx {
        match exact_package(&package.package, &["@"]) {
            Some((name, version)) if is_npm_name(&name) => {
                return Ok((
                    Source::Npm { name, version },
                    package.args.clone(),
                    package.env.clone(),
                ));
            }
            _ => reason = "its npm package has no exact version".to_owned(),
        }
    }
    if let Some(package) = &entry.distribution.uvx {
        match exact_package(&package.package, &["==", "@"]) {
            Some((name, version)) if is_python_name(&name) => {
                return Ok((
                    Source::Python { name, version },
                    package.args.clone(),
                    package.env.clone(),
                ));
            }
            _ => reason = "its Python package has no exact version".to_owned(),
        }
    }
    Err(reason)
}

fn download(target: &Target, host: Host) -> Result<Source, String> {
    if !https(&target.archive) {
        return Err("its download address is not https".into());
    }
    if archive::Kind::of(&target.archive).is_none() {
        return Err("its download is in a format rein cannot unpack".into());
    }
    let sha256 = target.sha256.as_deref().map(str::to_ascii_lowercase);
    if sha256
        .as_deref()
        .is_some_and(|sum| sum.len() != 64 || !sum.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err("its checksum is not one rein can check".into());
    }
    let program =
        inside(&target.cmd).ok_or("its program is outside the folder it is installed in")?;
    let script = program.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
    });
    if host.windows() && script {
        // See `resolve_acp_command`: a script's arguments are read again.
        return Err("it starts through a Windows command script, which rein does not run".into());
    }
    Ok(Source::Download {
        url: target.archive.clone(),
        sha256,
        program,
    })
}

/// A path the registry names, when it stays inside the install's folder. It
/// may be written with either separator.
fn inside(path: &str) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for component in Path::new(&path.replace('\\', "/")).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) if !part.to_string_lossy().contains([':', '\0']) => {
                clean.push(part);
            }
            _ => return None,
        }
    }
    (clean.file_name().is_some()).then_some(clean)
}

/// Splits `name@version` at the last separator, when the version is exact.
fn exact_package(package: &str, separators: &[&str]) -> Option<(String, String)> {
    separators.iter().find_map(|separator| {
        let (name, version) = package.rsplit_once(separator)?;
        let exact = is_version(version)
            && version.starts_with(|first: char| first.is_ascii_digit())
            && version.contains('.');
        exact.then(|| (name.to_owned(), version.to_owned()))
    })
}

fn is_npm_name(name: &str) -> bool {
    let part = |part: &str| {
        part.starts_with(|first: char| first.is_ascii_alphanumeric())
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
    };
    match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, name)| part(scope) && part(name)),
        None => part(name),
    }
}

fn is_python_name(name: &str) -> bool {
    !name.contains('/') && is_npm_name(name)
}

/// A free instance id: `wanted`, else `wanted-2`, `wanted-3`, …
fn free_id(wanted: &str, specs: &[AcpAgentSpec]) -> String {
    let taken = |id: &str| specs.iter().any(|spec| spec.id == id);
    if !taken(wanted) {
        return wanted.to_owned();
    }
    let short = wanted
        .get(..58)
        .unwrap_or(wanted)
        .trim_end_matches('-')
        .to_owned();
    (2_u32..)
        .map(|number| format!("{short}-{number}"))
        .find(|id| !taken(id))
        .expect("an unused number")
}

/// The commands that install `source` into `directory`.
fn commands(source: &Source, directory: &Path, windows: bool) -> Vec<InstallCommand> {
    let command = |program: &str, args: Vec<String>| {
        let display = std::iter::once(program.trim_end_matches(".cmd").to_owned())
            .chain(args.iter().map(|arg| shown(arg)))
            .collect::<Vec<_>>()
            .join(" ");
        InstallCommand {
            display,
            program: program.to_owned(),
            args,
        }
    };
    let owned = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    match source {
        Source::Download { .. } => Vec::new(),
        Source::Npm { name, version } => {
            let folder = directory.display().to_string();
            let package = format!("{name}@{version}");
            vec![command(
                if windows { "npm.cmd" } else { "npm" },
                owned(&[
                    "install",
                    "--prefix",
                    &folder,
                    "--no-audit",
                    "--no-fund",
                    &package,
                ]),
            )]
        }
        Source::Python { name, version } => {
            let folder = directory.join("python").display().to_string();
            let package = format!("{name}=={version}");
            vec![
                command("uv", owned(&["venv", &folder])),
                command(
                    "uv",
                    owned(&["pip", "install", "--python", &folder, &package]),
                ),
            ]
        }
    }
}

/// An argument as a person would type it.
fn shown(arg: &str) -> String {
    if arg.chars().any(|c| c.is_whitespace() || c == '\'') {
        format!("'{}'", arg.replace('\'', "'\\''"))
    } else {
        arg.to_owned()
    }
}

/// Whether two names are one variable. Windows ignores case, and a saved name
/// is only ASCII.
fn same_variable(one: &str, other: &str, windows: bool) -> bool {
    one == other || (windows && one.eq_ignore_ascii_case(other))
}

/// The variables an install sets by itself: the entry's, under `own`, the ones
/// rein needs for an agent it knows. Each variable is there once.
fn default_variables(
    entry: BTreeMap<String, String>,
    own: BTreeMap<String, String>,
    windows: bool,
) -> BTreeMap<String, String> {
    let mut defaults = BTreeMap::new();
    for (name, value) in entry.into_iter().chain(own) {
        defaults.retain(|known: &String, _| !same_variable(known, &name, windows));
        defaults.insert(name, value);
    }
    defaults
}

/// The saved variables an update of `installed` keeps: all but the ones an
/// earlier install set by itself and nobody changed. Without a record of what
/// that install set, every saved variable counts as the person's.
fn kept_variables(installed: &StoredAgent, windows: bool) -> BTreeMap<String, String> {
    let saved = &installed.spec.env;
    let untouched = |name: &String, value: &String| {
        installed.registry_env.iter().any(|(set, default)| {
            // Under another spelling only when its own is gone: beside it,
            // the other one is the person's.
            default == value
                && (set == name || (same_variable(set, name, windows) && !saved.contains_key(set)))
        })
    };
    saved
        .iter()
        .filter(|(name, value)| !untouched(name, value))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// Works out one install. `tag` names it and its folder.
fn plan(
    entry: &Entry,
    host: Host,
    agents: &[StoredAgent],
    root: &Path,
    tag: &str,
) -> Result<(Plan, AcpRegistryPlan), ProtoError> {
    let (source, args, env) = source(entry, host).map_err(|reason| {
        ProtoError::new(
            ProtoErrorCode::Unsupported,
            format!("{} cannot be installed here: {reason}", entry.name),
            "Install it yourself and add its command under Local coding agents.",
        )
    })?;
    // An agent rein knows is started the way rein knows works.
    let mut agent = match provider_for_registry(&entry.id) {
        Some(provider) => provider.agent(),
        None => AcpAgentSpec {
            id: entry.id.clone(),
            name: entry.name.trim().chars().take(80).collect(),
            command: String::new(),
            args,
            env: BTreeMap::new(),
            working_dir: AcpWorkingDir::ThreadWorkspace,
        },
    };
    let specs: Vec<AcpAgentSpec> = agents.iter().map(|agent| agent.spec.clone()).collect();
    let installed = agents
        .iter()
        .find(|agent| registry_install_of(&agent.spec) == Some(entry.id.as_str()));
    let windows = host.windows();
    let mut defaults = default_variables(env, std::mem::take(&mut agent.env), windows);
    match installed {
        Some(installed) => {
            // An update keeps what the person set themselves.
            agent.id = installed.spec.id.clone();
            agent.name = installed.spec.name.clone();
            agent.working_dir = installed.spec.working_dir.clone();
            agent.env = kept_variables(installed, windows);
            defaults.retain(|name, _| {
                !agent
                    .env
                    .keys()
                    .any(|kept| same_variable(kept, name, windows))
            });
        }
        None => agent.id = free_id(&agent.id, &specs),
    }
    agent.env.extend(defaults.clone());
    let directory =
        root.join(&entry.id)
            .join(format!("{}-{}", entry.version, tag.get(..8).unwrap_or(tag)));
    let commands = commands(&source, &directory, windows);
    let (shown_source, sha256, program) = match &source {
        Source::Download {
            url,
            sha256,
            program,
        } => (
            url.clone(),
            sha256.clone(),
            directory.join(program).display().to_string(),
        ),
        Source::Npm { name, version } => (format!("{name}@{version}"), None, name.clone()),
        Source::Python { name, version } => (format!("{name}=={version}"), None, name.clone()),
    };
    // Checked now, so a person is never asked to confirm a launch line the
    // daemon would refuse once it is installed.
    agent.command = if matches!(source, Source::Download { .. }) {
        program.clone()
    } else {
        "installed-by-rein".to_owned()
    };
    let agent = validated(agent)?;
    let wire = AcpRegistryPlan {
        agent: listed(entry, host, &specs),
        kind: kind(&source),
        source: shown_source,
        sha256,
        commands: commands
            .iter()
            .map(|command| command.display.clone())
            .collect(),
        directory: directory.display().to_string(),
        program,
        args: agent.args.clone(),
        // A saved value can be a credential, so a kept variable is only its
        // name. A name has no `=`, which tells the two apart.
        env: agent
            .env
            .keys()
            .map(|name| match defaults.get(name) {
                Some(value) => format!("{name}={value}"),
                None => name.clone(),
            })
            .collect(),
        instance_id: agent.id.clone(),
        confirmation: tag.to_owned(),
    };
    let plan = Plan {
        made: Instant::now(),
        registry_id: entry.id.clone(),
        updates: installed.map(|installed| installed.revision),
        source,
        commands,
        directory,
        agent,
        defaults,
    };
    Ok((plan, wire))
}

/// Whether `tool` is a program on `PATH`.
fn on_path(tool: &str) -> bool {
    let names = if cfg!(windows) && !tool.contains('.') {
        vec![format!("{tool}.exe"), format!("{tool}.cmd")]
    } else {
        vec![tool.to_owned()]
    };
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .any(|dir| names.iter().any(|name| dir.join(name).is_file()))
    })
}

/// Downloads or installs a plan's source into its folder.
async fn carry_out(plan: &Plan, http: &reqwest::Client) -> Result<Launch, ProtoError> {
    if let Source::Download {
        url,
        sha256,
        program,
    } = &plan.source
    {
        archive::fetch(http, url, sha256.as_deref(), &plan.directory, program).await?;
        return Ok(Launch {
            command: plan.directory.join(program).display().to_string(),
            args: Vec::new(),
        });
    }
    for command in &plan.commands {
        let tail = Mutex::new(std::collections::VecDeque::new());
        let keep = |line: rein_harness::versions::UpdateLine| {
            let mut tail = lock(&tail);
            if tail.len() == ERROR_LINES {
                tail.pop_front();
            }
            tail.push_back(line.text);
        };
        crate::server::check_effect()?;
        let code = run_install(command, &keep).await.map_err(failed)?;
        if code != 0 {
            let said: Vec<String> = lock(&tail).iter().cloned().collect();
            return Err(failed(format!(
                "`{}` ended with code {code}: {}",
                command.display,
                said.join(" ")
            )));
        }
    }
    match &plan.source {
        Source::Npm { name, .. } => npm_launch(&plan.directory, name, cfg!(windows)),
        Source::Python { name, .. } => python_launch(&plan.directory, name, cfg!(windows)),
        Source::Download { .. } => unreachable!("handled above"),
    }
}

#[derive(Deserialize)]
struct Manifest {
    #[serde(default)]
    bin: Value,
}

/// How to start an installed npm package: the command `npx` would run.
fn npm_launch(directory: &Path, package: &str, windows: bool) -> Result<Launch, ProtoError> {
    let folder = directory.join("node_modules").join(package);
    let manifest: Manifest = std::fs::read(folder.join("package.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| failed(format!("npm finished without installing `{package}`")))?;
    let own_name = package.rsplit('/').next().unwrap_or(package);
    let command = match &manifest.bin {
        Value::String(file) => Some((own_name.to_owned(), file.clone())),
        Value::Object(commands) => {
            let only = (commands.len() == 1)
                .then(|| commands.iter().next())
                .flatten();
            commands
                .get_key_value(own_name)
                .or(only)
                .and_then(|(name, file)| Some((name.clone(), file.as_str()?.to_owned())))
        }
        _ => None,
    };
    let (name, file) = command
        .and_then(|(name, file)| Some((inside(&name)?, inside(&file)?)))
        .filter(|(name, _)| name.components().count() == 1)
        .ok_or_else(|| {
            failed(format!(
                "`{package}` does not say which command it installs"
            ))
        })?;
    let file = folder.join(file);
    if !windows {
        let command = directory.join("node_modules").join(".bin").join(name);
        if !command.is_file() {
            return Err(failed(format!(
                "npm did not install a command for `{package}`"
            )));
        }
        return Ok(Launch {
            command: command.display().to_string(),
            args: Vec::new(),
        });
    }
    // npm's Windows commands are scripts, which rein does not start: run what
    // the script runs.
    let extension = file
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase());
    match extension.as_deref() {
        Some("exe") => Ok(Launch {
            command: file.display().to_string(),
            args: Vec::new(),
        }),
        Some("js" | "mjs" | "cjs") => Ok(Launch {
            command: "node".into(),
            args: vec![file.display().to_string()],
        }),
        _ => Err(failed(format!(
            "`{package}` starts in a way rein cannot run on Windows"
        ))),
    }
}

/// How to start an installed Python package: its own command, as `uvx` would.
fn python_launch(directory: &Path, package: &str, windows: bool) -> Result<Launch, ProtoError> {
    let environment = directory.join("python");
    let command = if windows {
        environment.join("Scripts").join(format!("{package}.exe"))
    } else {
        environment.join("bin").join(package)
    };
    if !command.is_file() {
        return Err(failed(format!(
            "`{package}` installs no command of its own name"
        )));
    }
    Ok(Launch {
        command: command.display().to_string(),
        args: Vec::new(),
    })
}

/// Makes an install's folder, private to the daemon's user and marked as
/// unfinished.
fn create_folder(directory: &Path) -> Result<(), ProtoError> {
    let make = || -> std::io::Result<()> {
        if let Some(parent) = directory.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::create_dir(directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        }
        std::fs::write(directory.join(UNFINISHED), b"")
    };
    make().map_err(|error| {
        invalid(
            format!("could not make {}: {error}", directory.display()),
            "Check that this folder can be written and has space.",
        )
    })
}

fn remove_folder(directory: &Path) {
    if let Err(error) = std::fs::remove_dir_all(directory) {
        tracing::warn!(
            %error,
            path = %directory.display(),
            "could not remove an unused ACP agent install"
        );
    }
}

/// Removes installs that were cut short, and earlier versions of an agent
/// that now runs another one. An agent nothing configured names is kept: its
/// list entry may have been removed by hand, or the list may be unreadable.
fn sweep(root: &Path, agents: &[AcpAgentSpec]) {
    let used: HashSet<(&str, &str)> = agents
        .iter()
        .filter_map(|agent| Some((registry_install_of(agent)?, registry_version_dir_of(agent)?)))
        .collect();
    let folders = |path: &Path| -> Vec<(String, PathBuf)> {
        std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            // Not through a link: only folders made here are removed.
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
            .collect()
    };
    for (id, path) in folders(root) {
        let configured = used.iter().any(|(used, _)| *used == id);
        for (version, path) in folders(&path) {
            if used.contains(&(id.as_str(), version.as_str())) {
                continue;
            }
            if configured || path.join(UNFINISHED).exists() {
                remove_folder(&path);
            }
        }
    }
}
