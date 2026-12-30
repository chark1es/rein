//! Speech models this computer downloads and runs itself.
//!
//! A person picks a model from a fixed list ([`catalog`]) in Settings → Voice.
//! The daemon downloads it with the program that runs it, checks every file
//! against its pinned digest, and from then on can transcribe dictation
//! without sending the audio anywhere. Nothing is bundled and nothing
//! downloads until a person asks for it. See `docs/local-speech.md`.
//!
//! The marker for a previous choice lives beside `<data_dir>/local-speech`. Inside it:
//!
//! - `settings.json`: the picked model and language.
//! - `models/<id>/`: one finished model.
//! - `runtime/<version>/`: the program, there while any model is.
//! - `partial/<id>/`: pinned downloads kept across restarts.
//! - `tmp/`: downloads and recordings in progress. It is emptied on start, and
//!   each download and recording deletes its own part when it ends.
//!
//! A download is complete in `tmp/` before it is renamed into place, so a
//! folder under `models/` or `runtime/` is always whole.

mod catalog;
mod download;
mod engine;
#[cfg(test)]
mod tests;
mod wav;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rein_protocol::local_speech::{
    LocalSpeechDownload, LocalSpeechFailure, LocalSpeechModel, LocalSpeechModelState,
    LocalSpeechView,
};
use rein_protocol::{ProtoError, ProtoErrorCode};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedRwLockWriteGuard, oneshot};

use catalog::{Model, ModelKind, Runtime};
use download::disk;

/// Folder inside the data directory.
const DIR: &str = "local-speech";
/// The settings file inside it.
const SETTINGS: &str = "settings.json";
/// Distinguish a missing choice after local use from a fresh installation.
const CHOSEN: &str = "local-speech-chosen";
/// Finished models.
const MODELS: &str = "models";
/// The program, by version.
const RUNTIME: &str = "runtime";
/// Work in progress.
const TMP: &str = "tmp";
const PARTIAL: &str = "partial";

/// How long one transcription may take, waiting for another included. A
/// client waits a little longer than this for the answer.
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a server may take to accept a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a download may go without a byte.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// Why a local speech request did nothing.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LocalSpeechError {
    /// There is no program for this system and processor.
    #[error("local speech models do not run on this computer's system")]
    Unsupported,
    /// The request names a model that is not in the list.
    #[error("there is no such speech model")]
    UnknownModel,
    /// Something else is using what the request would change.
    #[error("{0}")]
    Busy(String),
    /// The saved speech choice could not be recovered on startup.
    #[error("could not read the dictation choice on this computer")]
    ChoiceRequired,
    /// The model is not downloaded.
    #[error("the speech model is not downloaded on this computer")]
    NotReady,
    /// The model does not take that language.
    #[error("the speech model does not know that language")]
    UnknownLanguage,
    /// The recording is not one a model can read.
    #[error("{0}")]
    InvalidAudio(String),
    /// A file could not be downloaded, or was not the one expected.
    #[error("{0}")]
    Download(String),
    /// The program failed.
    #[error("{0}")]
    Engine(String),
    /// The transcription took too long.
    #[error("the speech model took too long")]
    Timeout,
    /// The data folder could not be read or written.
    #[error("{0}")]
    Local(String),
}

