//! A standalone `reind` updating itself for another rein (ADR-095).
//!
//! Prepare does what `reind update` does before it touches the install:
//! read the latest release, download the archive for this target with the
//! signed `SHA256SUMS`, verify both against the compiled key and extract the
//! binary, which stays in memory. Commit first makes sure the service still
//! starts this daemon again, takes the installation lock and brings the
//! Windows task up to date, all within [`BEGIN_TIMEOUT`]; only then does it
//! write a record of the install, replace the binary the same way
//! `reind update` does, and ask the daemon to stop with
//! [`crate::service::RESTART_EXIT_CODE`]: the service starts the new binary.
//! A daemon its service would not start again (started by hand, a unit with
//! no restart policy) first checks that the new binary runs, putting the old
//! one back when it does not, and then restarts itself in place
//! ([`super::in_place`], ADR-161). Once the replace has started it runs to
//! the end on its own thread, and the restart is asked for only after it
//! succeeded.
//!
//! Every signed standalone daemon offers this ([`decide`]). A build without
//! the signing key never does.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use async_trait::async_trait;
use rein_managed_policy::ManagedPolicy;
use rein_protocol::{HostUpdateFailure, HostUpdateStage, SelfUpdateBlock, SelfUpdateMethod};
use serde::{Deserialize, Serialize};

use super::availability::ReleaseCheck;
use super::in_place::{self, RestartMode};
use super::{Backend, Capability, Failure, LaunchEnv, Progress, RestartSignal};
use crate::service::Supervision;
use crate::update::{self, ReleaseInfo};

/// The install record's file name in the data directory.
pub const RECORD_FILE: &str = "host-update.json";

/// How long the service probe at startup may take.
const SUPERVISION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a commit may take to get ready to replace the binary: the
/// service re-check, the installation lock and the Windows task. Nothing is
/// replaced after it ran out.
pub const BEGIN_TIMEOUT: Duration = super::COMMIT_TIMEOUT;

/// Whether `binary` is the daemon a desktop app bundles, in the layouts
/// Tauri installs it in (ADR-161): inside a macOS `.app` bundle, beside the
/// app's `rein.exe` on Windows, and beside the app's `rein` in a `usr/bin`
/// folder on Linux (the `.deb` installs to `/usr/bin`, an AppImage mounts
/// its own `usr/bin`).
///
/// Such a binary belongs to the app's installer and updater: replacing it in
/// place would break the macOS bundle's signature ("rein is damaged") and
/// leave the app and its daemon on different versions. It is refused whether
/// or not the app started this daemon. A standalone `reind` in a folder that
/// merely holds some other `rein` (`~/.local/bin`) still updates.
pub fn desktop_bundle(binary: &Path) -> bool {
    desktop_bundle_on(binary, cfg!(windows))
}

fn desktop_bundle_on(binary: &Path, windows: bool) -> bool {
    let in_app_bundle = binary
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .windows(2)
        .any(|pair| pair[0].ends_with(".app") && pair[1] == "Contents");
    let Some(dir) = binary.parent() else {
        return in_app_bundle;
    };
    let beside_the_app = if windows {
        dir.join("rein.exe").is_file()
    } else {
        dir.ends_with("usr/bin") && dir.join("rein").is_file()
    };
    in_app_bundle || beside_the_app
}

/// The method for a standalone daemon, from what is known at startup.
///
/// Every signed build updates itself (ADR-161): one its service starts again
/// exits for it, any other restarts in place ([`in_place::restart_mode`],
/// decided again at commit). `NoService` and `ServiceNoRestart` are no
/// longer reported; a view keeps their words for older daemons.
pub fn decide(signed: bool, _supervision: Supervision) -> Capability {
    if !signed {
        return Capability::blocked(SelfUpdateBlock::DevBuild);
    }
    Capability {
        method: SelfUpdateMethod::Daemon,
        blocked: None,
        not_applied_version: None,
    }
}

/// Where releases come from; a test answers without the network.
#[async_trait]
pub trait Releases: Send + Sync {
    /// The newest published release.
    async fn latest(&self) -> anyhow::Result<ReleaseInfo>;
    /// Whether `release` has what an install here needs: this target's
    /// archive, `SHA256SUMS` and its signature ([`update::install_assets`]).
    /// Read from its metadata alone; nothing is downloaded (ADR-138).
    fn installable(&self, release: &ReleaseInfo) -> anyhow::Result<()>;
    /// The verified daemon binary of `release` for this target.
    async fn binary(&self, release: &ReleaseInfo) -> anyhow::Result<Vec<u8>>;
}

/// The releases this computer's policy allows, from GitHub or from the
/// administrator's feed, checked against the compiled key.
pub struct SignedReleases {
    client: update::ReleaseClient,
    public_key: String,
}

#[async_trait]
impl Releases for SignedReleases {
    async fn latest(&self) -> anyhow::Result<ReleaseInfo> {
        self.client.latest().await
    }

    fn installable(&self, release: &ReleaseInfo) -> anyhow::Result<()> {
        update::install_assets(release, update::TARGET_TRIPLE).map(|_| ())
    }

    async fn binary(&self, release: &ReleaseInfo) -> anyhow::Result<Vec<u8>> {
        let assets = update::install_assets(release, update::TARGET_TRIPLE)?;
        let asset = assets.archive_name.clone();
        let archive = self.client.download(assets.archive).await?;
        let sums = self.client.download(assets.sums).await?;
        let signature = String::from_utf8(self.client.download(assets.sums_signature).await?)
            .context("SHA256SUMS.sig is not UTF-8")?;
        let sums = String::from_utf8(sums).context("SHA256SUMS is not UTF-8")?;
        update::verify_download(&asset, &archive, &sums, &signature, &self.public_key)?;
        update::extract_binary(&archive, update::TARGET_TRIPLE)
    }
}

/// What a commit does to the installation; injectable so a test never
/// replaces itself. Both steps block.
pub trait Installer: Send + Sync {
    /// Everything before the binary changes: how this daemon comes back
    /// after it (its service, or in place), the installation lock, the
    /// Windows task's launcher. Returns what must be held until the replace
    /// ends (the lock). A failure changes nothing.
    fn begin(&self, current: &Path) -> Result<Box<dyn Send>, Failure>;

    /// How the daemon comes back, as the last [`Self::begin`] found it.
    fn restart_mode(&self) -> RestartMode {
        RestartMode::Service
    }

    /// Puts the new binary in place.
    fn replace(&self, current: &Path, binary: &[u8]) -> anyhow::Result<()>;

