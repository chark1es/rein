//! Draws a page in a headless browser on this computer (ADR-270).
//!
//! The browser is one already installed here (Chrome, Chromium, Edge, Brave,
//! or the Chromium Playwright keeps). Each check starts its own, with an
//! empty profile that is deleted afterwards, and talks to it over the
//! DevTools protocol on loopback.
//!
//! The page is untrusted. What holds it:
//!
//! - it has the thread's policy ([`PAGE_CSP`]) and sandbox, as response
//!   headers, so its origin is opaque and its policy allows no network;
//! - every request the page makes is stopped here, except the one for the
//!   page itself, which is answered from memory;
//! - behind that, the browser has no working proxy, DNS or WebRTC, so a
//!   request that got past both still reaches nothing;
//! - the browser keeps its own sandbox (never `--no-sandbox`), gets none of
//!   the daemon's environment beyond what it needs to start, and is ended
//!   with everything it started when the check ends, however it ends.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, oneshot};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::document::{MEASURE_JS, PAGE_CSP, PAGE_SANDBOX, compose_standalone};
use crate::process_tree::ChildTree;

/// Names a browser to use instead of looking for one.
pub const BROWSER_ENV: &str = "REIN_HTML_BROWSER";

/// The frame's height before the page reports its own, and its limits
/// (`APP_DEFAULT_HEIGHT`, `APP_MIN_HEIGHT` and `APP_MAX_HEIGHT` in the UI).
const START_HEIGHT: u32 = 320;
const MIN_HEIGHT: u32 = 80;
/// The tallest frame a thread gives a page; a longer page scrolls inside it.
pub const MAX_HEIGHT: u32 = 2000;

/// Browsers running at once.
const MAX_BROWSERS: usize = 2;
/// The whole check, waiting for a free browser included.
const CHECK_WAIT: Duration = Duration::from_secs(40);
/// For the browser to start.
const START_WAIT: Duration = Duration::from_secs(15);
/// For the page's `load` event.
const LOAD_WAIT: Duration = Duration::from_secs(8);
/// For any one answer of the browser. A page stuck in a loop gives none.
const ANSWER_WAIT: Duration = Duration::from_secs(8);
/// For the page's own scripts to draw after `load`.
const SETTLE: Duration = Duration::from_millis(600);
/// For the page to lay out again in its final frame.
const RELAYOUT: Duration = Duration::from_millis(200);

/// Largest picture handed to an agent, before base64.
const MAX_IMAGE_BYTES: usize = 3 * 1024 * 1024;
const MAX_CONSOLE_LINES: usize = 60;
const MAX_CONSOLE_CHARS: usize = 600;

/// Where the page seems to come from. `.invalid` never resolves.
const PAGE_URL: &str = "https://html-preview.invalid/";

/// What to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckRequest {
    /// The agent's HTML.
    pub html: String,
    /// The frame's width in CSS pixels.
    pub width: u32,
    /// Dark instead of light.
    pub dark: bool,
}

/// One thing the page's console says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleLine {
    /// `error`, `warning`, `log` and so on.
    pub level: String,
    /// The words, cut to a limit.
    pub text: String,
    /// The line of the HTML it is about.
    pub line: Option<u64>,
}

/// What the page looked like.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checked {
    /// The picture's bytes, unless it was too large.
    pub image: Option<Vec<u8>>,
    /// The picture's media type.
    pub image_type: String,
    /// The content's height in the thread's frame.
    pub content_height: u32,
    /// The content's width; more than the frame's when it overflows.
    pub content_width: u32,
    /// The height the picture shows.
    pub shown_height: u32,
    /// The content grew again once the frame had its height, as `100vh` does.
    pub follows_frame: bool,
    /// The page did not finish loading in time.
    pub still_loading: bool,
    /// The console, oldest first.
    pub console: Vec<ConsoleLine>,
    /// Console lines past the limit.
    pub console_dropped: usize,
}

/// Draws pages. The tools use [`HeadlessChecker`]; tests their own.
#[async_trait]
pub trait PageChecker: Send + Sync {
    /// Draws one page, or says in the agent's words why not.
    async fn check(&self, request: CheckRequest) -> Result<Checked, String>;
}

/// Draws pages in this computer's own browser.
pub struct HeadlessChecker {
    running: Semaphore,
}