impl From<LocalSpeechError> for ProtoError {
    fn from(error: LocalSpeechError) -> Self {
        use LocalSpeechError as E;
        let (code, hint) = match &error {
            E::Unsupported => (
                ProtoErrorCode::Unsupported,
                "Pick a text generator for dictation in Settings → Voice instead.",
            ),
            E::UnknownModel => (
                ProtoErrorCode::NotFound,
                "Update rein on this computer, or pick another model.",
            ),
            E::Busy(_) => (ProtoErrorCode::Conflict, "Try again when it is done."),
            E::ChoiceRequired => (
                ProtoErrorCode::Conflict,
                "Choose a speech model again in Settings → Voice, then retry the recording.",
            ),
            E::NotReady => (
                ProtoErrorCode::NotFound,
                "Download it in Settings → Voice, or pick another way to transcribe.",
            ),
            E::UnknownLanguage => (
                ProtoErrorCode::InvalidRequest,
                "Pick a language from the list, or let the model detect it.",
            ),
            E::InvalidAudio(_) => (
                ProtoErrorCode::InvalidRequest,
                "Reload or update the app you recorded with, then record again.",
            ),
            E::Download(_) => (
                ProtoErrorCode::Internal,
                "Check this computer's internet connection, then try again.",
            ),
            E::Engine(_) => (
                ProtoErrorCode::Internal,
                "Try another model, or remove this one and download it again.",
            ),
            E::Timeout => (
                ProtoErrorCode::Internal,
                "Pick a smaller model in Settings → Voice, or record less at a time.",
            ),
            E::Local(_) => (
                ProtoErrorCode::Internal,
                "Check the disk rein keeps its data on, then try again.",
            ),
        };
        Self::new(code, error.to_string(), hint)
    }
}

/// What a person picked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    // Require the field. Only an explicit null permits a generator.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    model: Option<String>,
    #[serde(default)]
    language: Option<String>,
}

/// The download running now.
struct Active {
    id: uuid::Uuid,
    model: &'static str,
    received: Arc<AtomicU64>,
    total: u64,
    /// Dropping it stops the download.
    _stop: oneshot::Sender<()>,
}

#[derive(Default)]
struct State {
    saved: Saved,
    choice_required: bool,
    speech_epoch: String,
    // Once local speech has ever been selected, an older app cannot prove
    // that its recording started after the switch back to a generator.
    local_history: bool,
    download: Option<Active>,
    failure: Option<LocalSpeechFailure>,
    /// Counted on open and when a writer stops, never on each progress read.
    partial_bytes: HashMap<&'static str, u64>,
}

/// What one download fetches.
struct Job {
    id: uuid::Uuid,
    model: Model,
    /// The model's files are missing.
    with_model: bool,
    /// The program, when it is missing.
    runtime: Option<Runtime>,
    received: Arc<AtomicU64>,
    staging: PathBuf,
    partial: PathBuf,
}

/// The computer's speech models.
pub struct LocalSpeechService {
    root: PathBuf,
    http: reqwest::Client,
    models: Vec<Model>,
    runtime: Option<Runtime>,
    state: Mutex<State>,
    /// Read while a recording is transcribed, written while files come or go.
    /// Waiting for it is only allowed before taking `state`: a transcription
    /// reads `state` while it holds this. With `state` held, only try.
    files: Arc<tokio::sync::RwLock<()>>,
    /// A retry waits for a cancelled writer to finish closing its files.
    downloads: tokio::sync::Mutex<()>,
    /// One transcription at a time: each uses half the processor.
    turn: tokio::sync::Semaphore,
}