    /// Checks that the binary now at `current` starts and is `version`, before
    /// the restart: nothing would bring the machine back from one that does
    /// not, and a service would only try it again ([`in_place::verify`]).
    fn verify(&self, current: &Path, version: &str) -> anyhow::Result<()> {
        in_place::verify(current, version)
    }

    /// Puts the previous binary back after a failed [`Self::verify`] or
    /// [`Self::watch`].
    fn rollback(&self, current: &Path) -> anyhow::Result<()> {
        update::rollback_binary(current)
    }

    /// Starts what puts the previous version back if the new one never
    /// serves, while this daemon still serves, and returns its process id
    /// once it said it watches ([`in_place::start_watcher`]).
    fn watch(&self, handoff: &in_place::Handoff) -> anyhow::Result<Option<in_place::WatcherNote>> {
        in_place::start_watcher(handoff)
    }
}

/// `{fromVersion, targetVersion}`, written right before the binary is
/// replaced. A daemon that starts on `fromVersion` again knows the update
/// did not apply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallRecord {
    /// The version that installed it.
    pub from_version: String,
    /// The version it installed.
    pub target_version: String,
}

/// Reads the record at startup: the version that did not apply, keeping the
/// file, or `None`, removing it.
pub fn read_not_applied(path: &Path, running: &str) -> Option<String> {
    let version = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<InstallRecord>(&bytes).ok())
        .filter(|record| record.from_version == running && record.target_version != running)
        .map(|record| record.target_version);
    if version.is_none() {
        let _ = std::fs::remove_file(path);
    }
    version
}

/// Writes the install record.
pub(crate) fn write_record(path: &Path, record: &InstallRecord) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        path,
        serde_json::to_vec(record).map_err(std::io::Error::other)?,
    )
}

struct Prepared {
    request_id: String,
    version: String,
    binary: Vec<u8>,
}

/// The standalone backend.
pub struct StandaloneBackend {
    capability: Capability,
    releases: Option<Arc<dyn Releases>>,
    current: PathBuf,
    record: PathBuf,
    running: String,
    prepared: Mutex<Option<Prepared>>,
    installer: Arc<dyn Installer>,
    restart: Arc<RestartSignal>,
    begin_timeout: Duration,
    /// The feed's newest release, cached for `Hello` (ADR-138).
    check: Option<Arc<ReleaseCheck>>,
}

impl StandaloneBackend {
    /// A backend with its effects injected.
    pub fn new(
        capability: Capability,
        releases: Option<Arc<dyn Releases>>,
        current: PathBuf,
        data_dir: &Path,
        installer: Arc<dyn Installer>,
        restart: Arc<RestartSignal>,
    ) -> Self {
        let record = data_dir.join(RECORD_FILE);
        let running = crate::version().to_owned();
        let capability = Capability {
            not_applied_version: read_not_applied(&record, &running),
            ..capability
        };
        let check = releases
            .as_ref()
            .map(|releases| ReleaseCheck::new(Arc::clone(releases), running.clone()));
        Self {
            capability,
            releases,
            current,
            record,
            running,
            prepared: Mutex::new(None),
            installer,
            restart,
            begin_timeout: BEGIN_TIMEOUT,
            check,
        }
    }

    /// The cached check of this daemon's feed; `None` in a build with no
    /// release source.
    pub fn release_check(&self) -> Option<Arc<ReleaseCheck>> {
        self.check.clone()
    }

    /// The same backend with another [`BEGIN_TIMEOUT`], for tests.
    #[must_use]
    pub fn with_begin_timeout(mut self, timeout: Duration) -> Self {
        self.begin_timeout = timeout;
        self
    }

    /// The backend for this process. A signed build asks its service manager
    /// whether it started this daemon; an unsigned one never does. Its
    /// releases, and whether it looks for them by itself, follow `policy`.
    pub async fn production(
        data_dir: &Path,
        launch: &LaunchEnv,
        restart: Arc<RestartSignal>,
        policy: &ManagedPolicy,
    ) -> Arc<dyn Backend> {
        let releases = update::configured_public_key().and_then(|key| {
            // No other feed is tried when the policy's cannot be used.
            let client = update::ReleaseClient::for_policy(policy)
                .inspect_err(|error| tracing::warn!("no updates of this machine: {error:#}"))
                .ok()?;
            Some(Arc::new(SignedReleases {
                client,
                public_key: key.to_owned(),
            }) as Arc<dyn Releases>)
        });
        let current = crate::service::current_binary_path().ok();
        let supervision = if releases.is_some() && current.is_some() {
            let launcher = launch.windows_launcher.clone();
            let job = launch.launchd_job.clone();
            tokio::time::timeout(
                SUPERVISION_PROBE_TIMEOUT,
                tokio::task::spawn_blocking(move || {
                    crate::service::supervision(launcher.as_deref(), job.as_deref())
                }),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(Supervision::NotStarted)
        } else {
            Supervision::NotStarted
        };
        let capability = if current.as_deref().is_some_and(desktop_bundle) {
            // A desktop app's daemon started some other way (a terminal, a
            // hand-written unit): only the app updates it.
            Capability::blocked(SelfUpdateBlock::DesktopNotAttached)
        } else {
            decide(releases.is_some() && current.is_some(), supervision)
        };
        tracing::info!(
            method = ?capability.method,
            blocked = ?capability.blocked,
            "remote updates of this machine"
        );
        let backend = Self::new(
            capability,
            releases,
            current.unwrap_or_default(),
            data_dir,
            Arc::new(ServiceInstaller {
                launch: launch.clone(),
                mode: Mutex::new(in_place::restart_mode(supervision)),
            }),
            restart,
        );
        // Even a daemon that cannot update itself from here says how far
        // behind it is ("update on that machine"), unless an administrator
        // turned the background check off.
        if policy.background_checks().unwrap_or(true)
            && let Some(check) = backend.release_check()
        {
            check.spawn_startup();
        }
        Arc::new(backend)
    }

    fn take_prepared(&self, request_id: &str) -> Option<Prepared> {
        let mut prepared = self
            .prepared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if prepared
            .as_ref()
            .is_some_and(|ready| ready.request_id == request_id)
        {
            prepared.take()
        } else {
            None
        }
    }
}

/// What `reind update` does to the install, under the same lock, after the
/// service is asked again whether it will start the new binary.
struct ServiceInstaller {
    launch: LaunchEnv,
    /// How the daemon comes back, from the last probe of its service.
    mode: Mutex<RestartMode>,
}

impl Installer for ServiceInstaller {
    fn begin(&self, current: &Path) -> Result<Box<dyn Send>, Failure> {
        // The unit, launch agent or task may have changed since startup (a
        // drop-in, a reinstall): a service that no longer restarts this
        // daemon means it restarts in place instead (ADR-161).
        let supervision = crate::service::supervision(
            self.launch.windows_launcher.as_deref(),
            self.launch.launchd_job.as_deref(),
        );
        *self
            .mode
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = in_place::restart_mode(supervision);
        if desktop_bundle(current) {
            return Err((
                HostUpdateFailure::Unavailable {
                    blocked: Some(SelfUpdateBlock::DesktopNotAttached),
                },
                Some("this reind belongs to the rein app installed here".to_owned()),
            ));
        }
        let install_failed =
            |error: anyhow::Error| (HostUpdateFailure::InstallFailed, Some(format!("{error:#}")));
        let lock = update::UpdateLock::acquire(current).map_err(install_failed)?;
        // Bringing a legacy machine-wide task up to date stops it, and with
        // it this daemon, halfway through; `reind update` on that machine
        // handles it.
        if crate::service::prepare_stops_legacy() {
            return Err(install_failed(anyhow::anyhow!(
                "an older scheduled task must be migrated first; run `reind update` there"
            )));
        }
        crate::service::prepare_replace(current).map_err(install_failed)?;
        Ok(Box::new(lock))
    }

