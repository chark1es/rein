//! End-to-end attachment tests over the real WebSocket (ADR-008).
//!
//! These tests exercise the wire contract, not the store's internals: a real
//! `axum` server, a `tokio-tungstenite` client, chunked binary frames, the
//! two-phase commit, resumable progress, range downloads and refcount GC.

use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rein_daemon::auth::TokenStore;
use rein_daemon::blobs::{AttachmentResolver, BlobStore, UploadOwner};
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_harness::FakeHarness;
use rein_protocol::{
    AttachmentId, BinaryFrame, BinaryKind, BlobInfo, BlobRange, ClientFrame, ClientRequest,
    DeviceId, DeviceInfo, Event, HarnessKind, Item, ProtoError, ProtoErrorCode, ResponseBody,
    ServerFrame, UploadTicket,
};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

const TIMEOUT: Duration = Duration::from_secs(5);

struct TestDaemon {
    addr: std::net::SocketAddr,
    token: String,
    _dir: tempfile::TempDir,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl TestDaemon {
    async fn stop(self) {
        self.shutdown().await;
    }

    async fn shutdown(mut self) -> tempfile::TempDir {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = self.task.await;
        self._dir
    }
}

async fn boot() -> TestDaemon {
    boot_in(tempfile::tempdir().expect("tempdir")).await
}

async fn boot_in(dir: tempfile::TempDir) -> TestDaemon {
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    };
    let daemon = DaemonBuilder::new(config)
        // Titles never spawn the machine's own claude or codex.
        .without_title_agents()
        .with_harness(Arc::new(FakeHarness::new()))
        .build()
        .await
        .expect("build daemon");
    let token = TokenStore::new(dir.path())
        .load()
        .expect("read token")
        .expect("token exists");
    let bound = daemon.bind().await.expect("bind daemon");
    let addr = bound.local_addr();
    let (shutdown, rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        bound
            .serve(async move {
                let _ = rx.await;
            })
            .await
    });
    TestDaemon {
        addr,
        token,
        _dir: dir,
        shutdown: Some(shutdown),
        task,
    }
}

struct Client {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    pending: VecDeque<(u64, Event)>,
}

use std::collections::VecDeque;

impl Client {
    async fn connect(daemon: &TestDaemon) -> Self {
        let url = format!("ws://{}/ws?token={}", daemon.addr, daemon.token);
        let (ws, _) = connect_async(url).await.expect("connect");
        Self {
            ws,
            next_id: 1,
            pending: VecDeque::new(),
        }
    }

    async fn request(&mut self, body: ClientRequest) -> Result<ResponseBody, ProtoError> {
        let id = self.next_id;
        self.next_id += 1;
        let frame = ClientFrame { id, body };
        self.ws
            .send(Message::Text(serde_json::to_string(&frame).unwrap().into()))
            .await
            .expect("send");
        loop {
            match self.read_json().await {
                ServerFrame::Response {
                    id: response_id,
                    result,
                } if response_id == id => return result,
                ServerFrame::Event { seq, event } => self.pending.push_back((seq, event)),
                _ => {}
            }
        }
    }

    async fn hello(&mut self) {
        self.request(ClientRequest::Hello {
            protocol_version: rein_protocol::PROTOCOL_VERSION,
            device: DeviceInfo {
                device_id: DeviceId::new("dev_blob"),
                name: "blob test".into(),
                platform: "linux".into(),
                app_version: "0.1.0".into(),
            },
        })
        .await
        .expect("hello");
    }

    async fn send_chunk(&mut self, stream_id: u32, seq: u64, payload: &[u8]) {
        let frame = BinaryFrame {
            kind: BinaryKind::BlobChunk,
            stream_id,
            seq,
            payload: payload.to_vec(),
        };
        self.ws
            .send(Message::Binary(frame.encode().into()))
            .await
            .expect("send chunk");
        let ack = self.read_binary().await;
        let ack = BinaryFrame::decode(&ack).expect("decode ack");
        assert_eq!(ack.kind, BinaryKind::Ack);
        assert_eq!(ack.stream_id, stream_id);
        assert_eq!(ack.seq, seq);
    }

    async fn upload(&mut self, name: &str, mime: Option<&str>, bytes: &[u8]) -> UploadTicket {
        let result = self
            .request(ClientRequest::BeginUpload {
                name: name.into(),
                size: bytes.len() as u64,
                mime_hint: mime.map(str::to_owned),
            })
            .await
            .expect("begin upload");
        let ResponseBody::UploadStarted { upload } = result else {
            panic!("unexpected BeginUpload response: {result:?}");
        };
        for (seq, chunk) in bytes.chunks(upload.chunk_size as usize).enumerate() {
            self.send_chunk(upload.stream_id, seq as u64, chunk).await;
        }
        upload
    }

