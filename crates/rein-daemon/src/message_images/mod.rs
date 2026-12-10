//! Images an agent shows in a thread by path (ADR-129).
//!
//! An agent writes `![shot](/tmp/shot.png)` or `![shot](C:\Users\me\shot.png)`
//! in its reply. The client asks this daemon, the one that ran the agent, to
//! copy that file into the blob store, then fetches it like any attachment.
//! The bytes therefore reach the desktop, the phone and the web app over the
//! same frames, the relay included, and the copy outlives the agent's
//! temporary file.
//!
//! The daemon serves a path only when one of the thread's assistant messages
//! names it, only a regular file (a final symlink must point at a file the
//! thread also names), only the image formats below with matching bytes, and
//! only up to [`MAX_MESSAGE_IMAGE_BYTES`]. The path may be outside the
//! workspace: agents save screenshots to `%TEMP%` or `/tmp`. The "named by the
//! agent in this thread" rule is what allows that.

pub mod paths;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use rein_protocol::{
    Event, Item, MessageImage, MessageImageUnavailable, MessageRole, ProtoError, ProtoErrorCode,
    ThreadId,
};

use crate::blobs::BlobStore;
use crate::threads::ThreadManager;

/// The largest image shown inline.
///
/// A phone screenshot is a few MiB and a 4K PNG about 10. Twenty leaves room
/// for those while keeping one decoded image well inside a phone webview's
/// memory, and the transfer under a minute on a slow relay link.
pub const MAX_MESSAGE_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// Threads whose referenced paths are kept in memory, newest first out last.
const CACHED_THREADS: usize = 32;

/// What the agent's messages of one thread name, read up to `next_seq`.
#[derive(Default)]
struct Named {
    next_seq: u64,
    keys: HashSet<String>,
}

/// Resolves the images agents show by path.
pub struct MessageImages {
    manager: Arc<ThreadManager>,
    blobs: Arc<BlobStore>,
    named: Mutex<(HashMap<ThreadId, Named>, Vec<ThreadId>)>,
}

impl std::fmt::Debug for MessageImages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageImages").finish_non_exhaustive()
    }
}

/// What a look at the file found.
#[derive(Debug)]
enum Inspection {
    /// A regular image: its bytes, sniffed media type and mtime.
    Image {
        bytes: Vec<u8>,
        mime: &'static str,
        mtime_ns: i64,
    },
    /// The same size and mtime as the copy already kept.
    Unchanged,
    /// Nothing at the path.
    Missing,
    /// There, but not something to show.
    Unavailable(MessageImageUnavailable),
    /// A symlink to a file no message names.
    Refused,
}

impl MessageImages {
    /// Wires the resolver to the thread journal and the blob store.
    pub fn new(manager: Arc<ThreadManager>, blobs: Arc<BlobStore>) -> Self {
        Self {
            manager,
            blobs,
            named: Mutex::new((HashMap::new(), Vec::new())),
        }
    }

    /// Answers `ResolveMessageImage`.
    pub async fn resolve(
        &self,
        thread_id: &ThreadId,
        raw: &str,
    ) -> Result<MessageImage, ProtoError> {
        let (workspace, named) = self.named_paths(thread_id).await?;
        let target = paths::local_target(raw, Some(&workspace)).ok_or_else(|| {
            ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "that is not a local file path",
                "Only a path an agent wrote in this thread can be shown",
            )
        })?;
        let key = paths::path_key(&target.path);
        if !named.contains(&key) {
            return Err(not_named());
        }
        let name = paths::file_name(&target.path);
        let kept = self
            .blobs
            .message_image(thread_id, &key)
            .await
            .map_err(|error| error.into_proto())?;
        let known = kept.as_ref().map(|(_, size, mtime)| (*size, *mtime));
        let path = target.path.clone();
        let inspection = tokio::task::spawn_blocking(move || inspect(&path, &named, known))
            .await
            .map_err(|error| ProtoError::plain(ProtoErrorCode::Internal, error.to_string()))?;
        match inspection {
            Inspection::Refused => Err(not_named()),
            Inspection::Unchanged => match kept {
                Some((blob, _, _)) => Ok(MessageImage::Ready { blob }),
                None => Ok(unavailable(MessageImageUnavailable::Missing, name)),
            },
            // The agent deleted its temporary file: the copy made when the
            // image was first shown still is.
            Inspection::Missing => match kept {
                Some((blob, _, _)) => Ok(MessageImage::Ready { blob }),
                None => Ok(unavailable(MessageImageUnavailable::Missing, name)),
            },
            Inspection::Unavailable(reason) => Ok(unavailable(reason, name)),
            Inspection::Image {
                bytes,
                mime,
                mtime_ns,
            } => self
                .blobs
                .adopt_message_image(thread_id, &key, &name, mime, bytes, mtime_ns)
                .await
                .map(|blob| MessageImage::Ready { blob })
                .map_err(|error| error.into_proto()),
        }
    }

    /// The thread's workspace and the keys of every path its assistant
    /// messages name, reading only the events added since the last ask.
    async fn named_paths(
        &self,
        thread_id: &ThreadId,
    ) -> Result<(String, HashSet<String>), ProtoError> {
        let since = {
            let named = self.named.lock().unwrap_or_else(|p| p.into_inner());
            named.0.get(thread_id).map_or(0, |entry| entry.next_seq)
        };
        let snapshot = self
            .manager
            .get_thread_transcript(thread_id, since)
            .await
            .map_err(|error| error.into_proto())?;
        let workspace = snapshot.summary.workspace_path.clone();
        let mut found = HashSet::new();
        let mut next_seq = since;
        for event in &snapshot.events {
            next_seq = next_seq.max(event.seq);
            if let Event::ItemCompleted {
                item:
                    Item::Message {
                        role: MessageRole::Assistant,
                        text,
                        ..
                    },
                ..
            } = &event.event
            {
                paths::referenced_keys(text, Some(&workspace), &mut found);
            }
        }
        let mut guard = self.named.lock().unwrap_or_else(|p| p.into_inner());
        let (map, order) = &mut *guard;
        let entry = map.entry(thread_id.clone()).or_default();
        entry.keys.extend(found);
        entry.next_seq = entry.next_seq.max(next_seq);
        let keys = entry.keys.clone();
        order.retain(|id| id != thread_id);
        order.push(thread_id.clone());
        while order.len() > CACHED_THREADS {
            let oldest = order.remove(0);
            map.remove(&oldest);
        }
        Ok((workspace, keys))
    }
}