    fn restart_mode(&self) -> RestartMode {
        *self
            .mode
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn replace(&self, current: &Path, binary: &[u8]) -> anyhow::Result<()> {
        update::replace_binary(current, binary)
    }
}

/// Where a commit's blocking work is, shared with the caller that waits for
/// it to begin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Beginning,
    /// The caller stopped waiting before the replace started; it never will.
    Abandoned,
    Replacing,
}

fn lock_phase(phase: &Mutex<Phase>) -> std::sync::MutexGuard<'_, Phase> {
    phase
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `Err` when this process was told to stop while the commit ran.
fn stopped_meanwhile(restart: &RestartSignal) -> anyhow::Result<()> {
    if restart.stopping() {
        anyhow::bail!("rein was stopped during the update");
    }
    Ok(())
}

fn failed(failure: HostUpdateFailure, error: impl std::fmt::Display) -> HostUpdateStage {
    HostUpdateStage::Failed {
        failure,
        detail: Some(error.to_string()),
    }
}

#[async_trait]
impl Backend for StandaloneBackend {
    fn capability(&self) -> Capability {
        self.capability.clone()
    }

    fn available_version(&self) -> Option<String> {
        self.check.as_ref().and_then(ReleaseCheck::available)
    }

    fn watch_available(&self, listener: super::AvailableListener) {
        if let Some(check) = &self.check {
            check.watch(listener);
        }
    }

    async fn prepare(&self, request_id: &str, progress: Progress) -> HostUpdateStage {
        let Some(releases) = &self.releases else {
            return HostUpdateStage::Failed {
                failure: HostUpdateFailure::Unavailable {
                    blocked: Some(SelfUpdateBlock::DevBuild),
                },
                detail: None,
            };
        };
        progress(HostUpdateStage::Checking);
        let release = match releases.latest().await {
            Ok(release) => release,
            Err(error) => return failed(HostUpdateFailure::CheckFailed, format!("{error:#}")),
        };
        if let Some(check) = &self.check {
            check.record(&release);
        }
        if !update::is_newer(&release.version, &self.running) {
            return HostUpdateStage::UpToDate;
        }
        // The same check the advertised version passed: a release without
        // this target's archive or signed checksums fails before any download.
        if let Err(error) = releases.installable(&release) {
            return failed(HostUpdateFailure::DownloadFailed, format!("{error:#}"));
        }
        // Installing it again would restart the machine without updating
        // it; someone retries it there (`reind update`).
        if self.capability.not_applied_version.as_deref() == Some(release.version.as_str()) {
            return HostUpdateStage::Failed {
                failure: HostUpdateFailure::NotApplied {
                    version: release.version,
                },
                detail: None,
            };
        }
        progress(HostUpdateStage::Downloading { percent: None });
        let binary = match releases.binary(&release).await {
            Ok(binary) => binary,
            Err(error) => return failed(HostUpdateFailure::DownloadFailed, format!("{error:#}")),
        };
        *self
            .prepared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Prepared {
            request_id: request_id.to_owned(),
            version: release.version.clone(),
            binary,
        });
        HostUpdateStage::ReadyToInstall {
            target_version: release.version,
        }
    }

