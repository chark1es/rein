//! Asking the person before a change that reaches beyond this conversation.
//!
//! The card is the MCP hub's own approval card (ADR-037): every connected app
//! shows it, only a device with the `approve` scope can answer it, and it is
//! denied when nobody does. This computer is the one that asks and the server
//! is `rein`, so it cannot be taken for a call from another computer.

use rein_mcp::HUB_SERVER_NAME;
use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::sharing::{ApprovalFilter, ConfirmationGate, ShareCall};
use rein_protocol::{Event, HostId};
use serde_json::Value;

use super::super::AgentToolsProvider;
use super::EnvironmentServices;

/// The longest request a card shows whole. The gate cuts its preview at 1,024
/// characters; a request past this is refused, so nothing the person approves
/// can hide behind the cut.
const MAX_SHOWN_CHARS: usize = 1_000;

/// Withdraws the card when the call ends without an answer: the agent
/// stopped, or the session went away.
struct Card<'a> {
    gate: &'a dyn ConfirmationGate,
    host: HostId,
}

impl Drop for Card<'_> {
    fn drop(&mut self) {
        // Only one of these cards is up at a time, so this names just it. An
        // answered card is already gone.
        self.gate
            .cancel_matching(&ApprovalFilter::grant(HUB_SERVER_NAME, self.host.clone()));
    }
}

impl AgentToolsProvider {
    /// Shows the person `shown` and returns only once they approved it, in
    /// the turn that asked. Callers check again afterwards that what was
    /// approved is still what is there.
    pub(in super::super) async fn environment_ask(
        &self,
        services: &EnvironmentServices,
        scope: &McpScope,
        tool: &str,
        shown: Value,
    ) -> Result<(), ToolError> {
        if shown.to_string().chars().count() > MAX_SHOWN_CHARS {
            return Err(ToolError::invalid(
                "this is too long for the person to review on one card; make it shorter",
            ));
        }
        check_visible(&shown)?;
        let Ok(_one) = services.asking.try_lock() else {
            return Err(ToolError::tool(
                "The person is still looking at another request. Wait for its answer first.",
            ));
        };
        let caller = Self::calling_thread(scope)?;
        // Subscribed before the turn is read, so one that ends meanwhile is
        // not missed.
        let mut events = self.manager.subscribe_shared();
        let (Some(turn), None) = self.manager.tool_admission(&caller).await else {
            return Err(ToolError::tool(
                "Only a turn the person started can ask for this",
            ));
        };
        let call = ShareCall {
            device_id: None,
            peer_verified: false,
            machine: self.host.clone(),
            server: HUB_SERVER_NAME.to_owned(),
            tool: tool.to_owned(),
            arguments: Some(shown),
        };
        let approved = {
            let _card = Card {
                gate: services.gate.as_ref(),
                host: self.host.clone(),
            };
            let answer = services.gate.confirm(&call);
            tokio::pin!(answer);
            loop {
                tokio::select! {
                    approved = &mut answer => break approved,
                    event = events.recv() => match event {
                        Ok(wire) => {
                            if wire.thread_id == caller
                                && matches!(
                                    &wire.event,
                                    Event::TurnCompleted { turn_id, .. } if *turn_id == turn
                                )
                            {
                                break false;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            if self.manager.tool_admission(&caller).await.0.as_ref()
                                != Some(&turn)
                            {
                                break false;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break false,
                    },
                }
            }
        };
        if !approved {
            return Err(ToolError::tool(
                "The person did not approve this, so nothing changed. Do not ask again unless they tell you to.",
            ));
        }
        // The card can wait for two minutes: the turn may have been stopped,
        // or the thread's access lowered, just before the answer. The switch
        // is the one of whichever group the tool belongs to.
        let allowed = self
            .privileged_groups(&self.settings.settings())
            .iter()
            .any(|group| group.enabled && group.names.contains(&tool));
        if !allowed
            || !self.settings.is_enabled(scope.harness)
            || !self.authorized_caller(scope, Some(&turn)).await
        {
            return Err(ToolError::tool(
                "This turn ended or lost full access while the person decided, so nothing changed",
            ));
        }
        Ok(())
    }
}

/// Refuses text that would not read on the card as it is: control characters,
/// and the invisible or direction-changing ones that can disguise a command.
pub(in super::super) fn check_visible(value: &Value) -> Result<(), ToolError> {
    match value {
        Value::String(text) if text.chars().any(is_hidden) => Err(ToolError::invalid(
            "remove line breaks and invisible characters: the person must see exactly what they approve",
        )),
        Value::Array(items) => items.iter().try_for_each(check_visible),
        Value::Object(map) => map.values().try_for_each(check_visible),
        _ => Ok(()),
    }
}

fn is_hidden(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_that_would_hide_on_a_card_is_refused() {
        assert!(check_visible(&json!({"command": "npx", "args": ["-y", "größe ✓"]})).is_ok());
        for hidden in [
            "a\nb",
            "a\u{202E}b",
            "a\u{200B}b",
            "a\u{E0041}b",
            "\u{1b}[8m",
        ] {
            assert!(
                check_visible(&json!({"args": ["ok", hidden]})).is_err(),
                "{hidden:?}"
            );
        }
    }
}
