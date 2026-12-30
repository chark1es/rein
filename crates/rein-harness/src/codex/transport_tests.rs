use super::*;
use crate::TransportCloseKind;
use std::time::Duration;
use tokio::time::timeout;

const BOUND: Duration = Duration::from_secs(2);

pub(super) async fn start(script: &str) -> Result<Box<dyn HarnessSession>, HarnessError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("codex");
    crate::test_scripts::write_script(&path, &format!("#!/bin/sh\n{script}\n"));
    let mut spec = crate::test_spec();
    spec.workspace = dir.path().to_owned();
    spec.mcp_endpoint = None;
    spec.env_overrides
        .insert("CODEX_HOME".into(), "home-test".into());
    let harness = CodexHarness::with_install(HarnessInstall {
        path,
        version: "0.0.0-fake".into(),
    });
    timeout(BOUND, harness.start_session(spec))
        .await
        .expect("startup hung")
}

async fn peer(on_turn: &str) -> Box<dyn HarnessSession> {
    start(&format!(r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"turn/start"'*) {on_turn} ;;
    *'"method":"thread/start"'*) printf '{{"id":%s,"result":{{"thread":{{"id":"root"}}}}}}\n' "$id" ;;
    *) if [ -n "$id" ]; then printf '{{"id":%s,"result":{{}}}}\n' "$id"; fi ;;
  esac
done"#)).await.unwrap()
}

fn input() -> UserInput {
    UserInput {
        text: "hi".into(),
        attachments: vec![],
    }
}

#[tokio::test]
async fn early_exit_explains_startup_failure() {
    let err = start("echo 'invalid setting' >&2; exit 2")
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        err.contains("invalid setting") && err.contains("2"),
        "{err}"
    );
}