    async fn commit(&mut self, upload: &UploadTicket, hash: &str) -> Result<BlobInfo, ProtoError> {
        match self
            .request(ClientRequest::CommitUpload {
                upload_id: upload.upload_id.clone(),
                blake3: hash.into(),
            })
            .await?
        {
            ResponseBody::UploadCommitted { blob } => Ok(blob),
            other => panic!("unexpected CommitUpload response: {other:?}"),
        }
    }

    async fn download(
        &mut self,
        id: &AttachmentId,
        range: Option<BlobRange>,
        thumbnail: bool,
    ) -> (rein_protocol::BlobDownload, Vec<u8>) {
        let result = self
            .request(ClientRequest::GetBlob {
                id: id.clone(),
                range,
                thumbnail,
            })
            .await
            .expect("get blob");
        let ResponseBody::Blob { download } = result else {
            panic!("unexpected GetBlob response: {result:?}");
        };
        let mut bytes = Vec::new();
        while bytes.len() < download.size as usize {
            let frame = self.read_binary().await;
            let frame = BinaryFrame::decode(&frame).expect("decode blob frame");
            assert_eq!(frame.kind, BinaryKind::BlobChunk);
            assert_eq!(frame.stream_id, download.stream_id);
            bytes.extend_from_slice(&frame.payload);
            if frame.payload.is_empty() {
                break;
            }
        }
        (download, bytes)
    }

    async fn read_json(&mut self) -> ServerFrame {
        loop {
            let message = tokio::time::timeout(TIMEOUT, self.ws.next())
                .await
                .expect("timed out")
                .expect("closed")
                .expect("websocket error");
            match message {
                Message::Text(text) => return serde_json::from_str(&text).expect("frame"),
                Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                Message::Close(_) => panic!("server closed the socket"),
            }
        }
    }

    async fn read_binary(&mut self) -> Vec<u8> {
        loop {
            let message = tokio::time::timeout(TIMEOUT, self.ws.next())
                .await
                .expect("timed out waiting for binary")
                .expect("closed")
                .expect("websocket error");
            match message {
                Message::Binary(bytes) => return bytes.into(),
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                Message::Text(text) => panic!("unexpected text while waiting for binary: {text}"),
                Message::Close(_) => panic!("server closed the socket"),
            }
        }
    }

    async fn next_event(&mut self) -> Event {
        if let Some((_, event)) = self.pending.pop_front() {
            return event;
        }
        loop {
            match self.read_json().await {
                ServerFrame::Event { event, .. } => return event,
                ServerFrame::Response { .. }
                | ServerFrame::TerminalEvent { .. }
                | ServerFrame::ProxyEvent { .. }
                | ServerFrame::UsageEvent { .. }
                | ServerFrame::AccountLimitsChanged { .. }
                | ServerFrame::HarnessEvent { .. }
                | ServerFrame::HarnessSetupEvent { .. }
                | ServerFrame::HarnessModelsEvent { .. }
                | ServerFrame::HostUpdateEvent { .. }
                | ServerFrame::HostUpdateAvailable { .. }
                | ServerFrame::FolderBadges { .. }
                | ServerFrame::GitStatusChanged { .. }
                | ServerFrame::HostLoadChanged { .. }
                | ServerFrame::MachineAppearance { .. }
                | ServerFrame::HomeWidgetsChanged { .. }
                | ServerFrame::ScheduleEvent { .. }
                | ServerFrame::ImportEvent { .. }
                | ServerFrame::ProjectCloneEvent { .. }
                | ServerFrame::ProjectActionEvent { .. }
                | ServerFrame::LocalServersChanged { .. }
                | ServerFrame::TunnelClosed { .. }
                | ServerFrame::BrowserCall { .. }
                | ServerFrame::BrowserAgentChanged { .. }
                | ServerFrame::ServerBrowserChanged { .. }
                | ServerFrame::ServerBrowserStreamEnded { .. }
                | ServerFrame::AppAppearanceCall { .. }
                | ServerFrame::DeviceStreamEnded { .. }
                | ServerFrame::DevicesEnabled { .. }
                | ServerFrame::DevicePanel { .. }
                | ServerFrame::ThreadGroupsChanged { .. }
                | ServerFrame::DamagedThreadCountChanged { .. }
                | ServerFrame::ThreadMovesChanged { .. }
                | ServerFrame::Watermark { .. } => {}
            }
        }
    }
}

