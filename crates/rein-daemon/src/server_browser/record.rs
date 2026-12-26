//! Recording a tab of the computer's own browser (ADR-280).
//!
//! The tab's stills go to `ffmpeg` at a steady rate, so the video runs as long
//! as what it shows. While the person has control nothing is written: what
//! they do in a tab, a password included, is not the recording's. The stills
//! go on meanwhile, for whoever watches, and one can arrive after the tab was
//! given back that was made before. So once the person has had the tab, a
//! still only says that the page changed, and the video gets a picture asked
//! for and answered while the agent had control ([`Showing`]). The video is
//! written to a folder of rein's own and deleted once it is in the
//! computer's file store, or when the tab closes first.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use rein_protocol::{BrowserActor, MAX_BROWSER_RECORDING, MAX_BROWSER_RECORDING_SECS};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

use super::chrome::Env;
use super::tab::{Shot, Tab};

/// Pictures a second.
const RATE: u32 = 8;

/// For `ffmpeg` to finish the file.
const FINISH_WAIT: Duration = Duration::from_secs(30);

/// Encoders to use, best first, with the kind of file each goes in.
const ENCODERS: &[(&str, &str)] = &[
    ("libx264", "mp4"),
    ("h264_videotoolbox", "mp4"),
    ("libopenh264", "mp4"),
    ("libvpx", "webm"),
    ("libvpx-vp9", "webm"),
];

/// A finished video, deleted with this value.
#[derive(Debug)]
pub struct Video {
    /// The file.
    pub path: PathBuf,
    /// `mp4` or `webm`.
    pub extension: &'static str,
    /// Seconds of what it shows.
    pub seconds: u32,
}