#[tokio::test]
async fn exit_during_a_request_wakes_it_and_refuses_new_work() {
    let mut session = peer("echo 'unexpected end' >&2; exit 0").await;
    let mut events = session.events();
    let err = timeout(BOUND, session.send(input()))
        .await
        .expect("send hung")
        .unwrap_err();
    assert!(
        matches!(err, HarnessError::Transport { .. }) && err.to_string().contains("unexpected end"),
        "{err}"
    );
    assert!(session.is_closed() && session.transport_health().unwrap().is_closed());
    assert!(matches!(
        session.send(input()).await,
        Err(HarnessError::NotSent { .. })
    ));
    timeout(BOUND, async {
        while let Some(event) = events.next().await {
            if let HarnessEvent::TransportClosed {
                kind: TransportCloseKind::Exit,
                message,
                ..
            } = event
            {
                assert!(message.contains("unexpected end"));
                return;
            }
        }
        panic!("missing exit report");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn crash_drains_output_then_ends_the_stream_with_session_alive() {
    let mut session = peer(
        r#"
      printf '{"id":%s,"result":{"turn":{"id":"turn"}}}\n' "$id"
      echo '{"method":"item/agentMessage/delta","params":{"delta":"partial"}}'
      echo 'bad configuration' >&2
      exit 1"#,
    )
    .await;
    let events = session.events();
    session.send(input()).await.unwrap();
    let events = timeout(BOUND, events.collect::<Vec<_>>())
        .await
        .expect("stream stayed open");
    assert!(matches!(events.first(), Some(HarnessEvent::TextDelta {text}) if text == "partial"));
    assert!(
        matches!(events.last(), Some(HarnessEvent::TransportClosed {kind: TransportCloseKind::Exit,message,..}) if message.contains("bad configuration"))
    );
}

#[tokio::test]
async fn intentional_shutdown_is_quiet() {
    let mut session = peer(":").await;
    let events = session.events();
    session.shutdown().await.unwrap();
    assert!(session.is_closed());
    assert!(
        timeout(BOUND, events.collect::<Vec<_>>())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn stdout_closed_by_a_live_process_wakes_the_request() {
    let mut session = peer("exec 1>&-; sleep 30").await;
    let mut events = session.events();
    assert!(matches!(
        timeout(BOUND, session.send(input())).await,
        Ok(Err(HarnessError::Transport { .. }))
    ));
    assert!(matches!(
        timeout(BOUND, events.next()).await.unwrap(),
        Some(HarnessEvent::TransportClosed {
            kind: TransportCloseKind::Eof,
            ..
        })
    ));
}

#[tokio::test]
async fn a_closed_stdin_wakes_the_next_request() {
    let mut session = peer(r#"exec 0<&-; printf '{"id":%s,"result":{}}\n' "$id"; sleep 30"#).await;
    session.send(input()).await.unwrap();
    assert!(matches!(
        timeout(BOUND, session.send(input())).await,
        Ok(Err(HarnessError::Transport { .. }))
    ));
    assert_eq!(
        session.transport_health().unwrap().close_kind(),
        Some(TransportCloseKind::Write)
    );
}

#[tokio::test]
async fn unanswered_turn_retires_the_session() {
    let mut session = peer(":").await;
    let mut events = session.events();
    tokio::time::pause();
    assert!(matches!(
        session.send(input()).await,
        Err(HarnessError::Transport { .. })
    ));
    tokio::time::resume();
    assert!(session.is_closed());
    assert!(matches!(
        session.send(input()).await,
        Err(HarnessError::NotSent { .. })
    ));
    assert!(
        matches!(timeout(BOUND, events.next()).await.unwrap(),Some(HarnessEvent::TransportClosed {kind: TransportCloseKind::Read,message,..}) if message.contains("turn/start"))
    );
}

#[tokio::test]
async fn noise_does_not_fail_a_turn_and_the_counter_resets() {
    let mut session = peer(
        r#"
      i=0; while [ "$i" -lt 98 ]; do echo '{}'; i=$((i+1)); done
      printf '\377\n'
      printf '{"id":%s,"result":{}}\n' "$id"
      echo 'wrapper output'
      echo '{"method":"item/agentMessage/delta","params":{"delta":"hi"}}'"#,
    )
    .await;
    let mut events = session.events();
    timeout(BOUND, session.send(input()))
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(timeout(BOUND,events.next()).await.unwrap(),Some(HarnessEvent::TextDelta { text }) if text=="hi")
    );
}

#[tokio::test]
async fn persistent_noise_closes_the_transport() {
    let mut session = peer("i=0; while [ \"$i\" -lt 100 ]; do echo noise; i=$((i+1)); done").await;
    let mut events = session.events();
    assert!(matches!(
        timeout(BOUND, session.send(input())).await,
        Ok(Err(HarnessError::Transport { .. }))
    ));
    assert!(matches!(
        timeout(BOUND, events.next()).await.unwrap(),
        Some(HarnessEvent::TransportClosed {
            kind: TransportCloseKind::Read,
            ..
        })
    ));
}

#[tokio::test]
async fn server_resolution_withdraws_only_the_matching_approval() {
    let mut session = peer(r#"
      printf '{"id":%s,"result":{}}\n' "$id"
      echo '{"id":7,"method":"item/commandExecution/requestApproval","params":{"itemId":"one","command":"pwd"}}'
      echo '{"id":"7","method":"item/commandExecution/requestApproval","params":{"itemId":"two","command":"ls"}}'
      echo '{"method":"serverRequest/resolved","params":{"requestId":"7"}}'
      echo '{"method":"serverRequest/resolved","params":{"requestId":"7"}}'
      echo '{"method":"serverRequest/resolved","params":{"requestId":7}}'"#).await;
    let mut events = session.events();
    session.send(input()).await.unwrap();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let Some(HarnessEvent::ApprovalRequested { approval_id, .. }) = events.next().await else {
            panic!("missing approval")
        };
        ids.push(approval_id);
    }
    for expected in ids.into_iter().rev() {
        assert!(
            matches!(timeout(BOUND,events.next()).await.unwrap(),Some(HarnessEvent::ApprovalWithdrawn{approval_id}) if approval_id==expected)
        );
        assert!(matches!(
            session
                .respond_approval(&expected, ApprovalDecision::Approve, None)
                .await,
            Err(HarnessError::Unsupported { .. })
        ));
    }
}

#[tokio::test]
async fn server_failure_names_the_session_home() {
    let mut session = peer(
        r#"
      printf '{"id":%s,"result":{}}\n' "$id"
      echo '{"method":"error","params":{"error":{"codexErrorInfo":"unauthorized"}}}'"#,
    )
    .await;
    let mut events = session.events();
    session.send(input()).await.unwrap();
    assert!(
        matches!(events.next().await,Some(HarnessEvent::Error {message, retryable:false}) if message.contains("codex login") && message.contains("CODEX_HOME") && message.contains("home-test"))
    );
}

#[tokio::test]
async fn idle_exit_carries_the_reset_and_redacts_stderr() {
    let credential = "sensitive".repeat(3);
    let mut session = start(&format!(
        r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [ -n "$id" ]; then
    printf '{{"id":%s,"result":{{"thread":{{"id":"root"}}}}}}\n' "$id"
  fi
  case "$line" in
    *'"method":"model/list"'*)
      echo 'token={credential}' >&2
      echo '429 Too Many Requests resets at 2035-11-13T15:00:00Z' >&2
      exit 0 ;;
  esac
done"#
    ))
    .await
    .unwrap();
    let events = timeout(BOUND, session.events().collect::<Vec<_>>())
        .await
        .unwrap();
    let Some(HarnessEvent::TransportClosed {
        kind: TransportCloseKind::Exit,
        reset_at: Some(reset),
        message,
        ..
    }) = events.last()
    else {
        panic!("missing reset on exit")
    };
    // An idle death keeps its one path: the report's reset.
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, HarnessEvent::LimitHit { .. }))
    );
    assert_eq!(reset.to_rfc3339(), "2035-11-13T15:00:00+00:00");
    assert!(!message.contains(&credential));
    assert!(!session.stderr_tail().contains(&credential));
    assert!(matches!(
        session.send(input()).await,
        Err(HarnessError::NotSent { .. })
    ));
}

#[tokio::test]
async fn a_mid_turn_quota_exit_raises_one_limit_before_the_report() {
    let mut session = peer(
        r#"
      printf '{"id":%s,"result":{"turn":{"id":"turn"}}}\n' "$id"
      echo '429 Too Many Requests resets at 2035-11-13T15:00:00Z' >&2
      exit 1"#,
    )
    .await;
    let events = session.events();
    session.send(input()).await.unwrap();
    let events = timeout(BOUND, events.collect::<Vec<_>>()).await.unwrap();
    let limits: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::LimitHit {
                reset_at,
                auto_resume,
            } => Some((*reset_at, *auto_resume)),
            _ => None,
        })
        .collect();
    let [(Some(limit_reset), true)] = limits[..] else {
        panic!("expected one resumable limit, got {limits:?}")
    };
    let [
        ..,
        HarnessEvent::LimitHit { .. },
        HarnessEvent::TransportClosed {
            kind: TransportCloseKind::Exit,
            reset_at: Some(report_reset),
            ..
        },
    ] = &events[..]
    else {
        panic!("the limit must come right before the exit report")
    };
    assert_eq!(*report_reset, limit_reset);
}

