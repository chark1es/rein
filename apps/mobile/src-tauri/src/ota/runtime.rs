//! The phone's update state for one process: launch, check, apply and
//! confirm (ADR-120). Tauri-free, so it is tested on any host; `assets` and
//! `lib.rs` connect it to the app.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use super::archive;
use super::fetch::{self, Fetch};
use super::manifest::{self, BundleRef, Rejection};
use super::state::{self, Bundle, OtaState, Source};

/// The value a build without a key carries in Tauri configs; never a key.
pub(crate) const PLACEHOLDER_PUBKEY: &str = "__REIN_UPDATER_PUBKEY__";
/// Where `ota-<fingerprint>` releases live. One constant; a build may
/// override it with `REIN_OTA_BASE_URL` for testing.
const DEFAULT_BASE_URL: &str = "https://github.com/chark1es/rein/releases/download";
/// Hex digits of the fingerprint in the release tag (64 bits).
pub const TAG_FINGERPRINT_LEN: usize = 16;
/// Automatic checks (launch, resume) run at most this often.
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The DOM event the UI listens for when a bundle is staged
/// (`apps/ui/src/features/updates/phoneOta.ts`).
pub const STAGED_EVENT: &str = "rein-ota-staged";

/// What this build was compiled with.
#[derive(Debug, Clone)]
pub struct BuildConfig {
    /// The native fingerprint; `None` disables updates.
    pub fingerprint: Option<String>,
    /// The minisign public key; `None` disables updates.
    pub public_key: Option<String>,
    /// The built-in bundle's place in the order.
    pub embedded: BundleRef,
    /// Release download base, without a trailing slash.
    pub base_url: String,
    /// Why updates are off in this build, if they are.
    pub disabled_reason: Option<&'static str>,
}

impl BuildConfig {
    /// Reads the values `build.rs` passes through.
    pub fn from_build() -> Self {
        Self::new(
            option_env!("REIN_OTA_RUNTIME"),
            option_env!("REIN_UPDATER_PUBKEY"),
            option_env!("REIN_OTA_EMBEDDED_ID"),
            option_env!("REIN_OTA_BASE_URL"),
        )
    }

    pub fn new(
        fingerprint: Option<&str>,
        public_key: Option<&str>,
        embedded_id: Option<&str>,
        base_url: Option<&str>,
    ) -> Self {
        let fingerprint = fingerprint
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let public_key = public_key
            .map(str::trim)
            .filter(|key| !key.is_empty() && *key != PLACEHOLDER_PUBKEY)
            .map(str::to_owned);
        let embedded = embedded_id.and_then(|id| BundleRef::parse(id.trim()));
        let base_url = base_url
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .unwrap_or(DEFAULT_BASE_URL)
            .trim_end_matches('/')
            .to_owned();
        let disabled_reason = if fingerprint.is_none() {
            Some("this build has no runtime fingerprint (REIN_OTA_RUNTIME)")
        } else if !fingerprint.as_deref().is_some_and(is_fingerprint) {
            Some("this build's runtime fingerprint is not a SHA-256")
        } else if public_key.is_none() {
            Some("this build has no update key (REIN_UPDATER_PUBKEY)")
        } else if public_key
            .as_deref()
            .is_some_and(|key| manifest::parse_public_key(key).is_err())
        {
            Some("this build's update key does not parse")
        } else if embedded.is_none() {
            Some("this build has no built-in bundle id (REIN_OTA_EMBEDDED_ID)")
        } else if !(base_url.starts_with("https://") || base_url.starts_with("http://")) {
            Some("the update address is not http(s)")
        } else {
            None
        };
        Self {
            fingerprint,
            public_key,
            // A disabled build never compares against it.
            embedded: embedded.unwrap_or(BundleRef {
                id: "0-builtin".into(),
                created_at: 0,
            }),
            base_url,
            disabled_reason,
        }
    }

    pub fn enabled(&self) -> bool {
        self.disabled_reason.is_none()
    }

