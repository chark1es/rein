//! Integration tests for the IDE-mode filesystem + git service.
//!
//! These exercise the security boundary (traversal, symlink escape), the
//! optimistic write contract, streamed search, git `HEAD` diffs, per-turn
//! snapshots and the watcher. Every test builds its own temporary workspace;
//! none touches the real data directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rein_daemon::fs::{FsError, FsService};
use rein_protocol::{DiffAgainst, DiffBaseline, FsCreateKind, FsFileContent, ThreadId, TurnId};

/// A temporary workspace plus daemon data directory.
struct Fixture {
    /// Kept alive for the whole test so the temporary workspace survives.
    ///
    /// No Windows test reaches through the directory handle, so the field is
    /// deliberately unread there and must not fail `-D warnings`.
    #[cfg_attr(windows, allow(dead_code))]
    dir: tempfile::TempDir,
    workspace: PathBuf,
    data: PathBuf,
    service: FsService,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("workspace");
        let data = dir.path().join("data");
        fs::create_dir_all(&workspace).expect("workspace");
        fs::create_dir_all(&data).expect("data");
        let service = FsService::new(data.clone()).expect("service");
        service.allow_root(&workspace).expect("allow root");
        Self {
            dir,
            workspace,
            data,
            service,
        }
    }

    fn workspace(&self) -> &str {
        self.workspace.to_str().expect("utf-8 workspace")
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.workspace.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent");
        }
        fs::write(path, content).expect("write");
    }
}

