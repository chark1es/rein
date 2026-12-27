//! What rein does differently for the ACP agents it supports by name.
//!
//! ACP leaves room for each agent's own behaviour: options that arrive late,
//! `_meta` fields and extension methods. [`AcpVendor`] says which agent a
//! client talks to; [`super::kiro`] and [`super::fx`] read that agent's frames
//! and [`super::session`] asks here at the few points where the shared runtime
//! has to act differently. [`AcpVendor::Standard`] changes nothing.
//!
//! `docs/providers/kiro-fx.md` records the source of each fact.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::{Map, Value};

use super::{AcpClient, AcpError, AcpSessionInfo, AgentCapabilities, fx, kiro};
use crate::HarnessEvent;

/// How long a model Kiro was just given may take to show in its options. A
/// recorded Kiro 2.27 sent it 40 to 90 ms after its answer.
const MODEL_ADVERT_BOUND: Duration = Duration::from_secs(2);
const MODEL_ADVERT_POLL: Duration = Duration::from_millis(20);
/// How long a probe spends on the catalogues of fx's other providers. The
/// whole probe has 30 seconds.
const OTHER_PROVIDERS_BOUND: Duration = Duration::from_secs(15);
/// How many early steer receipts a session remembers.
const READ_STEER_LIMIT: usize = 64;

/// The code Copilot reports a lost session with.
const LOST_SESSION_CODE: i64 = -32_603;
/// What Copilot answers every prompt with once its process lost the session,
/// until the process is replaced.
const COPILOT_LOST_SESSION: &[&str] = &[
    "session event delivery failed: session not found: ",
    "session lock unavailable during is_session_generation_current: acquisition timed out",
];

/// The agent behind an ACP client.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AcpVendor {
    /// Any agent that gets the shared runtime's behaviour alone.
    #[default]
    Standard,
    /// GitHub Copilot, its CLI or its SDK. Its frames are the shared ones;
    /// only its lost sessions are its own.
    Copilot,
    /// Kiro's CLI, V3 engine.
    Kiro,
    /// fx.
    Fx,
}

impl AcpVendor {
    /// The vendor of a provider in [`crate::acp_providers`].
    pub(crate) fn of_provider(id: &str) -> Self {
        match id {
            "copilot" => Self::Copilot,
            "kiro" => Self::Kiro,
            "fx" => Self::Fx,
            _ => Self::Standard,
        }
    }

    /// Whether this agent's frames are mapped by the shared runtime alone.
    pub(crate) fn has_shared_frames(self) -> bool {
        matches!(self, Self::Standard | Self::Copilot)
    }

    /// Whether a failed prompt says that the agent lost its session, so every
    /// later prompt to this process fails the same way.
    pub(crate) fn lost_session(self, error: &AcpError) -> bool {
        let AcpError::Rpc {
            code: LOST_SESSION_CODE,
            message,
            data,
            ..
        } = error
        else {
            return false;
        };
        // Older versions put the cause in `data.details`.
        let details = data
            .as_ref()
            .and_then(|data| data.get("details"))
            .and_then(Value::as_str);
        self == Self::Copilot
            && [Some(message.as_str()), details]
                .into_iter()
                .flatten()
                .any(|text| {
                    COPILOT_LOST_SESSION
                        .iter()
                        .any(|marker| text.contains(marker))
                })
    }

    /// `_meta` for `initialize`'s client capabilities.
    pub(crate) fn client_meta(self) -> Option<Value> {
        (self == Self::Kiro).then(kiro::client_meta)
    }

    /// Extra parameters for `session/new`, `session/load` and
    /// `session/resume`.
    pub(crate) fn session_params(self) -> Map<String, Value> {
        let mut params = Map::new();
        if self == Self::Fx {
            params.insert("_meta".into(), fx::session_meta());
        }
        params
    }

    /// Whether this agent reads a message into a turn that is running.
    pub(crate) fn steers(self, capabilities: &AgentCapabilities) -> bool {
        match self {
            Self::Standard | Self::Copilot => false,
            Self::Kiro => kiro::is_v3(&capabilities.raw),
            Self::Fx => fx::steers(&capabilities.raw),
        }
    }

    /// Whether `text` is a `/compact` this agent runs through a method of its
    /// own instead of a prompt.
    pub(crate) fn compacts_with_a_request(
        self,
        capabilities: &AgentCapabilities,
        text: &str,
    ) -> bool {
        self == Self::Kiro
            && text.split_whitespace().next() == Some("/compact")
            && kiro::compacts(&capabilities.raw)
    }

