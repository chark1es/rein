//! The service against a browser played by the test: a task that reads the
//! commands on the other end of the pipe and answers as Chromium does.
//! `a_real_browser_opens_types_and_forgets` runs a real one when asked to.

use super::*;
use async_trait::async_trait;
use rein_protocol::{BrowserCallResult, BrowserOp, ServerBrowserInput, TypedText};
use std::path::Path;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

struct Ports(u16);

#[async_trait]
impl ThreadPorts for Ports {
    async fn listed(&self, _thread: &ThreadId, port: u16) -> bool {
        port == self.0
    }
}

fn thread(id: &str) -> ThreadId {
    ThreadId::from(id.to_owned())
}

async fn service(dir: &Path, program: Option<PathBuf>) -> Arc<ServerBrowserService> {
    let agents = BrowserAgentService::new(dir.to_path_buf());
    agents.set_enabled(true).unwrap();
    let blobs = BlobStore::open(
        dir.join("blobs"),
        dir.join("attachments"),
        16 << 20,
        Duration::from_secs(3600),
    )
    .await
    .unwrap();
    let mut env = Env::from_process();
    env.program = program.or(env.program);
    let service = ServerBrowserService::new(dir, env, agents, Arc::new(blobs));
    service.start(Arc::new(Ports(5173)));
    service
}