impl Drop for Video {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A recording under way. Dropping it ends it and deletes the file.
pub struct Recording {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<Video, String>>,
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn command(env: &Env, ffmpeg: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(ffmpeg);
    command
        .env_clear()
        .envs(env.inherited.iter().map(|(name, value)| (name, value)))
        .kill_on_drop(true);
    command
}

/// The first of [`ENCODERS`] that `ffmpeg -encoders` lists.
fn pick_encoder(listed: &str) -> Option<(&'static str, &'static str)> {
    let names: Vec<&str> = listed
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .collect();
    ENCODERS
        .iter()
        .copied()
        .find(|(name, _)| names.contains(name))
}

/// `ffmpeg`'s arguments: pictures in on standard input, a `width` by `height`
/// video out. A picture of another size is fitted in, so a tab may be resized
/// meanwhile.
fn arguments(encoder: &str, (width, height): (u32, u32), file: &Path) -> Vec<OsString> {
    // The common pixel format takes even sizes only.
    let (width, height) = (width.max(2) & !1, height.max(2) & !1);
    let fit = format!(
        "scale={width}:{height}:force_original_aspect_ratio=decrease,\
         pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1"
    );
    let mut args: Vec<OsString> = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "image2pipe",
        "-framerate",
        &RATE.to_string(),
        "-c:v",
        "mjpeg",
        "-i",
        "pipe:0",
        "-an",
        "-vf",
        &fit,
        "-c:v",
        encoder,
        "-pix_fmt",
        "yuv420p",
        "-b:v",
        "1500k",
        "-fs",
        &MAX_BROWSER_RECORDING.to_string(),
    ]
    .iter()
    .map(OsString::from)
    .collect();
    if encoder.starts_with("libvpx") {
        args.extend(["-deadline", "realtime", "-cpu-used", "6"].map(OsString::from));
    } else {
        args.extend(["-movflags", "+faststart"].map(OsString::from));
        if encoder == "libx264" {
            args.extend(["-preset", "veryfast"].map(OsString::from));
        }
    }
    args.push("-y".into());
    args.push(file.into());
    args
}

/// Starts recording `tab` into `folder`.
pub async fn start(env: &Env, folder: &Path, tab: &Arc<Tab>) -> Result<Recording, String> {
    let ffmpeg = env.ffmpeg().ok_or(
        "recording here needs ffmpeg, which this computer does not have; the person can install it",
    )?;
    let listed = tokio::time::timeout(
        Duration::from_secs(10),
        command(env, &ffmpeg)
            .args(["-hide_banner", "-encoders"])
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .map_err(|_| "ffmpeg did not answer".to_owned())?
    .map_err(|error| format!("ffmpeg did not start: {error}"))?;
    let (encoder, extension) = pick_encoder(&String::from_utf8_lossy(&listed.stdout))
        .ok_or("this computer's ffmpeg can write neither H.264 nor VP8")?;
    super::profiles::private_dir(folder).map_err(|error| error.to_string())?;
    let video = Video {
        path: folder.join(format!("{}.{extension}", uuid::Uuid::now_v7().simple())),
        extension,
        seconds: 0,
    };
    let mut child = command(env, &ffmpeg)
        .args(arguments(encoder, tab.now().size, &video.path))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("ffmpeg did not start: {error}"))?;
    let stdin = child.stdin.take().ok_or("ffmpeg took no pictures")?;
    let (stop, stopped) = oneshot::channel();
    tab.change(|state| state.recording = true);
    let task = tokio::spawn(run(Arc::clone(tab), child, stdin, stopped, video));
    Ok(Recording {
        stop: Some(stop),
        task,
    })
}

/// Marks the tab as no longer recorded, however the recording ends.
struct Mark(Arc<Tab>);

impl Drop for Mark {
    fn drop(&mut self) {
        self.0.change(|state| state.recording = false);
    }
}

/// What the video shows: only pictures made while the agent had control.
#[derive(Default)]
struct Showing {
    /// How often control had changed hands when `picture` was made.
    handovers: u64,
    picture: Option<Arc<Shot>>,
    /// The newest still when `picture` was asked for: another one since means
    /// that the page changed.
    still: Option<Arc<Shot>>,
}

impl Showing {
    /// The picture to write now, if there is one. `shots` is only looked at:
    /// everybody else who follows the stills gets them as before.
    async fn next(
        &mut self,
        tab: &Tab,
        shots: &watch::Receiver<Option<Arc<Shot>>>,
    ) -> Option<Arc<Shot>> {
        // Before the state: a still that was there before the person ever had
        // the tab shows nothing of theirs.
        let still = shots.borrow().clone();
        let now = tab.now();
        if now.handovers != self.handovers {
            *self = Self {
                handovers: now.handovers,
                ..Self::default()
            };
        }
        if now.control == BrowserActor::Person {
            return None;
        }
        if now.handovers == 0 {
            return still;
        }
        // The page makes no picture while a dialog holds it.
        if (self.picture.is_none() || self.still != still)
            && now.dialog.is_none()
            && let Some(picture) = tab.picture(now.handovers).await
        {
            self.picture = Some(picture);
            self.still = still;
        }
        // The person may have taken it while the picture was made.
        self.picture
            .clone()
            .filter(|_| tab.now().handovers == now.handovers)
    }
}

async fn run(
    tab: Arc<Tab>,
    mut child: tokio::process::Child,
    mut stdin: tokio::process::ChildStdin,
    mut stopped: oneshot::Receiver<()>,
    mut video: Video,
) -> Result<Video, String> {
    let mark = Mark(Arc::clone(&tab));
    let (looking, shots) = tab.look();
    let mut showing = Showing::default();
    let mut ticks = tokio::time::interval(Duration::from_secs(1) / RATE);
    let mut written = 0u32;
    while written < MAX_BROWSER_RECORDING_SECS * RATE {
        tokio::select! {
            biased;
            _ = &mut stopped => break,
            _ = ticks.tick() => {}
        }
        let shot = tokio::select! {
            biased;
            _ = &mut stopped => break,
            shot = showing.next(&tab, &shots) => shot,
        };
        let Some(shot) = shot else { continue };
        // It ends early when the file is as large as it may get.
        if stdin.write_all(&shot.0).await.is_err() {
            break;
        }
        written += 1;
    }
    drop((looking, mark));
    let _ = stdin.shutdown().await;
    drop(stdin);
    if written == 0 {
        return Err("the tab showed nothing to record".into());
    }
    let ended = tokio::time::timeout(FINISH_WAIT, child.wait())
        .await
        .map_err(|_| "ffmpeg did not finish the video".to_owned())?
        .map_err(|error| error.to_string())?;
    if !ended.success() {
        return Err("ffmpeg could not write the video".into());
    }
    video.seconds = written.div_ceil(RATE);
    Ok(video)
}

impl Recording {
    /// Ends it and returns the video.
    pub async fn finish(mut self) -> Result<Video, String> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        (&mut self.task)
            .await
            .map_err(|_| "the recording was interrupted".to_owned())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_browser::cdp::Cdp;
    use crate::server_browser::tab::NewTab;
    use base64::Engine as _;
    use rein_protocol::{BrowserAppearance, ThreadId};
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt as _, DuplexStream};

    /// The browser's end of an agent's tab.
    struct Page(DuplexStream);

    impl Page {
        fn new() -> (Arc<Tab>, Self) {
            let (ours, theirs) = tokio::io::duplex(1 << 20);
            let (reader, writer) = tokio::io::split(ours);
            let (cdp, _events) = Cdp::start(reader, writer);
            let new = NewTab {
                id: "t".into(),
                thread: ThreadId::from("th".to_owned()),
                owner: BrowserActor::Agent,
                profile: None,
                target: "target".into(),
                context: None,
                session: "s".into(),
                appearance: BrowserAppearance::System,
            };
            (Tab::new(cdp, new), Self(theirs))
        }