#[tokio::test]
async fn a_quota_exit_only_supplies_a_missing_reset() {
    for message in [
        Some("try later"),
        Some("resets at 2035-11-13T15:00:00Z"),
        None,
    ] {
        let frame = match message {
            Some(message) => json!({"method":"error","params":{"willRetry":false,
                "error":{"message":message,"codexErrorInfo":"usageLimitExceeded"}}}),
            // An unrelated update before turn/started must not hide the open turn.
            None => json!({"method":"account/rateLimits/updated","params":{"rateLimits":{}}}),
        };
        let mut session = peer(&format!(
            r#"
      printf '{{"id":%s,"result":{{"turn":{{"id":"turn"}}}}}}\n' "$id"
      echo '{frame}'
      echo '429 Too Many Requests resets in 2h' >&2
      exit 1"#,
        ))
        .await;
        let events = session.events();
        session.send(input()).await.unwrap();
        let events = timeout(BOUND, events.collect::<Vec<_>>()).await.unwrap();
        let limits: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::LimitHit {
                    reset_at,
                    auto_resume,
                } => Some((*reset_at, *auto_resume)),
                _ => None,
            })
            .collect();
        let Some(HarnessEvent::TransportClosed {
            reset_at: Some(reset),
            ..
        }) = events.last()
        else {
            panic!("missing exit reset");
        };
        match message {
            Some("try later") => assert_eq!(limits, [(None, false), (Some(*reset), true)]),
            Some(_) => {
                let [(Some(original), true)] = limits[..] else {
                    panic!("expected only the original limit, got {limits:?}");
                };
                assert_eq!(original.to_rfc3339(), "2035-11-13T15:00:00+00:00");
            }
            None => assert_eq!(limits, [(Some(*reset), true)]),
        }
    }
}