fn not_named() -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Forbidden,
        "no message in this thread shows that file",
        "Only a path an agent wrote in this thread can be shown",
    )
}

fn unavailable(reason: MessageImageUnavailable, name: String) -> MessageImage {
    MessageImage::Unavailable { reason, name }
}

/// Looks at one referenced path. Blocking: runs off the async runtime.
fn inspect(path: &str, named: &HashSet<String>, known: Option<(u64, i64)>) -> Inspection {
    let path = Path::new(path);
    let Ok(link) = std::fs::symlink_metadata(path) else {
        return Inspection::Missing;
    };
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return Inspection::Missing;
    };
    if link.file_type().is_symlink() {
        // A symlink the agent named may only lead to a file it also named.
        let Some(target) = canonical.to_str() else {
            return Inspection::Refused;
        };
        if !named.contains(&paths::path_key(&strip_verbatim(target))) {
            return Inspection::Refused;
        }
    }
    let Ok(metadata) = std::fs::metadata(&canonical) else {
        return Inspection::Missing;
    };
    if !metadata.is_file() {
        return Inspection::Unavailable(MessageImageUnavailable::NotAnImage);
    }
    let Some(expected) = image_kind(path) else {
        return Inspection::Unavailable(MessageImageUnavailable::NotAnImage);
    };
    if metadata.len() > MAX_MESSAGE_IMAGE_BYTES {
        return Inspection::Unavailable(MessageImageUnavailable::TooLarge);
    }
    let mtime_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| {
            i64::try_from(since.as_nanos()).unwrap_or(i64::MAX)
        });
    if known == Some((metadata.len(), mtime_ns)) {
        return Inspection::Unchanged;
    }
    let Ok(bytes) = std::fs::read(&canonical) else {
        return Inspection::Missing;
    };
    // The file may have grown between the size check and the read.
    if bytes.len() as u64 > MAX_MESSAGE_IMAGE_BYTES {
        return Inspection::Unavailable(MessageImageUnavailable::TooLarge);
    }
    match sniff(&bytes, expected) {
        Some(mime) => Inspection::Image {
            bytes,
            mime,
            mtime_ns,
        },
        None => Inspection::Unavailable(MessageImageUnavailable::NotAnImage),
    }
}

/// `canonicalize` on Windows answers `\\?\C:\…`; the agent wrote `C:\…`.
fn strip_verbatim(path: &str) -> String {
    path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
}

/// The image formats shown inline, by extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageKind {
    Png,
    Jpeg,
    Gif,
    Webp,
    Avif,
    Bmp,
    Svg,
}

fn image_kind(path: &Path) -> Option<ImageKind> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => ImageKind::Png,
        "jpg" | "jpeg" => ImageKind::Jpeg,
        "gif" => ImageKind::Gif,
        "webp" => ImageKind::Webp,
        "avif" => ImageKind::Avif,
        "bmp" => ImageKind::Bmp,
        "svg" => ImageKind::Svg,
        _ => return None,
    })
}

/// The media type when the bytes are the format the extension claims.
fn sniff(bytes: &[u8], expected: ImageKind) -> Option<&'static str> {
    if expected == ImageKind::Svg {
        return looks_like_svg(bytes).then_some("image/svg+xml");
    }
    let detected = infer::get(bytes)?.mime_type();
    let (kind, mime) = match detected {
        "image/png" => (ImageKind::Png, "image/png"),
        "image/jpeg" => (ImageKind::Jpeg, "image/jpeg"),
        "image/gif" => (ImageKind::Gif, "image/gif"),
        "image/webp" => (ImageKind::Webp, "image/webp"),
        "image/avif" => (ImageKind::Avif, "image/avif"),
        "image/bmp" => (ImageKind::Bmp, "image/bmp"),
        _ => return None,
    };
    (kind == expected).then_some(mime)
}