fn git(workspace: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_repo(fixture: &Fixture) {
    git(&fixture.workspace, &["init", "-q"]);
    git(
        &fixture.workspace,
        &["config", "user.email", "test@rein.dev"],
    );
    git(&fixture.workspace, &["config", "user.name", "rein test"]);
    git(&fixture.workspace, &["add", "."]);
    git(&fixture.workspace, &["commit", "-q", "-m", "initial"]);
}

#[test]
fn traversal_is_rejected_before_touching_disk() {
    let fixture = Fixture::new();
    fixture.write("inside.txt", "ok");

    for path in ["../outside.txt", "src/../../outside.txt", "/etc/passwd"] {
        assert!(
            matches!(
                fixture.service.read(fixture.workspace(), path),
                Err(FsError::Forbidden(_) | FsError::NotFound(_))
            ),
            "{path:?} should not resolve"
        );
    }
}

#[cfg(unix)]
#[test]
fn symlink_escape_is_rejected() {
    let fixture = Fixture::new();
    let outside = fixture.dir.path().join("secret.txt");
    fs::write(&outside, "top secret").expect("outside file");
    std::os::unix::fs::symlink(&outside, fixture.workspace.join("escape.txt")).expect("symlink");

    let error = fixture
        .service
        .read(fixture.workspace(), "escape.txt")
        .expect_err("symlink escape must fail");
    assert!(matches!(error, FsError::Forbidden(_)), "got {error:?}");
}

/// A download crosses the same boundary as a read.
#[test]
fn a_download_stays_inside_the_workspace() {
    let fixture = Fixture::new();
    fixture.write("notes.txt", "mine");
    fixture.write("folder/a.txt", "a");
    let open = |workspace: &str, path: &str| fixture.service.open_download(workspace, path);
    assert_eq!(
        open(fixture.workspace(), "notes.txt").expect("open").size,
        4
    );
    for path in ["../data/x", "/etc/passwd"] {
        assert!(
            matches!(
                open(fixture.workspace(), path),
                Err(FsError::Forbidden(_) | FsError::NotFound(_))
            ),
            "{path:?} should not resolve"
        );
    }
    assert!(matches!(
        open(fixture.workspace(), "folder"),
        Err(FsError::Invalid(_))
    ));
    // A folder no thread or project uses is nobody's workspace.
    let elsewhere = fixture.data.to_str().expect("utf-8 path");
    assert!(matches!(
        open(elsewhere, "notes.txt"),
        Err(FsError::Forbidden(_))
    ));
    #[cfg(unix)]
    {
        let outside = fixture.dir.path().join("secret.txt");
        fs::write(&outside, "top secret").expect("outside file");
        std::os::unix::fs::symlink(&outside, fixture.workspace.join("escape.txt"))
            .expect("symlink");
        assert!(matches!(
            open(fixture.workspace(), "escape.txt"),
            Err(FsError::Forbidden(_))
        ));
    }
}

#[test]
fn a_file_over_the_download_cap_is_refused() {
    let fixture = Fixture::new();
    let file = fs::File::create(fixture.workspace.join("disk.img")).expect("create");
    file.set_len(rein_daemon::fs::MAX_DOWNLOAD_BYTES + 1)
        .expect("a sparse file");
    assert!(matches!(
        fixture
            .service
            .open_download(fixture.workspace(), "disk.img"),
        Err(FsError::TooLarge(_))
    ));
}

#[tokio::test]
async fn files_are_found_by_name_only_in_an_authorised_workspace() {
    let fixture = Fixture::new();
    fixture.write("a/b/c/d/e/f/g/h/i/Invoice.java", "x");
    fixture.write("readme.md", "x");
    let workspace = fixture.workspace().to_owned();
    let elsewhere = fixture.data.to_str().expect("utf-8 path").to_owned();
    let service = std::sync::Arc::new(fixture.service);
    let found = service
        .find_files(workspace, "invoice".into(), 20)
        .await
        .expect("find");
    assert_eq!(found.paths, vec!["a/b/c/d/e/f/g/h/i/Invoice.java"]);
    assert!(matches!(
        service.find_files(elsewhere, "x".into(), 20).await,
        Err(FsError::Forbidden(_))
    ));
}

#[test]
fn read_returns_raw_bytes_only_when_asked() {
    let fixture = Fixture::new();
    let png = [0x89_u8, 0x50, 0x4e, 0x47, 0x00, 0xff];
    fs::write(fixture.workspace.join("pixel.png"), png).expect("write png");

    let text = fixture
        .service
        .read(fixture.workspace(), "pixel.png")
        .expect("read as text");
    assert!(text.content.is_none(), "binary files have no text");
    assert!(
        text.bytes_base64.is_none(),
        "ordinary reads do not carry bytes"
    );

    let raw = fixture
        .service
        .read_with(fixture.workspace(), "pixel.png", true, None, None)
        .expect("read as bytes");
    assert_eq!(raw.bytes_base64.as_deref(), Some("iVBORwD/"));
    assert!(raw.binary);
    assert!(raw.bytes_omitted.is_none());

    // A bytes read carries the base64 form *instead of* decoded text, so one
    // text asset cannot double a response past a transport frame.
    fixture.write("style.css", ".panel { color: red }");
    let css = fixture
        .service
        .read_with(fixture.workspace(), "style.css", true, None, None)
        .expect("read css as bytes");
    assert!(css.content.is_none());
    assert!(!css.binary);
    assert!(css.bytes_base64.is_some());
}

#[test]
fn an_embedded_asset_fits_one_secure_frame() {
    use rein_daemon::fs::MAX_INLINE_BYTES;
    use rein_protocol::{FsOmitted, ResponseBody, ServerFrame};

    let fixture = Fixture::new();
    // The largest asset the preview embeds must still fit a 512 KiB frame
    // once base64 and the response envelope are counted.
    let bytes = vec![0x42_u8; MAX_INLINE_BYTES as usize];
    fs::write(fixture.workspace.join("big.bin"), &bytes).expect("write asset");
    let read = fixture
        .service
        .read_with(
            fixture.workspace(),
            "big.bin",
            true,
            None,
            Some(rein_daemon::fs::MAX_RESPONSE_BYTES),
        )
        .expect("read as bytes");
    let base64 = read.bytes_base64.as_deref().expect("base64 present");
    assert_eq!(base64.len(), (MAX_INLINE_BYTES as usize).div_ceil(3) * 4);

    let frame = ServerFrame::Response {
        id: 1,
        result: Ok(ResponseBody::FsFile { file: read }),
    };
    let encoded = serde_json::to_vec(&frame).expect("serialize frame");
    assert!(
        encoded.len() <= rein_transport::DEFAULT_MAX_FRAME_BYTES,
        "{} bytes over the {} byte frame limit",
        encoded.len(),
        rein_transport::DEFAULT_MAX_FRAME_BYTES
    );

    // One byte over the cap comes back typed, not as a failed request.
    let too_big = vec![0x42_u8; MAX_INLINE_BYTES as usize + 1];
    fs::write(fixture.workspace.join("too-big.bin"), &too_big).expect("write large asset");
    let skipped = fixture
        .service
        .read_with(
            fixture.workspace(),
            "too-big.bin",
            true,
            None,
            Some(rein_daemon::fs::MAX_RESPONSE_BYTES),
        )
        .expect("large assets are a result, not an error");
    assert_eq!(skipped.bytes_omitted, Some(FsOmitted::TooLarge));
    assert!(skipped.bytes_base64.is_none());
    assert!(skipped.content.is_none());
}

#[test]
fn a_preview_text_read_fits_one_secure_frame() {
    use rein_protocol::{FsOmitted, ResponseBody, ServerFrame};

    /// The preview's own text cap; `loadPreview` asks for the same bound.
    const PREVIEW_TEXT_BYTES: u64 = 400 * 1024;

    let fixture = Fixture::new();
    // A document at the cap comes back whole, and its serialized frame still
    // fits the secure transport.
    let text = format!("<p>{}</p>", "a".repeat(PREVIEW_TEXT_BYTES as usize - 8));
    fixture.write("report.html", &text);
    let read = fixture
        .service
        .read_with(
            fixture.workspace(),
            "report.html",
            false,
            Some(PREVIEW_TEXT_BYTES),
            Some(rein_daemon::fs::MAX_RESPONSE_BYTES),
        )
        .expect("read a bounded document");
    assert_eq!(read.content.as_deref(), Some(text.as_str()));
    assert!(read.content_omitted.is_none());

    let frame = ServerFrame::Response {
        id: 1,
        result: Ok(ResponseBody::FsFile { file: read }),
    };
    let encoded = serde_json::to_vec(&frame).expect("serialize frame");
    assert!(
        encoded.len() <= rein_transport::DEFAULT_MAX_FRAME_BYTES,
        "{} bytes over the {} byte frame limit",
        encoded.len(),
        rein_transport::DEFAULT_MAX_FRAME_BYTES
    );

    // One byte over the requested cap is a typed result, not a failed read,
    // and its hint names the limit honestly.
    let larger = "a".repeat(PREVIEW_TEXT_BYTES as usize + 1);
    fixture.write("larger.html", &larger);
    let omitted = fixture
        .service
        .read_with(
            fixture.workspace(),
            "larger.html",
            false,
            Some(PREVIEW_TEXT_BYTES),
            Some(rein_daemon::fs::MAX_RESPONSE_BYTES),
        )
        .expect("over-cap text is a result, not an error");
    assert_eq!(omitted.content_omitted, Some(FsOmitted::TooLarge));
    assert!(omitted.content.is_none());
    assert!(!omitted.truncated, "a preview cap is not the editor limit");
    assert_eq!(omitted.size_bytes, PREVIEW_TEXT_BYTES + 1);
    let hint = omitted.hint.unwrap_or_default();
    assert!(hint.contains("400 KiB"), "hint names the cap: {hint}");
    assert!(
        hint.contains("401 KiB"),
        "one unit for size and cap: {hint}"
    );

    // JSON escaping can push a file that is under the raw cap past the
    // serialized frame. Each of these must come back typed: an oversized frame
    // closes the whole paired session, so the guard turns it into a result.
    let escape_dense = [
        ("all quotes", "\"".repeat(PREVIEW_TEXT_BYTES as usize)),
        (
            "quotes and newlines",
            "\"\n".repeat(PREVIEW_TEXT_BYTES as usize / 2),
        ),
        (
            "control characters",
            "\u{1}".repeat(PREVIEW_TEXT_BYTES as usize),
        ),
    ];
    for (name, dense) in escape_dense {
        let file = format!("{}.html", name.replace(' ', "-"));
        fixture.write(&file, &dense);
        let read = fixture
            .service
            .read_with(
                fixture.workspace(),
                &file,
                false,
                Some(PREVIEW_TEXT_BYTES),
                Some(rein_daemon::fs::MAX_RESPONSE_BYTES),
            )
            .expect("escape-dense text is a result, not an error");
        assert_eq!(read.content_omitted, Some(FsOmitted::TooLarge), "{name}");
        assert!(read.content.is_none(), "{name}");
        assert_eq!(read.size_bytes, PREVIEW_TEXT_BYTES, "{name}");
        let hint = read.hint.clone().unwrap_or_default();
        assert!(hint.contains("512 KiB"), "{name}: {hint}");
        assert!(
            !hint.contains("MiB"),
            "{name}: one unit for size and limit: {hint}"
        );

        // The typed result itself is small enough to send.
        let frame = ServerFrame::Response {
            id: 1,
            result: Ok(ResponseBody::FsFile { file: read }),
        };
        let encoded = serde_json::to_vec(&frame).expect("serialize omitted frame");
        assert!(
            encoded.len() <= rein_transport::DEFAULT_MAX_FRAME_BYTES,
            "{name}: {} bytes over the frame limit",
            encoded.len()
        );
    }
}

#[test]
fn an_editor_text_read_of_one_mebibyte_succeeds_on_loopback() {
    // The plain loopback WebSocket has no transport frame bound: the editor's
    // documented 2 MiB read limit is the only limit here.
    let fixture = Fixture::new();
    let text = "a".repeat(1024 * 1024);
    fixture.write("notes.txt", &text);
    let read = fixture
        .service
        .read(fixture.workspace(), "notes.txt")
        .expect("a 1 MiB read on loopback");
    assert_eq!(read.content.as_deref(), Some(text.as_str()));
    assert!(read.content_omitted.is_none());
    assert!(!read.truncated);
    assert_eq!(read.size_bytes, 1024 * 1024);
}

#[test]
fn an_editor_text_read_that_cannot_fit_one_frame_is_typed_on_a_secure_session() {
    use rein_protocol::FsOmitted;

    // Plain text under the editor's 2 MiB limit is still larger than one
    // Noise frame; on a secure session the editor shows its "too large" notice
    // instead of the session closing mid-response.
    let fixture = Fixture::new();
    let text = "a".repeat(1024 * 1024);
    fixture.write("notes.txt", &text);
    let read = fixture
        .service
        .read_with(
            fixture.workspace(),
            "notes.txt",
            false,
            None,
            Some(rein_daemon::fs::MAX_RESPONSE_BYTES),
        )
        .expect("an oversized response is a result, not an error");
    assert_eq!(read.content_omitted, Some(FsOmitted::TooLarge));
    assert!(read.content.is_none());
    assert!(read.truncated, "the editor draws its too-large notice");
    assert_eq!(read.size_bytes, 1024 * 1024);
    let hint = read.hint.unwrap_or_default();
    assert!(hint.contains("1024 KiB"), "{hint}");
    assert!(hint.contains("512 KiB"), "{hint}");
    assert!(!hint.contains("MiB"), "one unit for size and limit: {hint}");
}

#[test]
fn an_omitted_read_reports_the_bytes_it_actually_saw() {
    // The pre-read metadata can be stale. A file that is larger than the read
    // bound is described by the bytes the bounded read delivered, never by an
    // older, larger size from before the read.
    let fixture = Fixture::new();
    let path = fixture.workspace.join("huge.txt");
    let file = std::fs::File::create(&path).expect("create");
    file.set_len(10 * 1024 * 1024).expect("sparse file");

    const CAP: u64 = 400 * 1024;
    let read = fixture
        .service
        .read_with(fixture.workspace(), "huge.txt", false, Some(CAP), None)
        .expect("over-cap text is a result, not an error");
    assert_eq!(
        read.content_omitted,
        Some(rein_protocol::FsOmitted::TooLarge)
    );
    assert_eq!(
        read.size_bytes,
        CAP + 1,
        "the delivered bytes, not the 10 MiB metadata size"
    );
    let hint = read.hint.unwrap_or_default();
    assert!(hint.contains("at least 401 KiB"), "{hint}");
    assert!(!hint.contains("10240 KiB"), "{hint}");
}

#[cfg(unix)]
#[test]
fn diff_does_not_follow_a_symlink_outside_the_workspace() {
    // A diff may report a path it cannot safely read as "missing", but it must
    // never follow a link out of the workspace and expose the target's bytes.
    let fixture = Fixture::new();
    let outside = fixture.dir.path().join("secret.txt");
    fs::write(&outside, "top secret\n").expect("outside file");
    std::os::unix::fs::symlink(&outside, fixture.workspace.join("escape.txt")).expect("symlink");

    let diff = fixture
        .service
        .diff(fixture.workspace(), "escape.txt", &DiffAgainst::Head)
        .expect("an escaping symlink is reported as missing, not an error");
    assert_eq!(diff.path, "escape.txt");
    assert!(
        diff.after.is_none(),
        "the bytes outside the workspace must not be read: {diff:?}"
    );
}

#[cfg(unix)]
#[test]
fn turn_changes_does_not_follow_a_symlink_out_of_the_workspace() {
    let fixture = Fixture::new();
    let thread = ThreadId::new("th_escape");
    let turn = TurnId::new("turn_escape");
    let snapshots = fixture.service.snapshots();
    // The turn announces a file that does not exist yet, so the snapshot
    // records its absence and the diff would treat everything as added.
    snapshots
        .capture(
            &fixture.workspace,
            &thread,
            &turn,
            &["escape.txt".to_owned()],
        )
        .expect("capture");

    // The path becomes a link to a file outside the workspace after capture.
    let outside = fixture.dir.path().join("secret.txt");
    fs::write(&outside, "top secret\n").expect("outside file");
    std::os::unix::fs::symlink(&outside, fixture.workspace.join("escape.txt")).expect("symlink");

    let changes = fixture
        .service
        .turn_changes(fixture.workspace(), &thread, &turn)
        .expect("turn changes");
    assert!(
        changes.files.is_empty(),
        "content outside the workspace must never be reported: {:?}",
        changes.files
    );
}

#[test]
fn listing_respects_gitignore_and_reports_statuses() {
    let fixture = Fixture::new();
    fs::write(fixture.workspace.join(".gitignore"), "ignored.txt\n").expect("gitignore");
    fixture.write("tracked.txt", "one\n");
    git_repo(&fixture);
    fixture.write("tracked.txt", "two\n");
    fixture.write("new.txt", "fresh\n");
    fixture.write("ignored.txt", "nope\n");

    let listing = fixture
        .service
        .list(fixture.workspace(), "")
        .expect("list root");
    let names: Vec<&str> = listing
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert!(names.contains(&"tracked.txt"), "{names:?}");
    assert!(names.contains(&"new.txt"), "{names:?}");
    assert!(!names.contains(&"ignored.txt"), "{names:?}");

    let tracked = listing
        .entries
        .iter()
        .find(|entry| entry.name == "tracked.txt")
        .expect("tracked entry");
    assert_eq!(
        tracked.git_status,
        Some(rein_protocol::GitFileStatus::Modified)
    );
    let new = listing
        .entries
        .iter()
        .find(|entry| entry.name == "new.txt")
        .expect("new entry");
    assert_eq!(
        new.git_status,
        Some(rein_protocol::GitFileStatus::Untracked)
    );
}

#[test]
fn binary_reads_refuse_with_a_hint_and_keep_an_etag() {
    let fixture = Fixture::new();
    fs::write(fixture.workspace.join("blob.bin"), [0u8, 159, 146, 150]).expect("binary");
    let file: FsFileContent = fixture
        .service
        .read(fixture.workspace(), "blob.bin")
        .expect("read");
    assert!(file.binary);
    assert!(file.content.is_none());
    assert!(file.etag.is_some());
    assert!(file.hint.expect("hint").contains("binary"));
}

#[test]
fn write_conflict_returns_current_content_instead_of_clobbering() {
    let fixture = Fixture::new();
    fixture.write("doc.md", "original\n");
    let opened = fixture
        .service
        .read(fixture.workspace(), "doc.md")
        .expect("read");
    let first = fixture
        .service
        .write(
            fixture.workspace(),
            "doc.md",
            "mine\n",
            opened.etag.as_deref(),
            Some("test"),
        )
        .expect("write");
    assert!(first.conflict.is_none());

    // Someone else saves between the client's read and its write.
    fs::write(fixture.workspace.join("doc.md"), "theirs\n").expect("theirs");
    let conflict = fixture
        .service
        .write(
            fixture.workspace(),
            "doc.md",
            "mine again\n",
            Some(first.etag.as_str()),
            Some("test"),
        )
        .expect("write");
    let conflict = conflict.conflict.expect("conflict payload");
    assert_eq!(conflict.current_content.as_deref(), Some("theirs\n"));
    assert_ne!(conflict.current_etag.as_deref(), Some(first.etag.as_str()));
    assert_eq!(
        fs::read_to_string(fixture.workspace.join("doc.md")).expect("file"),
        "theirs\n",
    );
}

#[test]
fn creates_deletes_and_restores_round_trip() {
    let fixture = Fixture::new();
    let entry = fixture
        .service
        .create(fixture.workspace(), "src/new.rs", FsCreateKind::File, None)
        .expect("create");
    assert_eq!(entry.path, "src/new.rs");
    let deleted = fixture
        .service
        .delete(fixture.workspace(), "src/new.rs", None, None)
        .expect("delete");
    assert!(!fixture.workspace.join("src/new.rs").exists());
    fixture
        .service
        .restore(fixture.workspace(), &deleted.trash_id, None)
        .expect("restore");
    assert!(fixture.workspace.join("src/new.rs").exists());

    let audit = fs::read_to_string(fixture.data.join("audit.jsonl")).expect("audit log");
    assert!(audit.contains("\"action\":\"delete\""), "{audit}");
    assert!(audit.contains("\"action\":\"restore\""), "{audit}");
}

/// Reads a file's etag the way the review panel learns it: from the daemon.
fn etag_of(fixture: &Fixture, rel: &str) -> String {
    fixture
        .service
        .read(fixture.workspace(), rel)
        .expect("read")
        .etag
        .expect("etag")
}

#[test]
fn a_delete_with_a_stale_etag_is_refused_and_keeps_the_file() {
    let fixture = Fixture::new();
    fixture.write("src/new.rs", "written by turn 1\n");
    let shown = etag_of(&fixture, "src/new.rs");
    // A later turn (or the person) edits the file after the review was shown.
    fixture.write("src/new.rs", "written by turn 1\nand edited later\n");

    let refused = fixture
        .service
        .delete(fixture.workspace(), "src/new.rs", Some(&shown), None)
        .expect_err("a stale etag must not delete");
    assert!(matches!(refused, FsError::Conflict(_)), "{refused:?}");
    assert_eq!(
        fs::read_to_string(fixture.workspace.join("src/new.rs")).expect("file"),
        "written by turn 1\nand edited later\n",
    );
    let audit = fs::read_to_string(fixture.data.join("audit.jsonl")).expect("audit log");
    assert!(audit.contains("\"action\":\"delete-conflict\""), "{audit}");
}

#[test]
fn a_delete_with_the_shown_etag_moves_the_file_to_the_trash() {
    let fixture = Fixture::new();
    fixture.write("src/new.rs", "written by the turn\n");
    let shown = etag_of(&fixture, "src/new.rs");
    let deleted = fixture
        .service
        .delete(fixture.workspace(), "src/new.rs", Some(&shown), None)
        .expect("the shown bytes may be deleted");
    assert!(!fixture.workspace.join("src/new.rs").exists());
    // Still reversible.
    fixture
        .service
        .restore(fixture.workspace(), &deleted.trash_id, None)
        .expect("restore");
    assert!(fixture.workspace.join("src/new.rs").exists());
}

#[test]
fn a_delete_with_an_etag_refuses_a_directory() {
    let fixture = Fixture::new();
    fixture.write("src/inner/a.rs", "a\n");
    let refused = fixture
        .service
        .delete(fixture.workspace(), "src/inner", Some("any"), None)
        .expect_err("a directory has no etag to match");
    assert!(matches!(refused, FsError::Conflict(_)), "{refused:?}");
    assert!(fixture.workspace.join("src/inner/a.rs").exists());
}

fn checkpoint(fixture: &Fixture, thread: &ThreadId, turn: &TurnId, ignored: &[String]) {
    git(&fixture.workspace, &["add", "-A"]);
    let output = Command::new("git")
        .current_dir(&fixture.workspace)
        .arg("write-tree")
        .output()
        .unwrap();
    assert!(output.status.success());
    fixture
        .service
        .snapshots()
        .record_checkpoint(
            &fixture.workspace,
            thread,
            turn,
            String::from_utf8_lossy(&output.stdout).trim(),
            ignored,
        )
        .unwrap();
}

#[test]
fn checkpoint_beats_mid_turn_absence_case_alias_and_ignored_paths() {
    let fixture = Fixture::new();
    fixture.write("foo.ts", "original");
    fixture.write(".gitignore", "ignored/\n");
    fixture.write("ignored/keep", "ignored");
    git_repo(&fixture);
    let thread = ThreadId::new("th_check");
    let turn = TurnId::new("turn_check");
    checkpoint(&fixture, &thread, &turn, &["ignored/".into()]);
    fs::rename(
        fixture.workspace.join("foo.ts"),
        fixture.workspace.join("aside"),
    )
    .unwrap();
    let store = fixture.service.snapshots();
    store
        .capture(
            &fixture.workspace,
            &thread,
            &turn,
            &["foo.ts".into(), "ignored/keep".into()],
        )
        .unwrap();
    fixture.write("foo.ts", "mid");
    store
        .capture(&fixture.workspace, &thread, &turn, &["Foo.ts".into()])
        .unwrap();
    fixture.write("Foo.ts", "after");
    fixture.write("ignored/keep", "changed");
    let changes = fixture
        .service
        .turn_changes(fixture.workspace(), &thread, &turn)
        .unwrap();
    assert!(
        changes
            .files
            .iter()
            .all(|f| f.baseline != Some(DiffBaseline::Absent))
    );
    let diff = fixture
        .service
        .diff(
            fixture.workspace(),
            "foo.ts",
            &DiffAgainst::AgentTurn {
                thread_id: thread,
                turn_id: turn,
            },
        )
        .unwrap();
    assert_eq!(diff.before.as_deref(), Some("original"));
    assert_eq!(
        changes
            .files
            .iter()
            .find(|f| f.path == "ignored/keep")
            .unwrap()
            .baseline,
        Some(DiffBaseline::Unavailable)
    );
}

#[test]
fn no_checkpoint_or_failed_resolution_never_proves_creation() {
    let fixture = Fixture::new();
    fixture.write("file", "bytes");
    git_repo(&fixture);
    let thread = ThreadId::new("th_legacy");
    let turn = TurnId::new("turn_legacy");
    let store = fixture.service.snapshots();
    store
        .capture(&fixture.workspace, &thread, &turn, &["new".into()])
        .unwrap();
    fixture.write("new", "bytes");
    assert_eq!(
        store.turn_changes(&fixture.workspace, &thread, &turn).files[0].baseline,
        Some(DiffBaseline::Unavailable)
    );
    let turn = TurnId::new("turn_error");
    checkpoint(&fixture, &thread, &turn, &[]);
    store
        .capture(&fixture.workspace, &thread, &turn, &["file/child".into()])
        .unwrap();
    fs::rename(
        fixture.workspace.join("file"),
        fixture.workspace.join("elsewhere"),
    )
    .unwrap();
    fixture.write("file/child", "keep");
    assert_eq!(
        store.turn_changes(&fixture.workspace, &thread, &turn).files[0].baseline,
        Some(DiffBaseline::Unavailable)
    );
}

#[test]
fn checkpoint_root_is_canonical_even_for_a_project_alias() {
    let fixture = Fixture::new();
    fixture.write("tracked", "original");
    git_repo(&fixture);
    let thread = ThreadId::new("th_alias");
    let turn = TurnId::new("turn_alias");
    checkpoint(&fixture, &thread, &turn, &[]);
    #[cfg(unix)]
    let root = {
        let link = fixture.dir.path().join("alias");
        std::os::unix::fs::symlink(&fixture.workspace, &link).unwrap();
        link
    };
    #[cfg(windows)]
    let root = PathBuf::from(fixture.workspace().trim_start_matches(r"\\?\"));
    let store = fixture.service.snapshots();
    store
        .capture(&root, &thread, &turn, &["tracked".into()])
        .unwrap();
    fixture.write("tracked", "edited");
    assert_eq!(
        store.turn_changes(&root, &thread, &turn).files[0].baseline,
        Some(DiffBaseline::Present)
    );
}

/// Two turns of one thread: turn 1 creates `foo.ts` (never committed), turn 2
/// edits it. Returns the thread and both turn ids.
fn two_turn_fixture(fixture: &Fixture) -> (ThreadId, TurnId, TurnId) {
    fixture.write("README.md", "committed\n");
    git_repo(fixture);
    let thread = ThreadId::new("th_two_turns");
    let first = TurnId::new("turn_1");
    let second = TurnId::new("turn_2");
    let snapshots = fixture.service.snapshots();
    checkpoint(fixture, &thread, &first, &[]);
    snapshots
        .capture(&fixture.workspace, &thread, &first, &["foo.ts".to_owned()])
        .expect("capture turn 1");
    fixture.write("foo.ts", "turn 1\n");
    checkpoint(fixture, &thread, &second, &[]);
    snapshots
        .capture(&fixture.workspace, &thread, &second, &["foo.ts".to_owned()])
        .expect("capture turn 2");
    fixture.write("foo.ts", "turn 1\nturn 2\n");
    (thread, first, second)
}

#[test]
fn reverting_turn_two_restores_turn_ones_file_not_nothing() {
    // The revert source is the turn: the state before turn 2 has turn 1's
    // file in it. HEAD has no such file, which is why a revert must never
    // compute its target from the "vs HEAD" view (it would delete the file).
    let fixture = Fixture::new();
    let (thread, _first, second) = two_turn_fixture(&fixture);

    let changes = fixture
        .service
        .turn_changes(fixture.workspace(), &thread, &second)
        .expect("turn 2 changes");
    let file = changes
        .files
        .iter()
        .find(|file| file.path == "foo.ts")
        .expect("foo.ts in turn 2");
    assert!(file.before_etag.is_some(), "turn 2 did not create foo.ts");
    let turn = fixture
        .service
        .diff(
            fixture.workspace(),
            "foo.ts",
            &DiffAgainst::AgentTurn {
                thread_id: thread.clone(),
                turn_id: second.clone(),
            },
        )
        .expect("turn diff");
    assert_eq!(turn.before.as_deref(), Some("turn 1\n"));
    let head = fixture
        .service
        .diff(fixture.workspace(), "foo.ts", &DiffAgainst::Head)
        .expect("head diff");
    assert_eq!(head.before, None, "HEAD has never seen foo.ts");

    // The revert the panel sends: the pre-turn bytes over the shown etag.
    let written = fixture
        .service
        .write(
            fixture.workspace(),
            "foo.ts",
            turn.before.as_deref().expect("pre-turn text"),
            file.after_etag.as_deref(),
            None,
        )
        .expect("revert turn 2");
    assert!(written.conflict.is_none(), "{written:?}");
    assert_eq!(
        fs::read_to_string(fixture.workspace.join("foo.ts")).expect("file"),
        "turn 1\n",
    );
}

#[test]
fn reverting_turn_one_deletes_only_the_bytes_it_was_shown() {
    let fixture = Fixture::new();
    let (thread, first, _second) = two_turn_fixture(&fixture);
    let changes = fixture
        .service
        .turn_changes(fixture.workspace(), &thread, &first)
        .expect("turn 1 changes");
    let file = changes
        .files
        .iter()
        .find(|file| file.path == "foo.ts")
        .expect("foo.ts in turn 1");
    assert!(file.before_etag.is_none(), "turn 1 created foo.ts");
    let shown = file.after_etag.clone().expect("foo.ts exists");

    // Someone edits it after the review loaded: the delete is refused.
    fixture.write("foo.ts", "turn 1\nturn 2\nmine\n");
    let refused = fixture
        .service
        .delete(fixture.workspace(), "foo.ts", Some(&shown), None)
        .expect_err("changed since it was shown");
    assert!(matches!(refused, FsError::Conflict(_)), "{refused:?}");
    assert!(fixture.workspace.join("foo.ts").exists());

    // Reloaded, the review shows the new bytes, and deleting those works.
    let reloaded = fixture
        .service
        .turn_changes(fixture.workspace(), &thread, &first)
        .expect("reload");
    let current = reloaded.files[0].after_etag.clone().expect("etag");
    fixture
        .service
        .delete(fixture.workspace(), "foo.ts", Some(&current), None)
        .expect("delete what was shown");
    assert!(!fixture.workspace.join("foo.ts").exists());
}

/// More than the snapshot store keeps (8 MiB) and more than `fs_read`
/// hashes (2 MiB), so neither side can learn its etag the cheap way.
fn oversized_text() -> String {
    "0123456789abcdef\n".repeat(9 * 1024 * 1024 / 17 + 1)
}

#[test]
fn a_turn_list_only_calls_a_recorded_absence_a_creation() {
    // An existing file too large to snapshot has a null `before_etag` just
    // like a file the turn created. Only `baseline` tells them apart, and a
    // revert deletes only on `absent`.
    let fixture = Fixture::new();
    let big = oversized_text();
    fixture.write("data/big.txt", &big);
    let thread = ThreadId::new("th_oversized");
    let turn = TurnId::new("turn_1");
    git_repo(&fixture);
    checkpoint(&fixture, &thread, &turn, &[]);
    fixture
        .service
        .snapshots()
        .capture(
            &fixture.workspace,
            &thread,
            &turn,
            &["data/big.txt".to_owned(), "src/new.rs".to_owned()],
        )
        .expect("capture");
    // The turn creates one file and appends to the big one.
    fixture.write("src/new.rs", "created\n");
    fixture.write("data/big.txt", &format!("{big}one more\n"));

    let changes = fixture
        .service
        .turn_changes(fixture.workspace(), &thread, &turn)
        .expect("changes");
    let big_file = changes
        .files
        .iter()
        .find(|file| file.path == "data/big.txt")
        .expect("big file listed");
    assert_eq!(big_file.before_etag, None, "too large to snapshot");
    assert_eq!(big_file.baseline, Some(DiffBaseline::Unavailable));
    let created = changes
        .files
        .iter()
        .find(|file| file.path == "src/new.rs")
        .expect("new file listed");
    assert_eq!(created.before_etag, None);
    assert_eq!(created.baseline, Some(DiffBaseline::Absent));
}

#[test]
fn a_guarded_delete_checks_a_file_too_large_to_read() {
    // `fs_read` gives no etag above 2 MiB; the daemon's own check still
    // hashes the whole file (streamed), so a stale etag is refused and the
    // shown one deletes.
    let fixture = Fixture::new();
    let big = oversized_text();
    fixture.write("gen/out.txt", &big);
    let read = fixture
        .service
        .read(fixture.workspace(), "gen/out.txt")
        .expect("read");
    assert_eq!(read.etag, None, "fs_read cannot hash a file this large");
    let shown = blake3::hash(big.as_bytes()).to_hex().to_string();

    fixture.write("gen/out.txt", &format!("{big}edited\n"));
    let refused = fixture
        .service
        .delete(fixture.workspace(), "gen/out.txt", Some(&shown), None)
        .expect_err("changed since shown");
    assert!(matches!(refused, FsError::Conflict(_)), "{refused:?}");
    assert!(fixture.workspace.join("gen/out.txt").exists());

    fixture.write("gen/out.txt", &big);
    fixture
        .service
        .delete(fixture.workspace(), "gen/out.txt", Some(&shown), None)
        .expect("the shown bytes delete");
    assert!(!fixture.workspace.join("gen/out.txt").exists());
}

#[cfg(unix)]
#[test]
fn a_guarded_delete_never_follows_a_link_to_the_file_behind_it() {
    let fixture = Fixture::new();
    fixture.write("keep.txt", "the person's file\n");
    fixture.write("real/inner.txt", "inside a linked folder\n");
    // A turn creates a link to an existing file, and a linked folder.
    std::os::unix::fs::symlink(
        fixture.workspace.join("keep.txt"),
        fixture.workspace.join("link.txt"),
    )
    .expect("file link");
    std::os::unix::fs::symlink(
        fixture.workspace.join("real"),
        fixture.workspace.join("alias"),
    )
    .expect("folder link");
    // The list and a read hash the target, so the shown etag matches it.
    let shown = etag_of(&fixture, "link.txt");
    let refused = fixture
        .service
        .delete(fixture.workspace(), "link.txt", Some(&shown), None)
        .expect_err("a link is refused");
    assert!(matches!(refused, FsError::Conflict(_)), "{refused:?}");
    assert_eq!(
        fs::read_to_string(fixture.workspace.join("keep.txt")).expect("target survives"),
        "the person's file\n",
    );
    assert!(
        fixture
            .workspace
            .join("link.txt")
            .symlink_metadata()
            .is_ok()
    );

    let shown = etag_of(&fixture, "alias/inner.txt");
    let refused = fixture
        .service
        .delete(fixture.workspace(), "alias/inner.txt", Some(&shown), None)
        .expect_err("a path through a linked folder is refused");
    assert!(matches!(refused, FsError::Conflict(_)), "{refused:?}");
    assert!(fixture.workspace.join("real/inner.txt").exists());
    let audit = fs::read_to_string(fixture.data.join("audit.jsonl")).expect("audit log");
    assert!(audit.contains("symlink"), "{audit}");
}

#[test]
fn diff_against_head_shows_both_sides() {
    let fixture = Fixture::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    git_repo(&fixture);
    fixture.write("src/main.rs", "fn main() {\n    println!(\"hi\");\n}\n");

    let diff = fixture
        .service
        .diff(fixture.workspace(), "src/main.rs", &DiffAgainst::Head)
        .expect("diff");
    assert_eq!(diff.label, "HEAD");
    assert_eq!(diff.before.as_deref(), Some("fn main() {}\n"));
    assert_eq!(
        diff.after.as_deref(),
        Some("fn main() {\n    println!(\"hi\");\n}\n")
    );
    assert!(diff.note.is_none());
}

#[test]
fn a_deleted_file_diffs_against_head_as_a_deletion() {
    // I4: the diff resolved the target with `Existing`, so a file the IDE was
    // asked to show after deletion failed instead of showing the deletion.
    let fixture = Fixture::new();
    fixture.write("src/gone.rs", "fn gone() {}\n");
    git_repo(&fixture);
    // Remove the parent too, so resolution must walk to an existing ancestor.
    fs::remove_dir_all(fixture.workspace.join("src")).expect("delete");

    let diff = fixture
        .service
        .diff(fixture.workspace(), "src/gone.rs", &DiffAgainst::Head)
        .expect("a deleted file must still diff");
    assert_eq!(diff.path, "src/gone.rs");
    assert_eq!(diff.before.as_deref(), Some("fn gone() {}\n"));
    assert!(
        diff.after.is_none(),
        "a deleted file has no current side: {diff:?}"
    );
    assert!(!diff.binary);
}

#[cfg(unix)]
#[test]
fn diff_refuses_a_dangling_symlink_leaf() {
    // A leaf that is itself a dangling symlink is not followed: the diff
    // reports the path as missing, so a deletion still renders.
    let fixture = Fixture::new();
    let outside = fixture.dir.path().join("not-yet.txt");
    std::os::unix::fs::symlink(&outside, fixture.workspace.join("trap.txt")).expect("symlink");

    let diff = fixture
        .service
        .diff(fixture.workspace(), "trap.txt", &DiffAgainst::Head)
        .expect("a dangling symlink is reported as missing, not an error");
    assert_eq!(diff.path, "trap.txt");
    assert!(
        diff.after.is_none(),
        "a dangling link has no readable current side: {diff:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_tracked_symlink_whose_target_was_deleted_diffs_as_a_deletion() {
    // A tracked link keeps its HEAD blob (the link target text) after the
    // target is deleted. Diffing the link must not error just because the
    // link is now dangling.
    let fixture = Fixture::new();
    fixture.write("target.txt", "content\n");
    std::os::unix::fs::symlink("target.txt", fixture.workspace.join("link.txt")).expect("symlink");
    git_repo(&fixture);
    fs::remove_file(fixture.workspace.join("target.txt")).expect("delete the target");

    let diff = fixture
        .service
        .diff(fixture.workspace(), "link.txt", &DiffAgainst::Head)
        .expect("a dangling tracked symlink must still diff");
    assert_eq!(diff.path, "link.txt");
    assert_eq!(diff.before.as_deref(), Some("target.txt"));
    assert!(
        diff.after.is_none(),
        "the link's target is gone, so there is no current side: {diff:?}"
    );
}

#[test]
fn diff_against_an_agent_turn_uses_the_pre_turn_snapshot() {
    let fixture = Fixture::new();
    fixture.write("notes.txt", "before the turn\n");
    let thread = ThreadId::new("th_test");
    let turn = TurnId::new("turn_test");
    let snapshots = fixture.service.snapshots();
    snapshots
        .capture(
            &fixture.workspace,
            &thread,
            &turn,
            &["notes.txt".to_owned()],
        )
        .expect("capture");

    fixture.write("notes.txt", "before the turn\nafter the turn\n");
    let against = DiffAgainst::AgentTurn {
        thread_id: thread.clone(),
        turn_id: turn.clone(),
    };
    let diff = fixture
        .service
        .diff(fixture.workspace(), "notes.txt", &against)
        .expect("diff");
    assert_eq!(diff.before.as_deref(), Some("before the turn\n"));
    assert_eq!(
        diff.after.as_deref(),
        Some("before the turn\nafter the turn\n")
    );

    let changes = fixture
        .service
        .turn_changes(fixture.workspace(), &thread, &turn)
        .expect("turn changes");
    assert_eq!(changes.files.len(), 1);
    assert_eq!(changes.files[0].path, "notes.txt");
    assert_eq!(changes.files[0].added, 1);
    assert_eq!(changes.files[0].removed, 0);
}

#[test]
fn a_file_the_turn_created_diffs_from_nothing() {
    let fixture = Fixture::new();
    let thread = ThreadId::new("th_new");
    let turn = TurnId::new("turn_new");
    let snapshots = fixture.service.snapshots();
    snapshots
        .capture(&fixture.workspace, &thread, &turn, &["new.txt".to_owned()])
        .expect("capture");
    fixture.write("new.txt", "written by the turn\n");

    let diff = fixture
        .service
        .diff(
            fixture.workspace(),
            "new.txt",
            &DiffAgainst::AgentTurn {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
            },
        )
        .expect("diff");
    assert!(
        diff.before.is_none(),
        "a new file has no pre-turn text, so revert can delete it"
    );
    assert_eq!(diff.after.as_deref(), Some("written by the turn\n"));
    assert!(diff.note.is_some());
}

#[test]
fn a_file_deleted_after_the_pre_turn_snapshot_diffs_as_a_deletion() {
    let fixture = Fixture::new();
    fixture.write("notes.txt", "before the turn\n");
    let thread = ThreadId::new("th_deleted");
    let turn = TurnId::new("turn_deleted");
    let snapshots = fixture.service.snapshots();
    snapshots
        .capture(
            &fixture.workspace,
            &thread,
            &turn,
            &["notes.txt".to_owned()],
        )
        .expect("capture");
    fs::remove_file(fixture.workspace.join("notes.txt")).expect("delete");

    let diff = fixture
        .service
        .diff(
            fixture.workspace(),
            "notes.txt",
            &DiffAgainst::AgentTurn {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
            },
        )
        .expect("a deletion must diff against the snapshot");
    assert_eq!(diff.before.as_deref(), Some("before the turn\n"));
    assert!(
        diff.after.is_none(),
        "a deleted file has no current side: {diff:?}"
    );

    let changes = fixture
        .service
        .turn_changes(fixture.workspace(), &thread, &turn)
        .expect("turn changes");
    assert_eq!(changes.files.len(), 1);
    assert_eq!(changes.files[0].path, "notes.txt");
}

#[tokio::test(flavor = "multi_thread")]
async fn search_streams_matches_and_finishes() {
    let fixture = Fixture::new();
    fixture.write("src/a.ts", "const needle = 1;\n");
    fixture.write("src/b.ts", "nothing here\n");
    fixture.write("README.md", "a needle in prose\n");

    let (search_id, mut rx) = fixture
        .service
        .search(
            fixture.workspace(),
            "needle",
            false,
            false,
            Some("*.ts"),
            None,
        )
        .expect("search");
    assert!(search_id.starts_with("search-"));

    let mut paths = Vec::new();
    let mut done = false;
    while let Some(batch) = rx.recv().await {
        for hit in batch.results {
            paths.push(hit.path);
        }
        if batch.done {
            done = true;
            break;
        }
    }
    assert!(done, "search never finished");
    assert_eq!(paths, vec!["src/a.ts".to_owned()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn watcher_reports_a_change_once_a_watch_exists() {
    let fixture = Fixture::new();
    fixture.write("watched.txt", "before\n");
    let mut changes = fixture.service.subscribe();
    // The watcher runs while the lease is held.
    let _watch = fixture
        .service
        .watch(fixture.workspace())
        .expect("watch workspace");

    // Give inotify a moment to attach before the write that should be seen.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    fixture.write("watched.txt", "after\n");

    let change = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let change = changes.recv().await.expect("broadcast");
            if change.path == "watched.txt" {
                return change;
            }
        }
    })
    .await
    .expect("watcher event within timeout");
    assert_eq!(change.change, rein_protocol::FsChangeKind::Modified);
}

#[cfg(unix)]
#[test]
fn create_refuses_a_dangling_symlink_leaf_that_points_outside() {
    let fixture = Fixture::new();
    let outside = fixture.dir.path().join("not-yet.txt");
    std::os::unix::fs::symlink(&outside, fixture.workspace.join("trap.txt")).expect("symlink");

    let error = fixture
        .service
        .create(
            fixture.workspace(),
            "trap.txt",
            FsCreateKind::File,
            Some("test"),
        )
        .expect_err("dangling symlink must not be followed");
    assert!(matches!(error, FsError::Forbidden(_)), "got {error:?}");
    assert!(
        !outside.exists(),
        "nothing may be created outside the workspace"
    );

    let error = fixture
        .service
        .write(fixture.workspace(), "trap.txt", "pwned", None, Some("test"))
        .expect_err("write through a dangling link must fail");
    assert!(matches!(error, FsError::Forbidden(_)), "got {error:?}");
    assert!(!outside.exists());
}

#[test]
fn saving_a_file_deleted_mid_edit_reports_a_conflict_instead_of_recreating_it() {
    let fixture = Fixture::new();
    fixture.write("gone.md", "original\n");
    let opened = fixture
        .service
        .read(fixture.workspace(), "gone.md")
        .expect("read");
    fs::remove_file(fixture.workspace.join("gone.md")).expect("delete");

    let result = fixture
        .service
        .write(
            fixture.workspace(),
            "gone.md",
            "mine\n",
            opened.etag.as_deref(),
            Some("test"),
        )
        .expect("write");
    let conflict = result.conflict.expect("deleted file must conflict");
    assert_eq!(conflict.current_etag, None);
    assert_eq!(conflict.current_content, None);
    assert_eq!(conflict.expected_etag, opened.etag);
    assert!(
        !fixture.workspace.join("gone.md").exists(),
        "the file must stay deleted"
    );

    // Keep-mine retries as a create (no base etag) and succeeds.
    let retry = fixture
        .service
        .write(fixture.workspace(), "gone.md", "mine\n", None, Some("test"))
        .expect("retry");
    assert!(retry.conflict.is_none());
}

#[test]
fn daemon_rechecks_the_checkpoint_on_revert_writes_and_deletes() {
    let fixture = Fixture::new();
    let (thread, first, second) = two_turn_fixture(&fixture);
    let created = DiffAgainst::AgentTurn {
        thread_id: thread.clone(),
        turn_id: first,
    };
    let edited = DiffAgainst::AgentTurn {
        thread_id: thread,
        turn_id: second,
    };
    let path = "foo.ts";
    let shown = etag_of(&fixture, path);
    let service = &fixture.service;
    assert!(
        service
            .delete_checked(fixture.workspace(), path, Some(&shown), None, Some(&edited))
            .is_err()
    );
    assert!(
        service
            .write_checked(
                fixture.workspace(),
                path,
                "wrong",
                Some(&shown),
                None,
                Some(&edited)
            )
            .is_err()
    );
    service
        .write_checked(
            fixture.workspace(),
            path,
            "turn 1\n",
            Some(&shown),
            None,
            Some(&edited),
        )
        .unwrap();
    let current = etag_of(&fixture, path);
    service
        .delete_checked(
            fixture.workspace(),
            path,
            Some(&current),
            None,
            Some(&created),
        )
        .unwrap();
    service
        .write_checked(
            fixture.workspace(),
            path,
            "turn 1\n",
            None,
            None,
            Some(&edited),
        )
        .unwrap();
    assert_eq!(etag_of(&fixture, path), current);
}

#[test]
fn revert_writes_refuse_linked_files_folders_and_junctions() {
    let fixture = Fixture::new();
    fixture.write("keep", "untouched");
    fixture.write("real/file", "untouched");
    let root = &fixture.workspace;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("keep"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("folder")).unwrap();
    }
    #[cfg(windows)]
    {
        assert!(
            Command::new("cmd")
                .current_dir(root)
                .args(["/C", "mklink", "/J", "folder", "real"])
                .status()
                .unwrap()
                .success()
        );
        // File symlinks need Developer Mode or elevation. A junction does not.
        let _ = std::os::windows::fs::symlink_file(root.join("keep"), root.join("link"));
    }
    let against = DiffAgainst::AgentTurn {
        thread_id: ThreadId::new("th"),
        turn_id: TurnId::new("turn"),
    };
    for path in ["link", "folder/file", "folder/new"] {
        if path == "link" && !root.join(path).exists() {
            continue;
        }
        let error = fixture
            .service
            .write_checked(
                fixture.workspace(),
                path,
                "old",
                Some(&etag_of(&fixture, "keep")),
                None,
                Some(&against),
            )
            .unwrap_err();
        assert!(error.to_string().contains("is a link"), "{error}");
    }
    assert_eq!(fs::read(root.join("keep")).unwrap(), b"untouched");
    assert_eq!(fs::read(root.join("real/file")).unwrap(), b"untouched");
    assert!(!root.join("real/new").exists());
}

#[test]
fn losing_checkpoint_proof_invalidates_a_previously_listed_delete() {
    let fixture = Fixture::new();
    let (thread, first, _) = two_turn_fixture(&fixture);
    let store = fixture.service.snapshots();
    let changes = store.turn_changes(&fixture.workspace, &thread, &first);
    let file = &changes.files[0];
    assert_eq!(file.baseline, Some(DiffBaseline::Absent));
    let manifest = fixture
        .data
        .join("snapshots")
        .join(thread.as_str())
        .join(first.as_str())
        .join("manifest.json");
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    let against = DiffAgainst::AgentTurn {
        thread_id: thread.clone(),
        turn_id: first.clone(),
    };
    for key in [
        "checkpoint_prefix",
        "ignored",
        "checkpoint",
        "checkpoint_complete",
        "authoritative",
    ] {
        let mut legacy = original.clone();
        let fields = if key == "authoritative" {
            &mut legacy["files"]["foo.ts"]
        } else {
            &mut legacy
        };
        assert!(fields.as_object_mut().unwrap().remove(key).is_some());
        fs::write(&manifest, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert_eq!(
            store
                .turn_changes(&fixture.workspace, &thread, &first)
                .files[0]
                .baseline,
            Some(DiffBaseline::Unavailable)
        );
        fixture
            .service
            .delete_checked(
                fixture.workspace(),
                "foo.ts",
                file.after_etag.as_deref(),
                None,
                Some(&against),
            )
            .expect_err("stale absence proof");
        assert!(fixture.workspace.join("foo.ts").is_file());
    }
}

#[test]
fn a_single_case_alias_of_a_checkpoint_file_cannot_prove_absence() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "original");
    git_repo(&fixture);
    let thread = ThreadId::new("th_case");
    let turn = TurnId::new("turn_case");
    checkpoint(&fixture, &thread, &turn, &[]);
    let store = fixture.service.snapshots();
    store
        .capture(&fixture.workspace, &thread, &turn, &["A.txt".into()])
        .unwrap();
    fixture.write("A.txt", "edited");
    assert_eq!(
        store.turn_changes(&fixture.workspace, &thread, &turn).files[0].baseline,
        Some(DiffBaseline::Unavailable)
    );
}

/// Backdates a file so it predates a turn opened afterwards.
fn backdate(fixture: &Fixture, rel: &str) {
    fs::File::options()
        .write(true)
        .open(fixture.workspace.join(rel))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60))
        .unwrap();
}