fn content_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

#[tokio::test]
async fn uploads_in_chunks_commits_dedupes_and_reads_ranges() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let bytes: Vec<u8> = (0..2_500_000u32).map(|value| value as u8).collect();
    let upload = client
        .upload("report.bin", Some("application/octet-stream"), &bytes)
        .await;
    let blob = client
        .commit(&upload, &content_hash(&bytes))
        .await
        .expect("commit");
    assert_eq!(blob.id, AttachmentId::from_content(&bytes));
    assert_eq!(blob.size, bytes.len() as u64);
    assert_eq!(blob.name, "report.bin");

    // A retried commit is idempotent and does not hash again.
    let again = client
        .commit(&upload, &content_hash(&bytes))
        .await
        .expect("idempotent commit");
    assert_eq!(again.id, blob.id);

    let (download, whole) = client.download(&blob.id, None, false).await;
    assert_eq!(download.size, bytes.len() as u64);
    assert_eq!(whole, bytes);

    let (range, slice) = client
        .download(
            &blob.id,
            Some(BlobRange {
                offset: 1_000,
                length: Some(512),
            }),
            false,
        )
        .await;
    assert_eq!(range.offset, 1_000);
    assert_eq!(range.size, 512);
    assert_eq!(slice, &bytes[1_000..1_512]);

    // The same bytes under another name dedupe to one content address.
    let second = client.upload("copy.bin", None, &bytes).await;
    let deduped = client
        .commit(&second, &content_hash(&bytes))
        .await
        .expect("dedupe commit");
    assert_eq!(deduped.id, blob.id);
    assert_eq!(deduped.name, "report.bin");

    daemon.stop().await;
}

#[tokio::test]
async fn bad_hashes_keep_the_upload_open_for_a_retry() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let bytes = b"the quick brown fox";
    let upload = client.upload("notes.txt", Some("text/plain"), bytes).await;
    let error = client
        .commit(&upload, &"0".repeat(64))
        .await
        .expect_err("mismatch must fail");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(error.message.contains("do not match"));

    let acknowledged = client
        .commit(&upload, &content_hash(bytes))
        .await
        .expect("retry succeeds");
    assert_eq!(acknowledged.size, bytes.len() as u64);

    daemon.stop().await;
}

#[tokio::test]
async fn query_upload_reports_progress_and_duplicates_are_retries() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let bytes = b"0123456789";
    let upload = client.upload("digits.txt", None, bytes).await;
    let status = match client
        .request(ClientRequest::QueryUpload {
            upload_id: upload.upload_id.clone(),
        })
        .await
        .expect("query")
    {
        ResponseBody::UploadStatus { upload } => upload,
        other => panic!("unexpected query response: {other:?}"),
    };
    assert_eq!(status.received_bytes, bytes.len() as u64);
    assert_eq!(status.size, bytes.len() as u64);
    assert!(status.committed.is_none());

    // Replaying the last chunk is a no-op rather than a corruption.
    client.send_chunk(upload.stream_id, 0, bytes).await;
    let status = match client
        .request(ClientRequest::QueryUpload {
            upload_id: upload.upload_id.clone(),
        })
        .await
        .expect("query")
    {
        ResponseBody::UploadStatus { upload } => upload,
        other => panic!("unexpected query response: {other:?}"),
    };
    assert_eq!(status.received_bytes, bytes.len() as u64);

    daemon.stop().await;
}

#[tokio::test]
async fn files_that_claim_to_be_images_must_contain_image_bytes() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let upload = client
        .upload("screenshot.png", Some("image/png"), b"not really a png")
        .await;
    let error = client
        .commit(&upload, &content_hash(b"not really a png"))
        .await
        .expect_err("invalid image must fail");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(error.message.contains("image"));

    daemon.stop().await;
}

#[tokio::test]
async fn uploads_above_the_configured_limit_are_refused_before_bytes_sent() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let error = client
        .request(ClientRequest::BeginUpload {
            name: "huge.bin".into(),
            size: 51 * 1024 * 1024,
            mime_hint: None,
        })
        .await
        .expect_err("limit must be enforced");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);

    daemon.stop().await;
}

