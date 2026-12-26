//! The HTML tools without a browser: what they take, what they say, and what
//! a thread gets to show.

use std::sync::Mutex;
use std::time::Duration;

use rein_protocol::HarnessKind;

use super::browser::ConsoleLine;
use super::*;

struct Folder(PathBuf);

#[async_trait]
impl ThreadFolders for Folder {
    async fn folder(&self, _thread: &ThreadId) -> Option<PathBuf> {
        Some(self.0.clone())
    }
}

/// Remembers what it was asked to draw and answers with `answer`.
struct FakeChecker {
    asked: Mutex<Vec<CheckRequest>>,
    answer: Result<Checked, String>,
}

#[async_trait]
impl PageChecker for FakeChecker {
    async fn check(&self, request: CheckRequest) -> Result<Checked, String> {
        self.asked.lock().unwrap().push(request);
        self.answer.clone()
    }
}

struct Fixture {
    provider: HtmlToolsProvider,
    checker: Arc<FakeChecker>,
    redactor: Arc<Redactor>,
    /// The thread's folder is `work` in it, the daemon's data `data`.
    dir: tempfile::TempDir,
}

fn fixture(answer: Result<Checked, String>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let (work, data) = (dir.path().join("work"), dir.path().join("data"));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let host = HostId::new("host_a");
    let checker = Arc::new(FakeChecker {
        asked: Mutex::default(),
        answer,
    });
    let redactor = Arc::new(Redactor::new());
    let provider = HtmlToolsProvider::new(
        Arc::new(Folder(work)),
        &data,
        Arc::new(AgentToolSettingsStore::open(&data, host.clone())),
        Arc::clone(&redactor),
        host,
    )
    .with_checker(Arc::clone(&checker) as Arc<dyn PageChecker>);
    Fixture {
        provider,
        checker,
        redactor,
        dir,
    }
}

fn drawn() -> Checked {
    Checked {
        image: Some(b"png".to_vec()),
        image_type: "image/png".into(),
        content_height: 640,
        content_width: 720,
        shown_height: 640,
        ..Checked::default()
    }
}

fn scope(host: &str, thread: Option<&str>) -> McpScope {
    McpScope::harness(
        HarnessKind::ClaudeCode,
        HostId::new(host),
        thread.map(ThreadId::new),
    )
}

async fn call(fixture: &Fixture, tool: &str, args: Value) -> Result<CallToolResult, ToolError> {
    let context = ToolCallContext::new(
        scope("host_a", Some("thr_1")),
        "rein",
        Duration::from_secs(5),
    );
    fixture.provider.call_tool(tool, args, &context).await
}

#[tokio::test]
async fn only_a_thread_on_this_computer_has_the_tools() {
    let fixture = fixture(Ok(drawn()));
    let listed = |scope: McpScope| {
        let provider = &fixture.provider;
        async move { provider.list_tools(&scope).await }
    };
    let tools = listed(scope("host_a", Some("thr_1"))).await;
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, TOOL_NAMES);
    assert!(tools.iter().all(ToolDefinition::read_only));
    assert!(listed(scope("host_a", None)).await.is_empty());
    assert!(listed(scope("host_b", Some("thr_1"))).await.is_empty());
}

#[tokio::test]
async fn a_preview_gives_the_picture_the_size_and_the_console() {
    let mut answer = drawn();
    answer.content_height = 2600;
    answer.content_width = 900;
    answer.follows_frame = true;
    answer.console = vec![ConsoleLine {
        level: "error".into(),
        text: "ReferenceError: nope".into(),
        line: Some(4),
    }];
    answer.console_dropped = 2;
    let fixture = fixture(Ok(answer));
    let result = call(
        &fixture,
        "html_preview",
        json!({"html": "<p>hi", "width": 400, "appearance": "dark"}),
    )
    .await
    .unwrap();
    assert_eq!(
        fixture.checker.asked.lock().unwrap()[0],
        CheckRequest {
            html: "<p>hi".into(),
            width: 400,
            dark: true
        }
    );
    let text = result.text_output();
    for said in [
        "400 px wide in dark mode",
        "2600 px high",
        "shows 2000 px",
        "vh units",
        "900 px wide and overflows",
        "- error (line 4): ReferenceError: nope",
        "and 2 more",
    ] {
        assert!(text.contains(said), "{said}: {text}");
    }
    assert!(matches!(
        &result.content[1],
        Content::Image { data, mime_type } if *data == STANDARD.encode("png") && mime_type == "image/png"
    ));
    // A preview shows the person nothing.
    assert!(result.meta.is_none());
}

#[tokio::test]
async fn a_computer_without_a_browser_says_so() {
    let fixture = fixture(Err("no Chrome was found".into()));
    let error = call(&fixture, "html_preview", json!({"html": "<p>hi"}))
        .await
        .unwrap_err();
    assert!(error.is_tool_error && error.message.contains("no Chrome"));
}