impl Default for HeadlessChecker {
    fn default() -> Self {
        Self {
            running: Semaphore::new(MAX_BROWSERS),
        }
    }
}

#[async_trait]
impl PageChecker for HeadlessChecker {
    async fn check(&self, request: CheckRequest) -> Result<Checked, String> {
        let draw = async {
            let _running = self
                .running
                .acquire()
                .await
                .map_err(|_| "rein is stopping".to_owned())?;
            let program = tokio::task::spawn_blocking(find_browser)
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| {
                    format!(
                        "no Chrome, Chromium or Edge was found on this computer, so the page cannot be checked here. The person can install one or set {BROWSER_ENV} to its path for the daemon. html_render works without it."
                    )
                })?;
            let browser = Browser::start(program).await?;
            Page::open(&browser.endpoint).await?.check(&request).await
        };
        tokio::time::timeout(CHECK_WAIT, draw)
            .await
            .unwrap_or_else(|_| {
                Err("the page was not drawn in time; a script may never finish, or this computer is busy".into())
            })
    }
}

// Finding a browser.

/// The places a browser may be, best first. `var` reads the environment.
fn candidates(os: &str, var: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let folder = |name: &str| {
        var(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    if let Some(named) = folder(BROWSER_ENV) {
        // The person's choice, right or wrong: never another one instead.
        return vec![named];
    }
    let mut found = Vec::new();
    match os {
        "macos" => {
            let apps = [
                "Google Chrome.app/Contents/MacOS/Google Chrome",
                "Chromium.app/Contents/MacOS/Chromium",
                "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
                "Brave Browser.app/Contents/MacOS/Brave Browser",
            ];
            let home = folder("HOME").map(|home| home.join("Applications"));
            for root in std::iter::once(PathBuf::from("/Applications")).chain(home) {
                found.extend(apps.iter().map(|app| root.join(app)));
            }
        }
        "windows" => {
            for root in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
                let Some(root) = folder(root) else { continue };
                for app in [
                    r"Google\Chrome\Application\chrome.exe",
                    r"Chromium\Application\chrome.exe",
                    r"Microsoft\Edge\Application\msedge.exe",
                    r"BraveSoftware\Brave-Browser\Application\brave.exe",
                ] {
                    found.push(root.join(app));
                }
            }
        }
        _ => {
            let path = var("PATH").unwrap_or_default();
            let folders: Vec<PathBuf> = std::env::split_paths(&path)
                .filter(|folder| folder.is_absolute())
                .collect();
            for name in [
                "google-chrome-stable",
                "google-chrome",
                "chromium",
                "chromium-browser",
                "microsoft-edge-stable",
                "microsoft-edge",
                "brave-browser",
            ] {
                found.extend(folders.iter().map(|folder| folder.join(name)));
            }
        }
    }
    found
}

/// The Chromium builds Playwright keeps, newest first.
fn playwright_browsers(os: &str, var: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let folder = |name: &str| {
        var(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let (cache, programs): (Option<PathBuf>, &[&str]) = match os {
        "macos" => (
            folder("HOME").map(|home| home.join("Library/Caches/ms-playwright")),
            &[
                "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
                "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
                "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
            ],
        ),
        "windows" => (
            folder("LOCALAPPDATA").map(|local| local.join("ms-playwright")),
            &[r"chrome-win\chrome.exe", r"chrome-win64\chrome.exe"],
        ),
        _ => (
            folder("XDG_CACHE_HOME")
                .or_else(|| folder("HOME").map(|home| home.join(".cache")))
                .map(|cache| cache.join("ms-playwright")),
            &["chrome-linux64/chrome", "chrome-linux/chrome"],
        ),
    };
    let Some(builds) = cache.and_then(|cache| std::fs::read_dir(cache).ok()) else {
        return Vec::new();
    };
    let mut builds: Vec<(u32, PathBuf)> = builds
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let build = name.to_str()?.strip_prefix("chromium-")?.parse().ok()?;
            Some((build, entry.path()))
        })
        .collect();
    builds.sort_by_key(|(build, _)| std::cmp::Reverse(*build));
    builds
        .iter()
        .flat_map(|(_, folder)| programs.iter().map(|program| folder.join(program)))
        .collect()
}

fn find_browser() -> Option<PathBuf> {
    let os = std::env::consts::OS;
    let var = |name: &str| std::env::var_os(name);
    let mut found = candidates(os, &var);
    if var(BROWSER_ENV).is_none_or(|named| named.is_empty()) {
        found.extend(playwright_browsers(os, &var));
    }
    found.into_iter().find(|program| program.is_file())
}

// Running it.

/// The environment a browser needs to start; the rest of the daemon's, which
/// may hold credentials, stays here.
const KEPT_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "TMP",
    "TEMP",
    "LD_LIBRARY_PATH",
    "FONTCONFIG_FILE",
    "FONTCONFIG_PATH",
    "XDG_RUNTIME_DIR",
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
];