#[tokio::test]
async fn thread_messages_carry_attachment_metadata_and_materialise_a_path() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let bytes = b"# Notes\nattachment content";
    let upload = client
        .upload("notes.md", Some("text/markdown"), bytes)
        .await;
    let blob = client
        .commit(&upload, &content_hash(bytes))
        .await
        .expect("commit");

    let host = match client
        .request(ClientRequest::ListHosts)
        .await
        .expect("hosts")
    {
        ResponseBody::Hosts { hosts } => hosts[0].host_id.clone(),
        other => panic!("unexpected hosts: {other:?}"),
    };
    let created = client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: "/tmp/rein-workspace".into(),
            model: "fake-model".into(),
            prompt: "read the notes".into(),
            attachments: vec![blob.id.clone()],
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread");
    let ResponseBody::ThreadCreated { .. } = created else {
        panic!("unexpected create response: {created:?}");
    };

    let mut found = None;
    for _ in 0..20 {
        if let Event::ItemCompleted {
            item: Item::Message { attachments, .. },
            ..
        } = client.next_event().await
            && !attachments.is_empty()
        {
            found = Some(attachments);
            break;
        }
    }
    let attachments = found.expect("the user item must carry the attachment");
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].id, blob.id);
    assert_eq!(attachments[0].name, "notes.md");
    let path = std::path::Path::new(&attachments[0].local_path);
    assert!(
        path.is_file(),
        "materialised path {} must exist",
        path.display()
    );
    assert_eq!(std::fs::read(path).unwrap(), bytes);

    daemon.stop().await;
}

#[tokio::test]
async fn unreferenced_blobs_are_collected_but_retained_ones_survive() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = BlobStore::open(
        dir.path().join("blobs"),
        dir.path().join("attachments"),
        1024 * 1024,
        Duration::from_millis(1),
    )
    .await
    .expect("store");

    let bytes = b"collect me";
    let upload = store
        .begin_upload(UploadOwner::Local, "collect.txt", bytes.len() as u64, None)
        .unwrap();
    store
        .append_chunk(UploadOwner::Local, upload.stream_id, 0, bytes)
        .unwrap();
    let blob = store
        .commit_upload(UploadOwner::Local, &upload.upload_id, &content_hash(bytes))
        .await
        .expect("commit");
    let path = dir
        .path()
        .join("blobs")
        .join(&blob.id.as_str()[..2])
        .join(&blob.id.as_str()[2..]);
    assert!(path.is_file());

    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(store.gc().await.expect("gc"), 1);
    assert!(!path.exists(), "unreferenced blob must be removed");

    let kept = store
        .begin_upload(
            UploadOwner::Local,
            "keep.txt",
            b"keep me".len() as u64,
            None,
        )
        .unwrap();
    store
        .append_chunk(UploadOwner::Local, kept.stream_id, 0, b"keep me")
        .unwrap();
    let kept = store
        .commit_upload(
            UploadOwner::Local,
            &kept.upload_id,
            &content_hash(b"keep me"),
        )
        .await
        .expect("commit");
    let thread = rein_protocol::ThreadId::new("th_gc");
    let resolved = store
        .resolve(&thread, std::slice::from_ref(&kept.id))
        .await
        .expect("resolve");
    assert_eq!(resolved.len(), 1);
    assert!(std::path::Path::new(&resolved[0].local_path).is_file());
    tokio::time::sleep(Duration::from_millis(5)).await;
    store.gc().await.expect("gc");
    assert_eq!(store.info(&kept.id).await.expect("retained").id, kept.id);
}

#[tokio::test]
async fn display_names_cannot_traverse_out_of_the_thread_directory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = BlobStore::open(
        dir.path().join("blobs"),
        dir.path().join("attachments"),
        1024 * 1024,
        Duration::from_secs(60),
    )
    .await
    .expect("store");

    let bytes = b"traversal";
    let upload = store
        .begin_upload(
            UploadOwner::Local,
            "../../etc/passwd",
            bytes.len() as u64,
            None,
        )
        .unwrap();
    store
        .append_chunk(UploadOwner::Local, upload.stream_id, 0, bytes)
        .unwrap();
    let blob = store
        .commit_upload(UploadOwner::Local, &upload.upload_id, &content_hash(bytes))
        .await
        .expect("commit");
    let resolved = store
        .resolve(
            &rein_protocol::ThreadId::new("th_safe"),
            std::slice::from_ref(&blob.id),
        )
        .await
        .expect("resolve");
    let path = std::path::Path::new(&resolved[0].local_path);
    assert!(path.starts_with(dir.path().join("attachments").join("th_safe")));
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("passwd")
    );
}

