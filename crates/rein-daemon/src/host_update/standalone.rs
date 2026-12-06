//! A standalone `reind` updating itself for another rein (ADR-089).
//!
//! Prepare does what `reind update` does before it touches the install:
//! read the latest release, download the archive for this target with the
//! signed `SHA256SUMS`, verify both against the compiled key and extract the
//! binary, which stays in memory. Commit takes the installation lock, writes
//! a record of the install, replaces the binary the same way `reind update`
//! does, and asks the daemon to stop with
//! [`crate::service::RESTART_EXIT_CODE`]: the service starts the new binary.
//!
//! Only a daemon its service started, and will start again, offers this
//! ([`decide`]). A build without the signing key never does.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rein_protocol::{HostUpdateFailure, HostUpdateStage, SelfUpdateBlock, SelfUpdateMethod};
use serde::{Deserialize, Serialize};

use super::{Backend, Capability, Failure, LaunchEnv, Progress, RestartSignal};
use crate::service::Supervision;
use crate::update::{self, ReleaseInfo};

/// The install record's file name in the data directory.
pub const RECORD_FILE: &str = "host-update.json";

/// How long the service probe at startup may take.
const SUPERVISION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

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

    async fn binary(&self, release: &ReleaseInfo) -> anyhow::Result<Vec<u8>> {
        use anyhow::Context as _;
        let sums_url = release
            .assets
            .get("SHA256SUMS.sig")
            .context("the release has no SHA256SUMS.sig")?;
        let asset = update::release_archive_name(release, update::TARGET_TRIPLE);
        let archive = self.client.download(release.asset(&asset)?).await?;
        let sums = self.client.download(release.asset("SHA256SUMS")?).await?;
        let signature = String::from_utf8(self.client.download(sums_url).await?)
            .context("SHA256SUMS.sig is not UTF-8")?;
        let sums = String::from_utf8(sums).context("SHA256SUMS is not UTF-8")?;
        update::verify_download(&asset, &archive, &sums, &signature, &self.public_key)?;
        update::extract_binary(&archive, update::TARGET_TRIPLE)
    }
}

/// Puts the new binary in place; injectable so a test never replaces itself.
pub type Install = dyn Fn(&Path, &[u8]) -> anyhow::Result<()> + Send + Sync;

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
    install: Arc<Install>,
    restart: Arc<RestartSignal>,
}

impl StandaloneBackend {
    /// A backend with its effects injected.
    pub fn new(
        capability: Capability,
        releases: Option<Arc<dyn Releases>>,
        current: PathBuf,
        data_dir: &Path,
        install: Arc<Install>,
        restart: Arc<RestartSignal>,
    ) -> Self {
        let record = data_dir.join(RECORD_FILE);
        let running = crate::version().to_owned();
        let capability = Capability {
            not_applied_version: read_not_applied(&record, &running),
            ..capability
        };
        Self {
            capability,
            releases,
            current,
            record,
            running,
            prepared: Mutex::new(None),
            install,
            restart,
        }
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
        Arc::new(Self::new(
            capability,
            releases,
            current.unwrap_or_default(),
            data_dir,
            Arc::new(replace_under_lock),
            restart,
        ))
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

/// What `reind update` does to the install, under the same lock: the Windows
/// task's launcher is brought up to date first, then the binary is replaced.
fn replace_under_lock(current: &Path, binary: &[u8]) -> anyhow::Result<()> {
    let _lock = update::UpdateLock::acquire(current)?;
    // Bringing a legacy machine-wide task up to date stops it, and with it
    // this daemon, halfway through; `reind update` on that machine handles it.
    if crate::service::prepare_stops_legacy() {
        anyhow::bail!("an older scheduled task must be migrated first; run `reind update` there");
    }
    crate::service::prepare_replace(current)?;
    update::replace_binary(current, binary)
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
        if !update::is_newer(&release.version, &self.running) {
            return HostUpdateStage::UpToDate;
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
        let install = Arc::clone(&self.install);
        let installed = tokio::task::spawn_blocking(move || {
            // Written before the replace: a binary that fails to start leaves
            // the old one running and the record says what did not apply.
            if let Err(error) = write_record(&path, &record) {
                tracing::warn!(%error, "could not record the update install");
            }
            let result = install(&current, &prepared.binary);
            if result.is_err() {
                let _ = std::fs::remove_file(&path);
            }
            result
        })
        .await
        .map_err(|error| anyhow::anyhow!("the install did not finish: {error}"))
        .and_then(|result| result);
        if let Err(error) = installed {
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
        self.restart.request();
        Ok(prepared.version)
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
    }

    #[async_trait]
    impl Releases for FakeReleases {
        async fn latest(&self) -> anyhow::Result<ReleaseInfo> {
            Ok(ReleaseInfo {
                version: self.latest.clone(),
                assets: HashMap::new(),
            })
        }

        async fn binary(&self, release: &ReleaseInfo) -> anyhow::Result<Vec<u8>> {
            if self.fail_download {
                anyhow::bail!("SHA256SUMS does not match");
            }
            Ok(format!("reind {}", release.version).into_bytes())
        }
    }

    fn backend(
        dir: &Path,
        latest: &str,
        fail_download: bool,
        install: Arc<Install>,
    ) -> (StandaloneBackend, Arc<RestartSignal>) {
        let restart = Arc::new(RestartSignal::default());
        let backend = StandaloneBackend::new(
            decide(true, Supervision::Started { restarts: true }),
            Some(Arc::new(FakeReleases {
                latest: latest.into(),
                fail_download,
            })),
            dir.join("reind"),
            dir,
            install,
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