#[tokio::test]
async fn a_slow_consumer_receives_the_whole_turn_before_exit() {
    let count = EVENT_CHANNEL_CAPACITY + 1;
    let mut session = peer(&format!(
        r#"
      printf '{{"id":%s,"result":{{"turn":{{"id":"turn"}}}}}}\n' "$id"
      i=0
      while [ "$i" -lt {count} ]; do
        printf '{{"method":"item/agentMessage/delta","params":{{"delta":"%s"}}}}\n' "$i"
        i=$((i+1))
      done
      echo '{{"method":"turn/completed","params":{{"turn":{{"status":"completed"}}}}}}'
      exit 0"#
    ))
    .await;
    let events = session.events();
    session.send(input()).await.unwrap();
    // The reader cannot see EOF while it is blocked publishing the last delta.
    timeout(BOUND, async {
        while !session.is_closed() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("child did not exit");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let events = timeout(BOUND, events.collect::<Vec<_>>()).await.unwrap();
    for i in 0..count {
        assert!(
            matches!(events.get(i), Some(HarnessEvent::TextDelta { text }) if text == &i.to_string()),
            "missing delta {i}"
        );
    }
    assert!(matches!(
        &events[count..],
        [
            HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                ..
            },
            HarnessEvent::TransportClosed {
                kind: TransportCloseKind::Exit,
                ..
            }
        ]
    ));
}

#[tokio::test]
async fn an_inherited_stdout_does_not_hold_the_stream_open() {
    let mut session = peer(
        r#"
      printf '{"id":%s,"result":{}}\n' "$id"
      (i=0; while [ "$i" -lt 60 ]; do echo banner || exit; sleep 0.05; i=$((i+1)); done) &
      exit 0"#,
    )
    .await;
    let events = session.events();
    session.send(input()).await.unwrap();
    let events = timeout(BOUND, events.collect::<Vec<_>>()).await.unwrap();
    assert!(matches!(
        events.last(),
        Some(HarnessEvent::TransportClosed {
            kind: TransportCloseKind::Exit,
            ..
        })
    ));
}

#[tokio::test]
async fn startup_includes_redacted_stderr_before_a_slow_exit() {
    let credential = "sensitive".repeat(3);
    let err = start(&format!(
        "echo 'invalid setting token={credential}' >&2; exec 1>&-; exec sleep 30"
    ))
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(err.contains("invalid setting token=[redacted]"), "{err}");
    assert!(!err.contains(&credential));
}

#[tokio::test]
async fn repeated_private_request_opens_once_and_resolution_withdraws_it() {
    #[derive(Debug)]
    struct Cards(tokio::sync::mpsc::UnboundedSender<()>);
    #[async_trait]
    impl crate::PrivateQuestions for Cards {
        async fn ask(
            &self,
            _: Vec<rein_protocol::SecretRequestField>,
            mut cancelled: tokio::sync::watch::Receiver<()>,
        ) -> Option<Vec<String>> {
            let _ = cancelled.changed().await;
            self.0.send(()).unwrap();
            None
        }
    }

    let mut session = peer(
        r#"
      printf '{"id":%s,"result":{"turn":{"id":"turn"}}}\n' "$id"
      echo '{"method":"turn/started","params":{"threadId":"root","turn":{"id":"turn"}}}'
      for i in 1 2; do
        echo '{"id":"ask","method":"item/tool/requestUserInput","params":{"threadId":"root","turnId":"turn","questions":[{"id":"p","question":"PIN?","isSecret":true}]}}'
      done
      echo '{"method":"serverRequest/resolved","params":{"threadId":"root","requestId":"ask"}}'"#,
    )
    .await;
    let (tx, mut withdrawn) = tokio::sync::mpsc::unbounded_channel();
    session.private_questions(Arc::new(Cards(tx)));
    session.send(input()).await.unwrap();
    assert_eq!(timeout(BOUND, withdrawn.recv()).await.unwrap(), Some(()));
    session.shutdown().await.unwrap();
    drop(session);
    assert_eq!(timeout(BOUND, withdrawn.recv()).await.unwrap(), None);
}