#[tokio::test]
async fn a_dictation_recording_is_transcribed_on_the_host_and_then_deleted() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let provider = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/audio/transcriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "text": "ship it"
        })))
        .expect(2)
        .mount(&provider)
        .await;

    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    // A browser's recording: WebM, which the store names by its bytes.
    let mut audio = vec![0x1a, 0x45, 0xdf, 0xa3];
    audio.extend_from_slice(b"\x9f\x42\x82\x84webm");
    audio.extend(std::iter::repeat_n(7u8, 4096));
    let upload = client
        .upload("dictation.webm", Some("audio/webm"), &audio)
        .await;
    let blob = client
        .commit(&upload, &content_hash(&audio))
        .await
        .expect("commit");

    // Off until a generator is picked: nothing is sent anywhere.
    let off = client
        .request(ClientRequest::TranscribeAudio {
            speech_epoch: None,
            local_only: false,
            blob: blob.id.clone(),
            path: None,
        })
        .await
        .expect_err("dictation is off");
    assert_eq!(off.code, ProtoErrorCode::Unsupported);
    // A failed attempt deletes the recording too: the device still has it,
    // and the host never keeps audio it was sent.
    let dropped = client
        .request(ClientRequest::GetBlob {
            id: blob.id.clone(),
            range: None,
            thumbnail: false,
        })
        .await
        .expect_err("deleted after a failed attempt");
    assert_eq!(dropped.code, ProtoErrorCode::NotFound);

    let ResponseBody::TextGenerator { generator } = client
        .request(ClientRequest::AddTextGenerator {
            generator: rein_protocol::TextGeneratorDraft {
                name: "Speech".into(),
                kind: rein_protocol::TextGeneratorKind::OpenAiCompatible,
                base_url: format!("{}/v1", provider.uri()),
                model: "chat-model".into(),
                api_key: None,
            },
        })
        .await
        .expect("add generator")
    else {
        panic!("unexpected AddTextGenerator response");
    };
    let ResponseBody::DictationSettings { settings } = client
        .request(ClientRequest::SetDictationSettings {
            settings: rein_protocol::DictationSettings {
                generator_id: Some(generator.id.clone()),
                model: Some("speech-model".into()),
                language: None,
            },
        })
        .await
        .expect("save dictation")
    else {
        panic!("unexpected SetDictationSettings response");
    };
    assert!(settings.enabled());

    // A recording begun under a local choice must not follow a later
    // settings change. The provider sees neither this nor the stale choice below.
    let upload = client
        .upload("dictation.webm", Some("audio/webm"), &audio)
        .await;
    let local = client.commit(&upload, &content_hash(&audio)).await.unwrap();
    let conflict = client
        .request(ClientRequest::TranscribeAudio {
            speech_epoch: None,
            local_only: true,
            blob: local.id,
            path: None,
        })
        .await
        .expect_err("no local model is ready");
    assert_eq!(conflict.code, ProtoErrorCode::Conflict);
    assert!(conflict.message.contains("No audio went to a generator"));
    assert!(!conflict.message.contains("stayed on this host"));
    assert!(provider.received_requests().await.unwrap().is_empty());

    // The device starts a new recording with the current destination.
    let ResponseBody::LocalSpeech { view } = client
        .request(ClientRequest::LocalSpeech {
            request: rein_protocol::local_speech::LocalSpeechRequest::Status,
        })
        .await
        .unwrap()
    else {
        panic!("expected speech settings")
    };
    // The daemon restarts between recording and upload. The same destination
    // still matches, and a client too old to send an epoch also works.
    drop(client);
    let daemon = boot_in(daemon.shutdown().await).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let epoch = view.speech_epoch.expect("recording choice");
    for speech_epoch in [Some(epoch.clone()), None] {
        let upload = client
            .upload("dictation.webm", Some("audio/webm"), &audio)
            .await;
        let blob = client.commit(&upload, &content_hash(&audio)).await.unwrap();
        let answer = client
            .request(ClientRequest::TranscribeAudio {
                speech_epoch,
                local_only: false,
                blob: blob.id.clone(),
                path: None,
            })
            .await
            .expect("transcribe");
        assert_eq!(
            answer,
            ResponseBody::Transcription {
                text: "ship it".into()
            }
        );
        let gone = client
            .request(ClientRequest::GetBlob {
                id: blob.id,
                range: None,
                thumbnail: false,
            })
            .await
            .expect_err("deleted");
        assert_eq!(gone.code, ProtoErrorCode::NotFound);
    }

    // A previously selected, now cleared local model makes both old
    // recordings uncertain. Neither may go to the same generator.
    drop(client);
    let dir = daemon.shutdown().await;
    let speech = dir.path().join("local-speech");
    std::fs::create_dir_all(&speech).unwrap();
    std::fs::write(speech.join("settings.json"), r#"{"model":null}"#).unwrap();
    let daemon = boot_in(dir).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    for (speech_epoch, hint) in [(Some(epoch), "Settings → Voice"), (None, "Update the app")] {
        let upload = client
            .upload("dictation.webm", Some("audio/webm"), &audio)
            .await;
        let blob = client.commit(&upload, &content_hash(&audio)).await.unwrap();
        let error = client
            .request(ClientRequest::TranscribeAudio {
                speech_epoch,
                local_only: false,
                blob: blob.id,
                path: None,
            })
            .await
            .expect_err("a fresh choice is required");
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert!(error.hint.unwrap().contains(hint));
    }
    daemon.stop().await;
}

