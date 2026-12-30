//! Installing and signing in harnesses from the app (ADR-116).
//!
//! Setup progress is filtered per connection, not just by topic: a sign-in's
//! prompt goes only to the connection that started it, and output only to
//! connections that hold `admin` (see [`crate::harness_setup`]). The check
//! runs as each event is forwarded, against the scopes the device holds at
//! that moment, and covers direct and relayed sessions alike, since both are
//! a [`Connection`] with an authenticated origin. A starter that loses
//! `admin` while its connection stays open hands its prompt to the `admin`
//! connections, as one that closes does.

use rein_protocol::{ClientRequest, PairScope, ProtoError, ResponseBody, ServerFrame, Topic};
use tokio::task::JoinHandle;

use std::sync::Arc;

use crate::harness_setup::{SetupBroadcast, SetupClient, SetupViewer};
use crate::remote::{DeviceRegistry, SessionOrigin};
use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::GetHarnessSetup
            | ClientRequest::InstallHarness { .. }
            | ClientRequest::SignInHarness { .. }
            | ClientRequest::SubmitHarnessSignInCode { .. }
            | ClientRequest::CancelHarnessSetup { .. }
    )
}

/// Handles one harness setup request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let setup = &conn.state.harness_setup;
    match request {
        ClientRequest::GetHarnessSetup => Ok(ResponseBody::HarnessSetup {
            harnesses: setup
                .list(SetupViewer {
                    client: &conn.setup_client,
                    admin: is_admin(conn),
                })
                .await,
        }),
        ClientRequest::InstallHarness { harness } => setup
            .start_install(harness, &conn.setup_client)
            .await
            .map(|()| ResponseBody::Ack),
        ClientRequest::SignInHarness {
            harness,
            same_machine,
        } => setup
            .start_sign_in(harness, same_machine, &conn.setup_client)
            .await
            .map(|()| ResponseBody::Ack),
        ClientRequest::SubmitHarnessSignInCode { harness, code } => {
            setup.submit_code(harness, code).map(|()| ResponseBody::Ack)
        }
        ClientRequest::CancelHarnessSetup { harness } => {
            setup.cancel(harness).map(|()| ResponseBody::Ack)
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Whether `conn` may change this computer's configuration right now.
fn is_admin(conn: &Connection) -> bool {
    crate::remote::authorize_scope(&conn.state.devices, &conn.origin, PairScope::Admin).is_ok()
}

/// The setup service's handle on a connection from `origin`. It holds
/// `admin` exactly while the device behind `origin` does, read afresh each
/// time, so a sign-in whose starter loses `admin` hands its prompt over.
pub(crate) fn setup_client(
    devices: &Arc<DeviceRegistry>,
    origin: &SessionOrigin,
) -> Arc<SetupClient> {
    let devices = Arc::clone(devices);
    let origin = origin.clone();
    SetupClient::checked(move || {
        crate::remote::authorize_scope(&devices, &origin, PairScope::Admin).is_ok()
    })
}

/// Spawns this service's transient-event forwarder for one connection.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    let devices = std::sync::Arc::clone(&conn.state.devices);
    let origin = conn.origin.clone();
    let client = std::sync::Arc::clone(&conn.setup_client);
    tokio::spawn(forward_loop(
        conn.state.harness_setup.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "harness setup broadcast",
            topic: Some(Topic::Hosts),
            lag: LagPolicy::Skip,
            full: FullPolicy::Wait,
            after_replay: false,
        },
        move |broadcast: SetupBroadcast, _last| {
            // Scopes can change while the connection stays open (a revoke,
            // a re-pair), so they are read for every event.
            let viewer = SetupViewer {
                client: &client,
                admin: crate::remote::authorize_scope(&devices, &origin, PairScope::Admin).is_ok(),
            };
            broadcast.audience.reaches(viewer).then(|| {
                ForwardFrame::transient(ServerFrame::HarnessSetupEvent {
                    event: broadcast.event,
                })
            })
        },
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU64};
    use std::sync::{Arc, RwLock};
    use std::time::Duration;

    use rein_protocol::{HarnessKind, HarnessSetupEvent, HostId};
    use tokio::sync::{Notify, mpsc};

    use super::*;
    use crate::harness_setup::tests::{loud_detail, setup};
    use crate::remote::SessionOrigin;
    use crate::server::{AppState, Outbound};

    async fn state() -> (tempfile::TempDir, AppState) {
        let data = tempfile::tempdir().expect("daemon dir");
        let config = crate::config::Config {
            data_dir: data.path().to_path_buf(),
            bind: "127.0.0.1:0".parse().expect("bind"),
            extra_bind: None,
            log_level: "off".to_owned(),
            tailscale: crate::remote::TailscaleMode::Off,
            network_access: None,
            network_port: 0,
        };
        let daemon = crate::daemon::DaemonBuilder::new(config)
            .with_local_host(HostId::new("host_setup_test"), "setup test")
            .without_title_agents()
            .build()
            .await
            .expect("build daemon");
        let bound = daemon.bind().await.expect("bind daemon");
        let mut state = bound.app_state().clone();
        // A Claude Code that is installed and signs in through a fake CLI.
        let (service, _, _) = setup(true, 0, false);
        state.harness_setup = service;
        (data, state)
    }

    fn connection(
        state: &AppState,
        origin: SessionOrigin,
    ) -> (Connection, mpsc::Receiver<Outbound>) {
        let (tx, rx) = mpsc::channel::<Outbound>(64);
        let client = setup_client(&state.devices, &origin);
        let connection = Connection {
            state: state.clone(),
            hello_done: true,
            pairing_cards: Default::default(),
            topics: Arc::new(RwLock::new(vec![Topic::All])),
            ready: Arc::new(AtomicBool::new(true)),
            last_seq: Arc::new(AtomicU64::new(0)),
            device: None,
            viewer_id: state.terminals.next_viewer_id(),
            paste_budget: Arc::new(tokio::sync::Semaphore::new(
                crate::terminal::session::INPUT_QUEUE_BYTES,
            )),
            tx: tx.clone(),
            origin,
            watches: HashMap::new(),
            reads: Default::default(),
            git_view: Default::default(),
            searches: HashMap::new(),
            downloads: tokio::task::JoinSet::new(),
            blob_sends: tokio::task::JoinSet::new(),
            blob_turns: Arc::new(tokio::sync::Semaphore::new(crate::server::MAX_BLOB_SENDS)),
            page_queue: crate::server::DownloadQueue::Plain(tx.clone()),
            chunks: HashMap::new(),
            overflowed: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
            replay_gate: Arc::default(),
            answer_gate: Arc::default(),
            answering: None,
            thread_watch: Arc::default(),
            watch_damage: tokio::sync::watch::channel(false).0,
            setup_client: client,
            local_servers: Arc::new(crate::local_servers::ConnectionServers::new(tx.clone())),
            browser_connection: 0,
            devices: Arc::new(crate::devices::ConnectionDevices::new(tx.clone())),
            bulk_reply: false,
        };
        (connection, rx)
    }

    /// Setup events this connection received, up to and including the
    /// first one `stop` picks.
    async fn received_until(
        rx: &mut mpsc::Receiver<Outbound>,
        stop: impl Fn(&HarnessSetupEvent) -> bool,
    ) -> Vec<HarnessSetupEvent> {
        let mut events = Vec::new();
        loop {
            let outbound = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("a frame in time")
                .expect("a frame");
            let Outbound::Text(text) = outbound else {
                continue;
            };
            let Ok(ServerFrame::HarnessSetupEvent { event }) = serde_json::from_str(&text) else {
                continue;
            };
            let last = stop(&event);
            events.push(event);
            if last {
                return events;
            }
        }
    }

    fn kinds(events: &[HarnessSetupEvent]) -> Vec<&'static str> {
        events
            .iter()
            .map(|event| match event {
                HarnessSetupEvent::Started { .. } => "started",
                HarnessSetupEvent::Output { .. } => "output",
                HarnessSetupEvent::Prompt { .. } => "prompt",
                HarnessSetupEvent::Finished { .. } => "finished",
            })
            .collect()
    }

    async fn listed_prompt(conn: &Connection) -> bool {
        let Ok(ResponseBody::HarnessSetup { harnesses }) =
            handle(conn, ClientRequest::GetHarnessSetup).await
        else {
            panic!("a setup list");
        };
        harnesses
            .iter()
            .find(|row| row.harness == HarnessKind::ClaudeCode)
            .expect("claude")
            .prompt
            .is_some()
    }

    /// The relay path: a relayed session's origin carries the key its Noise
    /// handshake authenticated, and the device's scopes come from that key.
    #[tokio::test]
    async fn a_view_only_device_never_gets_a_sign_ins_code_or_output() {
        let (_data, state) = state().await;
        let viewer_key = [1u8; 32];
        let admin_key = [2u8; 32];
        state
            .devices
            .insert_scoped("phone", viewer_key, vec![PairScope::View])
            .expect("pair viewer");
        state
            .devices
            .insert_scoped("tablet", admin_key, PairScope::ALL.to_vec())
            .expect("pair admin");

        let (starter, mut starter_rx) = connection(&state, SessionOrigin::local());
        let (other_admin, mut admin_rx) = connection(
            &state,
            SessionOrigin::relay(Some("tablet".into()), Some(admin_key)),
        );
        // A view-only device that claims the admin's device id: the claim
        // is ignored, the key decides.
        let (viewer, mut viewer_rx) = connection(
            &state,
            SessionOrigin::relay(Some("tablet".into()), Some(viewer_key)),
        );
        let (direct_viewer, mut direct_rx) = connection(&state, SessionOrigin::secure(viewer_key));
        let forwarders: Vec<_> = [&starter, &other_admin, &viewer, &direct_viewer]
            .into_iter()
            .map(spawn)
            .collect();

        assert!(matches!(
            handle(
                &starter,
                ClientRequest::SignInHarness {
                    harness: HarnessKind::ClaudeCode,
                    same_machine: false,
                },
            )
            .await,
            Ok(ResponseBody::Ack)
        ));
        let starter_saw = received_until(&mut starter_rx, |event| {
            matches!(event, HarnessSetupEvent::Prompt { .. })
        })
        .await;
        assert_eq!(kinds(&starter_saw), ["started", "output", "prompt"]);
        assert!(listed_prompt(&starter).await);
        assert!(!listed_prompt(&other_admin).await);
        assert!(!listed_prompt(&viewer).await);
        assert!(!listed_prompt(&direct_viewer).await);

        // The starter's page closes; the other admin takes the prompt over.
        state.harness_setup.client_left(&starter.setup_client);
        forwarders[0].abort();
        drop(starter);
        assert!(listed_prompt(&other_admin).await);
        assert!(!listed_prompt(&viewer).await);

        // A cancel's `finished` reaches everyone and marks the end of what
        // each connection was sent.
        let finished =
            |event: &HarnessSetupEvent| matches!(event, HarnessSetupEvent::Finished { .. });
        handle(
            &other_admin,
            ClientRequest::CancelHarnessSetup {
                harness: HarnessKind::ClaudeCode,
            },
        )
        .await
        .expect("cancelled");
        assert_eq!(
            kinds(&received_until(&mut admin_rx, finished).await),
            ["started", "output", "prompt", "finished"],
            "an admin that did not start it gets the output, and the prompt only once the starter left"
        );
        assert_eq!(
            kinds(&received_until(&mut viewer_rx, finished).await),
            ["started", "finished"]
        );
        assert_eq!(
            kinds(&received_until(&mut direct_rx, finished).await),
            ["started", "finished"]
        );
        for forwarder in forwarders {
            forwarder.abort();
        }
    }

    #[tokio::test]
    async fn an_admin_that_did_not_start_a_sign_in_gets_no_prompt_while_its_starter_is_open() {
        let (_data, state) = state().await;
        let (starter, mut starter_rx) = connection(&state, SessionOrigin::local());
        let (other_admin, mut admin_rx) = connection(&state, SessionOrigin::local());
        let forwarders: Vec<_> = [&starter, &other_admin].into_iter().map(spawn).collect();
        state
            .harness_setup
            .start_sign_in(HarnessKind::ClaudeCode, false, &starter.setup_client)
            .await
            .expect("started");
        received_until(&mut starter_rx, |event| {
            matches!(event, HarnessSetupEvent::Prompt { .. })
        })
        .await;
        // The cancel's `finished` marks the end of what this connection was
        // sent: everything before it has been forwarded (or dropped).
        handle(
            &starter,
            ClientRequest::CancelHarnessSetup {
                harness: HarnessKind::ClaudeCode,
            },
        )
        .await
        .expect("cancelled");
        let other = received_until(&mut admin_rx, |event| {
            matches!(event, HarnessSetupEvent::Finished { .. })
        })
        .await;
        assert_eq!(kinds(&other), ["started", "output", "finished"]);
        assert!(!listed_prompt(&other_admin).await);
        for forwarder in forwarders {
            forwarder.abort();
        }
    }

    /// A failed sign-in's `finished` reaches every device, so it carries only
    /// rein's sentence; what the CLI said as it gave up (here a vendor link
    /// and a device code) reaches admins as output.
    #[tokio::test]
    async fn a_failed_sign_ins_cli_words_reach_admins_as_output_and_never_a_view_device() {
        let (_data, state) = state().await;
        let viewer_key = [3u8; 32];
        state
            .devices
            .insert_scoped("phone", viewer_key, vec![PairScope::View])
            .expect("pair viewer");
        let (starter, mut starter_rx) = connection(&state, SessionOrigin::local());
        let (viewer, mut viewer_rx) =
            connection(&state, SessionOrigin::relay(None, Some(viewer_key)));
        let forwarders: Vec<_> = [&starter, &viewer].into_iter().map(spawn).collect();
        handle(
            &starter,
            ClientRequest::SignInHarness {
                harness: HarnessKind::ClaudeCode,
                same_machine: false,
            },
        )
        .await
        .expect("started");
        received_until(&mut starter_rx, |event| {
            matches!(event, HarnessSetupEvent::Prompt { .. })
        })
        .await;
        handle(
            &starter,
            ClientRequest::SubmitHarnessSignInCode {
                harness: HarnessKind::ClaudeCode,
                code: "loud".into(),
            },
        )
        .await
        .expect("code sent");
        let finished =
            |event: &HarnessSetupEvent| matches!(event, HarnessSetupEvent::Finished { .. });
        let detail = loud_detail();
        let admin_saw = received_until(&mut starter_rx, finished).await;
        assert!(
            admin_saw.iter().any(|event| matches!(
                event,
                HarnessSetupEvent::Output { line, .. } if *line == detail
            )),
            "an admin gets what the CLI said as output: {admin_saw:?}"
        );
        let viewer_saw = received_until(&mut viewer_rx, finished).await;
        assert_eq!(kinds(&viewer_saw), ["started", "finished"]);
        for event in admin_saw.iter().chain(&viewer_saw) {
            if let HarnessSetupEvent::Finished { message, .. } = event {
                assert_eq!(
                    message,
                    "Claude Code could not finish signing in. Start sign-in again."
                );
            }
        }
        let leaked = serde_json::to_string(&viewer_saw).expect("json");
        assert!(!leaked.contains("vendor.example"), "{leaked}");
        assert!(!leaked.contains("2468"), "{leaked}");
        for forwarder in forwarders {
            forwarder.abort();
        }
    }

    /// A starter whose device loses `admin` while its connection stays open
    /// (a grant lapses, a re-pair with fewer scopes) no longer gets the
    /// prompt, and the `admin` connections take it over, as when it closes.
    #[tokio::test]
    async fn a_starter_that_loses_admin_hands_its_prompt_to_the_admins() {
        let (_data, state) = state().await;
        let tablet_key = [4u8; 32];
        let phone_key = [5u8; 32];
        state
            .devices
            .insert_scoped("tablet", tablet_key, PairScope::ALL.to_vec())
            .expect("pair tablet");
        state
            .devices
            .insert_scoped("phone", phone_key, vec![PairScope::View])
            .expect("pair phone");
        let (starter, mut starter_rx) =
            connection(&state, SessionOrigin::relay(None, Some(tablet_key)));
        let (other_admin, mut admin_rx) = connection(&state, SessionOrigin::local());
        let (viewer, mut viewer_rx) =
            connection(&state, SessionOrigin::relay(None, Some(phone_key)));
        let forwarders: Vec<_> = [&starter, &other_admin, &viewer]
            .into_iter()
            .map(spawn)
            .collect();
        handle(
            &starter,
            ClientRequest::SignInHarness {
                harness: HarnessKind::ClaudeCode,
                same_machine: false,
            },
        )
        .await
        .expect("started");
        received_until(&mut starter_rx, |event| {
            matches!(event, HarnessSetupEvent::Prompt { .. })
        })
        .await;
        assert!(listed_prompt(&starter).await);
        assert!(!listed_prompt(&other_admin).await);

        // The tablet is paired again with `view` only; its socket stays open.
        state
            .devices
            .insert_scoped("tablet", tablet_key, vec![PairScope::View])
            .expect("demote tablet");
        assert!(!listed_prompt(&starter).await, "a demoted starter loses it");
        assert!(listed_prompt(&other_admin).await, "an admin may finish it");
        assert!(!listed_prompt(&viewer).await);
        // The open admin page is sent the prompt without reloading.
        let admin_saw = received_until(&mut admin_rx, |event| {
            matches!(event, HarnessSetupEvent::Prompt { .. })
        })
        .await;
        assert_eq!(kinds(&admin_saw), ["started", "output", "prompt"]);

        let finished =
            |event: &HarnessSetupEvent| matches!(event, HarnessSetupEvent::Finished { .. });
        handle(
            &other_admin,
            ClientRequest::CancelHarnessSetup {
                harness: HarnessKind::ClaudeCode,
            },
        )
        .await
        .expect("cancelled");
        assert_eq!(
            kinds(&received_until(&mut starter_rx, finished).await),
            ["finished"],
            "the demoted starter is not sent the prompt again"
        );
        assert_eq!(
            kinds(&received_until(&mut viewer_rx, finished).await),
            ["started", "finished"]
        );
        for forwarder in forwarders {
            forwarder.abort();
        }
    }
}