impl std::fmt::Debug for LocalSpeechService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalSpeechService")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl LocalSpeechService {
    /// Opens `<data_dir>/local-speech` and clears what an interrupted run
    /// left in it. Downloads nothing.
    ///
    /// # Errors
    /// Only when the HTTP client cannot be built. A folder that cannot be
    /// read must not stop the daemon: it reads as no models.
    pub fn open(data_dir: &Path) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(format!("reind/{}", crate::version()))
            // Redirects included: the hosts hand files over to their CDNs.
            .https_only(true)
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(IDLE_TIMEOUT)
            .build()?;
        Ok(Self::with_catalog(
            data_dir.join(DIR),
            http,
            catalog::models(),
            catalog::runtime_for(std::env::consts::OS, std::env::consts::ARCH),
        ))
    }

    fn with_catalog(
        root: PathBuf,
        http: reqwest::Client,
        models: Vec<Model>,
        runtime: Option<Runtime>,
    ) -> Self {
        remove_tree(&root.join(TMP));
        let cache = root.join(PARTIAL);
        prune_downloads(&cache, &models, runtime.as_ref());
        let partial_bytes = models
            .iter()
            .map(|model| (model.id, saved_bytes(&cache, model.id)))
            .collect();
        // A program from another version of rein is no use to this one.
        if let Ok(entries) = std::fs::read_dir(root.join(RUNTIME)) {
            for entry in entries.flatten() {
                let current = runtime
                    .as_ref()
                    .is_some_and(|runtime| entry.file_name() == *runtime.version);
                if !current {
                    remove_tree(&entry.path());
                }
            }
        }
        let path = root.join(SETTINGS);
        let marker = root.with_file_name(CHOSEN);
        let settings = std::fs::read(&path);
        // An older host wrote even a cleared model to this file. Without a
        // marker we cannot rule out a local recording made before it cleared.
        let had_settings = settings.is_ok();
        let choice = match settings {
            Ok(bytes) => serde_json::from_slice::<Saved>(&bytes).map_err(std::io::Error::other),
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && matches!(marker.try_exists(), Ok(false)) =>
            {
                Ok(Saved::default())
            }
            Err(error) => Err(error),
        };
        let choice_required = choice.is_err();
        let saved = choice.unwrap_or_else(|error| {
            tracing::warn!(%error, path = %path.display(), "dictation paused until a choice is made");
            Saved::default()
        });
        // Older installations have a settings file but no marker yet.
        if (had_settings || choice_required) && !marker.exists() {
            let _ = crate::text_generation::write_atomic(&marker, &[]);
        }
        Self {
            root,
            http,
            models,
            runtime,
            state: Mutex::new(State {
                local_history: choice_required
                    || had_settings
                    || !matches!(marker.try_exists(), Ok(false)),
                saved,
                choice_required,
                speech_epoch: uuid::Uuid::now_v7().to_string(),
                partial_bytes,
                ..State::default()
            }),
            files: Arc::new(tokio::sync::RwLock::new(())),
            downloads: tokio::sync::Mutex::new(()),
            turn: tokio::sync::Semaphore::new(1),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn model(&self, id: &str) -> Result<&Model, LocalSpeechError> {
        self.models
            .iter()
            .find(|model| model.id == id)
            .ok_or(LocalSpeechError::UnknownModel)
    }

    fn model_dir(&self, id: &str) -> PathBuf {
        self.root.join(MODELS).join(id)
    }

    fn runtime_dir(&self, runtime: &Runtime) -> PathBuf {
        self.root.join(RUNTIME).join(&runtime.version)
    }

    fn has_model(&self, model: &Model) -> bool {
        let dir = self.model_dir(model.id);
        model
            .files
            .iter()
            .all(|file| has_size(&dir.join(file.name), file.size))
    }

    fn has_runtime(&self) -> bool {
        self.runtime.as_ref().is_some_and(|runtime| {
            let dir = self.runtime_dir(runtime);
            dir.join(runtime.program).is_file()
                && has_size(&dir.join(runtime.detector.name), runtime.detector.size)
        })
    }

    fn ready(&self, model: &Model) -> bool {
        self.has_runtime() && self.has_model(model)
    }

    /// The models, the choice and any download.
    pub fn view(&self) -> LocalSpeechView {
        self.view_of(&self.lock())
    }

    fn view_of(&self, state: &State) -> LocalSpeechView {
        let has_runtime = self.has_runtime();
        let runtime_size = match &self.runtime {
            Some(runtime) if !has_runtime => runtime.size(),
            _ => 0,
        };
        LocalSpeechView {
            supported: self.runtime.is_some(),
            models: self
                .models
                .iter()
                .map(|model| {
                    let size = model.size();
                    let partial_bytes = state
                        .partial_bytes
                        .get(model.id)
                        .copied()
                        .filter(|size| *size > 0);
                    let (state, model_bytes) = match (self.has_model(model), has_runtime) {
                        (true, true) => (LocalSpeechModelState::Ready, 0),
                        (true, false) => (LocalSpeechModelState::NeedsRuntime, 0),
                        (false, _) => (LocalSpeechModelState::Absent, size),
                    };
                    LocalSpeechModel {
                        id: model.id.to_owned(),
                        name: model.name.to_owned(),
                        license: model.license.to_owned(),
                        source: model.source.clone(),
                        languages: model
                            .languages
                            .iter()
                            .map(|&code| code.to_owned())
                            .collect(),
                        picks_language: model.kind == ModelKind::Whisper,
                        size_bytes: size,
                        download_bytes: model_bytes + runtime_size,
                        partial_bytes,
                        state,
                    }
                })
                .collect(),
            selected: state.saved.model.clone(),
            choice_required: state.choice_required,
            speech_epoch: Some(state.speech_epoch.clone()),
            language: state.saved.language.clone(),
            download: state.download.as_ref().map(|active| LocalSpeechDownload {
                model_id: active.model.to_owned(),
                received_bytes: active.received.load(Ordering::Relaxed),
                total_bytes: active.total,
            }),
            failure: state.failure.clone(),
        }
    }

    /// Only a host with no history of local speech may accept a recording
    /// from an older app or a previous boot without proof of the choice.
    pub(crate) fn permits_generator(&self, epoch: Option<&str>) -> bool {
        let state = self.lock();
        !state.choice_required
            && state.saved.model.is_none()
            && (!state.local_history || epoch == Some(state.speech_epoch.as_str()))
    }

    /// Whether dictation uses a model here. True even when the model cannot
    /// run any more: the recording then fails rather than going to a service
    /// the person did not pick.
    pub fn is_selected(&self) -> bool {
        let state = self.lock();
        state.choice_required || state.saved.model.is_some()
    }

    /// Starts downloading a model, with the program when it is missing.
    ///
    /// # Errors
    /// When the model is unknown, cannot run here, or another is downloading.
    pub fn download(self: &Arc<Self>, id: &str) -> Result<LocalSpeechView, LocalSpeechError> {
        let runtime = self.runtime.clone().ok_or(LocalSpeechError::Unsupported)?;
        let model = self.model(id)?.clone();
        let mut state = self.lock();
        if state.download.is_some() {
            return Err(LocalSpeechError::Busy(
                "another speech model is still downloading".into(),
            ));
        }
        let with_model = !self.has_model(&model);
        let runtime = (!self.has_runtime()).then_some(runtime);
        state.failure = None;
        if !with_model && runtime.is_none() {
            return Ok(self.view_of(&state));
        }
        let total =
            runtime.as_ref().map_or(0, Runtime::size) + if with_model { model.size() } else { 0 };
        let received = Arc::new(AtomicU64::new(0));
        let (stop, stopped) = oneshot::channel();
        let uuid = uuid::Uuid::now_v7();
        state.download = Some(Active {
            id: uuid,
            model: model.id,
            received: Arc::clone(&received),
            total,
            _stop: stop,
        });
        let job = Job {
            id: uuid,
            partial: self.root.join(PARTIAL).join(model.id),
            model,
            with_model,
            runtime,
            received,
            staging: self
                .root
                .join(TMP)
                .join(format!("download-{}", uuid.simple())),
        };
        let view = self.view_of(&state);
        drop(state);
        tokio::spawn(Arc::clone(self).run_download(job, stopped));
        Ok(view)
    }

    /// Stops the download. Downloading the same model resumes it.
    pub fn cancel_download(&self) -> LocalSpeechView {
        let mut state = self.lock();
        if let Some(active) = state.download.take() {
            // The last write may still be flushing. The writer recounts
            // once its files have closed, also after a failed download.
            let size = state.partial_bytes.entry(active.model).or_default();
            *size = (*size).max(active.received.load(Ordering::Relaxed));
        }
        self.view_of(&state)
    }

    async fn run_download(self: Arc<Self>, job: Job, mut stopped: oneshot::Receiver<()>) {
        let _writer = self.downloads.lock().await;
        // Serialise creation with Remove. A cancelled job may still have
        // been waiting behind another writer when its files were removed.
        let service = Arc::clone(&self);
        let id = job.id;
        let partial = job.partial.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            let state = service.lock();
            if state.download.as_ref().is_none_or(|active| active.id != id) {
                return None;
            }
            Some(prepare_download(&service.root, &partial))
        })
        .await;
        let fetched = match prepared {
            Ok(Some(Ok(()))) => Some(self.fetch_all(&job, &mut stopped).await),
            Ok(result) => result,
            Err(error) => Some(Err(LocalSpeechError::Local(error.to_string()))),
        };
        let job = Arc::new(job);
        let unpacked = match fetched {
            // Never cut short, so nothing still writes to the staging folder
            // when it is deleted below.
            Some(Ok(())) => {
                let job = Arc::clone(&job);
                let unpacked = tokio::task::spawn_blocking(move || unpack_runtime(&job))
                    .await
                    .unwrap_or_else(|error| Err(LocalSpeechError::Local(error.to_string())));
                Some(unpacked)
            }
            other => other,
        };
        let ready = match unpacked {
            // A recording may take minutes to transcribe: waiting for it
            // blocks no thread, and a cancel ends the wait.
            Some(Ok(())) => tokio::select! {
                _ = stopped => None,
                files = Arc::clone(&self.files).write_owned() => Some(Ok(files)),
            },
            Some(Err(error)) => Some(Err(error)),
            None => None,
        };
        let service = Arc::clone(&self);
        let finishing = Arc::clone(&job);
        let finished = tokio::task::spawn_blocking(move || {
            if let Some(ready) = ready {
                service.finish_download(&finishing, ready);
            } else {
                service.refresh_saved_bytes(&mut service.lock(), finishing.model.id);
            }
            remove_tree(&finishing.staging);
            service.drop_unused_runtime();
        })
        .await;
        if let Err(error) = finished {
            tracing::error!(%error, "a speech model download ended badly");
            // The user may have cancelled and started a new download.
            self.finish_download(&job, Err(LocalSpeechError::Local(error.to_string())));
        }
    }

    async fn fetch_file(
        &self,
        job: &Job,
        file: &catalog::RemoteFile,
        into: &Path,
        stopped: &mut oneshot::Receiver<()>,
    ) -> Result<(), LocalSpeechError> {
        let cached = job.partial.join(download::key(file));
        download::fetch(&self.http, file, &cached, &job.received, stopped).await?;
        // Stage only files verified during this attempt. Keep the cached
        // link until the whole model is installed. Some volumes lack links.
        let to = into.join(file.name);
        if tokio::fs::hard_link(&cached, &to).await.is_err() {
            tokio::fs::copy(&cached, &to).await.map_err(disk)?;
        }
        Ok(())
    }

    async fn fetch_all(
        &self,
        job: &Job,
        stopped: &mut oneshot::Receiver<()>,
    ) -> Result<(), LocalSpeechError> {
        // Each holds only downloaded files until everything has arrived.
        let model = job.staging.join(MODELS);
        let runtime = job.staging.join(RUNTIME);
        let archives = job.staging.join("archives");
        for dir in [&model, &runtime, &archives] {
            tokio::fs::create_dir_all(dir).await.map_err(disk)?;
        }
        if let Some(program) = &job.runtime {
            for file in &program.archives {
                self.fetch_file(job, file, &archives, stopped).await?;
            }
            self.fetch_file(job, &program.detector, &runtime, stopped)
                .await?;
        }
        if job.with_model {
            for file in &job.model.files {
                self.fetch_file(job, file, &model, stopped).await?;
            }
        }
        Ok(())
    }

    fn refresh_saved_bytes(&self, state: &mut State, id: &'static str) {
        state
            .partial_bytes
            .insert(id, saved_bytes(&self.root.join(PARTIAL), id));
    }

    /// Puts a finished download in place, unless it was cancelled meanwhile.
    /// `ready` holds the files, locked before the state is, or says why the
    /// download failed.
    fn finish_download(
        &self,
        job: &Job,
        ready: Result<OwnedRwLockWriteGuard<()>, LocalSpeechError>,
    ) {
        let mut state = self.lock();
        if state
            .download
            .as_ref()
            .is_none_or(|active| active.id != job.id)
        {
            self.refresh_saved_bytes(&mut state, job.model.id);
            return;
        }
        let result = ready.and_then(|_files| {
            if let Some(runtime) = &job.runtime {
                install(&job.staging.join(RUNTIME), &self.runtime_dir(runtime))?;
            }
            if job.with_model {
                install(&job.staging.join(MODELS), &self.model_dir(job.model.id))?;
            }
            remove_tree(&job.partial);
            Ok(())
        });
        self.refresh_saved_bytes(&mut state, job.model.id);
        state.download = None;
        if let Err(error) = result {
            tracing::warn!(%error, model = job.model.id, "a speech model download failed");
            state.failure = Some(LocalSpeechFailure {
                model_id: job.model.id.to_owned(),
                message: error.to_string(),
            });
        }
    }

    /// Deletes the program once no model needs it.
    fn drop_unused_runtime(&self) {
        let state = self.lock();
        let used = state.download.is_some()
            || self
                .models
                .iter()
                .any(|model| self.model_dir(model.id).exists());
        if !used && let Ok(_files) = self.files.try_write() {
            remove_tree(&self.root.join(RUNTIME));
        }
    }

    /// Deletes a model, and the program with the last one. Blocks on the
    /// disk.
    ///
    /// # Errors
    /// While the model downloads, or while a recording is transcribed.
    pub fn remove(&self, id: &str) -> Result<LocalSpeechView, LocalSpeechError> {
        self.remove_files(id, true)
    }

    /// Delete only the retry cache, even if another app finished the download
    /// and picked the model while the confirmation was on screen.
    pub(crate) fn remove_partial(&self, id: &str) -> Result<LocalSpeechView, LocalSpeechError> {
        self.remove_files(id, false)
    }

    fn remove_files(&self, id: &str, installed: bool) -> Result<LocalSpeechView, LocalSpeechError> {
        let model = self.model(id)?.id;
        let mut state = self.lock();
        if state
            .download
            .as_ref()
            .is_some_and(|active| active.model == model)
        {
            return Err(LocalSpeechError::Busy(
                "the speech model is still downloading".into(),
            ));
        }
        let files = if installed {
            Some(self.files.try_write().map_err(|_| {
                LocalSpeechError::Busy("a recording is being transcribed right now".into())
            })?)
        } else {
            None
        };
        // Only Configure may change where recordings go. A missing selected
        // model pauses dictation until it is restored or the person chooses.
        let cache = self.root.join(PARTIAL);
        let partial = is_directory(&cache).then(|| cache.join(model));
        for dir in partial
            .into_iter()
            .chain(installed.then(|| self.model_dir(model)))
        {
            if !dir.try_exists().map_err(disk)? {
                continue;
            }
            // Moved aside first: a deletion that stops half-way leaves no
            // half model, only something the next start clears.
            let gone = self
                .root
                .join(TMP)
                .join(format!("removed-{}", uuid::Uuid::now_v7().simple()));
            std::fs::create_dir_all(self.root.join(TMP)).map_err(disk)?;
            std::fs::rename(&dir, &gone).map_err(disk)?;
            remove_tree(&gone);
        }
        state.partial_bytes.remove(model);
        if state
            .failure
            .as_ref()
            .is_some_and(|failure| failure.model_id == model)
        {
            state.failure = None;
        }
        if !installed {
            return Ok(self.view_of(&state));
        }
        drop(files);
        drop(state);
        self.drop_unused_runtime();
        Ok(self.view())
    }

    /// Picks the model dictation uses, or none. Blocks on the disk.
    ///
    /// # Errors
    /// When the model is not ready or does not take the language.
    pub fn configure(
        &self,
        id: Option<&str>,
        language: Option<&str>,
    ) -> Result<LocalSpeechView, LocalSpeechError> {
        let language = language.map(str::trim).filter(|code| !code.is_empty());
        let mut state = self.lock();
        let saved = match id {
            None => Saved {
                model: None,
                language: state.saved.language.clone(),
            },
            Some(id) => {
                let model = self.model(id)?;
                if !self.ready(model) {
                    return Err(LocalSpeechError::NotReady);
                }
                if language.is_some_and(|code| !model.languages.contains(&code)) {
                    return Err(LocalSpeechError::UnknownLanguage);
                }
                Saved {
                    model: Some(model.id.to_owned()),
                    language: language.map(str::to_owned),
                }
            }
        };
        self.save(&saved)?;
        if state.saved != saved || state.choice_required {
            state.speech_epoch = uuid::Uuid::now_v7().to_string();
        }
        state.local_history |= saved.model.is_some();
        state.saved = saved;
        state.choice_required = false;
        Ok(self.view_of(&state))
    }

    fn save(&self, saved: &Saved) -> Result<(), LocalSpeechError> {
        let bytes = serde_json::to_vec_pretty(saved)
            .map_err(|error| LocalSpeechError::Local(error.to_string()))?;
        std::fs::create_dir_all(&self.root).map_err(disk)?;
        if saved.model.is_some() {
            crate::text_generation::write_atomic(&self.root.with_file_name(CHOSEN), &[])
                .map_err(disk)?;
        }
        crate::text_generation::write_atomic(&self.root.join(SETTINGS), &bytes).map_err(disk)
    }

    /// Transcribes one recording with the picked model. Empty when it holds
    /// no speech.
    ///
    /// # Errors
    /// When no model is picked or ready, the recording is not a 16 kHz mono
    /// WAV, or the program fails or takes over two minutes.
    pub async fn transcribe(self: &Arc<Self>, audio: &[u8]) -> Result<String, LocalSpeechError> {
        let deadline = tokio::time::Instant::now() + TRANSCRIBE_TIMEOUT;
        let audio = wav::prepare(audio)?;
        let _turn = tokio::time::timeout_at(deadline, self.turn.acquire())
            .await
            .map_err(|_| LocalSpeechError::Timeout)?
            .map_err(|error| LocalSpeechError::Local(error.to_string()))?;
        let _files = self.files.read().await;
        let saved = {
            let state = self.lock();
            if state.choice_required {
                return Err(LocalSpeechError::ChoiceRequired);
            }
            state.saved.clone()
        };
        let model = self
            .model(saved.model.as_deref().ok_or(LocalSpeechError::NotReady)?)?
            .clone();
        let runtime = self.runtime.clone().ok_or(LocalSpeechError::Unsupported)?;
        if !self.ready(&model) {
            return Err(LocalSpeechError::NotReady);
        }
        let service = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let limit = deadline.saturating_duration_since(tokio::time::Instant::now());
            service.run_model(&model, &runtime, saved.language.as_deref(), &audio, limit)
        })
        .await
        .map_err(|error| LocalSpeechError::Engine(error.to_string()))?
    }

    fn run_model(
        &self,
        model: &Model,
        runtime: &Runtime,
        language: Option<&str>,
        audio: &[u8],
        limit: Duration,
    ) -> Result<String, LocalSpeechError> {
        let tmp = self.root.join(TMP);
        std::fs::create_dir_all(&tmp).map_err(disk)?;
        // Only this user can read it, and it is deleted when this returns.
        let folder = format!("recording-{}", uuid::Uuid::now_v7().simple());
        let work = WorkDir::create(tmp.join(&folder))?;
        std::fs::write(work.0.join("recording.wav"), audio).map_err(disk)?;
        engine::Run {
            root: &self.root,
            runtime: &format!("{RUNTIME}/{}", runtime.version),
            program: runtime.program,
            detector: runtime.detector.name,
            model: &format!("{MODELS}/{}", model.id),
            kind: model.kind,
            language: language.filter(|code| model.languages.contains(code)),
            recording: &format!("{TMP}/{folder}/recording.wav"),
        }
        .transcribe(limit)
    }
}