/// The browser's arguments, for an empty `profile`.
fn arguments(profile: &Path) -> Vec<OsString> {
    let mut user_data = OsString::from("--user-data-dir=");
    user_data.push(profile);
    let mut arguments: Vec<OsString> = [
        "--headless=new",
        "--remote-debugging-port=0",
        "--remote-debugging-address=127.0.0.1",
        // No way out: a proxy nobody answers on, for loopback too, no names,
        // and no UDP around the proxy.
        "--proxy-server=socks5://127.0.0.1:9",
        "--proxy-bypass-list=<-loopback>",
        "--host-resolver-rules=MAP * ~NOTFOUND",
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
        "--webrtc-ip-handling-policy=disable_non_proxied_udp",
        // Nothing of its own either.
        "--no-first-run",
        "--no-default-browser-check",
        "--no-service-autorun",
        "--disable-background-networking",
        "--disable-breakpad",
        "--disable-component-update",
        "--disable-default-apps",
        "--disable-domain-reliability",
        "--disable-extensions",
        "--disable-sync",
        "--metrics-recording-only",
        "--password-store=basic",
        "--use-mock-keychain",
        "--disable-gpu",
        "--disable-dev-shm-usage",
        "--hide-scrollbars",
        "--mute-audio",
        "--js-flags=--max-old-space-size=256",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    arguments.push(user_data);
    arguments.push("about:blank".into());
    arguments
}

/// A running browser. Dropping it ends it and deletes its profile.
struct Browser {
    /// Its DevTools address, on loopback.
    endpoint: String,
    running: Option<(ChildTree, tempfile::TempDir)>,
}

impl Browser {
    async fn start(program: PathBuf) -> Result<Self, String> {
        let (tell, told) = oneshot::channel();
        // The guard exists before anything waits, so a check that is given up
        // while the browser starts still ends it.
        let mut browser = tokio::task::spawn_blocking(move || Self::spawn(&program, tell))
            .await
            .map_err(|error| error.to_string())??;
        let endpoint = match tokio::time::timeout(START_WAIT, told).await {
            Ok(Ok(Ok(endpoint))) => endpoint,
            Ok(Ok(Err(words))) => return Err(format!("the browser did not start: {words}")),
            _ => return Err("the browser did not start in time".into()),
        };
        if !is_local_endpoint(&endpoint) {
            return Err("the browser listens somewhere rein does not expect".into());
        }
        browser.endpoint = endpoint;
        Ok(browser)
    }

    fn spawn(
        program: &Path,
        tell: oneshot::Sender<Result<String, String>>,
    ) -> Result<Self, String> {
        let profile = tempfile::Builder::new()
            .prefix("rein-html-")
            .tempdir()
            .map_err(|error| format!("the browser has no room for a profile: {error}"))?;
        let mut command = Command::new(program);
        command
            .args(arguments(profile.path()))
            .env_clear()
            .envs(
                KEPT_ENV
                    .iter()
                    .filter_map(|name| Some((*name, std::env::var_os(name)?))),
            )
            .current_dir(profile.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut tree = ChildTree::spawn(&mut command, Command::spawn)
            .map_err(|error| format!("the browser did not start: {error}"))?;
        let stderr = tree.child().stderr.take();
        let browser = Self {
            endpoint: String::new(),
            running: Some((tree, profile)),
        };
        if let Some(stderr) = stderr {
            // Reads to the end, so the browser never writes to a closed pipe.
            std::thread::spawn(move || listen(BufReader::new(stderr), tell));
        }
        Ok(browser)
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Some((mut tree, profile)) = self.running.take() {
            // Ending it waits for it; the runtime's threads do not.
            std::thread::spawn(move || {
                tree.kill();
                drop(profile);
            });
        }
    }
}

/// Tells where the browser listens, once it says so on standard error, or
/// what it said last when it ends without.
fn listen(stderr: impl BufRead, tell: oneshot::Sender<Result<String, String>>) {
    let mut tell = Some(tell);
    let mut last = VecDeque::new();
    for line in stderr.split(b'\n') {
        let Ok(line) = line else { break };
        let line = String::from_utf8_lossy(&line);
        if let Some(endpoint) = line.trim().strip_prefix("DevTools listening on ") {
            if let Some(tell) = tell.take() {
                let _ = tell.send(Ok(endpoint.to_owned()));
            }
        } else if tell.is_some() && !line.trim().is_empty() {
            last.push_back(cut(line.trim(), 300));
            if last.len() > 3 {
                last.pop_front();
            }
        }
    }
    if let Some(tell) = tell {
        let words = Vec::from(last).join(" / ");
        let _ = tell.send(Err(if words.is_empty() {
            "it ended without saying why".into()
        } else {
            words
        }));
    }
}

fn is_local_endpoint(endpoint: &str) -> bool {
    url::Url::parse(endpoint).is_ok_and(|url| {
        url.scheme() == "ws"
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
            && url.port().is_some()
            && url.path().starts_with("/devtools/browser/")
    })
}

/// `text` cut to `max` characters.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

// Driving it.

/// What the browser has said about the page.
#[derive(Default)]
struct Seen {
    /// The page was handed over; any later request for a page is it leaving.
    served: bool,
    loaded: bool,
    crashed: bool,
    console: Vec<ConsoleLine>,
    dropped: usize,
}

impl Seen {
    fn say(&mut self, level: &str, text: &str, line: Option<u64>) {
        if self.console.len() >= MAX_CONSOLE_LINES {
            self.dropped += 1;
            return;
        }
        self.console.push(ConsoleLine {
            level: level.to_owned(),
            text: cut(text.trim(), MAX_CONSOLE_CHARS),
            line,
        });
    }

    /// Takes one event of the browser; the answer to a paused request is a
    /// command to send.
    fn take(&mut self, event: &Value, body: &str) -> Option<(&'static str, Value)> {
        let params = &event["params"];
        // DevTools counts lines from 0.
        let line = |value: &Value| value.as_u64().map(|line| line + 1);
        match event["method"].as_str()? {
            "Fetch.requestPaused" => return Some(self.answer(params, body)),
            // The empty tab the page opens in may report its own load late.
            "Page.loadEventFired" => self.loaded |= self.served,
            "Inspector.targetCrashed" => self.crashed = true,
            "Runtime.consoleAPICalled" => {
                let words = params["args"]
                    .as_array()
                    .map(|args| args.iter().map(words).collect::<Vec<_>>().join(" "))
                    .unwrap_or_default();
                let at = &params["stackTrace"]["callFrames"][0]["lineNumber"];
                self.say(params["type"].as_str().unwrap_or("log"), &words, line(at));
            }
            "Runtime.exceptionThrown" => {
                let details = &params["exceptionDetails"];
                let words = details["exception"]["description"]
                    .as_str()
                    .or_else(|| details["text"].as_str())
                    .unwrap_or("uncaught error");
                self.say("error", words, line(&details["lineNumber"]));
            }
            "Log.entryAdded" => {
                let entry = &params["entry"];
                self.say(
                    entry["level"].as_str().unwrap_or("info"),
                    entry["text"].as_str().unwrap_or_default(),
                    line(&entry["lineNumber"]),
                );
            }
            _ => {}
        }
        None
    }

    /// The page itself from memory, once; nothing else.
    fn answer(&mut self, params: &Value, body: &str) -> (&'static str, Value) {
        let id = &params["requestId"];
        let url = params["request"]["url"].as_str().unwrap_or_default();
        if !self.served && url == PAGE_URL {
            self.served = true;
            return (
                "Fetch.fulfillRequest",
                json!({
                    "requestId": id,
                    "responseCode": 200,
                    "responseHeaders": [
                        {"name": "Content-Type", "value": "text/html; charset=utf-8"},
                        {"name": "Content-Security-Policy", "value": format!("sandbox {PAGE_SANDBOX}; {PAGE_CSP}")},
                        {"name": "X-Content-Type-Options", "value": "nosniff"},
                        {"name": "Referrer-Policy", "value": "no-referrer"},
                    ],
                    "body": STANDARD.encode(body),
                }),
            );
        }
        // What the page carries itself is no request to anyone.
        if url.starts_with("data:") || url.starts_with("blob:") {
            return ("Fetch.continueRequest", json!({"requestId": id}));
        }
        self.say(
            "error",
            &format!("blocked a request to {}", cut(url, 200)),
            None,
        );
        (
            "Fetch.failRequest",
            json!({"requestId": id, "errorReason": "BlockedByClient"}),
        )
    }
}

/// A console argument as text.
fn words(argument: &Value) -> String {
    match argument.get("value") {
        Some(Value::String(text)) => return text.clone(),
        Some(value) => return value.to_string(),
        None => {}
    }
    if let Some(text) = argument["unserializableValue"].as_str() {
        return text.to_owned();
    }
    let kind = argument["subtype"].as_str();
    if let Some(properties) = argument["preview"]["properties"].as_array()
        && kind != Some("error")
    {
        let list = kind == Some("array");
        let parts: Vec<String> = properties
            .iter()
            .map(|property| {
                let value = property["value"].as_str().unwrap_or("…");
                if list {
                    value.to_owned()
                } else {
                    format!("{}: {value}", property["name"].as_str().unwrap_or("?"))
                }
            })
            .collect();
        let inside = parts.join(", ");
        return if list {
            format!("[{inside}]")
        } else {
            format!("{{{inside}}}")
        };
    }
    argument["description"]
        .as_str()
        .or_else(|| argument["type"].as_str())
        .unwrap_or_default()
        .to_owned()
}

/// The page's size as [`MEASURE_JS`] answers it.
fn size(answer: &Value) -> Result<(u32, u32), String> {
    let value = &answer["result"]["value"];
    let side = |name: &str| {
        value[name]
            .as_f64()
            .filter(|side| side.is_finite() && *side >= 0.0)
            .map(|side| side.min(1_000_000.0) as u32)
    };
    side("width")
        .zip(side("height"))
        .ok_or_else(|| "the page could not be measured".to_owned())
}

/// One DevTools connection, driving one page.
struct Page {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// The page's session; none until it is attached.
    session: Option<String>,
    next_id: u64,
    seen: Seen,
    /// The document the page is served.
    body: String,
}

impl Page {
    async fn open(endpoint: &str) -> Result<Self, String> {
        let (socket, _) =
            tokio::time::timeout(ANSWER_WAIT, tokio_tungstenite::connect_async(endpoint))
                .await
                .map_err(|_| "the browser did not answer".to_owned())?
                .map_err(|error| format!("the browser did not answer: {error}"))?;
        Ok(Self {
            socket,
            session: None,
            next_id: 1,
            seen: Seen::default(),
            body: String::new(),
        })
    }

    async fn send(&mut self, method: &str, params: Value) -> Result<u64, String> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = &self.session {
            message["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::Text(message.to_string().into()))
            .await
            .map_err(|_| "the browser went away".to_owned())?;
        Ok(id)
    }

    /// The browser's next message, with an event already dealt with.
    async fn next(&mut self) -> Result<Value, String> {
        loop {
            let text = match self.socket.next().await {
                Some(Ok(Message::Text(text))) => text,
                Some(Ok(Message::Close(_)) | Err(_)) | None => {
                    return Err("the browser went away".into());
                }
                Some(Ok(_)) => continue,
            };
            let Ok(message) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            if message.get("method").is_some() {
                if let Some((method, params)) = self.seen.take(&message, &self.body) {
                    self.send(method, params).await?;
                }
                if self.seen.crashed {
                    return Err("the page crashed the browser; it may use too much memory".into());
                }
            }
            return Ok(message);
        }
    }

    /// Sends a command and waits for its answer.
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.send(method, params).await?;
        let answer = async {
            loop {
                let mut message = self.next().await?;
                if message["id"].as_u64() != Some(id) {
                    continue;
                }
                if let Some(error) = message.get("error") {
                    let words = error["message"].as_str().unwrap_or("it failed");
                    return Err(format!("the browser refused {method}: {words}"));
                }
                return Ok(message["result"].take());
            }
        };
        tokio::time::timeout(ANSWER_WAIT, answer)
            .await
            .unwrap_or_else(|_| {
                Err("the page stopped answering; one of its scripts may never finish".into())
            })
    }

    /// Follows the page for `time`, or until it has loaded.
    async fn follow(&mut self, time: Duration, until_loaded: bool) -> Result<(), String> {
        let end = Instant::now() + time;
        while !(until_loaded && self.seen.loaded) {
            match tokio::time::timeout_at(end, self.next()).await {
                Ok(message) => {
                    message?;
                }
                Err(_) => break,
            }
        }
        Ok(())
    }

    async fn frame(&mut self, width: u32, height: u32) -> Result<(), String> {
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": false}),
        )
        .await
        .map(|_| ())
    }

    async fn check(mut self, request: &CheckRequest) -> Result<Checked, String> {
        self.body = compose_standalone(&request.html, request.dark);
        // Only a hint to the browser, which older ones may not know.
        let _ = self
            .call("Browser.setDownloadBehavior", json!({"behavior": "deny"}))
            .await;
        let target = self
            .call("Target.createTarget", json!({"url": "about:blank"}))
            .await?;
        let attached = self
            .call(
                "Target.attachToTarget",
                json!({"targetId": target["targetId"], "flatten": true}),
            )
            .await?;
        let session = attached["sessionId"]
            .as_str()
            .ok_or("the browser opened no page")?;
        self.session = Some(session.to_owned());

        self.call("Fetch.enable", json!({"patterns": [{"urlPattern": "*"}]}))
            .await?;
        for domain in ["Page.enable", "Runtime.enable", "Log.enable"] {
            self.call(domain, json!({})).await?;
        }
        self.frame(request.width, START_HEIGHT).await?;
        let scheme = if request.dark { "dark" } else { "light" };
        self.call(
            "Emulation.setEmulatedMedia",
            json!({"features": [{"name": "prefers-color-scheme", "value": scheme}]}),
        )
        .await?;
        // A page is transparent in the thread: draw it on the thread's own
        // background (`--bg` in tokens.css).
        let (r, g, b) = if request.dark {
            (19, 20, 22)
        } else {
            (253, 253, 254)
        };
        self.call(
            "Emulation.setDefaultBackgroundColorOverride",
            json!({"color": {"r": r, "g": g, "b": b, "a": 1}}),
        )
        .await?;
        // WebRTC is the one way out no policy or interception covers.
        self.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": "delete window.RTCPeerConnection; delete window.webkitRTCPeerConnection; delete window.WebTransport;"}),
        )
        .await?;

        let opened = self.call("Page.navigate", json!({"url": PAGE_URL})).await?;
        if let Some(error) = opened["errorText"].as_str() {
            return Err(format!("the page did not open: {error}"));
        }
        let page_frame = opened["frameId"].clone();
        self.follow(LOAD_WAIT, true).await?;
        let still_loading = !self.seen.loaded;
        self.follow(SETTLE, false).await?;

        // Measured from a world of its own, so the page's scripts cannot
        // answer for it.
        let world = self
            .call(
                "Page.createIsolatedWorld",
                json!({"frameId": page_frame, "worldName": "rein"}),
            )
            .await?;
        let measure = json!({
            "contextId": world["executionContextId"],
            "expression": format!("({MEASURE_JS})()"),
            "returnByValue": true,
        });
        let (_, first) = size(&self.call("Runtime.evaluate", measure.clone()).await?)?;
        let shown_height = first.clamp(MIN_HEIGHT, MAX_HEIGHT);
        self.frame(request.width, shown_height).await?;
        self.follow(RELAYOUT, false).await?;
        let (content_width, content_height) = size(&self.call("Runtime.evaluate", measure).await?)?;

        let (image, image_type) = self.picture().await?;
        Ok(Checked {
            image,
            image_type: image_type.to_owned(),
            content_height,
            content_width,
            shown_height,
            follows_frame: content_height > first.saturating_add(1),
            still_loading,
            console: self.seen.console,
            console_dropped: self.seen.dropped,
        })
    }

    /// A PNG of the frame, or a JPEG when that is too large.
    async fn picture(&mut self) -> Result<(Option<Vec<u8>>, &'static str), String> {
        for (params, media) in [
            (json!({"format": "png"}), "image/png"),
            (json!({"format": "jpeg", "quality": 75}), "image/jpeg"),
        ] {
            let shot = self.call("Page.captureScreenshot", params).await?;
            let bytes = shot["data"]
                .as_str()
                .and_then(|data| STANDARD.decode(data).ok())
                .ok_or("the page could not be captured")?;
            if bytes.len() <= MAX_IMAGE_BYTES {
                return Ok((Some(bytes), media));
            }
        }
        Ok((None, ""))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paused(id: &str, url: &str) -> Value {
        json!({"method": "Fetch.requestPaused", "params": {"requestId": id, "request": {"url": url}}})
    }

    #[test]
    fn only_the_page_itself_is_answered_and_only_once() {
        let mut seen = Seen::default();
        let (method, params) = seen.take(&paused("1", PAGE_URL), "<p>hi").unwrap();
        assert_eq!(method, "Fetch.fulfillRequest");
        assert_eq!(params["body"], STANDARD.encode("<p>hi"));
        let policy = params["responseHeaders"][1]["value"].as_str().unwrap();
        assert!(policy.starts_with("sandbox allow-scripts allow-forms; default-src 'none'"));
        // The page going to its own address again is a page leaving.
        for url in [PAGE_URL, "https://example.com/x", "http://127.0.0.1:3773/"] {
            let (method, params) = seen.take(&paused("2", url), "<p>hi").unwrap();
            assert_eq!(method, "Fetch.failRequest", "{url}");
            assert_eq!(params["errorReason"], "BlockedByClient");
        }
        assert_eq!(seen.console.len(), 3);
        assert!(seen.console[1].text.contains("https://example.com/x"));
        let (method, _) = seen
            .take(&paused("3", "data:image/png;base64,AA"), "")
            .unwrap();
        assert_eq!(method, "Fetch.continueRequest");
    }

    #[test]
    fn the_console_reads_as_text_with_the_pages_own_lines() {
        let mut seen = Seen::default();
        seen.take(
            &json!({"method": "Runtime.consoleAPICalled", "params": {
                "type": "warning",
                "args": [
                    {"type": "string", "value": "rows"},
                    {"type": "number", "value": 3},
                    {"type": "undefined"},
                    {"type": "object", "description": "Object", "preview": {"properties": [{"name": "a", "value": "1"}]}},
                    {"type": "object", "subtype": "array", "preview": {"properties": [{"name": "0", "value": "x"}, {"name": "1", "value": "y"}]}}
                ],
                "stackTrace": {"callFrames": [{"lineNumber": 11}]}
            }}),
            "",
        );
        seen.take(
            &json!({"method": "Runtime.exceptionThrown", "params": {"exceptionDetails": {
                "text": "Uncaught", "lineNumber": 4,
                "exception": {"description": "ReferenceError: nope is not defined"}
            }}}),
            "",
        );
        assert_eq!(
            seen.console,
            vec![
                ConsoleLine {
                    level: "warning".into(),
                    text: "rows 3 undefined {a: 1} [x, y]".into(),
                    line: Some(12),
                },
                ConsoleLine {
                    level: "error".into(),
                    text: "ReferenceError: nope is not defined".into(),
                    line: Some(5),
                },
            ]
        );
    }

    #[test]
    fn only_the_pages_own_load_counts() {
        let mut seen = Seen::default();
        let load = json!({"method": "Page.loadEventFired", "params": {}});
        seen.take(&load, "");
        assert!(!seen.loaded);
        seen.take(&paused("1", PAGE_URL), "");
        seen.take(&load, "");
        assert!(seen.loaded);
    }

    #[test]
    fn a_noisy_console_is_cut() {
        let mut seen = Seen::default();
        for _ in 0..MAX_CONSOLE_LINES + 5 {
            seen.say("log", &"é".repeat(MAX_CONSOLE_CHARS + 10), None);
        }
        assert_eq!(seen.console.len(), MAX_CONSOLE_LINES);
        assert_eq!(seen.dropped, 5);
        assert_eq!(seen.console[0].text.chars().count(), MAX_CONSOLE_CHARS + 1);
    }

    #[test]
    fn the_browser_keeps_its_sandbox_and_has_no_way_out() {
        let arguments = arguments(Path::new("/tmp/profile"));
        let has = |wanted: &str| arguments.iter().any(|argument| argument == wanted);
        assert!(has("--user-data-dir=/tmp/profile"));
        assert!(has("--host-resolver-rules=MAP * ~NOTFOUND"));
        assert!(has("--proxy-bypass-list=<-loopback>"));
        assert!(!has("--no-sandbox") && !has("--disable-web-security"));
        assert!(!KEPT_ENV.iter().any(|name| name.starts_with("REIN_")));
    }

    #[cfg(unix)]
    #[test]
    fn a_named_browser_is_the_only_one_tried() {
        let var = |name: &str| match name {
            BROWSER_ENV => Some(OsString::from("/opt/my/chrome")),
            "PATH" => Some(OsString::from("/usr/bin")),
            _ => None,
        };
        assert_eq!(candidates("linux", &var), [PathBuf::from("/opt/my/chrome")]);
        let var = |name: &str| (name == "PATH").then(|| OsString::from("/usr/bin"));
        assert_eq!(
            candidates("linux", &var)[0],
            PathBuf::from("/usr/bin").join("google-chrome-stable")
        );
    }

    #[test]
    fn playwrights_newest_chromium_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        for build in [
            "chromium-998",
            "chromium-1255",
            "chromium_headless_shell-2000",
            "webkit-1",
        ] {
            std::fs::create_dir_all(dir.path().join("ms-playwright").join(build)).unwrap();
        }
        let cache = dir.path().as_os_str().to_owned();
        let var = |name: &str| (name == "XDG_CACHE_HOME").then(|| cache.clone());
        let found = playwright_browsers("linux", &var);
        assert_eq!(found.len(), 4);
        assert!(found[0].ends_with("chromium-1255/chrome-linux64/chrome"));
        assert!(found[2].ends_with("chromium-998/chrome-linux64/chrome"));
    }

    #[test]
    fn the_endpoint_comes_from_what_the_browser_says() {
        let (tell, mut told) = oneshot::channel();
        let said = b"[1:2] warning\n\nDevTools listening on ws://127.0.0.1:41/devtools/browser/ab\r\nmore\n";
        listen(&said[..], tell);
        let endpoint = told.try_recv().unwrap().unwrap();
        assert_eq!(endpoint, "ws://127.0.0.1:41/devtools/browser/ab");
        assert!(is_local_endpoint(&endpoint));
        for other in [
            "ws://192.168.1.5:41/devtools/browser/ab",
            "wss://127.0.0.1:41/devtools/browser/ab",
            "ws://127.0.0.1:41/other",
        ] {
            assert!(!is_local_endpoint(other), "{other}");
        }
        let (tell, mut told) = oneshot::channel();
        listen(&b"No usable sandbox!\n"[..], tell);
        assert_eq!(told.try_recv().unwrap(), Err("No usable sandbox!".into()));
    }

    #[test]
    fn a_size_is_read_or_refused() {
        let answer = json!({"result": {"value": {"width": 700, "height": 5e9}}});
        assert_eq!(size(&answer), Ok((700, 1_000_000)));
        assert!(size(&json!({"result": {"value": {"width": 700}}})).is_err());
    }

    /// Draws a real page. Needs a browser, so it runs only when asked for:
    /// `cargo test -p rein-daemon html_tools -- --ignored`.
    #[tokio::test]
    #[ignore = "needs a Chromium browser on this computer"]
    async fn a_real_browser_draws_measures_and_blocks() {
        let html = "<!doctype html>\n<div style=\"height:700px\">hi</div>\n<script>console.log('drawn', innerWidth);\nfetch('https://example.com/').catch(() => console.log('no network'));\nfetch('http://127.0.0.1:9/').catch(() => {});</script>";
        let checked = HeadlessChecker::default()
            .check(CheckRequest {
                html: html.into(),
                width: 500,
                dark: true,
            })
            .await
            .unwrap();
        assert!(checked.content_height >= 700 && checked.content_height < 760);
        assert_eq!(checked.shown_height, checked.content_height);
        assert!(!checked.follows_frame && !checked.still_loading);
        assert!(checked.image.unwrap().starts_with(b"\x89PNG"));
        let said = |text: &str| checked.console.iter().any(|line| line.text.contains(text));
        assert!(said("drawn 500") && said("no network"));
        let drawn = checked.console.iter().find(|line| line.text == "drawn 500");
        assert_eq!(drawn.unwrap().line, Some(3));
    }
}