/// UTF-8 text whose first element (after an XML declaration, comments and a
/// doctype) is `<svg`. It is shown only through `<img>`, where an SVG's
/// scripts never run.
fn looks_like_svg(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(4096)];
    let text = match std::str::from_utf8(head) {
        Ok(text) => text,
        // The cut may split a character; the start must still decode.
        Err(error) if error.valid_up_to() > 0 => {
            std::str::from_utf8(&head[..error.valid_up_to()]).unwrap_or("")
        }
        Err(_) => return false,
    };
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        if let Some(after) = rest.strip_prefix("<?") {
            let Some(end) = after.find("?>") else {
                return false;
            };
            rest = after[end + 2..].trim_start();
        } else if let Some(after) = rest.strip_prefix("<!--") {
            let Some(end) = after.find("-->") else {
                return false;
            };
            rest = after[end + 3..].trim_start();
        } else if rest.len() >= 9 && rest[..9].eq_ignore_ascii_case("<!doctype") {
            let Some(end) = rest.find('>') else {
                return false;
            };
            rest = rest[end + 1..].trim_start();
        } else {
            break;
        }
    }
    rest.starts_with("<svg")
        && rest[4..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_whitespace() || ch == '>' || ch == '/')
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, b'I', b'H', b'D', b'R',
    ];

    fn named(paths: &[&Path]) -> HashSet<String> {
        paths
            .iter()
            .map(|path| paths::path_key(path.to_str().unwrap()))
            .collect()
    }

    #[test]
    fn a_referenced_png_is_read_with_its_type() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.png");
        std::fs::write(&path, PNG).unwrap();
        let inspection = inspect(path.to_str().unwrap(), &named(&[&path]), None);
        assert!(matches!(
            inspection,
            Inspection::Image {
                mime: "image/png",
                ..
            }
        ));
    }

    #[test]
    fn an_unchanged_file_is_not_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.png");
        std::fs::write(&path, PNG).unwrap();
        let Inspection::Image { mtime_ns, .. } =
            inspect(path.to_str().unwrap(), &named(&[&path]), None)
        else {
            panic!("first look reads the image");
        };
        let again = inspect(
            path.to_str().unwrap(),
            &named(&[&path]),
            Some((PNG.len() as u64, mtime_ns)),
        );
        assert!(matches!(again, Inspection::Unchanged));
    }

    #[test]
    fn wrong_bytes_other_extensions_and_directories_are_not_images() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake.png");
        std::fs::write(&fake, b"not a png at all").unwrap();
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, PNG).unwrap();
        let folder = dir.path().join("folder.png");
        std::fs::create_dir(&folder).unwrap();
        for path in [&fake, &text, &folder] {
            let inspection = inspect(path.to_str().unwrap(), &named(&[path]), None);
            assert!(
                matches!(
                    inspection,
                    Inspection::Unavailable(MessageImageUnavailable::NotAnImage)
                ),
                "{} gave {inspection:?}",
                path.display()
            );
        }
    }

    #[test]
    fn an_oversized_file_is_refused_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge.png");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_MESSAGE_IMAGE_BYTES + 1).unwrap();
        let inspection = inspect(path.to_str().unwrap(), &named(&[&path]), None);
        assert!(matches!(
            inspection,
            Inspection::Unavailable(MessageImageUnavailable::TooLarge)
        ));
    }

    #[test]
    fn a_missing_file_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone.png");
        let inspection = inspect(path.to_str().unwrap(), &named(&[&path]), None);
        assert!(matches!(inspection, Inspection::Missing));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_only_leads_to_a_file_the_thread_also_names() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret.png");
        std::fs::write(&secret, PNG).unwrap();
        let link = dir.path().join("link.png");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let refused = inspect(link.to_str().unwrap(), &named(&[&link]), None);
        assert!(matches!(refused, Inspection::Refused));
        let canonical = std::fs::canonicalize(&secret).unwrap();
        let allowed = inspect(link.to_str().unwrap(), &named(&[&link, &canonical]), None);
        assert!(matches!(allowed, Inspection::Image { .. }));
    }

    #[test]
    fn svg_is_recognised_from_its_markup_only() {
        assert!(looks_like_svg(
            b"<?xml version=\"1.0\"?>\n<!-- made by hand -->\n<svg xmlns=\"http://www.w3.org/2000/svg\"/>"
        ));
        assert!(looks_like_svg(b"\xef\xbb\xbf<svg>"));
        assert!(!looks_like_svg(b"<html><svg></svg></html>"));
        assert!(!looks_like_svg(b"<svgfoo>"));
        assert!(!looks_like_svg(PNG));
        assert_eq!(sniff(PNG, ImageKind::Jpeg), None);
        assert_eq!(sniff(PNG, ImageKind::Png), Some("image/png"));
    }

    #[test]
    fn windows_verbatim_prefixes_compare_like_the_written_path() {
        assert_eq!(
            paths::path_key(&strip_verbatim(r"\\?\C:\Users\me\a.png")),
            paths::path_key(r"C:\Users\me\a.png")
        );
    }
}
