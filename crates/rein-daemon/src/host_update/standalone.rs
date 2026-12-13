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
//! Once the replace has started it runs to the end on its own thread, and the
//! restart is asked for only after it succeeded.
//!
//! Only a daemon its service started, and will start again, offers this
//! ([`decide`]). A build without the signing key never does.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rein_protocol::{HostUpdateFailure, HostUpdateStage, SelfUpdateBlock, SelfUpdateMethod};
use serde::{Deserialize, Serialize};

use super::availability::ReleaseCheck;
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

/// The method for a standalone daemon, from what is known at startup.
pub fn decide(signed: bool, supervision: Supervision) -> Capability {
    if !signed {
        return Capability::blocked(SelfUpdateBlock::DevBuild);
    }
    match supervision {
        Supervision::NotStarted => Capability::blocked(SelfUpdateBlock::NoService),
        Supervision::Started { restarts: false } => {
            Capability::blocked(SelfUpdateBlock::ServiceNoRestart)
        }
        Supervision::Started { restarts: true } => Capability {
            method: SelfUpdateMethod::Daemon,
            blocked: None,
            not_applied_version: None,
        },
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

/// GitHub releases checked against the compiled key.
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
        use anyhow::Context as _;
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
    /// Everything before the binary changes: the service still starts this
    /// daemon again after the restart exit, the installation lock, the
    /// Windows task's launcher. Returns what must be held until the replace
    /// ends (the lock). A failure changes nothing.
    fn begin(&self, current: &Path) -> Result<Box<dyn Send>, Failure>;

    /// Puts the new binary in place.
    fn replace(&self, current: &Path, binary: &[u8]) -> anyhow::Result<()>;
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

fn write_record(path: &Path, record: &InstallRecord) -> std::io::Result<()> {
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
    /// whether it started this daemon; an unsigned one never does.
    pub async fn production(
        data_dir: &Path,
        launch: &LaunchEnv,
        restart: Arc<RestartSignal>,
    ) -> Arc<dyn Backend> {
        let releases = update::configured_public_key().and_then(|key| {
            let repository = update::ReleaseRepository::configured().ok()?;
            let client = update::ReleaseClient::new(repository).ok()?;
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
        let capability = decide(releases.is_some() && current.is_some(), supervision);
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
            }),
            restart,
        );
        // Even a daemon that cannot update itself from here says how far
        // behind it is ("update on that machine").
        if let Some(check) = backend.release_check() {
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
}

impl Installer for ServiceInstaller {
    fn begin(&self, current: &Path) -> Result<Box<dyn Send>, Failure> {
        // The unit, launch agent or task may have changed since startup (a
        // drop-in, a reinstall): replacing the binary under a service that no
        // longer restarts this daemon would leave the machine down.
        let supervision = crate::service::supervision(
            self.launch.windows_launcher.as_deref(),
            self.launch.launchd_job.as_deref(),
        );
        if let Capability {
            method: SelfUpdateMethod::None,
            blocked,
            ..
        } = decide(true, supervision)
        {
            return Err((
                HostUpdateFailure::Unavailable { blocked },
                Some("the service would not start the updated daemon".to_owned()),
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
            let result = installer.replace(&current, &prepared.binary);
            drop(lock);
            if let Err(error) = result {
                let _ = std::fs::remove_file(&path);
                tracing::warn!(error = %format!("{error:#}"), "remote update install failed");
                return Err((HostUpdateFailure::InstallFailed, Some(format!("{error:#}"))));
            }
            tracing::info!(
                version = %prepared.version,
                "installed reind {}; restarting through the service",
                prepared.version
            );
            progress(HostUpdateStage::Restarting {
                target_version: prepared.version.clone(),
            });
            restart.request();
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

    #[test]
    fn only_a_signed_daemon_its_service_restarts_offers_updates() {
        let started = Supervision::Started { restarts: true };
        assert_eq!(decide(true, started).method, SelfUpdateMethod::Daemon);
        assert_eq!(
            decide(false, started).blocked,
            Some(SelfUpdateBlock::DevBuild)
        );
        assert_eq!(
            decide(true, Supervision::NotStarted).blocked,
            Some(SelfUpdateBlock::NoService)
        );
        assert_eq!(
            decide(true, Supervision::Started { restarts: false }).blocked,
            Some(SelfUpdateBlock::ServiceNoRestart)
        );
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
