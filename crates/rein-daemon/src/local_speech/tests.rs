//! The service against a local server that hands out small made-up files.

use std::io::Write as _;

use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::catalog::{FileDigest, RemoteFile};
use super::*;

const TOKENS: &[u8] = b"a 0\nb 1\n";
const ENCODER: &[u8] = b"the encoder";
const DECODER: &[u8] = b"the decoder";
const DETECTOR: &[u8] = b"the detector";
const PROGRAM: &str = "speech-program";

/// Prints one spoken part, like the real program does.
const SCRIPT: &[u8] = b"#!/bin/sh\necho 'config' >&2\necho '0.100 -- 1.000: Hello there.'\n";

fn sha256(bytes: &[u8]) -> FileDigest {
    FileDigest::Sha256(hex::encode(Sha256::digest(bytes)))
}

fn git_blob(bytes: &[u8]) -> FileDigest {
    let mut hasher = Sha1::new();
    hasher.update(format!("blob {}\0", bytes.len()).as_bytes());
    hasher.update(bytes);
    FileDigest::GitBlob(hex::encode(hasher.finalize()))
}

fn file(server: &MockServer, name: &'static str, bytes: &[u8], digest: FileDigest) -> RemoteFile {
    RemoteFile {
        url: format!("{}/{name}", server.uri()),
        name,
        size: bytes.len() as u64,
        digest,
    }
}

/// The program's archive, with an entry that tries to leave its folder.
fn archive() -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for (name, bytes) in [
        ("tool.data/data/bin/speech-program", SCRIPT),
        ("tool.data/data/bin/another-program", b"no".as_slice()),
        ("sherpa_onnx/lib/libspeech.so", b"library".as_slice()),
        ("sherpa_onnx/lib/../../../escaped.so", b"library".as_slice()),
        ("sherpa_onnx/lib/speech.lib", b"no".as_slice()),
    ] {
        zip.start_file(name, options).expect("an entry");
        zip.write_all(bytes).expect("its bytes");
    }
    zip.finish().expect("a zip").into_inner()
}

struct Fixture {
    server: MockServer,
    dir: tempfile::TempDir,
    archive: Vec<u8>,
}

impl Fixture {
    async fn new() -> Self {
        Self {
            server: MockServer::start().await,
            dir: tempfile::tempdir().expect("a folder"),
            archive: archive(),
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join(DIR)
    }

    fn open(&self) -> Arc<LocalSpeechService> {
        let model = |id: &'static str| Model {
            id,
            name: "A model",
            license: "MIT",
            source: "https://example.com".into(),
            kind: ModelKind::Whisper,
            languages: &["en", "ja"],
            files: vec![
                file(&self.server, "encoder.onnx", ENCODER, sha256(ENCODER)),
                file(&self.server, "decoder.onnx", DECODER, sha256(DECODER)),
                file(&self.server, "tokens.txt", TOKENS, git_blob(TOKENS)),
            ],
        };
        Arc::new(LocalSpeechService::with_catalog(
            self.root(),
            reqwest::Client::new(),
            vec![model("one"), model("two")],
            Some(Runtime {
                version: "v1".into(),
                program: PROGRAM,
                archives: vec![file(
                    &self.server,
                    "programs.zip",
                    &self.archive,
                    sha256(&self.archive),
                )],
                detector: file(&self.server, "detector.onnx", DETECTOR, sha256(DETECTOR)),
            }),
        ))
    }

    async fn serve(&self, name: &str, answer: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(format!("/{name}")))
            .respond_with(answer)
            .mount(&self.server)
            .await;
    }

    /// Serves every file but the ones in `except`.
    async fn serve_all_but(&self, except: &[&str]) {
        for (name, bytes) in [
            ("programs.zip", self.archive.as_slice()),
            ("detector.onnx", DETECTOR),
            ("encoder.onnx", ENCODER),
            ("decoder.onnx", DECODER),
            ("tokens.txt", TOKENS),
        ] {
            if !except.contains(&name) {
                self.serve(name, ResponseTemplate::new(200).set_body_bytes(bytes))
                    .await;
            }
        }
    }

    /// Nothing is left of a download: no partial file, model or program.
    async fn assert_clean(&self) {
        let left = || {
            let count =
                |name: &str| std::fs::read_dir(self.root().join(name)).map_or(0, Iterator::count);
            count(TMP) + count(MODELS) + count(RUNTIME)
        };
        for _ in 0..500 {
            if left() == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{} entries are left", left());
    }
}