#[test]
fn without_a_checkpoint_revert_writes_back_a_pre_turn_observation_but_never_deletes() {
    // The default setup: no Labs file rewind, no linked worktree, so no
    // checkpoint. The turn is opened at dispatch, then tools name files.
    let fixture = Fixture::new();
    fixture.write("edited.ts", "before\n");
    fixture.write("late.ts", "untouched\n");
    backdate(&fixture, "edited.ts");
    let thread = ThreadId::new("th_default");
    let turn = TurnId::new("turn_default");
    let store = fixture.service.snapshots();
    store.open_turn(&fixture.workspace, &thread, &turn).unwrap();
    // A shell step rewrites late.ts before any tool names it: its first
    // observation postdates the turn's start, so it holds mid-turn bytes.
    fixture.write("late.ts", "mid-turn\n");
    store
        .capture(
            &fixture.workspace,
            &thread,
            &turn,
            &["edited.ts".into(), "late.ts".into(), "created.ts".into()],
        )
        .unwrap();
    fixture.write("edited.ts", "after\n");
    fixture.write("late.ts", "after\n");
    fixture.write("created.ts", "new\n");

    let changes = fixture
        .service
        .turn_changes(fixture.workspace(), &thread, &turn)
        .unwrap();
    let baseline = |path: &str| {
        changes
            .files
            .iter()
            .find(|file| file.path == path)
            .unwrap()
            .baseline
    };
    assert_eq!(baseline("edited.ts"), Some(DiffBaseline::Present));
    assert_eq!(baseline("late.ts"), Some(DiffBaseline::Unavailable));
    assert_eq!(baseline("created.ts"), Some(DiffBaseline::Unavailable));
    let against = DiffAgainst::AgentTurn {
        thread_id: thread.clone(),
        turn_id: turn.clone(),
    };
    let diff = fixture
        .service
        .diff(fixture.workspace(), "edited.ts", &against)
        .unwrap();
    assert_eq!(diff.before.as_deref(), Some("before\n"));
    assert_eq!(diff.baseline, Some(DiffBaseline::Present));

    let service = &fixture.service;
    // A stale etag is a conflict and leaves the file alone.
    let stale = service
        .write_checked(
            fixture.workspace(),
            "edited.ts",
            "before\n",
            Some("stale"),
            None,
            Some(&against),
        )
        .unwrap_err();
    assert!(matches!(stale, FsError::Conflict(_)), "{stale:?}");
    // Only the text the diff shows can be written back.
    let shown = etag_of(&fixture, "edited.ts");
    assert!(
        service
            .write_checked(
                fixture.workspace(),
                "edited.ts",
                "other\n",
                Some(&shown),
                None,
                Some(&against),
            )
            .is_err()
    );
    service
        .write_checked(
            fixture.workspace(),
            "edited.ts",
            "before\n",
            Some(&shown),
            None,
            Some(&against),
        )
        .unwrap();
    assert_eq!(
        fs::read_to_string(fixture.workspace.join("edited.ts")).unwrap(),
        "before\n"
    );

    // A first observation made after the turn changed the file is not
    // writable, even with its own bytes.
    let late = etag_of(&fixture, "late.ts");
    assert!(matches!(
        service.write_checked(
            fixture.workspace(),
            "late.ts",
            "mid-turn\n",
            Some(&late),
            None,
            Some(&against),
        ),
        Err(FsError::Conflict(_))
    ));
    assert_eq!(
        fs::read_to_string(fixture.workspace.join("late.ts")).unwrap(),
        "after\n"
    );

    // Without a checkpoint nothing proves the turn created a file.
    let created = etag_of(&fixture, "created.ts");
    assert!(matches!(
        service.delete_checked(
            fixture.workspace(),
            "created.ts",
            Some(&created),
            None,
            Some(&against),
        ),
        Err(FsError::Conflict(_))
    ));
    assert!(fixture.workspace.join("created.ts").exists());
}