    async fn commit(&self, request_id: &str, progress: Progress) -> Result<String, Failure> {
        let Some(prepared) = self.take_prepared(request_id) else {
            return Err((HostUpdateFailure::NotPrepared, None));
        };
        let record = InstallRecord {
            from_version: self.running.clone(),
            target_version: prepared.version.clone(),
        };
        let path = self.record.clone();
        let current = self.current.clone();
        let installer = Arc::clone(&self.installer);
        let restart = Arc::clone(&self.restart);
        let phase = Arc::new(Mutex::new(Phase::Beginning));
        let worker_phase = Arc::clone(&phase);
        let (began, begun) = tokio::sync::oneshot::channel::<()>();
        // The whole commit runs on one blocking thread, which owns it to the
        // end: a caller that stops waiting cannot leave a replaced binary
        // behind without the restart that starts it.
        let worker = tokio::task::spawn_blocking(move || -> Result<String, Failure> {
            let lock = installer.begin(&current)?;
            {
                let mut phase = lock_phase(&worker_phase);
                if *phase == Phase::Abandoned {
                    return Err((
                        HostUpdateFailure::InstallFailed,
                        Some("the install did not start in time".to_owned()),
                    ));
                }
                *phase = Phase::Replacing;
            }
            let _ = began.send(());
            // Written before the replace: a binary that fails to start leaves
            // the old one running and the record says what did not apply.
            if let Err(error) = write_record(&path, &record) {
                tracing::warn!(%error, "could not record the update install");
            }
            let mode = installer.restart_mode();
            let mut result = installer.replace(&current, &prepared.binary);
            let mut handoff = in_place::Handoff::new(
                current.clone(),
                prepared.version.clone(),
                record.from_version.clone(),
                update::sha256_hex(&prepared.binary),
                path.clone(),
            );
            // Nothing would bring this machine back from a binary that does
            // not start, so it is run once before the old one stops, still
            // under the lock (its startup recovery then leaves the install
            // alone), and the watcher that puts the old one back if it never
            // serves must say it watches. Either failing swaps the old binary
            // back, and this daemon keeps serving.
            // A stop that came meanwhile (the person, the unit) wins: nothing
            // more starts, and the install is undone before this returns.
            //
            // A service starts the new binary itself and would keep trying one
            // that cannot run here, so it is run once for a service too.
            if result.is_ok()
                && mode == RestartMode::Service
                && let Err(error) = installer.verify(&current, &prepared.version)
            {
                let error = error.context("the new reind did not start");
                result = Err(match installer.rollback(&current) {
                    Ok(()) => error.context("the previous version was put back"),
                    Err(rollback) => error.context(format!(
                        "the previous version could not be put back: {rollback:#}"
                    )),
                });
            }
            if result.is_ok() && mode == RestartMode::InPlace {
                let checked = installer
                    .verify(&current, &prepared.version)
                    .context("the new reind did not start")
                    .and_then(|()| stopped_meanwhile(&restart))
                    .and_then(|()| {
                        installer
                            .watch(&handoff)
                            .context("the restart watcher did not start")
                    });
                match checked {
                    Ok(watcher) => handoff.watcher = watcher,
                    Err(error) => {
                        result = match installer.rollback(&current) {
                            Ok(()) => Err(error.context("the previous version was put back")),
                            Err(rollback) => Err(error.context(format!(
                                "the previous version could not be put back: {rollback:#}"
                            ))),
                        };
                    }
                }
            }
            let fail = |error: anyhow::Error| -> Result<String, Failure> {
                let _ = std::fs::remove_file(&path);
                tracing::warn!(error = %format!("{error:#}"), "remote update install failed");
                Err((HostUpdateFailure::InstallFailed, Some(format!("{error:#}"))))
            };
            if let Err(error) = result {
                drop(lock);
                return fail(error);
            }
            progress(HostUpdateStage::Restarting {
                target_version: prepared.version.clone(),
            });
            match mode {
                RestartMode::Service => {
                    drop(lock);
                    tracing::info!(
                        version = %prepared.version,
                        "installed reind {}; restarting through the service",
                        prepared.version
                    );
                    restart.request();
                }
                RestartMode::InPlace => {
                    tracing::info!(
                        version = %prepared.version,
                        "installed reind {}; restarting in place",
                        prepared.version
                    );
                    // Still under the update lock: a stop that came after
                    // the watcher said it watches undoes the install here,
                    // and the watcher gets the stop note and starts nothing.
                    if let Err(handoff) = restart.request_in_place(handoff) {
                        let undone = installer.rollback(&current);
                        in_place::stand_down(&handoff);
                        drop(lock);
                        let error = anyhow::anyhow!("rein was stopped during the update");
                        return fail(match undone {
                            Ok(()) => error.context("the previous version was put back"),
                            Err(rollback) => error.context(format!(
                                "the previous version could not be put back: {rollback:#}"
                            )),
                        });
                    }
                    drop(lock);
                }
            }
            Ok(prepared.version)
        });
        // Only the steps before the replace are bounded. `begun` also ends
        // when the worker returns without replacing (its sender dropped).
        if tokio::time::timeout(self.begin_timeout, begun)
            .await
            .is_err()
        {
            let mut phase = lock_phase(&phase);
            if *phase == Phase::Beginning {
                *phase = Phase::Abandoned;
                return Err((
                    HostUpdateFailure::InstallFailed,
                    Some("the install did not start in time".to_owned()),
                ));
            }
        }
        worker.await.unwrap_or_else(|error| {
            Err((
                HostUpdateFailure::InstallFailed,
                Some(format!("the install did not finish: {error}")),
            ))
        })
    }