    /// `<base>/ota-<first 16 hex>/<file>`.
    pub fn release_url(&self, file: &str) -> Option<String> {
        let fingerprint = self.fingerprint.as_deref()?;
        let short = fingerprint.get(..TAG_FINGERPRINT_LEN)?;
        Some(format!("{}/ota-{short}/{file}", self.base_url))
    }
}

fn is_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn random_suffix() -> String {
    let mut bytes = [0u8; 6];
    if getrandom::fill(&mut bytes).is_err() {
        return format!("{}", now_ms());
    }
    archive::hex(&bytes)
}

/// The folders under app data the updates use.
#[derive(Debug, Clone)]
struct Dirs {
    root: PathBuf,
}

impl Dirs {
    fn bundles(&self) -> PathBuf {
        self.root.join("bundles")
    }
    fn bundle(&self, id: &str) -> PathBuf {
        self.bundles().join(id)
    }
    fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }
    fn state_file(&self) -> PathBuf {
        self.root.join("state.json")
    }
    fn has_bundle(&self, id: &str) -> bool {
        manifest::valid_id(id)
            && fs::symlink_metadata(self.bundle(id).join("index.html"))
                .is_ok_and(|meta| meta.is_file())
    }
}

/// What the UI is told (`ota_status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OtaStatus {
    pub enabled: bool,
    /// The installed app's version (the store build).
    pub app_version: &'static str,
    pub fingerprint: Option<String>,
    /// `embedded` or `ota`.
    pub source: &'static str,
    pub active_id: Option<String>,
    /// Unix seconds.
    pub active_created_at: Option<u64>,
    pub pending: Option<Bundle>,
    /// Unix milliseconds.
    pub last_check_at: Option<u64>,
    pub last_error: Option<String>,
    pub checking: bool,
    /// A downloaded bundle this start rolled back because the last start
    /// never drew its first screen.
    pub rolled_back: Option<String>,
}

/// What a check ended with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    /// A newer bundle was downloaded and is ready for the next start.
    Staged,
    /// Nothing newer is published.
    UpToDate,
    /// The check could not finish; the status says why.
    Failed,
    /// An automatic check ran too recently, or one is already running.
    Skipped,
}

/// The phone's update state for this process, shared by the asset provider
/// and the commands.
pub struct Ota {
    config: BuildConfig,
    dirs: OnceLock<Dirs>,
    /// What this process serves. Lock order: `state`, then `serving`.
    serving: RwLock<(Source, Option<PathBuf>)>,
    state: Mutex<OtaState>,
    /// One check at a time.
    check_lock: Mutex<()>,
    checking: AtomicBool,
    /// Set by `launch` when it rolled a bundle back.
    rolled_back: OnceLock<String>,
    /// Whether the served bundle's page was already looked at by
    /// [`Ota::note_page_served`], so every later page load skips the lock.
    page_noted: AtomicBool,
    /// Since when the app is in the foreground, while a served start is
    /// unconfirmed; its foreground time decides whether an end counts as a
    /// strike (`state::STRIKE_AFTER_FOREGROUND_MS`). Lock order: `state`,
    /// then this.
    front_since: Mutex<Option<Instant>>,
}

impl Ota {
    pub fn new(config: BuildConfig) -> Self {
        let fingerprint = config.fingerprint.clone().unwrap_or_default();
        Self {
            config,
            dirs: OnceLock::new(),
            serving: RwLock::new((Source::Embedded, None)),
            state: Mutex::new(OtaState::new(&fingerprint)),
            check_lock: Mutex::new(()),
            checking: AtomicBool::new(false),
            rolled_back: OnceLock::new(),
            page_noted: AtomicBool::new(false),
            front_since: Mutex::new(None),
        }
    }

    pub fn enabled(&self) -> bool {
        self.config.enabled()
    }

    /// The HTTPS client for a check. Plain `http://` is allowed only when a
    /// test build points the base URL at one.
    pub fn http(&self) -> fetch::Http {
        fetch::Http::new(!self.config.base_url.starts_with("http://"))
    }