async fn ended(service: &LocalSpeechService) -> LocalSpeechView {
    for _ in 0..1_000 {
        let view = service.view();
        if view.download.is_none() {
            return view;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the download did not end");
}

/// Waits until a finished download is in line for the files. Someone in line
/// already keeps new readers out.
async fn waits_to_install(service: &LocalSpeechService) {
    for _ in 0..1_000 {
        if service.files.try_read().is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the download did not wait for the files");
}

fn state_of(view: &LocalSpeechView, id: &str) -> LocalSpeechModelState {
    view.models
        .iter()
        .find(|model| model.id == id)
        .expect("a listed model")
        .state
}

#[tokio::test]
async fn opening_fetches_nothing() {
    let fixture = Fixture::new().await;
    let service = fixture.open();
    let view = service.view();
    assert!(view.supported && view.download.is_none() && view.selected.is_none());
    assert_eq!(state_of(&view, "one"), LocalSpeechModelState::Absent);
    assert!(view.models[0].download_bytes > view.models[0].size_bytes);
    assert!(fixture.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_model_downloads_is_picked_and_goes_with_its_program() {
    let fixture = Fixture::new().await;
    fixture.serve_all_but(&[]).await;
    let service = fixture.open();
    assert_eq!(
        service.configure(Some("one"), None),
        Err(LocalSpeechError::NotReady)
    );

    let started = service.download("one").expect("it starts");
    assert_eq!(started.download.expect("a download").model_id, "one");
    let view = ended(&service).await;
    assert_eq!(view.failure, None);
    assert_eq!(state_of(&view, "one"), LocalSpeechModelState::Ready);
    // The program is here now, so the other model costs only its own files.
    assert_eq!(view.models[1].download_bytes, view.models[1].size_bytes);
    // Downloading alone changes nothing about dictation.
    assert!(!service.is_selected());

    let runtime = fixture.root().join(RUNTIME).join("v1");
    assert!(runtime.join("libspeech.so").is_file());
    assert!(!runtime.join("another-program").exists());
    assert!(!runtime.join("speech.lib").exists());
    assert!(!fixture.dir.path().join("escaped.so").exists());

    assert_eq!(
        service.configure(Some("one"), Some("xx")),
        Err(LocalSpeechError::UnknownLanguage)
    );
    service
        .configure(Some("one"), Some("ja"))
        .expect("it is picked");
    // The choice and the files outlive the daemon.
    let reopened = fixture.open();
    let view = reopened.view();
    assert_eq!(view.selected.as_deref(), Some("one"));
    assert_eq!(view.language.as_deref(), Some("ja"));
    assert_eq!(state_of(&view, "one"), LocalSpeechModelState::Ready);

    let view = reopened.remove("one").expect("it is removed");
    assert_eq!(view.selected, None);
    assert_eq!(state_of(&view, "one"), LocalSpeechModelState::Absent);
    fixture.assert_clean().await;
}

#[tokio::test]
async fn a_changed_file_is_refused_and_nothing_is_kept() {
    let fixture = Fixture::new().await;
    fixture.serve_all_but(&["tokens.txt"]).await;
    // The right size, other bytes.
    fixture
        .serve(
            "tokens.txt",
            ResponseTemplate::new(200).set_body_bytes(b"a 0\nc 1\n".as_slice()),
        )
        .await;
    let service = fixture.open();
    service.download("one").expect("it starts");
    let failure = ended(&service).await.failure.expect("a failure");
    assert_eq!(failure.model_id, "one");
    assert!(failure.message.contains("integrity"), "{}", failure.message);
    fixture.assert_clean().await;
}

#[tokio::test]
async fn a_refused_or_missized_file_fails_at_once() {
    for answer in [
        ResponseTemplate::new(404),
        ResponseTemplate::new(200).set_body_bytes(b"far too many bytes for it".as_slice()),
    ] {
        let fixture = Fixture::new().await;
        fixture.serve_all_but(&["encoder.onnx"]).await;
        fixture.serve("encoder.onnx", answer).await;
        let service = fixture.open();
        service.download("one").expect("it starts");
        assert!(ended(&service).await.failure.is_some());
        fixture.assert_clean().await;
    }
}

#[tokio::test]
async fn a_brief_server_error_is_retried() {
    let fixture = Fixture::new().await;
    Mock::given(path("/encoder.onnx"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&fixture.server)
        .await;
    fixture.serve_all_but(&[]).await;
    let service = fixture.open();
    service.download("one").expect("it starts");
    let view = ended(&service).await;
    assert_eq!(view.failure, None);
    assert_eq!(state_of(&view, "one"), LocalSpeechModelState::Ready);
}

#[tokio::test]
async fn cancelling_deletes_what_arrived() {
    let fixture = Fixture::new().await;
    fixture.serve_all_but(&["decoder.onnx"]).await;
    fixture
        .serve(
            "decoder.onnx",
            ResponseTemplate::new(200)
                .set_body_bytes(DECODER)
                .set_delay(Duration::from_secs(60)),
        )
        .await;
    let service = fixture.open();
    service.download("one").expect("it starts");
    assert!(matches!(
        service.download("two"),
        Err(LocalSpeechError::Busy(_))
    ));
    assert!(matches!(
        service.remove("one"),
        Err(LocalSpeechError::Busy(_))
    ));
    // Wait until files have really been written.
    for _ in 0..1_000 {
        let received = service.view().download.map_or(0, |it| it.received_bytes);
        if received > fixture.archive.len() as u64 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let view = service.cancel_download();
    assert_eq!(view.download, None);
    assert_eq!(view.failure, None, "a cancel is not a failure");
    fixture.assert_clean().await;
}

#[tokio::test]
async fn a_download_is_installed_only_after_a_recording_is_transcribed() {
    let fixture = Fixture::new().await;
    fixture.serve_all_but(&[]).await;
    let service = fixture.open();
    // What a transcription holds while it runs.
    let recording = service.files.read().await;
    service.download("one").expect("it starts");
    waits_to_install(&service).await;

    // The state stays free meanwhile, and nothing is in place yet.
    let view = service.view();
    assert_eq!(view.download.expect("still going").model_id, "one");
    assert_eq!(
        state_of(&service.view(), "one"),
        LocalSpeechModelState::Absent
    );
    assert!(!fixture.root().join(RUNTIME).exists());
    assert!(matches!(
        service.remove("two"),
        Err(LocalSpeechError::Busy(_))
    ));

    drop(recording);
    let view = ended(&service).await;
    assert_eq!(view.failure, None);
    assert_eq!(state_of(&view, "one"), LocalSpeechModelState::Ready);
}

#[tokio::test]
async fn cancelling_does_not_wait_for_a_recording() {
    let fixture = Fixture::new().await;
    fixture.serve_all_but(&[]).await;
    let service = fixture.open();
    let recording = service.files.read().await;
    service.download("one").expect("it starts");
    waits_to_install(&service).await;

    let view = service.cancel_download();
    assert_eq!(view.download, None);
    assert_eq!(view.failure, None, "a cancel is not a failure");
    // Everything goes while the recording is still being transcribed, and
    // the download no longer keeps another one out.
    fixture.assert_clean().await;
    assert!(service.files.try_read().is_ok());

    drop(recording);
    assert_eq!(
        state_of(&service.view(), "one"),
        LocalSpeechModelState::Absent
    );
}

#[tokio::test]
async fn opening_clears_an_interrupted_download_and_an_old_program() {
    let fixture = Fixture::new().await;
    for left in ["tmp/download-1/models", "runtime/v0"] {
        std::fs::create_dir_all(fixture.root().join(left)).expect("a folder");
    }
    let _service = fixture.open();
    fixture.assert_clean().await;
}

#[tokio::test]
async fn a_broken_connection_continues_where_it_stopped() {
    // The first answer closes after four bytes; only a request for the rest
    // is answered after it.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let served = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let mut asked = Vec::new();
        for answer in [
            "HTTP/1.1 200 OK\r\ncontent-length: 11\r\nconnection: close\r\n\r\nthe ",
            "HTTP/1.1 206 Partial Content\r\ncontent-length: 7\r\n\
             content-range: bytes 4-10/11\r\nconnection: close\r\n\r\nencoder",
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 4096];
            let length = socket.read(&mut request).await.unwrap();
            asked.push(String::from_utf8_lossy(&request[..length]).to_ascii_lowercase());
            socket.write_all(answer.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
        asked
    });
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("encoder.onnx");
    let received = AtomicU64::new(0);
    let remote = RemoteFile {
        url: format!("http://{address}/encoder.onnx"),
        name: "encoder.onnx",
        size: ENCODER.len() as u64,
        digest: sha256(ENCODER),
    };
    download::fetch(&reqwest::Client::new(), &remote, &to, &received)
        .await
        .expect("the whole file");
    assert_eq!(std::fs::read(&to).unwrap(), ENCODER);
    assert_eq!(received.load(Ordering::Relaxed), ENCODER.len() as u64);
    let asked = served.await.unwrap();
    assert!(!asked[0].contains("range:"));
    assert!(asked[1].contains("range: bytes=4-"), "{}", asked[1]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_recording_is_transcribed_here_and_deleted() {
    let fixture = Fixture::new().await;
    fixture.serve_all_but(&[]).await;
    let service = fixture.open();
    service.download("one").expect("it starts");
    ended(&service).await;
    let recording = wav::sample_wav(wav::SAMPLE_RATE, 1_600);
    assert_eq!(
        service.transcribe(&recording).await,
        Err(LocalSpeechError::NotReady),
        "no model is picked"
    );
    service.configure(Some("one"), None).expect("it is picked");
    assert_eq!(
        service.transcribe(&recording).await.as_deref(),
        Ok("Hello there.")
    );
    assert!(matches!(
        service.transcribe(b"webm").await,
        Err(LocalSpeechError::InvalidAudio(_))
    ));
    let left = std::fs::read_dir(fixture.root().join(TMP)).map_or(0, Iterator::count);
    assert_eq!(left, 0, "the recording is gone");
}