    /// How long a Stop waits for the agent to start the prompt it cancels.
    pub(crate) fn cancel_hold(self) -> Option<Duration> {
        (self == Self::Kiro).then_some(kiro::CANCEL_HOLD)
    }

    /// The person's text for a prompt the agent refused or failed, and whether
    /// sending the same prompt again can work. `None` keeps the shared text.
    pub(crate) fn prompt_failure(self, error: &AcpError) -> Option<(String, bool)> {
        let AcpError::Rpc {
            code,
            message,
            data,
            ..
        } = error
        else {
            return None;
        };
        let message = message.trim();
        if message.is_empty() {
            return None;
        }
        let retryable = match self {
            Self::Standard | Self::Copilot => return None,
            Self::Kiro => kiro::retryable(data.as_ref()),
            Self::Fx => fx::retryable(*code),
        };
        Some((message.to_owned(), retryable))
    }

    /// The model id rein shows and stores for the agent's own `model`.
    pub(crate) fn shown_model(self, options: &Value, model: &str) -> String {
        match self {
            Self::Fx => fx::shown_model(options, model),
            Self::Standard | Self::Copilot | Self::Kiro => model.to_owned(),
        }
    }
}

/// A model request, ready for the shared selection.
pub(crate) struct ModelRequest {
    /// The model to look up in the session's catalogue.
    pub(crate) model: String,
    /// The agent took the model but never showed a catalogue to check it
    /// against.
    pub(crate) unlisted: bool,
    /// The fx provider and model to go back to if the selection fails.
    undo: Option<(String, Option<String>)>,
}

/// Gets the session ready to select `requested`: Kiro shows its catalogue only
/// after a model was written, and fx's belongs to the selected provider.
pub(crate) async fn prepare_model(
    client: &AcpClient,
    session: &mut AcpSessionInfo,
    requested: &str,
) -> Result<ModelRequest, AcpError> {
    let mut request = ModelRequest {
        model: requested.to_owned(),
        unlisted: false,
        undo: None,
    };
    match client.vendor() {
        AcpVendor::Standard | AcpVendor::Copilot => {}
        AcpVendor::Kiro => {
            if !reveal_kiro_models(client, session).await? {
                return Ok(request);
            }
            if session.models.is_empty() {
                set_option(client, session, kiro::MODEL_OPTION, requested).await?;
                session.current_model_id = Some(requested.to_owned());
                request.unlisted = true;
            }
        }
        AcpVendor::Fx => {
            let Some(target) = fx::target(&session.config_options, &session.models, requested)
            else {
                return Ok(request);
            };
            if target.provider != target.current_provider {
                let before = session.current_model_id.clone();
                set_option(client, session, fx::PROVIDER_OPTION, &target.provider).await?;
                request.undo = Some((target.current_provider, before));
            }
            request.model = target.model;
        }
    }
    Ok(request)
}

/// Asks a Kiro V3 session for its models, by selecting Kiro's own `auto`.
/// Returns whether it had to ask.
pub(crate) async fn reveal_kiro_models(
    client: &AcpClient,
    session: &mut AcpSessionInfo,
) -> Result<bool, AcpError> {
    if client.vendor() != AcpVendor::Kiro
        || !session.models.is_empty()
        || !kiro::is_v3(&client.capabilities().raw)
    {
        return Ok(false);
    }
    set_option(client, session, kiro::MODEL_OPTION, kiro::AUTO_MODEL).await?;
    wait_for_model(client, session, kiro::AUTO_MODEL).await;
    Ok(true)
}

/// The models of every fx provider the session is not on, by the ids rein
/// shows. A provider that is signed out or does not answer is left out.
pub(crate) async fn other_fx_models(
    client: &AcpClient,
    session: &mut AcpSessionInfo,
) -> Vec<(String, String)> {
    let deadline = tokio::time::Instant::now() + OTHER_PROVIDERS_BOUND;
    let current = current_value(&session.config_options, fx::PROVIDER_OPTION);
    let mut found = Vec::new();
    for (provider, name) in fx::providers(&session.config_options) {
        if Some(&provider) == current.as_ref() {
            continue;
        }
        let switched = tokio::time::timeout_at(
            deadline,
            set_option(client, session, fx::PROVIDER_OPTION, &provider),
        )
        .await;
        match switched {
            // The next request would wait behind the one that is late.
            Err(_) => break,
            Ok(Err(error)) => tracing::debug!(
                target: "rein_harness::acp",
                %error,
                "fx offered a provider it could not list"
            ),
            Ok(Ok(())) => found.extend(session.models.iter().map(|model| {
                (
                    fx::shown_model(&session.config_options, &model.model_id),
                    format!("{} ({name})", model.name),
                )
            })),
        }
    }
    found
}