    /// The folder files are served from, or `None` for the built-in bundle.
    pub fn serving_dir(&self) -> Option<PathBuf> {
        self.serving
            .read()
            .map_or(None, |serving| serving.1.clone())
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, OtaState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    pub(crate) fn note_error(&self, error: String) {
        self.lock_state().last_error = Some(error);
    }

    /// Chooses this process's bundle. Called once, from `Assets::setup`.
    pub fn launch(&self, app_data: &Path) {
        if !self.enabled() {
            return;
        }
        let dirs = Dirs {
            root: app_data.join("ota"),
        };
        let _ = self.dirs.set(dirs.clone());
        let fingerprint = self.config.fingerprint.clone().unwrap_or_default();
        let stored = fs::read(dirs.state_file())
            .ok()
            .map(|bytes| OtaState::from_json(&bytes, &fingerprint));
        let launch = state::plan_launch(
            stored,
            &fingerprint,
            &self.config.embedded,
            &|id| dirs.has_bundle(id),
            now_ms(),
        );
        if let Some(id) = launch.rolled_back {
            let _ = self.rolled_back.set(id);
        }
        let mut guard = self.lock_state();
        *guard = launch.state;
        self.set_serving(&dirs, launch.source);
        if let Err(error) = persist(&dirs, &guard) {
            guard.last_error = Some(error);
        }
        collect_garbage(&dirs, &guard);
    }

    fn set_serving(&self, dirs: &Dirs, source: Source) {
        let dir = match &source {
            Source::Ota(bundle) => Some(dirs.bundle(&bundle.id)),
            Source::Embedded => None,
        };
        if let Ok(mut serving) = self.serving.write() {
            *serving = (source, dir);
        }
    }

    pub fn status(&self) -> OtaStatus {
        let state = self.lock_state();
        let source = self
            .serving
            .read()
            .map_or(Source::Embedded, |serving| serving.0.clone());
        let (source_name, active_id, active_created_at) = match &source {
            Source::Ota(bundle) => ("ota", Some(bundle.id.clone()), Some(bundle.created_at)),
            Source::Embedded => ("embedded", None, None),
        };
        OtaStatus {
            enabled: self.enabled(),
            fingerprint: self.config.fingerprint.clone(),
            source: source_name,
            active_id,
            active_created_at,
            pending: state.pending.clone(),
            last_check_at: state.last_check_ms,
            last_error: state.last_error.clone(),
            checking: self.checking.load(Ordering::SeqCst),
            rolled_back: self.rolled_back.get().cloned(),
            app_version: env!("CARGO_PKG_VERSION"),
        }
    }

    /// The interface drew its first screen: keep this bundle.
    pub fn mark_healthy(&self) {
        let Some(dirs) = self.dirs.get() else {
            return;
        };
        let mut state = self.lock_state();
        let serving = self
            .serving
            .read()
            .map_or(Source::Embedded, |serving| serving.0.clone());
        if state::mark_healthy(&mut state, &serving)
            && let Err(error) = persist(dirs, &state)
        {
            state.last_error = Some(error);
        }
    }

    /// The page (`index.html`) of the served bundle was handed to the
    /// WebView. For a bundle on probation that is the evidence a start that
    /// never confirms was the bundle's doing (see `state::plan_launch`).
    pub fn note_page_served(&self) {
        if self.page_noted.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(dirs) = self.dirs.get() else {
            return;
        };
        let mut state = self.lock_state();
        let serving = self
            .serving
            .read()
            .map_or(Source::Embedded, |serving| serving.0.clone());
        if state.note_served(&serving) {
            *self.lock_front_since() = Some(Instant::now());
            if let Err(error) = persist(dirs, &state) {
                state.last_error = Some(error);
            }
        }
    }

    fn lock_front_since(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.front_since
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// The app left the foreground. While a served start is unconfirmed, its
    /// time in front is added up and saved, so a later end in the background
    /// counts as a strike only after a real look (`state::plan_launch`).
    // Called from the phone shell's window events, which only exist on Android and iOS.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
    pub fn note_suspended(&self) {
        let Some(dirs) = self.dirs.get() else {
            return;
        };
        let mut state = self.lock_state();
        let since = self.lock_front_since().take();
        let foreground_ms = since.map_or(0, |since| {
            u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
        });
        if state.note_left_foreground(foreground_ms)
            && let Err(error) = persist(dirs, &state)
        {
            state.last_error = Some(error);
        }
    }

    /// The app came back to the foreground.
    // Called from the phone shell's window events, which only exist on Android and iOS.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
    pub fn note_resumed(&self) {
        let Some(dirs) = self.dirs.get() else {
            return;
        };
        let mut state = self.lock_state();
        if !state.watching_served() {
            return;
        }
        self.lock_front_since().get_or_insert_with(Instant::now);
        if state.note_back_in_front()
            && let Err(error) = persist(dirs, &state)
        {
            state.last_error = Some(error);
        }
    }

    /// Promotes the staged bundle now. The caller reloads the page; until it
    /// does, the running page may ask for a chunk the new bundle lacks.
    ///
    /// An `automatic` apply (the interface's own, at a safe return to the
    /// app) leaves a bundle with a strike staged until its cooldown is over;
    /// the person tapping Restart tries it at once.
    pub fn apply_now(&self, automatic: bool) -> Result<(), String> {
        let dirs = self
            .dirs
            .get()
            .ok_or_else(|| "interface updates are off in this build".to_string())?;
        let mut state = self.lock_state();
        if automatic && state.retry_waits(now_ms()) {
            return Err("the interface update will be tried again later".into());
        }
        let embedded = self.config.embedded.clone();
        if !state.promote_pending(&embedded, &|id| dirs.has_bundle(id)) {
            persist(dirs, &state)?;
            return Err("no interface update is ready".into());
        }
        let source = state.active.clone().map_or(Source::Embedded, Source::Ota);
        self.set_serving(dirs, source);
        // The reload that follows serves the new bundle's page.
        self.page_noted.store(false, Ordering::SeqCst);
        persist(dirs, &state)
    }

    /// Checks for and downloads a newer bundle. `automatic` checks respect
    /// [`CHECK_INTERVAL`] and give way to a running check.
    pub fn check(&self, fetch: &dyn Fetch, automatic: bool) -> Outcome {
        let Some(dirs) = self.dirs.get() else {
            return Outcome::Skipped;
        };
        if !self.enabled() {
            return Outcome::Skipped;
        }
        let _guard = if automatic {
            match self.check_lock.try_lock() {
                Ok(guard) => guard,
                Err(_) => return Outcome::Skipped,
            }
        } else {
            self.check_lock
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
        };
        if automatic {
            let last = self.lock_state().last_check_ms;
            if last.is_some_and(|last| {
                now_ms().saturating_sub(last) < CHECK_INTERVAL.as_millis() as u64
            }) {
                return Outcome::Skipped;
            }
        }
        self.checking.store(true, Ordering::SeqCst);
        let result = self.download_newer(dirs, fetch);
        self.checking.store(false, Ordering::SeqCst);

        let mut state = self.lock_state();
        state.last_check_ms = Some(now_ms());
        let outcome = match result {
            Ok(Some(bundle)) => {
                // Replace an older staged bundle; its folder goes with it.
                if let Some(old) = state.pending.replace(bundle)
                    && !state.kept_ids().contains(&old.id.as_str())
                {
                    let _ = fs::remove_dir_all(dirs.bundle(&old.id));
                }
                state.last_error = None;
                Outcome::Staged
            }
            Ok(None) => {
                state.last_error = None;
                Outcome::UpToDate
            }
            Err(error) => {
                state.last_error = Some(error);
                Outcome::Failed
            }
        };
        if let Err(error) = persist(dirs, &state) {
            state.last_error = Some(error);
        }
        outcome
    }

    /// The network half of a check: `Ok(None)` when nothing newer is
    /// published.
    fn download_newer(&self, dirs: &Dirs, fetch: &dyn Fetch) -> Result<Option<Bundle>, String> {
        let (Some(fingerprint), Some(public_key)) =
            (&self.config.fingerprint, &self.config.public_key)
        else {
            return Err("interface updates are off in this build".into());
        };
        let manifest_url = self
            .config
            .release_url("manifest.json")
            .ok_or("no update address")?;
        let signature_url = self
            .config
            .release_url("manifest.json.sig")
            .ok_or("no update address")?;
        let archive_url = self
            .config
            .release_url("bundle.tar.gz")
            .ok_or("no update address")?;

        // Nothing published for this build yet is not a failure.
        let Some(manifest_bytes) = fetch.small(&manifest_url, manifest::MAX_MANIFEST_BYTES)? else {
            return Ok(None);
        };
        let signature = fetch
            .small(&signature_url, manifest::MAX_SIGNATURE_BYTES)?
            .ok_or_else(|| format!("{signature_url} is not published"))?;
        let signature =
            String::from_utf8(signature).map_err(|_| "the signature is not text".to_string())?;
        let (newest, blocked) = {
            let state = self.lock_state();
            (state.newest(&self.config.embedded), state.blocked.clone())
        };
        let expect = manifest::Expectation {
            fingerprint,
            newest: &newest,
            blocked: &blocked,
        };
        let manifest = match manifest::verify(&manifest_bytes, &signature, public_key, &expect) {
            Ok(manifest) => manifest,
            Err(Rejection::NotNewer | Rejection::Blocked) => return Ok(None),
            Err(rejection) => return Err(rejection.to_string()),
        };

        let tmp = dirs.tmp();
        fs::create_dir_all(&tmp).map_err(|error| format!("create {}: {error}", tmp.display()))?;
        fs::create_dir_all(dirs.bundles())
            .map_err(|error| format!("create {}: {error}", dirs.bundles().display()))?;
        let suffix = random_suffix();
        let archive_path = tmp.join(format!("{}-{suffix}.tar.gz", manifest.id));
        let result = fetch
            .archive(
                &archive_url,
                &archive_path,
                manifest.archive_size,
                &manifest.archive_sha256,
            )
            .and_then(|()| {
                archive::unpack_bundle(
                    &archive_path,
                    &tmp.join(format!("{}-{suffix}", manifest.id)),
                    &dirs.bundle(&manifest.id),
                )
            });
        let _ = fs::remove_file(&archive_path);
        result?;
        Ok(Some(Bundle {
            id: manifest.id,
            created_at: manifest.created_at,
            ui_version: manifest.ui_version,
        }))
    }
}

/// Writes the state file atomically: a unique temp file, synced, renamed.
fn persist(dirs: &Dirs, state: &OtaState) -> Result<(), String> {
    fs::create_dir_all(&dirs.root)
        .map_err(|error| format!("create {}: {error}", dirs.root.display()))?;
    let bytes = serde_json::to_vec_pretty(state).map_err(|error| error.to_string())?;
    let tmp = dirs
        .root
        .join(format!("state.json.{}.tmp", random_suffix()));
    let write = || -> std::io::Result<()> {
        use std::io::Write as _;
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, dirs.state_file())
    };
    write().map_err(|error| {
        let _ = fs::remove_file(&tmp);
        format!("save the update state: {error}")
    })
}

/// Removes bundle folders no state field refers to, and leftover downloads.
fn collect_garbage(dirs: &Dirs, state: &OtaState) {
    let on_disk: Vec<String> = fs::read_dir(dirs.bundles())
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    for name in state::garbage(state, &on_disk) {
        let _ = fs::remove_dir_all(dirs.bundles().join(name));
    }
    // Launch runs before any check, so anything here is from a run that died.
    let _ = fs::remove_dir_all(dirs.tmp());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ota::archive;
    use crate::ota::archive::tests::{Item, scratch, tar_gz};
    use crate::ota::manifest::tests::{FINGERPRINT, manifest};
    use crate::ota::test_keys::TestKey;
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;

    /// Serves files from memory under the release URLs.
    struct Files(HashMap<String, Vec<u8>>);

    impl Fetch for Files {
        fn small(&self, url: &str, cap: usize) -> Result<Option<Vec<u8>>, String> {
            let Some(bytes) = self.0.get(url).cloned() else {
                return Ok(None);
            };
            if bytes.len() > cap {
                return Err("too large".into());
            }
            Ok(Some(bytes))
        }
        fn archive(&self, url: &str, dest: &Path, size: u64, sha256: &str) -> Result<(), String> {
            let bytes = self.small(url, usize::MAX)?.ok_or("missing")?;
            archive::download_verified(&bytes[..], dest, size, sha256)
        }
    }

    const EMBEDDED_ID: &str = "1700000000-aaaaaaaaaaaa";

    fn ota_for(key: &TestKey) -> (Ota, PathBuf) {
        let public = key.public_tauri();
        let config = BuildConfig::new(
            Some(FINGERPRINT),
            Some(&public),
            Some(EMBEDDED_ID),
            Some("https://example.invalid/releases/download/"),
        );
        assert!(config.enabled(), "{:?}", config.disabled_reason);
        let dir = scratch("runtime");
        let ota = Ota::new(config);
        ota.launch(&dir);
        (ota, dir)
    }

    fn published(key: &TestKey, id: &str, index: &[u8]) -> Files {
        let archive = tar_gz(&[
            Item::File("index.html", index),
            Item::File("assets/a.js", b"1"),
        ]);
        let sha = archive::hex(&Sha256::digest(&archive));
        let manifest = manifest(id, &sha, archive.len() as u64);
        let bytes = serde_json::to_vec_pretty(&manifest).expect("json");
        let base = format!(
            "https://example.invalid/releases/download/ota-{}",
            &FINGERPRINT[..TAG_FINGERPRINT_LEN]
        );
        Files(HashMap::from([
            (
                format!("{base}/manifest.json.sig"),
                key.sign_tauri(&bytes).into_bytes(),
            ),
            (format!("{base}/manifest.json"), bytes),
            (format!("{base}/bundle.tar.gz"), archive),
        ]))
    }

    const PAGE: &[u8] = b"<html><script type=module src=/assets/a.js></script></html>";

    #[test]
    fn a_build_without_its_values_never_checks() {
        let ota = Ota::new(BuildConfig::new(None, None, None, None));
        assert!(!ota.enabled());
        let dir = scratch("disabled");
        ota.launch(&dir);
        assert!(!dir.join("ota").exists(), "a disabled build writes nothing");
        assert_eq!(ota.check(&Files(HashMap::new()), false), Outcome::Skipped);
        assert_eq!(ota.status().source, "embedded");
        assert!(!ota.status().enabled);
        for (fingerprint, key, id) in [
            (
                Some(FINGERPRINT),
                Some(PLACEHOLDER_PUBKEY),
                Some(EMBEDDED_ID),
            ),
            (Some("short"), Some("x"), Some(EMBEDDED_ID)),
            (Some(FINGERPRINT), Some("not a key"), Some(EMBEDDED_ID)),
        ] {
            assert!(!BuildConfig::new(fingerprint, key, id, None).enabled());
        }
        fs::remove_dir_all(dir).ok();
    }

    /// iOS sends `Suspended` for Control Center or a system prompt but only
    /// `Focused(true)` after it, no `Resumed`; the shell calls `note_resumed`
    /// for both, so time in front keeps adding up after such an interruption.
    #[test]
    fn focus_after_an_interruption_keeps_counting_time_in_front() {
        let key = TestKey::generate();
        let (ota, dir) = ota_for(&key);
        let files = published(&key, "1800000000-bbbbbbbbbbbb", PAGE);
        assert_eq!(ota.check(&files, false), Outcome::Staged);
        let served = Ota::new(ota.config.clone());
        served.launch(&dir);
        served.note_page_served();
        let pause = std::time::Duration::from_millis(30);

        std::thread::sleep(pause);
        served.note_suspended();
        let before = served.lock_state().served_foreground_ms;
        assert!(before >= 30, "first visit counted: {before}");
        assert!(!served.lock_state().served_in_front);

        // Focused(true) alone: back in front.
        served.note_resumed();
        assert!(served.lock_state().served_in_front);
        std::thread::sleep(pause);
        // A later real `Resumed` (or a second focus) does not restart the visit.
        served.note_resumed();
        std::thread::sleep(pause);
        served.note_suspended();
        let after = served.lock_state().served_foreground_ms;
        assert!(after >= before + 60, "second visit counted whole: {after}");
        assert!(!served.lock_state().served_in_front);

        // Saved, so the next start sees it.
        let next = Ota::new(ota.config.clone());
        next.launch(&dir);
        assert_eq!(next.status().rolled_back, None, "no strike after Suspended");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn check_stage_restart_confirm_then_crash_rolls_back() {
        let key = TestKey::generate();
        let (ota, dir) = ota_for(&key);
        let files = published(&key, "1800000000-bbbbbbbbbbbb", PAGE);

        // Check: staged, still serving the built-in bundle.
        assert_eq!(ota.check(&files, false), Outcome::Staged);
        let status = ota.status();
        assert_eq!(status.source, "embedded");
        assert_eq!(
            status.pending.as_ref().map(|bundle| bundle.id.as_str()),
            Some("1800000000-bbbbbbbbbbbb")
        );
        assert!(status.last_check_at.is_some());
        // Checking again finds nothing newer.
        assert_eq!(ota.check(&files, false), Outcome::UpToDate);
        // An automatic check right after is throttled.
        assert_eq!(ota.check(&files, true), Outcome::Skipped);

        // Cold start: the staged bundle is served.
        let restart = |ota_dir: &Path| {
            let next = Ota::new(ota.config.clone());
            next.launch(ota_dir);
            next
        };
        let second = restart(&dir);
        let served = second.serving_dir().expect("serving the update");
        assert_eq!(fs::read(served.join("index.html")).expect("index"), PAGE);
        assert_eq!(second.status().source, "ota");
        second.mark_healthy();

        // A confirmed bundle survives restarts.
        let third = restart(&dir);
        assert_eq!(
            third.status().active_id.as_deref(),
            Some("1800000000-bbbbbbbbbbbb")
        );

        // A newer bundle that never confirms is rolled back to the confirmed one.
        let newer = published(&key, "1900000000-cccccccccccc", PAGE);
        assert_eq!(third.check(&newer, false), Outcome::Staged);
        let fourth = restart(&dir);
        assert_eq!(
            fourth.status().active_id.as_deref(),
            Some("1900000000-cccccccccccc")
        );
        // ... the app is ended before its page is served: no strike.
        let unserved = restart(&dir);
        assert_eq!(
            unserved.status().active_id.as_deref(),
            Some("1900000000-cccccccccccc")
        );
        assert_eq!(unserved.status().rolled_back, None);
        // ... its page is served, glanced at and left; the process ends in
        // the background later: no strike either.
        unserved.note_page_served();
        unserved.note_suspended();
        let glanced = restart(&dir);
        assert_eq!(
            glanced.status().active_id.as_deref(),
            Some("1900000000-cccccccccccc")
        );
        assert_eq!(glanced.status().rolled_back, None);
        // ... its page is served and the app dies in front before drawing
        // (it left and came back first); the next start rolls back, but only
        // for now.
        glanced.note_page_served();
        glanced.note_suspended();
        glanced.note_resumed();
        let fifth = restart(&dir);
        assert_eq!(
            fifth.status().active_id.as_deref(),
            Some("1800000000-bbbbbbbbbbbb")
        );
        assert!(fifth.status().last_error.is_some());
        assert_eq!(
            fifth.status().rolled_back.as_deref(),
            Some("1900000000-cccccccccccc")
        );
        assert_eq!(
            fifth.status().pending.map(|bundle| bundle.id),
            Some("1900000000-cccccccccccc".to_string()),
            "staged again for one more try"
        );
        // An automatic apply waits out the cooldown; Restart tries it now.
        assert!(fifth.apply_now(true).is_err());
        fifth.apply_now(false).expect("Restart applies");
        assert_eq!(
            fifth.status().active_id.as_deref(),
            Some("1900000000-cccccccccccc")
        );
        // ... and it fails again after serving its page: blocked for good.
        fifth.note_page_served();
        let sixth = restart(&dir);
        assert_eq!(
            sixth.status().active_id.as_deref(),
            Some("1800000000-bbbbbbbbbbbb")
        );
        assert_eq!(sixth.status().pending, None);
        // The blocked bundle is never downloaded again.
        assert_eq!(sixth.check(&newer, false), Outcome::UpToDate);
        assert!(
            !dir.join("ota/bundles/1900000000-cccccccccccc").exists(),
            "collected"
        );
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn apply_now_switches_the_served_folder() {
        let key = TestKey::generate();
        let (ota, dir) = ota_for(&key);
        assert!(ota.apply_now(false).is_err(), "nothing staged");
        let files = published(&key, "1800000000-bbbbbbbbbbbb", PAGE);
        assert_eq!(ota.check(&files, false), Outcome::Staged);
        ota.apply_now(true).expect("applies");
        assert!(ota.serving_dir().is_some());
        assert_eq!(ota.status().pending, None);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_tampered_archive_is_never_staged() {
        let key = TestKey::generate();
        let (ota, dir) = ota_for(&key);
        let mut files = published(&key, "1800000000-bbbbbbbbbbbb", PAGE);
        for (url, bytes) in &mut files.0 {
            if url.ends_with("bundle.tar.gz") {
                let last = bytes.len() - 1;
                bytes[last] ^= 1;
            }
        }
        assert_eq!(ota.check(&files, false), Outcome::Failed);
        let status = ota.status();
        assert_eq!(status.pending, None);
        assert!(
            status
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("SHA-256"))
        );
        assert!(!dir.join("ota/bundles/1800000000-bbbbbbbbbbbb").exists());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn nothing_published_is_up_to_date() {
        let key = TestKey::generate();
        let (ota, dir) = ota_for(&key);
        assert_eq!(ota.check(&Files(HashMap::new()), false), Outcome::UpToDate);
        assert_eq!(ota.status().last_error, None);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn the_status_uses_the_keys_the_ui_reads() {
        let ota = Ota::new(BuildConfig::new(None, None, None, None));
        let json = serde_json::to_value(ota.status()).expect("json");
        for key in [
            "enabled",
            "fingerprint",
            "source",
            "activeId",
            "activeCreatedAt",
            "pending",
            "lastCheckAt",
            "lastError",
            "checking",
            "rolledBack",
            "appVersion",
        ] {
            assert!(json.get(key).is_some(), "{key}");
        }
        assert_eq!(
            serde_json::to_value(Outcome::UpToDate).expect("json"),
            serde_json::json!("upToDate")
        );
    }

    /// `packaging/scripts/test-ota-publish.sh` publishes into a folder with a
    /// key it generates, then runs this to check the result with the phone's
    /// own verifier. Ignored unless that script sets the variables.
    #[test]
    #[ignore = "run by packaging/scripts/test-ota-publish.sh"]
    fn a_published_fixture_verifies() {
        let dir = PathBuf::from(std::env::var("REIN_OTA_FIXTURE_DIR").expect("fixture dir"));
        let public = fs::read_to_string(std::env::var("REIN_OTA_FIXTURE_PUBKEY").expect("key"))
            .expect("read key");
        let manifest_bytes = fs::read(dir.join("manifest.json")).expect("manifest");
        let signature = fs::read_to_string(dir.join("manifest.json.sig")).expect("signature");
        let parsed: manifest::Manifest =
            serde_json::from_slice(&manifest_bytes).expect("parse manifest");
        let embedded = BundleRef::parse("0-builtin").expect("id");
        let expect = manifest::Expectation {
            fingerprint: &parsed.fingerprint,
            newest: &embedded,
            blocked: &[],
        };
        let manifest =
            manifest::verify(&manifest_bytes, &signature, &public, &expect).expect("verifies");
        let out = scratch("fixture");
        archive::download_verified(
            fs::File::open(dir.join("bundle.tar.gz")).expect("archive"),
            &out.join("bundle.tar.gz"),
            manifest.archive_size,
            &manifest.archive_sha256,
        )
        .expect("archive matches");
        archive::unpack_bundle(
            &out.join("bundle.tar.gz"),
            &out.join("scratch"),
            &out.join("bundle"),
        )
        .expect("unpacks");
        assert!(out.join("bundle/index.html").is_file());
        // A changed byte breaks the signature.
        let mut tampered = manifest_bytes.clone();
        tampered[0] ^= 1;
        assert!(manifest::verify(&tampered, &signature, &public, &expect).is_err());
        fs::remove_dir_all(out).ok();
    }
}