        /// Waits for the next picture asked for.
        async fn asked(&mut self) -> Value {
            let mut held = Vec::new();
            loop {
                match self.0.read_u8().await.unwrap() {
                    0 => {
                        let command: Value = serde_json::from_slice(&held).unwrap();
                        if command["method"] == "Page.captureScreenshot" {
                            return command["id"].clone();
                        }
                        held.clear();
                    }
                    byte => held.push(byte),
                }
            }
        }

        async fn answer(&mut self, id: Value, jpeg: &[u8]) {
            let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
            let mut bytes = json!({"id": id, "result": {"data": data}})
                .to_string()
                .into_bytes();
            bytes.push(0);
            self.0.write_all(&bytes).await.unwrap();
        }
    }

    fn bytes(shot: Option<Arc<Shot>>) -> Option<Vec<u8>> {
        shot.map(|shot| shot.0.clone())
    }

    #[tokio::test]
    async fn a_still_of_the_person_s_turn_is_never_recorded_after_it() {
        let (tab, mut page) = Page::new();
        let (_looking, shots) = tab.look();
        let mut showing = Showing::default();
        tab.still(vec![1], &json!(1));
        assert_eq!(bytes(showing.next(&tab, &shots).await), Some(vec![1]));

        tab.hand_to(BrowserActor::Person);
        tab.still(vec![2], &json!(1));
        assert_eq!(showing.next(&tab, &shots).await, None);
        // Whoever watches the tab still sees it.
        assert_eq!(bytes(shots.borrow().clone()), Some(vec![2]));

        // Given back: a new picture, not the still that is left.
        tab.hand_to(BrowserActor::Agent);
        let (shown, ()) = tokio::join!(showing.next(&tab, &shots), async {
            let id = page.asked().await;
            page.answer(id, &[3]).await;
        });
        assert_eq!(bytes(shown), Some(vec![3]));
        // The page did not change: the same one goes on.
        assert_eq!(bytes(showing.next(&tab, &shots).await), Some(vec![3]));

        // A still made in the person's turn that arrives only now.
        tab.still(vec![4], &json!(1));
        let (shown, ()) = tokio::join!(showing.next(&tab, &shots), async {
            let id = page.asked().await;
            page.answer(id, &[5]).await;
        });
        assert_eq!(bytes(shown), Some(vec![5]));
    }

    #[tokio::test]
    async fn a_picture_is_dropped_if_the_person_had_the_tab_while_it_was_made() {
        let (tab, mut page) = Page::new();
        let (_looking, shots) = tab.look();
        let mut showing = Showing::default();
        tab.hand_to(BrowserActor::Person);
        tab.hand_to(BrowserActor::Agent);
        let (shown, ()) = tokio::join!(showing.next(&tab, &shots), async {
            let id = page.asked().await;
            // Taken and given back again before the answer.
            tab.hand_to(BrowserActor::Person);
            tab.hand_to(BrowserActor::Agent);
            page.answer(id, &[6]).await;
        });
        assert_eq!(shown, None);
        let (shown, ()) = tokio::join!(showing.next(&tab, &shots), async {
            let id = page.asked().await;
            page.answer(id, &[7]).await;
        });
        assert_eq!(bytes(shown), Some(vec![7]));
    }

    #[test]
    fn the_encoder_is_the_best_one_listed_by_its_whole_name() {
        let listed = "Encoders:\n ------\n V....D libvpx-vp9  VP9\n V....D libx264rgb x\n V....D libvpx VP8\n";
        assert_eq!(pick_encoder(listed), Some(("libvpx", "webm")));
        assert_eq!(
            pick_encoder(" V..... libx264 H.264\n V..... libvpx VP8"),
            Some(("libx264", "mp4"))
        );
        assert_eq!(pick_encoder(" V..... mpeg4 MPEG-4"), None);
    }

    #[test]
    fn a_video_has_an_even_size_a_limit_and_its_file_last() {
        let args = arguments("libx264", (391, 845), Path::new("/tmp/-x.mp4"));
        let text: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(text.iter().any(|arg| arg.starts_with("scale=390:844:")));
        let limit = text.iter().position(|arg| arg == "-fs").unwrap();
        assert_eq!(text[limit + 1], MAX_BROWSER_RECORDING.to_string());
        assert_eq!(text.last().unwrap(), "/tmp/-x.mp4");
    }

    #[test]
    fn a_video_nobody_keeps_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        std::fs::write(&path, b"x").unwrap();
        drop(Video {
            path: path.clone(),
            extension: "mp4",
            seconds: 1,
        });
        assert!(!path.exists());
    }
}