#[tokio::test]
async fn a_render_keeps_the_page_for_its_thread() {
    let fixture = fixture(Ok(drawn()));
    let result = call(
        &fixture,
        "html_render",
        json!({"title": " Sales ", "html": "<!doctype html><button>Go</button>"}),
    )
    .await
    .unwrap();
    assert_eq!(result.structured_content, Some(json!({"title": "Sales"})));
    let uri = rein_mcp::apps::tool_resource_uri(result.meta.as_ref()).unwrap();
    assert!(uri.starts_with(store::PAGE_URI));
    let read = |scope: McpScope, uri: String| {
        let provider = &fixture.provider;
        async move { provider.read_resource(&uri, &scope).await }
    };
    let page = read(scope("host_a", Some("thr_1")), uri.clone())
        .await
        .unwrap();
    assert_eq!(page[0].uri, uri);
    assert!(rein_mcp::apps::is_app_mime(page[0].mime_type.as_deref()));
    assert!(page[0].meta.is_none(), "no origins, no device features");
    let text = page[0].text.as_deref().unwrap();
    assert!(text.ends_with("</script><button>Go</button>"), "{text}");
    assert!(
        read(scope("host_b", Some("thr_1")), uri.clone())
            .await
            .is_err()
    );
    assert!(read(scope("host_a", None), uri).await.is_err());
    assert!(
        read(
            scope("host_a", Some("thr_1")),
            "ui://rein/html/../../auth".into()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn a_secret_an_agent_was_given_never_reaches_the_kept_page() {
    let fixture = fixture(Ok(drawn()));
    let thread = ThreadId::new("thr_1");
    let secret = ["dlv", &"Q9w".repeat(9)].concat();
    let service = crate::secret_requests::SecretRequests::open(fixture.dir.path()).unwrap();
    let _waiting = service.register(
        &thread,
        None,
        thread.clone(),
        "sr_1",
        &[rein_protocol::SecretRequestField {
            name: "key".into(),
            label: "Key".into(),
            placeholder: None,
            secret: true,
        }],
    );
    let values = [("key".to_owned(), secret.clone())].into_iter().collect();
    service
        .answer(
            &thread,
            "sr_1",
            rein_protocol::SecretAnswer::Save {
                values: rein_protocol::SecretValues(values),
            },
        )
        .unwrap();
    fixture.redactor.set_delivered(service.delivered());
    // The image only looks like it holds a token's start.
    let image = "data:image/png;base64,iVBORATBBghp_AAAA";
    let result = call(
        &fixture,
        "html_render",
        json!({"title": secret, "html": format!("<p>{secret}</p><img src=\"{image}\">")}),
    )
    .await
    .unwrap();
    let uri = rein_mcp::apps::tool_resource_uri(result.meta.as_ref()).unwrap();
    let kept = fixture.provider.pages.read(&uri).unwrap().unwrap();
    assert!(!kept.contains(&secret) && kept.contains(image), "{kept}");
    assert!(!result.text_output().contains(&secret));
}

#[tokio::test]
async fn a_file_must_be_html_inside_the_threads_folder() {
    let fixture = fixture(Ok(drawn()));
    let work = fixture.dir.path().join("work");
    std::fs::create_dir(work.join("out")).unwrap();
    std::fs::write(work.join("out/report.html"), "<p>report").unwrap();
    std::fs::write(work.join(".env"), "SECRET=1").unwrap();
    std::fs::write(work.join("binary.html"), [0xff, 0xfe, 0x00]).unwrap();
    std::fs::write(work.join("big.html"), "x".repeat(MAX_HTML_BYTES + 1)).unwrap();
    std::fs::write(fixture.dir.path().join("outside.html"), "<p>no").unwrap();
    let absolute = work.join("out/report.html").to_string_lossy().into_owned();
    for path in ["out/report.html", absolute.as_str()] {
        call(&fixture, "html_preview", json!({"path": path}))
            .await
            .unwrap();
    }
    assert!(
        fixture
            .checker
            .asked
            .lock()
            .unwrap()
            .iter()
            .all(|asked| asked.html == "<p>report")
    );
    let mut refused = vec![
        "../outside.html",
        ".env",
        "out",
        "missing.html",
        "binary.html",
        "big.html",
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../outside.html", work.join("link.html")).unwrap();
        refused.push("link.html");
    }
    refused.push("https://example.com/page.html");
    for path in refused {
        let result = call(&fixture, "html_preview", json!({"path": path})).await;
        assert!(result.is_err(), "{path}");
    }
    assert_eq!(fixture.checker.asked.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn bad_arguments_are_refused() {
    let fixture = fixture(Ok(drawn()));
    for (tool, args) in [
        ("html_preview", json!({})),
        ("html_preview", json!({"html": "a", "path": "b.html"})),
        ("html_preview", json!({"html": "  "})),
        ("html_preview", json!({"html": "a", "width": 100})),
        ("html_preview", json!({"html": "a", "appearance": "blue"})),
        ("html_preview", json!({"html": "a", "url": "https://x"})),
        (
            "html_preview",
            json!({"html": "x".repeat(MAX_HTML_BYTES + 1)}),
        ),
        ("html_render", json!({"html": "a"})),
        ("html_render", json!({"html": "a", "title": "two\nlines"})),
        (
            "html_render",
            json!({"html": "a", "title": "x".repeat(121)}),
        ),
        ("html_other", json!({"html": "a"})),
    ] {
        assert!(
            call(&fixture, tool, args.clone()).await.is_err(),
            "{tool} {args}"
        );
    }
    assert!(fixture.checker.asked.lock().unwrap().is_empty());
}