/// Waits until the agent's options describe the model just written, so the
/// thinking levels checked next are that model's.
pub(crate) async fn settle_model(client: &AcpClient, session: &mut AcpSessionInfo, model: &str) {
    if client.vendor() == AcpVendor::Kiro && session.model_config_id.is_some() {
        wait_for_model(client, session, model).await;
    }
}

async fn wait_for_model(client: &AcpClient, session: &mut AcpSessionInfo, model: &str) {
    let deadline = tokio::time::Instant::now() + MODEL_ADVERT_BOUND;
    loop {
        if let Some(update) = client.latest_config_update(&session.session_id) {
            session.apply_config_at(update.seq, update.config);
        }
        if current_value(&session.config_options, kiro::MODEL_OPTION).as_deref() == Some(model) {
            return;
        }
        if client.is_closed() || tokio::time::Instant::now() >= deadline {
            tracing::debug!(
                target: "rein_harness::acp",
                "the agent did not announce the model it was given"
            );
            return;
        }
        tokio::time::sleep(MODEL_ADVERT_POLL).await;
    }
}

/// Puts back what [`prepare_model`] changed for a selection that failed. Best
/// effort: the failure being reported is the selection's.
pub(crate) async fn undo_model(
    client: &AcpClient,
    session: &mut AcpSessionInfo,
    request: ModelRequest,
) {
    let Some((provider, model)) = request.undo else {
        return;
    };
    let mut result = set_option(client, session, fx::PROVIDER_OPTION, &provider).await;
    if result.is_ok()
        && let Some(model) = model
        && session.current_model_id.as_deref() != Some(model.as_str())
    {
        result = set_option(client, session, fx::MODEL_OPTION, &model).await;
    }
    if let Err(error) = result {
        tracing::warn!(
            target: "rein_harness::acp",
            %error,
            "could not return to the provider the session ran on"
        );
    }
}

/// Writes one option and folds the list the agent answers with.
pub(crate) async fn set_option(
    client: &AcpClient,
    session: &mut AcpSessionInfo,
    option: &str,
    value: &str,
) -> Result<(), AcpError> {
    let session_id = session.session_id.clone();
    let reply = client.set_config_option(&session_id, option, value).await?;
    if let Some(reply) = reply {
        session.apply_config_at(reply.seq, reply.config);
    }
    if let Some(update) = client.latest_config_update(&session.session_id) {
        session.apply_config_at(update.seq, update.config);
    }
    Ok(())
}

/// The `configOptions` entry called `id`.
pub(crate) fn option<'a>(options: &'a Value, id: &str) -> Option<&'a Value> {
    options
        .as_array()?
        .iter()
        .find(|option| option.get("id").and_then(Value::as_str) == Some(id))
}

/// The value an option has now.
pub(crate) fn current_value(options: &Value, id: &str) -> Option<String> {
    option(options, id)?
        .get("currentValue")?
        .as_str()
        .map(str::to_owned)
}

/// The steers an agent took but has not said it read (ADR-183).
///
/// Its answer can overtake the call that registers the steer, so a receipt
/// for an unknown id is remembered.
#[derive(Debug, Default)]
pub(crate) struct SteerLedger {
    /// The agent's id for the steer, the daemon's, and the prompt generation.
    pending: Vec<(String, String, u64)>,
    read: HashSet<String>,
    settled_through: u64,
}

/// What registering a steer found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteerState {
    /// The agent will say when it reads it.
    Pending,
    /// The agent already did.
    Read,
    /// The turn ended without reading it.
    TurnOver,
}

impl SteerLedger {
    pub(crate) fn register(
        &mut self,
        native: String,
        steer_id: &str,
        generation: u64,
    ) -> SteerState {
        if self.read.remove(&native) {
            return SteerState::Read;
        }
        if generation <= self.settled_through {
            return SteerState::TurnOver;
        }
        self.pending.push((native, steer_id.to_owned(), generation));
        SteerState::Pending
    }