type HeldAnswers = (&'static str, Vec<Value>);

/// The commands a browser got, and the way to say something as it.
#[derive(Clone)]
struct Played {
    heard: Arc<Mutex<Vec<Value>>>,
    say: mpsc::UnboundedSender<Value>,
    /// A method whose answers wait for [`Played::release`], and those answers.
    held: Arc<Mutex<Option<HeldAnswers>>>,
}

impl Played {
    fn methods(&self) -> Vec<String> {
        lock(&self.heard)
            .iter()
            .filter_map(|command| command["method"].as_str().map(str::to_owned))
            .collect()
    }

    /// The first command `which` picks, once it came.
    async fn command(&self, which: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..400 {
            let found = lock(&self.heard).iter().find(|c| which(c)).cloned();
            if let Some(found) = found {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no such command among {:?}", self.methods());
    }

    /// Keeps back the answers to `method`.
    fn hold(&self, method: &'static str) {
        *lock(&self.held) = Some((method, Vec::new()));
    }

    /// Gives the answers kept back, and keeps back no more.
    fn release(&self) {
        let held = lock(&self.held).take();
        for answer in held.into_iter().flat_map(|(_, answers)| answers) {
            self.say.send(answer).unwrap();
        }
    }

    fn event(&self, session: Option<&str>, method: &str, params: Value) {
        let mut event = json!({"method": method, "params": params});
        if let Some(session) = session {
            event["sessionId"] = json!(session);
        }
        self.say.send(event).unwrap();
    }
}

/// A browser under `key`, played. Its pages are `page-1`, `page-2` and so on,
/// on sessions `session-1` and so on.
async fn play(service: &Arc<ServerBrowserService>, key: Option<String>) -> Played {
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    let (reader, writer) = tokio::io::split(ours);
    let (cdp, events) = Cdp::start(reader, writer);
    let browser = Arc::new(Browser {
        key: key.clone(),
        cdp,
        process: tokio::sync::Mutex::new(None),
        scratch: None,
        arrived: Mutex::default(),
        arrival: Notify::new(),
        expecting: Mutex::new(0),
        sessions: Mutex::default(),
        gone: AtomicBool::new(false),
    });
    tokio::spawn(hear(Arc::downgrade(service), Arc::clone(&browser), events));
    service.browsers.lock().await.insert(key, browser);
    let (say, mut said) = mpsc::unbounded_channel::<Value>();
    let played = Played {
        heard: Arc::default(),
        say,
        held: Arc::default(),
    };
    let (mut reader, mut writer) = tokio::io::split(theirs);
    tokio::spawn(async move {
        while let Some(message) = said.recv().await {
            let mut bytes = message.to_string().into_bytes();
            bytes.push(0);
            if writer.write_all(&bytes).await.is_err() {
                return;
            }
        }
    });
    let browser = played.clone();
    tokio::spawn(async move {
        let (mut held, mut pages) = (Vec::new(), 0);
        while let Ok(byte) = reader.read_u8().await {
            if byte != 0 {
                held.push(byte);
                continue;
            }
            let command: Value = serde_json::from_slice(&held).unwrap();
            held.clear();
            lock(&browser.heard).push(command.clone());
            let session = command["sessionId"].as_str();
            let result = match command["method"].as_str().unwrap() {
                "Target.createBrowserContext" => json!({"browserContextId": "storage"}),
                "Target.createTarget" => {
                    pages += 1;
                    browser.event(
                        None,
                        "Target.attachedToTarget",
                        json!({
                            "sessionId": format!("session-{pages}"),
                            "waitingForDebugger": true,
                            "targetInfo": {"targetId": format!("page-{pages}"), "type": "page"},
                        }),
                    );
                    json!({"targetId": format!("page-{pages}")})
                }
                "Page.navigate" => {
                    let frame = json!({
                        "id": session.unwrap().replace("session", "page"),
                        "url": command["params"]["url"],
                    });
                    let id = frame["id"].clone();
                    browser.event(session, "Page.frameNavigated", json!({"frame": frame}));
                    browser.event(session, "Page.frameStoppedLoading", json!({"frameId": id}));
                    json!({"loaderId": "l"})
                }
                "Page.captureScreenshot" => json!({"data": "AAAA"}),
                _ => json!({}),
            };
            let answer = json!({"id": command["id"], "result": result});
            match lock(&browser.held).as_mut() {
                Some((method, answers)) if command["method"] == *method => answers.push(answer),
                _ => {
                    let _ = browser.say.send(answer);
                }
            }
        }
    });
    played
}

/// An agent's call, as the hub makes it.
async fn call(
    service: &Arc<ServerBrowserService>,
    who: &str,
    op: BrowserOp,
) -> Result<BrowserCallResult, crate::browser_agent::CallError> {
    service.agents.call(&thread(who), op).await
}

fn opened(result: Result<BrowserCallResult, crate::browser_agent::CallError>) -> String {
    match result {
        Ok(BrowserCallResult::Ok { tab: Some(tab), .. }) => tab,
        other => panic!("not opened: {other:?}"),
    }
}

fn site(url: &str) -> BrowserOp {
    BrowserOp::Open { url: url.into() }
}

/// On, with a program that is there but never run: tests play the browser.
async fn ready(dir: &Path) -> Arc<ServerBrowserService> {
    let service = service(dir, Some(PathBuf::from("/bin/sh"))).await;
    service.set_enabled(true).await.unwrap();
    service
}

/// Commands that would read or write a session. None is ever sent.
const FORBIDDEN: &[&str] = &[
    "Storage.",
    "Network.",
    "CacheStorage.",
    "IndexedDB.",
    "DOMStorage.",
];

#[tokio::test]
async fn an_agent_s_tab_is_private_and_its_rules_are_in_force_before_it_loads() {
    let dir = tempfile::tempdir().unwrap();
    let service = ready(dir.path()).await;
    let browser = play(&service, None).await;
    let tab = opened(call(&service, "t1", site("https://example.com/")).await);
    let methods = browser.methods();
    let at = |name: &str| methods.iter().position(|method| method == name).unwrap();
    assert!(at("Target.createBrowserContext") < at("Target.createTarget"));
    assert!(at("Fetch.enable") < at("Runtime.runIfWaitingForDebugger"));
    assert!(at("Runtime.runIfWaitingForDebugger") < at("Page.navigate"));
    let made = browser
        .command(|c| c["method"] == "Target.createTarget")
        .await;
    assert_eq!(made["params"]["browserContextId"], "storage");
    for method in &methods {
        assert!(
            !FORBIDDEN.iter().any(|start| method.starts_with(start)) && !method.contains("ookie"),
            "{method}"
        );
    }
    // Another thread's agent cannot use it, and closing it drops its storage.
    let theirs = call(&service, "t2", BrowserOp::Close { tab: tab.clone() }).await;
    assert_eq!(theirs, Err(crate::browser_agent::CallError::NoTab));
    call(&service, "t1", BrowserOp::Close { tab })
        .await
        .unwrap();
    browser
        .command(|c| c["method"] == "Target.disposeBrowserContext")
        .await;
    assert!(service.view(true, true).tabs.is_empty());
}

#[tokio::test]
async fn a_page_s_every_request_is_held_to_the_agent_s_rules() {
    let dir = tempfile::tempdir().unwrap();
    let service = ready(dir.path()).await;
    let browser = play(&service, None).await;
    opened(call(&service, "t1", site("https://example.com/")).await);
    for (request, url, answer) in [
        ("a", "http://localhost:5173/app.js", "Fetch.continueRequest"),
        ("b", "http://127.0.0.1:9/", "Fetch.failRequest"),
        ("c", "http://169.254.169.254/latest/", "Fetch.failRequest"),
        ("d", "http://192.168.1.1/", "Fetch.failRequest"),
        ("e", "https://cdn.example.com/x.js", "Fetch.continueRequest"),
    ] {
        browser.event(
            Some("session-1"),
            "Fetch.requestPaused",
            json!({"requestId": request, "request": {"url": url}, "resourceType": "Script"}),
        );
        let said = browser
            .command(|c| c["params"]["requestId"] == request)
            .await;
        assert_eq!(said["method"], answer, "{url}");
    }
    // A frame in a process of its own is held to the same.
    browser.event(
        Some("session-1"),
        "Target.attachedToTarget",
        json!({"sessionId": "frame", "targetInfo": {"targetId": "f", "type": "iframe"}}),
    );
    browser.event(
        Some("frame"),
        "Fetch.requestPaused",
        json!({"requestId": "f", "request": {"url": "http://localhost:22/"}}),
    );
    let said = browser.command(|c| c["params"]["requestId"] == "f").await;
    assert_eq!(
        (&said["method"], &said["sessionId"]),
        (&json!("Fetch.failRequest"), &json!("frame"))
    );
}

#[tokio::test]
async fn an_agent_s_page_opens_no_window_and_the_person_s_opens_a_tab() {
    let dir = tempfile::tempdir().unwrap();
    let service = ready(dir.path()).await;
    let browser = play(&service, None).await;
    opened(call(&service, "t1", site("https://example.com/")).await);
    let popup = |opener: &str, target: &str| {
        json!({
            "sessionId": format!("s-{target}"),
            "targetInfo": {"targetId": target, "type": "page", "openerId": opener},
        })
    };
    browser.event(None, "Target.attachedToTarget", popup("page-1", "ad"));
    browser
        .command(|c| c["method"] == "Target.closeTarget" && c["params"]["targetId"] == "ad")
        .await;
    service
        .person_open(&thread("t1"), None, Some("https://example.com/"))
        .await
        .unwrap();
    browser.event(None, "Target.attachedToTarget", popup("page-2", "sign-in"));
    browser
        .command(|c| {
            c["method"] == "Runtime.runIfWaitingForDebugger" && c["sessionId"] == "s-sign-in"
        })
        .await;
    for _ in 0..200 {
        if service.view(true, true).tabs.len() == 3 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the person's window became no tab");
}

#[tokio::test]
async fn a_profile_is_closed_to_agents_until_the_person_opens_it() {
    let dir = tempfile::tempdir().unwrap();
    let service = ready(dir.path()).await;
    let prefs = ServerBrowserPrefs::default;
    let id = service.create_profile("Work", prefs()).unwrap();
    let browser = play(&service, Some(id.clone())).await;
    let in_profile = || BrowserOp::OpenProfile {
        url: "https://example.com/".into(),
        profile: id.clone(),
    };
    assert!(service.agent_profiles().is_empty());
    let refused = call(&service, "t1", in_profile()).await.unwrap();
    assert!(
        matches!(refused, BrowserCallResult::Err { .. }),
        "{refused:?}"
    );
    assert!(
        !browser
            .methods()
            .contains(&"Target.createTarget".to_owned())
    );
    service.update_profile(&id, "Work", prefs(), true).unwrap();
    let tab = opened(call(&service, "t1", in_profile()).await);
    // No storage of its own: the profile's.
    assert!(
        !browser
            .methods()
            .contains(&"Target.createBrowserContext".to_owned())
    );

    // The person signs in: the agent sees neither the page nor its address,
    // and runs no script there, then or later.
    service.agents.set_scripts(true).unwrap();
    service.person_control(&tab, true).await.unwrap();
    let shot = call(&service, "t1", BrowserOp::Screenshot { tab: tab.clone() }).await;
    assert!(matches!(shot, Ok(BrowserCallResult::Err { .. })));
    let status = call(&service, "t1", BrowserOp::Status { tab: tab.clone() }).await;
    let Ok(BrowserCallResult::Ok { url, status, .. }) = status else {
        panic!("no status");
    };
    assert_eq!((url, status.unwrap().scripts), (None, false));
    service.person_control(&tab, false).await.unwrap();
    let script = BrowserOp::Evaluate {
        tab: tab.clone(),
        script: "return 1".into(),
    };
    let run = call(&service, "t1", script).await;
    assert!(matches!(run, Ok(BrowserCallResult::Err { .. })));
    assert!(!browser.methods().contains(&"Runtime.evaluate".to_owned()));

    // Taken from agents, their tab in it closes.
    service.update_profile(&id, "Work", prefs(), false).unwrap();
    assert!(service.view(true, true).tabs.is_empty());
    assert!(!service.agents.owns(&thread("t1"), &tab));
}

/// The permission is read before the tab gets ready and the tab is listed
/// after: taken back in between, there is no tab yet to close.
#[tokio::test]
async fn a_profile_taken_from_agents_while_a_tab_opens_in_it_gets_no_tab() {
    let dir = tempfile::tempdir().unwrap();
    let service = ready(dir.path()).await;
    let prefs = ServerBrowserPrefs::default;
    let id = service.create_profile("Work", prefs()).unwrap();
    service.update_profile(&id, "Work", prefs(), true).unwrap();
    let browser = play(&service, Some(id.clone())).await;
    browser.hold("Fetch.enable");
    let op = BrowserOp::OpenProfile {
        url: "https://example.com/".into(),
        profile: id.clone(),
    };
    let (opened, ()) = tokio::join!(call(&service, "t1", op), async {
        browser.command(|c| c["method"] == "Fetch.enable").await;
        service.update_profile(&id, "Work", prefs(), false).unwrap();
        browser.release();
    });
    assert!(
        matches!(opened, Ok(BrowserCallResult::Err { .. })),
        "{opened:?}"
    );
    browser
        .command(|c| c["method"] == "Target.closeTarget" && c["params"]["targetId"] == "page-1")
        .await;
    assert!(service.view(true, true).tabs.is_empty());
    assert!(service.agents.tabs_of(&thread("t1")).is_empty());
    assert!(!browser.methods().contains(&"Page.navigate".to_owned()));
}

#[tokio::test]
async fn turned_off_while_a_tab_opens_it_leaves_none() {
    let dir = tempfile::tempdir().unwrap();
    let service = ready(dir.path()).await;
    let browser = play(&service, None).await;
    browser.hold("Fetch.enable");
    let who = thread("t1");
    let (opened, ()) = tokio::join!(service.person_open(&who, None, None), async {
        browser.command(|c| c["method"] == "Fetch.enable").await;
        // Off waits for the tab on its way before it ends the browsers.
        let (off, ()) = tokio::join!(service.set_enabled(false), async {
            while service.state() != ServerBrowserState::Off {
                tokio::task::yield_now().await;
            }
            browser.release();
        });
        off.unwrap();
    });
    assert_eq!(opened.unwrap_err(), Trouble::Off);
    assert!(service.view(true, true).tabs.is_empty());
    assert!(service.browsers.lock().await.is_empty());
}

#[tokio::test]
async fn a_picture_made_while_the_person_had_the_tab_is_not_given_out_after() {
    let dir = tempfile::tempdir().unwrap();
    let service = ready(dir.path()).await;
    let prefs = ServerBrowserPrefs::default;
    let id = service.create_profile("Work", prefs()).unwrap();
    service.update_profile(&id, "Work", prefs(), true).unwrap();
    let browser = play(&service, Some(id.clone())).await;
    let op = BrowserOp::OpenProfile {
        url: "https://example.com/".into(),
        profile: id,
    };
    let tab = opened(call(&service, "t1", op).await);
    browser.hold("Page.captureScreenshot");
    let shot = BrowserOp::Screenshot { tab: tab.clone() };
    let (shot, ()) = tokio::join!(call(&service, "t1", shot), async {
        browser
            .command(|c| c["method"] == "Page.captureScreenshot")
            .await;
        let tab = service.tab(&tab).unwrap();
        tab.hand_to(BrowserActor::Person);
        tab.hand_to(BrowserActor::Agent);
        browser.release();
    });
    assert!(
        matches!(
            shot,
            Ok(BrowserCallResult::Err {
                code: rein_protocol::BrowserCallError::PersonHasControl,
                ..
            })
        ),
        "{shot:?}"
    );
}

#[tokio::test]
async fn what_the_person_types_reaches_the_page_in_order_and_only_when_it_is_theirs() {
    let dir = tempfile::tempdir().unwrap();
    let service = ready(dir.path()).await;
    let browser = play(&service, None).await;
    let tab = opened(call(&service, "t1", site("https://example.com/")).await);
    let text = |text: &str| ServerBrowserInput::Text {
        text: TypedText(text.into()),
    };
    let refused = service
        .queue_input(1, tab.clone(), text("x"))
        .unwrap()
        .await;
    assert_eq!(refused.unwrap(), Err(Trouble::AgentHasControl));
    service.person_control(&tab, true).await.unwrap();
    let waits: Vec<_> = "secret"
        .chars()
        .map(|c| {
            service
                .queue_input(1, tab.clone(), text(&c.to_string()))
                .unwrap()
        })
        .collect();
    for wait in waits {
        wait.await.unwrap().unwrap();
    }
    let typed: String = lock(&browser.heard)
        .iter()
        .filter(|c| c["method"] == "Input.insertText")
        .filter_map(|c| c["params"]["text"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(typed, "secret");
}

#[tokio::test]
async fn off_closes_everything_and_shows_a_viewer_without_access_no_tab() {
    let dir = tempfile::tempdir().unwrap();
    let service = ready(dir.path()).await;
    let _browser = play(&service, None).await;
    let tab = opened(call(&service, "t1", site("https://example.com/")).await);
    let mut state = service.tab(&tab).unwrap().follow();
    assert_eq!(service.view(true, false).tabs.len(), 1);
    assert!(service.view(false, false).tabs.is_empty());
    service.set_enabled(false).await.unwrap();
    let ended = state
        .wait_for(|state| state.ended.is_some())
        .await
        .unwrap()
        .ended;
    assert_eq!(ended, Some(ServerBrowserStreamEnd::TurnedOff));
    assert!(service.browsers.lock().await.is_empty());
    assert_eq!(
        call(&service, "t1", site("https://example.com/")).await,
        Err(crate::browser_agent::CallError::NoHost)
    );
    let person = service.person_open(&thread("t1"), None, None).await;
    assert_eq!(person.unwrap_err(), Trouble::Off);
}

#[tokio::test]
async fn without_the_opt_in_nothing_is_offered_or_written() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path(), Some(PathBuf::from("/bin/sh"))).await;
    assert_eq!(service.state(), ServerBrowserState::Off);
    assert!(!service.agents.hosted_here());
    assert!(!dir.path().join(profiles::FOLDER).exists());
    service.set_enabled(true).await.unwrap();
    assert!(service.agents.hosted_here());
    service.agents.set_enabled(false).unwrap();
    assert!(!service.agents.hosted_here());
}

/// Needs a Chromium (`REIN_CHROMIUM` or on `PATH`) that can sandbox itself:
/// `cargo test -p rein-daemon a_real_browser -- --ignored`.
#[tokio::test]
#[ignore = "needs a Chromium on this computer"]
async fn a_real_browser_opens_types_and_forgets() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path(), None).await;
    service.set_enabled(true).await.unwrap();
    assert_eq!(service.state(), ServerBrowserState::Ready);
    // A page of our own, on the one port the thread lists.
    let app = axum::Router::new().route(
        "/",
        axum::routing::get(|| async {
            axum::response::Html(
                "<title>Form</title><h1>Hello</h1><label>Name <input></label>\
                 <button onclick=\"document.title = document.querySelector('input').value\">Save</button>",
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:5173")
        .await
        .unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let tab = opened(call(&service, "t1", site("http://localhost:5173/")).await);
    let read = |result| match result {
        Ok(BrowserCallResult::Ok { text, title, .. }) => (text.unwrap_or_default(), title),
        other => panic!("{other:?}"),
    };
    let snapshot = || BrowserOp::Snapshot { tab: tab.clone() };
    let (text, _) = read(call(&service, "t1", snapshot()).await);
    let element = |role: &str| {
        let line = text.lines().find(|line| line.contains(role)).unwrap();
        let from = line.find("[ref=").unwrap() + 5;
        line[from..].split(']').next().unwrap().to_owned()
    };
    let field = BrowserOp::Type {
        tab: tab.clone(),
        element: element("textbox"),
        text: "Ada".into(),
        submit: false,
    };
    call(&service, "t1", field).await.unwrap();
    let save = BrowserOp::Click {
        tab: tab.clone(),
        element: element("button"),
        button: None,
        count: None,
        modifiers: Vec::new(),
    };
    call(&service, "t1", save).await.unwrap();
    let (_, title) = read(call(&service, "t1", snapshot()).await);
    assert_eq!(title.as_deref(), Some("Ada"));
    if service.env.ffmpeg().is_some() {
        let start = BrowserOp::RecordStart { tab: tab.clone() };
        call(&service, "t1", start).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        let stop = BrowserOp::RecordStop { tab: tab.clone() };
        match call(&service, "t1", stop).await {
            Ok(BrowserCallResult::Ok {
                file: Some(file), ..
            }) => {
                assert!(file.mime.starts_with("video/") && file.size > 0);
            }
            other => panic!("{other:?}"),
        }
    }
    service.shutdown().await;
    let left = lock(&service.saved).private_root();
    let left = std::fs::read_dir(left).map(Iterator::count).unwrap_or(0);
    assert!(left <= 1, "only the empty videos folder stays");
}