/// A private folder deleted when dropped.
struct WorkDir(PathBuf);

impl WorkDir {
    fn create(path: PathBuf) -> Result<Self, LocalSpeechError> {
        let builder = &mut std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }

        builder.create(&path).map_err(disk)?;
        Ok(Self(path))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        remove_tree(&self.0);
    }
}

fn has_size(path: &Path, size: u64) -> bool {
    std::fs::metadata(path).is_ok_and(|found| found.is_file() && found.len() == size)
}

/// Unpacks a downloaded program beside its detector.
fn unpack_runtime(job: &Job) -> Result<(), LocalSpeechError> {
    let Some(runtime) = &job.runtime else {
        return Ok(());
    };
    let into = job.staging.join(RUNTIME);
    for archive in &runtime.archives {
        let archive = job.staging.join("archives").join(archive.name);
        download::unpack(&archive, &into, runtime.program)?;
    }
    if into.join(runtime.program).is_file() {
        Ok(())
    } else {
        Err(LocalSpeechError::Local(
            "the download did not hold the speech program".into(),
        ))
    }
}

fn saved_bytes(cache: &Path, model: &str) -> u64 {
    let dir = cache.join(model);
    if !is_directory(cache) || !is_directory(&dir) {
        return 0;
    }
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| file.path().symlink_metadata().ok())
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .sum()
}