    async fn cancel(&self, request_id: &str) {
        let _ = self.take_prepared(request_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// ADR-161: a daemon started by hand, or by a service with no restart
    /// policy, was refused ("Update on that machine"). Every signed build
    /// now updates; only a development build is still refused.
    #[test]
    fn every_signed_daemon_offers_updates_whatever_started_it() {
        for supervision in [
            Supervision::Started { restarts: true },
            Supervision::Started { restarts: false },
            Supervision::NotStarted,
        ] {
            let capability = decide(true, supervision);
            assert_eq!(
                capability.method,
                SelfUpdateMethod::Daemon,
                "{supervision:?}"
            );
            assert_eq!(capability.blocked, None);
            assert_eq!(
                decide(false, supervision).blocked,
                Some(SelfUpdateBlock::DevBuild)
            );
        }
    }

    /// A bundled daemon never replaces itself, whatever started it.
    #[test]
    fn a_desktop_bundles_daemon_is_never_replaced_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let mac = dir.path().join("rein.app/Contents/MacOS");
        std::fs::create_dir_all(&mac).unwrap();
        assert!(desktop_bundle(&mac.join("reind")));

        let windows = dir.path().join("Program Files/rein");
        std::fs::create_dir_all(&windows).unwrap();
        std::fs::write(windows.join("rein.exe"), b"app").unwrap();
        assert!(desktop_bundle_on(&windows.join("reind.exe"), true));

        // The .deb, and an AppImage's own mount.
        for linux in ["usr/bin", "tmp/.mount_rein1a2b/usr/bin"] {
            let linux = dir.path().join(linux);
            std::fs::create_dir_all(&linux).unwrap();
            std::fs::write(linux.join("rein"), b"app").unwrap();
            assert!(desktop_bundle_on(&linux.join("reind"), false), "{linux:?}");
        }

        let standalone = dir.path().join("home/me/.local/bin");
        std::fs::create_dir_all(&standalone).unwrap();
        std::fs::write(standalone.join("rein-connect"), b"other").unwrap();
        assert!(!desktop_bundle_on(&standalone.join("reind"), false));
        // Some other tool named `rein` beside a standalone reind does not
        // make it the app's.
        std::fs::write(standalone.join("rein"), b"other").unwrap();
        assert!(!desktop_bundle_on(&standalone.join("reind"), false));
        std::fs::write(standalone.join("rein.exe"), b"other").unwrap();
        assert!(!desktop_bundle_on(&standalone.join("reind"), false));
        // A folder merely named like a bundle is not one.
        assert!(!desktop_bundle(Path::new("/opt/my.app/reind")));
    }

    struct FakeReleases {
        latest: String,
        fail_download: bool,
        /// The release lists no signature for its checksums.
        unsigned: bool,
    }

    /// What a published release lists: this target's archive and the signed
    /// checksums, or the checksums alone when `unsigned`.
    fn listed(version: &str, unsigned: bool) -> HashMap<String, String> {
        let mut names = vec![
            update::archive_name(version, update::TARGET_TRIPLE),
            "SHA256SUMS".to_owned(),
        ];
        if !unsigned {
            names.push("SHA256SUMS.sig".to_owned());
        }
        names
            .into_iter()
            .map(|name| {
                let url = format!("https://example.test/{name}");
                (name, url)
            })
            .collect()
    }

    #[async_trait]
    impl Releases for FakeReleases {
        async fn latest(&self) -> anyhow::Result<ReleaseInfo> {
            Ok(ReleaseInfo {
                version: self.latest.clone(),
                assets: listed(&self.latest, self.unsigned),
            })
        }

        fn installable(&self, release: &ReleaseInfo) -> anyhow::Result<()> {
            update::install_assets(release, update::TARGET_TRIPLE).map(|_| ())
        }

        async fn binary(&self, release: &ReleaseInfo) -> anyhow::Result<Vec<u8>> {
            if self.fail_download {
                anyhow::bail!("SHA256SUMS does not match");
            }
            Ok(format!("reind {}", release.version).into_bytes())
        }
    }

    type Replace = dyn Fn(&Path, &[u8]) -> anyhow::Result<()> + Send + Sync;
    type Begin = dyn Fn() -> Result<(), Failure> + Send + Sync;

    /// An installer whose steps are closures.
    struct Scripted {
        begin: Box<Begin>,
        replace: Arc<Replace>,
    }

    impl Installer for Scripted {
        fn begin(&self, _current: &Path) -> Result<Box<dyn Send>, Failure> {
            (self.begin)()?;
            Ok(Box::new(()))
        }

        fn replace(&self, current: &Path, binary: &[u8]) -> anyhow::Result<()> {
            (self.replace)(current, binary)
        }

        /// There is no program to run in these tests.
        fn verify(&self, _current: &Path, _version: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn backend(
        dir: &Path,
        latest: &str,
        fail_download: bool,
        replace: Arc<Replace>,
    ) -> (StandaloneBackend, Arc<RestartSignal>) {
        scripted(
            dir,
            latest,
            fail_download,
            Scripted {
                begin: Box::new(|| Ok(())),
                replace,
            },
        )
    }

    fn scripted(
        dir: &Path,
        latest: &str,
        fail_download: bool,
        installer: Scripted,
    ) -> (StandaloneBackend, Arc<RestartSignal>) {
        let restart = Arc::new(RestartSignal::default());
        let backend = StandaloneBackend::new(
            decide(true, Supervision::Started { restarts: true }),
            Some(Arc::new(FakeReleases {
                latest: latest.into(),
                fail_download,
                unsigned: false,
            })),
            dir.join("reind"),
            dir,
            Arc::new(installer),
            Arc::clone(&restart),
        );
        (backend, restart)
    }

    fn quiet() -> Progress {
        Arc::new(|_| {})
    }

    fn newer() -> String {
        let current = semver::Version::parse(crate::version()).expect("semver");
        format!("{}.{}.{}", current.major, current.minor, current.patch + 1)
    }

    #[tokio::test]
    async fn the_hello_reports_the_feeds_newer_release_once_checked() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, _restart) = backend(dir.path(), &newer(), false, Arc::new(|_, _| Ok(())));
        let check = backend.release_check().expect("a signed build checks");
        assert!(check.refresh().await);
        assert_eq!(backend.available_version(), Some(newer()));

        // A machine on the newest release reports nothing.
        let current = tempfile::tempdir().unwrap();
        let (backend, _restart) = backend_on(current.path(), crate::version());
        backend.release_check().unwrap().refresh().await;
        assert_eq!(backend.available_version(), None);

        // A build with no release source never checks.
        let none = StandaloneBackend::new(
            Capability::blocked(SelfUpdateBlock::DevBuild),
            None,
            dir.path().join("reind"),
            dir.path(),
            Arc::new(Scripted {
                begin: Box::new(|| Ok(())),
                replace: Arc::new(|_, _| Ok(())),
            }),
            Arc::new(RestartSignal::default()),
        );
        assert!(none.release_check().is_none());
        assert_eq!(none.available_version(), None);
    }

    #[tokio::test]
    async fn a_preparation_refreshes_what_the_hello_reports() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, _restart) = backend(dir.path(), &newer(), false, Arc::new(|_, _| Ok(())));
        backend.prepare("r1", quiet()).await;
        assert_eq!(
            backend.release_check().unwrap().known(),
            Some(newer()),
            "known without another request"
        );
    }

    #[tokio::test]
    async fn a_release_it_cannot_install_is_never_advertised() {
        let dir = tempfile::tempdir().unwrap();
        let backend = StandaloneBackend::new(
            decide(true, Supervision::Started { restarts: true }),
            Some(Arc::new(FakeReleases {
                latest: newer(),
                fail_download: false,
                unsigned: true,
            })),
            dir.path().join("reind"),
            dir.path(),
            Arc::new(Scripted {
                begin: Box::new(|| Ok(())),
                replace: Arc::new(|_, _| Ok(())),
            }),
            Arc::new(RestartSignal::default()),
        );
        // The background check reads the release and finds no signature.
        assert!(backend.release_check().unwrap().refresh().await);
        assert_eq!(backend.available_version(), None);
        // A preparation's read goes through the same check, and fails before
        // it downloads anything.
        let stage = backend.prepare("r1", quiet()).await;
        assert!(
            matches!(
                &stage,
                HostUpdateStage::Failed {
                    failure: HostUpdateFailure::DownloadFailed,
                    detail: Some(detail),
                } if detail.contains("SHA256SUMS.sig")
            ),
            "{stage:?}"
        );
        assert_eq!(backend.release_check().unwrap().known(), None);
    }

    /// An installer for a daemon nothing would start again: it records
    /// what the commit asked of it.
    struct InPlace {
        verify: Result<(), String>,
        watch: Result<Option<in_place::WatcherNote>, String>,
        log: Arc<Mutex<Vec<String>>>,
        gate: Option<Gate>,
    }

    /// Holds one step of the commit until the test lets it go.
    struct Gate {
        step: &'static str,
        reached: std::sync::mpsc::Sender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl InPlace {
        fn pause(&self, step: &str) {
            if let Some(gate) = self.gate.as_ref().filter(|gate| gate.step == step) {
                let _ = gate.reached.send(());
                let _ = gate.release.lock().unwrap().recv();
            }
        }
    }

    impl Installer for InPlace {
        fn begin(&self, _current: &Path) -> Result<Box<dyn Send>, Failure> {
            Ok(Box::new(()))
        }

        fn restart_mode(&self) -> RestartMode {
            RestartMode::InPlace
        }

        fn replace(&self, _current: &Path, _binary: &[u8]) -> anyhow::Result<()> {
            self.log.lock().unwrap().push("replace".into());
            Ok(())
        }

        fn verify(&self, _current: &Path, version: &str) -> anyhow::Result<()> {
            self.log.lock().unwrap().push(format!("verify {version}"));
            self.pause("verify");
            self.verify.clone().map_err(anyhow::Error::msg)
        }

        fn rollback(&self, _current: &Path) -> anyhow::Result<()> {
            self.log.lock().unwrap().push("rollback".into());
            Ok(())
        }

        fn watch(
            &self,
            handoff: &in_place::Handoff,
        ) -> anyhow::Result<Option<in_place::WatcherNote>> {
            self.log
                .lock()
                .unwrap()
                .push(format!("watch {}", handoff.target_version));
            self.pause("watch");
            self.watch.clone().map_err(anyhow::Error::msg)
        }
    }

    fn watcher_note() -> in_place::WatcherNote {
        in_place::WatcherNote {
            pid: 4242,
            started: Some(7),
        }
    }

    fn in_place_backend(
        dir: &Path,
        verify: Result<(), String>,
    ) -> (
        StandaloneBackend,
        Arc<RestartSignal>,
        Arc<Mutex<Vec<String>>>,
    ) {
        watched_backend(dir, verify, Ok(Some(watcher_note())))
    }

    fn watched_backend(
        dir: &Path,
        verify: Result<(), String>,
        watch: Result<Option<in_place::WatcherNote>, String>,
    ) -> (
        StandaloneBackend,
        Arc<RestartSignal>,
        Arc<Mutex<Vec<String>>>,
    ) {
        gated_backend(dir, verify, watch, None)
    }

    fn gated_backend(
        dir: &Path,
        verify: Result<(), String>,
        watch: Result<Option<in_place::WatcherNote>, String>,
        gate: Option<Gate>,
    ) -> (
        StandaloneBackend,
        Arc<RestartSignal>,
        Arc<Mutex<Vec<String>>>,
    ) {
        let restart = Arc::new(RestartSignal::default());
        let log = Arc::new(Mutex::new(Vec::new()));
        let backend = StandaloneBackend::new(
            decide(true, Supervision::NotStarted),
            Some(Arc::new(FakeReleases {
                latest: newer(),
                fail_download: false,
                unsigned: false,
            })),
            dir.join("reind"),
            dir,
            Arc::new(InPlace {
                verify,
                watch,
                log: Arc::clone(&log),
                gate,
            }),
            Arc::clone(&restart),
        );
        (backend, restart, log)
    }

    /// ADR-161: a daemon started by hand installs, checks the new binary
    /// runs, and restarts itself in place on the path it started from.
    #[tokio::test]
    async fn a_daemon_nothing_restarts_checks_the_new_binary_and_restarts_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, restart, log) = in_place_backend(dir.path(), Ok(()));
        assert_eq!(backend.capability().method, SelfUpdateMethod::Daemon);
        backend.prepare("r1", quiet()).await;
        assert_eq!(backend.commit("r1", quiet()).await.unwrap(), newer());
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                "replace".to_string(),
                format!("verify {}", newer()),
                format!("watch {}", newer())
            ]
        );
        assert!(restart.requested());
        let handoff = restart.in_place().expect("a restart in place");
        assert_eq!(
            handoff.watcher,
            Some(watcher_note()),
            "the watcher said it watches"
        );
        assert_eq!(handoff.handover, dir.path().join(in_place::HANDOVER_FILE));
        assert_eq!(handoff.ack, dir.path().join(in_place::WATCHER_FILE));
        assert_eq!(handoff.current, dir.path().join("reind"));
        assert_eq!(handoff.target_version, newer());
        assert_eq!(handoff.from_version, crate::version());
        assert_eq!(handoff.record, dir.path().join(RECORD_FILE));
        assert_eq!(handoff.ready, dir.path().join(in_place::READY_FILE));
        assert_eq!(handoff.target_sha256.len(), 64);
        assert!(
            dir.path().join(RECORD_FILE).exists(),
            "the record says what to expect"
        );
    }

    #[tokio::test]
    async fn a_new_binary_that_does_not_run_is_rolled_back_and_nothing_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, restart, log) = in_place_backend(dir.path(), Err("exec format error".into()));
        backend.prepare("r1", quiet()).await;
        let (failure, detail) = backend.commit("r1", quiet()).await.unwrap_err();
        assert_eq!(failure, HostUpdateFailure::InstallFailed);
        let detail = detail.unwrap();
        assert!(detail.contains("did not start"), "{detail}");
        assert!(detail.contains("put back"), "{detail}");
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                "replace".to_string(),
                format!("verify {}", newer()),
                "rollback".to_string()
            ]
        );
        assert!(!restart.requested(), "the old daemon keeps running");
        assert!(!dir.path().join(RECORD_FILE).exists());
    }

    /// GPT r2 P1-3: no watcher, no restart. A watcher that does not say it
    /// watches puts the previous binary back before anything stops, and the
    /// old daemon keeps serving.
    #[tokio::test]
    async fn a_restart_nothing_would_watch_is_rolled_back_and_the_old_daemon_serves() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, restart, log) = watched_backend(
            dir.path(),
            Ok(()),
            Err("the restart watcher exited with exit status: 1".into()),
        );
        backend.prepare("r1", quiet()).await;
        let (failure, detail) = backend.commit("r1", quiet()).await.unwrap_err();
        assert_eq!(failure, HostUpdateFailure::InstallFailed);
        let detail = detail.unwrap();
        assert!(detail.contains("watcher did not start"), "{detail}");
        assert!(detail.contains("put back"), "{detail}");
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                "replace".to_string(),
                format!("verify {}", newer()),
                format!("watch {}", newer()),
                "rollback".to_string()
            ]
        );
        assert!(!restart.requested(), "the old daemon keeps serving");
        assert!(!dir.path().join(RECORD_FILE).exists());
    }

    /// GPT r3 P2-1: a stop that `serve` saw while the commit was still
    /// checking the new binary (or starting its watcher) wins once the check
    /// ends: the install is undone, no restart is asked for, and a watcher
    /// that already said it watches gets the stop note, so it starts nothing.
    #[tokio::test]
    async fn a_stop_during_the_check_undoes_the_install_and_asks_no_restart() {
        for step in ["verify", "watch"] {
            let dir = tempfile::tempdir().unwrap();
            let (reached, reached_rx) = std::sync::mpsc::channel();
            let (release, release_rx) = std::sync::mpsc::channel();
            let (backend, restart, log) = gated_backend(
                dir.path(),
                Ok(()),
                Ok(Some(watcher_note())),
                Some(Gate {
                    step,
                    reached,
                    release: Mutex::new(release_rx),
                }),
            );
            backend.prepare("r1", quiet()).await;
            let stopper = {
                let restart = Arc::clone(&restart);
                tokio::task::spawn_blocking(move || {
                    reached_rx.recv().unwrap();
                    // `serve` shuts down for the stop before the check ends.
                    restart.stop();
                    release.send(()).unwrap();
                })
            };
            let (failure, detail) = backend.commit("r1", quiet()).await.unwrap_err();
            stopper.await.unwrap();
            assert_eq!(failure, HostUpdateFailure::InstallFailed, "{step}");
            let detail = detail.unwrap();
            assert!(detail.contains("stopped during the update"), "{detail}");
            assert!(detail.contains("put back"), "{detail}");
            let mut expected = vec!["replace".to_string(), format!("verify {}", newer())];
            if step == "watch" {
                expected.push(format!("watch {}", newer()));
            }
            expected.push("rollback".to_string());
            assert_eq!(*log.lock().unwrap(), expected, "{step}");
            assert!(!restart.requested(), "nothing restarts ({step})");
            assert_eq!(restart.in_place(), None);
            assert!(!dir.path().join(RECORD_FILE).exists());
            #[cfg(unix)]
            if step == "watch" {
                let note: in_place::HandoverNote = serde_json::from_slice(
                    &std::fs::read(dir.path().join(in_place::HANDOVER_FILE)).unwrap(),
                )
                .unwrap();
                assert_eq!(note.kind, in_place::HandoverKind::Stop);
                assert_eq!(note.pid, std::process::id());
            }
        }
    }

    /// A new version that cannot run on this machine is undone, and the service
    /// keeps the daemon it has.
    #[tokio::test]
    async fn a_service_never_restarts_into_a_binary_that_does_not_start() {
        #[derive(Default)]
        struct Broken(Arc<Mutex<Vec<&'static str>>>);
        impl Installer for Broken {
            fn begin(&self, _current: &Path) -> Result<Box<dyn Send>, Failure> {
                Ok(Box::new(()))
            }
            fn replace(&self, _current: &Path, _binary: &[u8]) -> anyhow::Result<()> {
                self.0.lock().unwrap().push("replace");
                Ok(())
            }
            fn verify(&self, _current: &Path, _version: &str) -> anyhow::Result<()> {
                self.0.lock().unwrap().push("verify");
                anyhow::bail!("GLIBC_2.99 not found")
            }
            fn rollback(&self, _current: &Path) -> anyhow::Result<()> {
                self.0.lock().unwrap().push("rollback");
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let steps = Arc::new(Mutex::new(Vec::new()));
        let restart = Arc::new(RestartSignal::default());
        let backend = StandaloneBackend::new(
            decide(true, Supervision::Started { restarts: true }),
            Some(Arc::new(FakeReleases {
                latest: newer(),
                fail_download: false,
                unsigned: false,
            })),
            dir.path().join("reind"),
            dir.path(),
            Arc::new(Broken(Arc::clone(&steps))),
            Arc::clone(&restart),
        );
        backend.prepare("r1", quiet()).await;
        let (failure, detail) = backend.commit("r1", quiet()).await.unwrap_err();
        assert_eq!(failure, HostUpdateFailure::InstallFailed);
        let detail = detail.unwrap();
        assert!(detail.contains("GLIBC_2.99"), "{detail}");
        assert!(detail.contains("was put back"), "{detail}");
        assert_eq!(*steps.lock().unwrap(), ["replace", "verify", "rollback"]);
        assert!(!restart.requested());
        assert!(!dir.path().join(RECORD_FILE).exists());
    }

    /// A service that restarts this daemon keeps the restart exit.
    #[tokio::test]
    async fn a_service_restart_is_not_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, restart) = backend_on(dir.path(), &newer());
        backend.prepare("r1", quiet()).await;
        backend.commit("r1", quiet()).await.unwrap();
        assert!(restart.requested());
        assert_eq!(restart.in_place(), None);
    }

    fn backend_on(dir: &Path, latest: &str) -> (StandaloneBackend, Arc<RestartSignal>) {
        backend(dir, latest, false, Arc::new(|_, _| Ok(())))
    }

    #[tokio::test]
    async fn prepare_downloads_the_newer_release_and_commit_installs_it_and_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let installed = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&installed);
        let (backend, restart) = backend(
            dir.path(),
            &newer(),
            false,
            Arc::new(move |path, bytes| {
                sink.lock().unwrap().push((path.to_owned(), bytes.to_vec()));
                Ok(())
            }),
        );
        let stages = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&stages);
        let progress: Progress = Arc::new(move |stage| seen.lock().unwrap().push(stage));
        assert_eq!(
            backend.prepare("r1", Arc::clone(&progress)).await,
            HostUpdateStage::ReadyToInstall {
                target_version: newer()
            }
        );
        assert_eq!(
            *stages.lock().unwrap(),
            vec![
                HostUpdateStage::Checking,
                HostUpdateStage::Downloading { percent: None }
            ]
        );
        assert_eq!(
            backend.commit("r2", quiet()).await.unwrap_err().0,
            HostUpdateFailure::NotPrepared,
            "another id"
        );
        assert_eq!(backend.commit("r1", progress).await.unwrap(), newer());
        assert_eq!(
            *installed.lock().unwrap(),
            vec![(
                dir.path().join("reind"),
                format!("reind {}", newer()).into_bytes()
            )]
        );
        assert!(restart.requested());
        let record: InstallRecord =
            serde_json::from_slice(&std::fs::read(dir.path().join(RECORD_FILE)).unwrap()).unwrap();
        assert_eq!(record.target_version, newer());
        assert_eq!(record.from_version, crate::version());
    }

    #[tokio::test]
    async fn the_same_or_an_older_release_is_up_to_date() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, _) = backend(dir.path(), crate::version(), false, Arc::new(|_, _| Ok(())));
        assert_eq!(
            backend.prepare("r1", quiet()).await,
            HostUpdateStage::UpToDate
        );
    }

    #[tokio::test]
    async fn a_release_that_did_not_apply_is_not_installed_again() {
        let dir = tempfile::tempdir().unwrap();
        write_record(
            &dir.path().join(RECORD_FILE),
            &InstallRecord {
                from_version: crate::version().into(),
                target_version: newer(),
            },
        )
        .unwrap();
        let (backend, _) = backend(dir.path(), &newer(), false, Arc::new(|_, _| Ok(())));
        assert_eq!(backend.capability().not_applied_version, Some(newer()));
        assert_eq!(
            backend.prepare("r1", quiet()).await,
            HostUpdateStage::Failed {
                failure: HostUpdateFailure::NotApplied { version: newer() },
                detail: None
            }
        );
    }

    #[tokio::test]
    async fn a_download_that_does_not_verify_fails_and_a_failed_install_keeps_the_old_binary() {
        let dir = tempfile::tempdir().unwrap();
        let (bad, _) = backend(dir.path(), &newer(), true, Arc::new(|_, _| Ok(())));
        assert!(matches!(
            bad.prepare("r1", quiet()).await,
            HostUpdateStage::Failed {
                failure: HostUpdateFailure::DownloadFailed,
                ..
            }
        ));

        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let (backend, restart) = backend(
            dir.path(),
            &newer(),
            false,
            Arc::new(move |_, _| {
                counted.fetch_add(1, Ordering::SeqCst);
                anyhow::bail!("another reind update is already running")
            }),
        );
        backend.prepare("r1", quiet()).await;
        let (failure, detail) = backend.commit("r1", quiet()).await.unwrap_err();
        assert_eq!(failure, HostUpdateFailure::InstallFailed);
        assert!(detail.unwrap().contains("already running"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            !restart.requested(),
            "nothing restarts after a failed install"
        );
        assert!(
            !dir.path().join(RECORD_FILE).exists(),
            "no false \"did not apply\""
        );
    }

    #[test]
    fn the_record_is_kept_only_while_the_update_did_not_apply() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RECORD_FILE);
        let record = InstallRecord {
            from_version: "2.2.0".into(),
            target_version: "2.3.0".into(),
        };
        write_record(&path, &record).unwrap();
        assert_eq!(read_not_applied(&path, "2.2.0").as_deref(), Some("2.3.0"));
        assert!(path.exists());
        assert_eq!(read_not_applied(&path, "2.3.0"), None, "it applied");
        assert!(!path.exists());
        std::fs::write(&path, b"junk").unwrap();
        assert_eq!(read_not_applied(&path, "2.2.0"), None);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_service_that_no_longer_restarts_refuses_before_anything_changes() {
        let dir = tempfile::tempdir().unwrap();
        let replaced = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&replaced);
        let (backend, restart) = scripted(
            dir.path(),
            &newer(),
            false,
            Scripted {
                begin: Box::new(|| {
                    Err((
                        HostUpdateFailure::Unavailable {
                            blocked: Some(SelfUpdateBlock::ServiceNoRestart),
                        },
                        None,
                    ))
                }),
                replace: Arc::new(move |_, _| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            },
        );
        backend.prepare("r1", quiet()).await;
        assert_eq!(
            backend.commit("r1", quiet()).await.unwrap_err().0,
            HostUpdateFailure::Unavailable {
                blocked: Some(SelfUpdateBlock::ServiceNoRestart)
            }
        );
        assert_eq!(replaced.load(Ordering::SeqCst), 0);
        assert!(!restart.requested());
        assert!(!dir.path().join(RECORD_FILE).exists());
    }

    #[tokio::test]
    async fn a_commit_that_cannot_begin_in_time_never_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        let replaced = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&replaced);
        let (backend, restart) = scripted(
            dir.path(),
            &newer(),
            false,
            Scripted {
                // The lock or the task takes longer than the commit may wait.
                begin: Box::new(move || {
                    let _ = held.lock().unwrap().recv();
                    Ok(())
                }),
                replace: Arc::new(move |_, _| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            },
        );
        let backend = backend.with_begin_timeout(Duration::from_millis(50));
        backend.prepare("r1", quiet()).await;
        let (failure, detail) = backend.commit("r1", quiet()).await.unwrap_err();
        assert_eq!(failure, HostUpdateFailure::InstallFailed);
        assert!(detail.unwrap().contains("in time"));
        // The slow step finishes after the caller gave up: nothing changes.
        release.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(replaced.load(Ordering::SeqCst), 0);
        assert!(!restart.requested());
        assert!(!dir.path().join(RECORD_FILE).exists());
    }

    #[tokio::test]
    async fn a_replace_that_started_runs_to_the_end_and_then_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, restart) = backend(
            dir.path(),
            &newer(),
            false,
            // Slower than the bound on beginning: the bound no longer applies.
            Arc::new(|_, _| {
                std::thread::sleep(Duration::from_millis(300));
                Ok(())
            }),
        );
        let backend = backend.with_begin_timeout(Duration::from_millis(50));
        backend.prepare("r1", quiet()).await;
        let stages = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&stages);
        let progress: Progress = Arc::new(move |stage| seen.lock().unwrap().push(stage));
        assert_eq!(backend.commit("r1", progress).await.unwrap(), newer());
        assert!(restart.requested(), "the restart follows the replace");
        assert_eq!(
            *stages.lock().unwrap(),
            vec![HostUpdateStage::Restarting {
                target_version: newer()
            }]
        );
    }

    #[tokio::test]
    async fn a_commit_whose_caller_went_away_still_restarts_after_the_replace() {
        let dir = tempfile::tempdir().unwrap();
        let (started, replacing) = std::sync::mpsc::channel::<()>();
        let started = Mutex::new(started);
        let (backend, restart) = backend(
            dir.path(),
            &newer(),
            false,
            Arc::new(move |_, _| {
                let _ = started.lock().unwrap().send(());
                std::thread::sleep(Duration::from_millis(200));
                Ok(())
            }),
        );
        backend.prepare("r1", quiet()).await;
        let backend = Arc::new(backend);
        let caller = {
            let backend = Arc::clone(&backend);
            tokio::spawn(async move { backend.commit("r1", quiet()).await })
        };
        tokio::task::spawn_blocking(move || replacing.recv().unwrap())
            .await
            .unwrap();
        // The caller stops waiting halfway through the replace.
        caller.abort();
        for _ in 0..100 {
            if restart.requested() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(restart.requested(), "a replaced binary is always restarted");
    }

    #[tokio::test]
    async fn cancel_drops_the_prepared_binary() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, _) = backend(dir.path(), &newer(), false, Arc::new(|_, _| Ok(())));
        backend.prepare("r1", quiet()).await;
        backend.cancel("r1").await;
        assert_eq!(
            backend.commit("r1", quiet()).await.unwrap_err().0,
            HostUpdateFailure::NotPrepared
        );
    }
}
