//! The browser on the computer itself (ADR-283).
//!
//! Starting a browser takes seconds and a page may take as long to answer, so
//! everything but ending a watch and changing a profile's settings is
//! answered from a task of its own. A tab's inputs are the exception that
//! matters: they go through one queue per connection, in the order they
//! arrived, or a password would be typed with its letters shuffled.
//!
//! The audit log says what was opened, closed or changed, and never an
//! address, a title or anything typed.

use rein_protocol::{
    ClientRequest, PairScope, ProtoError, ResponseBody, ServerBrowserRequest, ServerFrame, Topic,
};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::remote::SessionOrigin;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};
use crate::server::{AppState, Connection, ReplySender, error_frame, record_audit, response_frame};
use crate::server_browser::Trouble;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::ServerBrowser { .. })
}

/// Whether the loop should hand this request to [`spawn_deferred`].
pub(in crate::server) fn defers_reply(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ServerBrowser { request }
            if !matches!(request, ServerBrowserRequest::Unwatch { .. })
    )
}

/// What a deferred request needs from its connection.
pub(in crate::server) struct Deferred {
    pub(in crate::server) state: AppState,
    pub(in crate::server) origin: SessionOrigin,
    pub(in crate::server) connection: u64,
    pub(in crate::server) replies: ReplySender,
    pub(in crate::server) frame_limit: Option<usize>,
}

async fn send(deferred: &Deferred, id: u64, answer: Result<ResponseBody, ProtoError>) {
    let frame = match answer {
        Ok(body) => response_frame(id, body, deferred.frame_limit),
        Err(error) => error_frame(id, error),
    };
    let _ = deferred.replies.send(frame).await;
}

/// Answers a request from its own task.
pub(in crate::server) fn spawn_deferred(id: u64, request: ClientRequest, deferred: Deferred) {
    let ClientRequest::ServerBrowser { request } = request else {
        return;
    };
    // Queued now, before the task runs, so the order holds.
    if let ServerBrowserRequest::Input { tab, input } = request {
        let queued = deferred
            .state
            .server_browser
            .queue_input(deferred.connection, tab, input);
        crate::server::spawn_checked(async move {
            let done = match queued {
                Ok(done) => done.await.unwrap_or(Err(Trouble::NoTab)),
                Err(trouble) => Err(trouble),
            };
            let done = done.map(|()| ResponseBody::Ack);
            send(&deferred, id, done.map_err(Trouble::into_proto)).await;
        });
        return;
    }
    crate::server::spawn_checked(async move {
        // A watch writes its own answer, ahead of the first still.
        if let ServerBrowserRequest::Watch { tab } = &request {
            let limit = deferred.frame_limit;
            let watched = deferred
                .state
                .server_browser
                .watch_with_reply(
                    deferred.connection,
                    &deferred.replies.tx,
                    tab,
                    |stream_id| {
                        deferred.replies.reply(response_frame(
                            id,
                            ResponseBody::ServerBrowserWatch { stream_id },
                            limit,
                        ))
                    },
                )
                .await;
            if let Err(trouble) = watched {
                send(&deferred, id, Err(trouble.into_proto())).await;
            }
            return;
        }
        let answered = answer(&deferred, request).await;
        send(&deferred, id, answered.map_err(Trouble::into_proto)).await;
    });
}

fn view(deferred: &Deferred) -> ResponseBody {
    let allowed = |scope| {
        crate::remote::authorize_scope(&deferred.state.devices, &deferred.origin, scope).is_ok()
    };
    ResponseBody::ServerBrowser {
        view: deferred
            .state
            .server_browser
            .view(allowed(PairScope::Terminal), allowed(PairScope::Admin)),
    }
}