#[test]
fn a_manifest_the_first_observation_opened_proves_nothing_about_the_turn() {
    // An older daemon, or a provider-started turn, has no dispatch marker:
    // the manifest's time is the first tool call's, which may be mid-turn.
    let fixture = Fixture::new();
    fixture.write("edited.ts", "before\n");
    backdate(&fixture, "edited.ts");
    let thread = ThreadId::new("th_unopened");
    let turn = TurnId::new("turn_unopened");
    let store = fixture.service.snapshots();
    store
        .capture(&fixture.workspace, &thread, &turn, &["edited.ts".into()])
        .unwrap();
    fixture.write("edited.ts", "after\n");
    assert_eq!(
        store.turn_changes(&fixture.workspace, &thread, &turn).files[0].baseline,
        Some(DiffBaseline::Unavailable)
    );
    let shown = etag_of(&fixture, "edited.ts");
    assert!(
        fixture
            .service
            .write_checked(
                fixture.workspace(),
                "edited.ts",
                "before\n",
                Some(&shown),
                None,
                Some(&DiffAgainst::AgentTurn {
                    thread_id: thread,
                    turn_id: turn,
                }),
            )
            .is_err()
    );
}

#[test]
fn restoring_a_deleted_file_that_has_reappeared_is_a_conflict() {
    let fixture = Fixture::new();
    fixture.write("gone.ts", "before\n");
    backdate(&fixture, "gone.ts");
    let thread = ThreadId::new("th_reappear");
    let turn = TurnId::new("turn_reappear");
    let store = fixture.service.snapshots();
    store.open_turn(&fixture.workspace, &thread, &turn).unwrap();
    store
        .capture(&fixture.workspace, &thread, &turn, &["gone.ts".into()])
        .unwrap();
    fs::remove_file(fixture.workspace.join("gone.ts")).unwrap();
    let changes = fixture
        .service
        .turn_changes(fixture.workspace(), &thread, &turn)
        .unwrap();
    assert_eq!(changes.files[0].after_etag, None);
    assert_eq!(changes.files[0].baseline, Some(DiffBaseline::Present));
    // Something else creates the path after the list was shown.
    fixture.write("gone.ts", "someone else's\n");
    let error = fixture
        .service
        .write_checked(
            fixture.workspace(),
            "gone.ts",
            "before\n",
            None,
            None,
            Some(&DiffAgainst::AgentTurn {
                thread_id: thread,
                turn_id: turn,
            }),
        )
        .unwrap_err();
    assert!(
        matches!(&error, FsError::Conflict(message) if message.contains("changed")),
        "{error:?}"
    );
    assert_eq!(
        fs::read_to_string(fixture.workspace.join("gone.ts")).unwrap(),
        "someone else's\n"
    );
}