fn is_directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

fn prepare_download(root: &Path, partial: &Path) -> Result<(), LocalSpeechError> {
    std::fs::create_dir_all(root).map_err(disk)?;
    for path in [root.join(PARTIAL).as_path(), partial] {
        match std::fs::create_dir(path) {
            Ok(()) => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists && is_directory(path) => {}
            Err(error) => return Err(disk(error)),
        }
    }
    Ok(())
}

/// Retain at most one file per pinned artifact per model. Never carry
/// over a file from a retired catalog entry or follow a link in the cache.
fn prune_downloads(root: &Path, models: &[Model], runtime: Option<&Runtime>) {
    if !is_directory(root) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = std::fs::remove_file(dir);
            continue;
        }
        let Some(model) = models.iter().find(|model| entry.file_name() == model.id) else {
            remove_tree(&dir);
            continue;
        };
        let expected: std::collections::HashMap<_, _> = model
            .files
            .iter()
            .chain(
                runtime
                    .into_iter()
                    .flat_map(|runtime| runtime.archives.iter().chain([&runtime.detector])),
            )
            .map(|file| (download::key(file), file.size))
            .collect();
        if let Ok(files) = std::fs::read_dir(dir) {
            for file in files.flatten() {
                let size = expected.get(file.file_name().to_string_lossy().as_ref());
                let Ok(meta) = file.path().symlink_metadata() else {
                    continue;
                };
                if meta.is_dir() {
                    remove_tree(&file.path());
                    continue;
                }
                // A crash between publication and cleanup can leave a link
                // to an installed file. Only the cache name may go.
                #[cfg(unix)]
                let linked = std::os::unix::fs::MetadataExt::nlink(&meta) != 1;
                #[cfg(not(unix))]
                let linked = false;
                if !meta.is_file() || linked || !size.is_some_and(|size| meta.len() <= *size) {
                    let _ = std::fs::remove_file(file.path());
                }
            }
        }
    }
}

/// Moves a complete folder into place, over an incomplete one.
fn install(from: &Path, to: &Path) -> Result<(), LocalSpeechError> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(disk)?;
    }
    remove_tree(to);
    std::fs::rename(from, to).map_err(disk)
}

/// Deletes a folder that may not exist. Tries a few times: Windows refuses
/// while a cancelled write is still closing its file.
fn remove_tree(path: &Path) {
    for attempt in 0..5 {
        match std::fs::remove_dir_all(path) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) if attempt == 4 => {
                tracing::warn!(%error, path = %path.display(), "could not delete local speech files; the next start tries again");
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}