async fn answer(
    deferred: &Deferred,
    request: ServerBrowserRequest,
) -> Result<ResponseBody, Trouble> {
    let service = &deferred.state.server_browser;
    let audit = |action: &str, kind: Option<&str>, id: Option<&str>, more: serde_json::Value| {
        record_audit(&deferred.state, &deferred.origin, action, kind, id, more);
    };
    let (profile, tab_kind) = (Some("browser_profile"), Some("browser_tab"));
    match request {
        ServerBrowserRequest::View => {}
        ServerBrowserRequest::SetEnabled { enabled } => {
            service.set_enabled(enabled).await?;
            let more = json!({ "enabled": enabled });
            audit("server_browser.set", None, None, more);
        }
        ServerBrowserRequest::CreateProfile { name, prefs } => {
            let id = service.create_profile(&name, prefs)?;
            let more = json!({ "name": name });
            audit("server_browser.profile.create", profile, Some(&id), more);
        }
        ServerBrowserRequest::UpdateProfile {
            id,
            name,
            prefs,
            agents,
        } => {
            service.update_profile(&id, &name, prefs, agents)?;
            let more = json!({ "name": name, "agents": agents });
            audit("server_browser.profile.update", profile, Some(&id), more);
        }
        ServerBrowserRequest::ImportProfilePrefs {
            id,
            language,
            time_zone,
            appearance,
        } => {
            let prefs = rein_protocol::ServerBrowserPrefs {
                language,
                time_zone,
                appearance,
                home_page: None,
            };
            service.import_profile_prefs(&id, prefs)?;
            audit(
                "server_browser.profile.import_prefs",
                profile,
                Some(&id),
                json!({}),
            );
        }
        ServerBrowserRequest::DeleteProfile { id } => {
            service.delete_profile(&id).await?;
            audit(
                "server_browser.profile.delete",
                profile,
                Some(&id),
                json!({}),
            );
        }
        ServerBrowserRequest::Open {
            thread_id,
            url,
            profile: named,
        } => {
            let tab = service
                .person_open(&thread_id, named.as_deref(), url.as_deref())
                .await?;
            let more = json!({ "thread_id": thread_id, "profile": named });
            audit("server_browser.open", tab_kind, Some(&tab.id), more);
            return Ok(ResponseBody::ServerBrowserTab { tab });
        }
        ServerBrowserRequest::Navigate { tab, url } => service.person_navigate(&tab, &url).await?,
        ServerBrowserRequest::Go { tab, back } => service.person_go(&tab, Some(back)).await?,
        ServerBrowserRequest::Reload { tab } => service.person_go(&tab, None).await?,
        ServerBrowserRequest::Close { tab } => {
            service.person_close(&tab)?;
            audit("server_browser.close", tab_kind, Some(&tab), json!({}));
        }
        ServerBrowserRequest::Control { tab, take } => {
            service.person_control(&tab, take).await?;
            let more = json!({ "take": take });
            audit("server_browser.control", tab_kind, Some(&tab), more);
        }
        ServerBrowserRequest::Resize { tab, width, height } => {
            service.person_resize(&tab, width, height).await?;
        }
        ServerBrowserRequest::Dialog { tab, accept, text } => {
            service.person_dialog(&tab, accept, text.as_deref()).await?;
        }
        // Answered before this, or by `handle`.
        ServerBrowserRequest::Input { .. }
        | ServerBrowserRequest::Watch { .. }
        | ServerBrowserRequest::Unwatch { .. } => return Ok(ResponseBody::Ack),
    }
    Ok(view(deferred))
}

/// Handles the one request that answers at once: ending a watch.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ServerBrowser {
            request: ServerBrowserRequest::Unwatch { stream_id },
        } => {
            conn.state
                .server_browser
                .unwatch(conn.browser_connection, stream_id);
            Ok(ResponseBody::Ack)
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Tells this connection that something changed, on the `hosts` topic. The
/// frame says only that: a connection that may see the tabs reads them.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.server_browser.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "server browser",
            topic: Some(Topic::Hosts),
            // The next one makes good a missed one.
            lag: LagPolicy::Skip,
            full: FullPolicy::Wait,
            after_replay: false,
        },
        |revision, _last| {
            Some(ForwardFrame::transient(ServerFrame::ServerBrowserChanged {
                revision,
            }))
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_end_of_a_watch_answers_at_once() {
        let request = |request| ClientRequest::ServerBrowser { request };
        assert!(defers_reply(&request(ServerBrowserRequest::View)));
        assert!(defers_reply(&request(ServerBrowserRequest::Watch {
            tab: "t".into()
        })));
        let unwatch = request(ServerBrowserRequest::Unwatch { stream_id: 1 });
        assert!(matches(&unwatch) && !defers_reply(&unwatch));
    }
}