#[tokio::test]
async fn a_selected_model_that_left_the_catalogue_keeps_the_recording_retryable() {
    let dir = tempfile::tempdir().unwrap();
    let speech = dir.path().join("local-speech");
    std::fs::create_dir_all(&speech).unwrap();
    std::fs::write(speech.join("settings.json"), r#"{"model":"retired"}"#).unwrap();
    let daemon = boot_in(dir).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    // One 16 kHz mono PCM sample. Invalid audio would fail before model lookup.
    let wav = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\
                \0\x7d\0\0\x02\0\x10\0data\x02\0\0\0\0\0";
    let upload = client.upload("speech.wav", Some("audio/wav"), wav).await;
    let blob = client.commit(&upload, &content_hash(wav)).await.unwrap();
    let error = client
        .request(ClientRequest::TranscribeAudio {
            speech_epoch: Some("local".into()),
            local_only: true,
            blob: blob.id,
            path: None,
        })
        .await
        .expect_err("the selected model disappeared");
    assert_eq!(error.code, ProtoErrorCode::Conflict);
    assert!(error.hint.unwrap().contains("Settings → Voice"));
    daemon.stop().await;
}

#[tokio::test]
async fn an_oversized_recording_is_refused_from_its_size_before_it_is_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = BlobStore::open(
        dir.path().join("blobs"),
        dir.path().join("attachments"),
        1024 * 1024,
        Duration::from_secs(60),
    )
    .await
    .expect("store");

    let bytes = vec![7u8; 64];
    let upload = store
        .begin_upload(UploadOwner::Local, "big.webm", bytes.len() as u64, None)
        .unwrap();
    store
        .append_chunk(UploadOwner::Local, upload.stream_id, 0, &bytes)
        .unwrap();
    let blob = store
        .commit_upload(UploadOwner::Local, &upload.upload_id, &content_hash(&bytes))
        .await
        .expect("commit");
    let (_, read) = store.read_at_most(&blob.id, 64).await.expect("fits");
    assert_eq!(read, bytes);

    // Take the bytes away: a read that touches the file now fails with an
    // I/O error, so a size refusal proves nothing was read.
    std::fs::remove_file(
        dir.path()
            .join("blobs")
            .join(&blob.id.as_str()[..2])
            .join(&blob.id.as_str()[2..]),
    )
    .expect("remove blob file");
    match store.read_at_most(&blob.id, 16).await {
        Err(rein_daemon::blobs::BlobError::TooLarge { size, max }) => {
            assert_eq!((size, max), (64, 16));
        }
        other => panic!("expected a size refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_recording_discarded_after_its_upload_is_deleted_at_once() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let mut audio = vec![0x1a, 0x45, 0xdf, 0xa3];
    audio.extend_from_slice(b"\x9f\x42\x82\x84webm");
    audio.extend(std::iter::repeat_n(3u8, 512));
    let upload = client
        .upload("dictation.webm", Some("audio/webm"), &audio)
        .await;
    let blob = client
        .commit(&upload, &content_hash(&audio))
        .await
        .expect("commit");

    let answer = client
        .request(ClientRequest::DiscardRecording {
            blob: blob.id.clone(),
        })
        .await
        .expect("discard");
    assert_eq!(answer, ResponseBody::Ack);
    let gone = client
        .request(ClientRequest::GetBlob {
            id: blob.id.clone(),
            range: None,
            thumbnail: false,
        })
        .await
        .expect_err("deleted");
    assert_eq!(gone.code, ProtoErrorCode::NotFound);
    // Discarding twice is fine: the device may retry after a dropped reply.
    client
        .request(ClientRequest::DiscardRecording {
            blob: blob.id.clone(),
        })
        .await
        .expect("already gone");

    // Anything that is not a recording stays: this is not a general delete.
    let text = b"a pending attachment";
    let upload = client.upload("notes.txt", Some("text/plain"), text).await;
    let note = client
        .commit(&upload, &content_hash(text))
        .await
        .expect("commit note");
    let refused = client
        .request(ClientRequest::DiscardRecording {
            blob: note.id.clone(),
        })
        .await
        .expect_err("not a recording");
    assert_eq!(refused.code, ProtoErrorCode::InvalidRequest);
    client
        .request(ClientRequest::GetBlob {
            id: note.id.clone(),
            range: None,
            thumbnail: false,
        })
        .await
        .expect("the note is still there");
    daemon.stop().await;
}

/// A real 4×4 PNG, so the daemon can make its thumbnail.
fn tiny_png() -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(4, 4, image::Rgba([40, 120, 200, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, image::ImageFormat::Png)
        .expect("encode png");
    bytes.into_inner()
}

/// Starts a thread whose agent (the fake harness echoes) writes `reply`, and
/// waits for that assistant message.
async fn thread_whose_agent_wrote(client: &mut Client, reply: &str) -> rein_protocol::ThreadId {
    let host = match client
        .request(ClientRequest::ListHosts)
        .await
        .expect("hosts")
    {
        ResponseBody::Hosts { hosts } => hosts[0].host_id.clone(),
        other => panic!("unexpected hosts: {other:?}"),
    };
    let created = client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: "/tmp/rein-workspace".into(),
            model: "fake-model".into(),
            prompt: reply.into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread");
    let ResponseBody::ThreadCreated { thread_id, .. } = created else {
        panic!("unexpected create response: {created:?}");
    };
    for _ in 0..40 {
        if let Event::ItemCompleted {
            item:
                Item::Message {
                    role: rein_protocol::MessageRole::Assistant,
                    ..
                },
            ..
        } = client.next_event().await
        {
            return thread_id;
        }
    }
    panic!("the agent never answered");
}

async fn resolve_image(
    client: &mut Client,
    thread_id: &rein_protocol::ThreadId,
    path: &str,
) -> Result<rein_protocol::MessageImage, ProtoError> {
    match client
        .request(ClientRequest::ResolveMessageImage {
            thread_id: thread_id.clone(),
            path: path.into(),
        })
        .await?
    {
        ResponseBody::MessageImage { image } => Ok(image),
        other => panic!("unexpected ResolveMessageImage response: {other:?}"),
    }
}

fn ready(image: rein_protocol::MessageImage) -> BlobInfo {
    match image {
        rein_protocol::MessageImage::Ready { blob } => blob,
        other => panic!("expected a ready image, got {other:?}"),
    }
}

fn unavailable(image: rein_protocol::MessageImage) -> rein_protocol::MessageImageUnavailable {
    match image {
        rein_protocol::MessageImage::Unavailable { reason, .. } => reason,
        other => panic!("expected an unavailable image, got {other:?}"),
    }
}

#[tokio::test]
async fn an_image_the_agent_named_is_copied_and_outlives_its_file() {
    use rein_protocol::MessageImageUnavailable as Why;

    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let files = tempfile::tempdir().expect("tempdir");
    let png = tiny_png();
    let shot = files.path().join("shot.png");
    std::fs::write(&shot, &png).unwrap();
    let secret = files.path().join("secret.png");
    std::fs::write(&secret, &png).unwrap();
    let fake = files.path().join("fake.png");
    std::fs::write(&fake, b"plain text with a png name").unwrap();
    let notes = files.path().join("notes.txt");
    std::fs::write(&notes, &png).unwrap();
    let folder = files.path().join("folder.png");
    std::fs::create_dir(&folder).unwrap();
    let huge = files.path().join("huge.png");
    std::fs::File::create(&huge)
        .unwrap()
        .set_len(rein_daemon::message_images::MAX_MESSAGE_IMAGE_BYTES + 1)
        .unwrap();
    let link = files.path().join("link.png");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, &link).unwrap();

    let named = |path: &std::path::Path| format!("![x](<{}>)", path.display());
    let reply = [&shot, &fake, &notes, &folder, &huge, &link]
        .iter()
        .map(|path| named(path))
        .collect::<Vec<_>>()
        .join("\n");
    let thread = thread_whose_agent_wrote(&mut client, &reply).await;

    let blob = ready(
        resolve_image(&mut client, &thread, shot.to_str().unwrap())
            .await
            .expect("a named image resolves"),
    );
    assert_eq!(blob.mime, "image/png");
    assert_eq!(blob.name, "shot.png");
    assert!(blob.has_thumbnail, "a raster image gets the 256 px preview");
    let (_, bytes) = client.download(&blob.id, None, false).await;
    assert_eq!(bytes, png, "the copy is the file's bytes");

    // A file:// spelling of the same path is the same reference.
    #[cfg(unix)]
    {
        let url = format!("file://{}", shot.display());
        let again = ready(resolve_image(&mut client, &thread, &url).await.unwrap());
        assert_eq!(again.id, blob.id);
    }

    let refused = resolve_image(&mut client, &thread, secret.to_str().unwrap())
        .await
        .expect_err("a path no message names is refused");
    assert_eq!(refused.code, ProtoErrorCode::Forbidden);

    for (path, why) in [
        (&fake, Why::NotAnImage),
        (&notes, Why::NotAnImage),
        (&folder, Why::NotAnImage),
        (&huge, Why::TooLarge),
    ] {
        let image = resolve_image(&mut client, &thread, path.to_str().unwrap())
            .await
            .expect("a named file answers");
        assert_eq!(unavailable(image), why, "{}", path.display());
    }

    #[cfg(unix)]
    {
        let refused = resolve_image(&mut client, &thread, link.to_str().unwrap())
            .await
            .expect_err("a symlink to a file no message names is refused");
        assert_eq!(refused.code, ProtoErrorCode::Forbidden);
    }

    // The agent deletes its temporary file: the copy is still shown.
    std::fs::remove_file(&shot).unwrap();
    let kept = ready(
        resolve_image(&mut client, &thread, shot.to_str().unwrap())
            .await
            .unwrap(),
    );
    assert_eq!(kept.id, blob.id);

    // A named file that never existed is missing, not an error.
    let gone = files.path().join("never.png");
    let other = thread_whose_agent_wrote(&mut client, &named(&gone)).await;
    let image = resolve_image(&mut client, &other, gone.to_str().unwrap())
        .await
        .unwrap();
    assert_eq!(unavailable(image), Why::Missing);
    // Another thread cannot borrow the first thread's reference.
    let refused = resolve_image(&mut client, &other, shot.to_str().unwrap())
        .await
        .expect_err("another thread's image is refused");
    assert_eq!(refused.code, ProtoErrorCode::Forbidden);

    daemon.stop().await;
}

/// `..` is resolved by the OS after the symlinks before it, so a request
/// spelled with it never borrows a named path, and a directory symlink of the
/// agent's on the way only leads to a file the thread also names.
#[cfg(unix)]
#[tokio::test]
async fn dot_dot_and_linked_directories_do_not_reach_unnamed_files() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let files = tempfile::tempdir().expect("tempdir");
    let a = files.path().join("A");
    let inner = files.path().join("B").join("inner");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&inner).unwrap();
    let png = tiny_png();
    std::fs::write(a.join("shot.png"), &png).unwrap();
    std::fs::write(files.path().join("B").join("shot.png"), &png).unwrap();
    std::fs::write(inner.join("deep.png"), &png).unwrap();
    std::os::unix::fs::symlink(&inner, a.join("l")).unwrap();
    let through = a.join("l").join("deep.png");

    let reply = format!(
        "![a](<{}>)\n![b](<{}>)",
        a.join("shot.png").display(),
        through.display()
    );
    let thread = thread_whose_agent_wrote(&mut client, &reply).await;

    let sneaky = format!("{}/l/../shot.png", a.display());
    let refused = resolve_image(&mut client, &thread, &sneaky)
        .await
        .expect_err("`..` after a directory symlink is refused");
    assert_eq!(refused.code, ProtoErrorCode::Forbidden);

    let refused = resolve_image(&mut client, &thread, through.to_str().unwrap())
        .await
        .expect_err("a linked directory leading to an unnamed file is refused");
    assert_eq!(refused.code, ProtoErrorCode::Forbidden);

    // The plainly named file still resolves.
    ready(
        resolve_image(&mut client, &thread, a.join("shot.png").to_str().unwrap())
            .await
            .unwrap(),
    );
    daemon.stop().await;
}

/// The user's main daemon runs on Windows, where agents write `C:\…` paths
/// with either slash.
#[cfg(windows)]
#[tokio::test]
async fn a_windows_path_with_either_slash_resolves() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let files = tempfile::tempdir().expect("tempdir");
    let shot = files.path().join("shot.png");
    std::fs::write(&shot, tiny_png()).unwrap();
    let native = shot.to_str().unwrap().to_owned();
    assert!(native.contains('\\'));
    let thread = thread_whose_agent_wrote(&mut client, &format!("![x]({native})")).await;
    let blob = ready(resolve_image(&mut client, &thread, &native).await.unwrap());
    let forward = native.replace('\\', "/");
    let again = ready(resolve_image(&mut client, &thread, &forward).await.unwrap());
    assert_eq!(again.id, blob.id);
    daemon.stop().await;
}