    /// The agent read the steer it calls `native`.
    pub(crate) fn read(&mut self, native: &str) -> Option<HarnessEvent> {
        let receipt = self.answer(native, true);
        if receipt.is_none() {
            if self.read.len() >= READ_STEER_LIMIT {
                self.read.clear();
            }
            self.read.insert(native.to_owned());
        }
        receipt
    }

    /// The agent will not read the steer it calls `native`.
    pub(crate) fn dropped(&mut self, native: &str) -> Option<HarnessEvent> {
        self.answer(native, false)
    }

    /// The turn ended: what it did not read, it never will.
    pub(crate) fn settle(&mut self, generation: u64) -> Vec<HarnessEvent> {
        self.settled_through = self.settled_through.max(generation);
        let (over, open): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|(_, _, steered)| *steered <= generation);
        self.pending = open;
        over.into_iter()
            .map(|(_, steer_id, _)| HarnessEvent::SteerReceipt {
                steer_id,
                accepted: false,
            })
            .collect()
    }

    fn answer(&mut self, native: &str, accepted: bool) -> Option<HarnessEvent> {
        let index = self.pending.iter().position(|(id, _, _)| id == native)?;
        let (_, steer_id, _) = self.pending.remove(index);
        Some(HarnessEvent::SteerReceipt { steer_id, accepted })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn receipt(steer_id: &str, accepted: bool) -> HarnessEvent {
        HarnessEvent::SteerReceipt {
            steer_id: steer_id.into(),
            accepted,
        }
    }

    #[test]
    fn a_steer_is_answered_once_whatever_the_order() {
        let mut steers = SteerLedger::default();
        assert_eq!(steers.register("a".into(), "one", 1), SteerState::Pending);
        assert_eq!(steers.read("a"), Some(receipt("one", true)));
        // The agent's receipt overtook the call that sent the steer.
        assert_eq!(steers.read("b"), None);
        assert_eq!(steers.register("b".into(), "two", 1), SteerState::Read);
        assert_eq!(steers.register("c".into(), "three", 1), SteerState::Pending);
        assert_eq!(steers.settle(1), vec![receipt("three", false)]);
        assert!(steers.settle(1).is_empty());
        assert_eq!(steers.register("d".into(), "four", 1), SteerState::TurnOver);
        assert_eq!(steers.register("e".into(), "five", 2), SteerState::Pending);
    }

    #[test]
    fn a_receipt_read_before_the_turn_ended_still_counts_after_it() {
        let mut steers = SteerLedger::default();
        steers.read("late");
        steers.settle(3);
        // Sending it again would deliver the message twice.
        assert_eq!(steers.register("late".into(), "one", 3), SteerState::Read);
    }

    #[test]
    fn only_named_vendors_replace_the_failure_text() {
        let refused = AcpError::Rpc {
            code: -32_000,
            message: "The model 'x' is not available.".into(),
            reason: None,
            data: Some(json!({"retryErrorType": "CLIENT_ERROR"})),
        };
        assert_eq!(AcpVendor::Standard.prompt_failure(&refused), None);
        assert_eq!(
            AcpVendor::Kiro.prompt_failure(&refused),
            Some(("The model 'x' is not available.".into(), false))
        );
        assert_eq!(
            AcpVendor::Fx.prompt_failure(&AcpError::Rpc {
                code: -32_603,
                message: "internal".into(),
                reason: None,
                data: None,
            }),
            Some(("internal".into(), true))
        );
    }

    #[test]
    fn only_copilots_own_words_mean_a_lost_session() {
        let failed = |code: i64, message: &str, data: Option<Value>| AcpError::Rpc {
            code,
            message: message.into(),
            reason: None,
            data,
        };
        let marker = "session event delivery failed: session not found: s-1";
        let lost = failed(-32_603, marker, None);
        assert!(AcpVendor::Copilot.lost_session(&lost));
        assert!(AcpVendor::Copilot.lost_session(&failed(
            -32_603,
            "Internal error",
            Some(json!({"details": marker}))
        )));
        assert!(!AcpVendor::Standard.lost_session(&lost));
        assert!(!AcpVendor::Copilot.lost_session(&failed(-32_602, marker, None)));
        assert!(!AcpVendor::Copilot.lost_session(&failed(
            -32_603,
            "The tool failed: session not found",
            None
        )));
    }
}
