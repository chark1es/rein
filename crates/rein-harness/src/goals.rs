//! What a harness's own goal feature reports (ADR-144).

/// One change a harness's own `/goal` reported.
///
/// Claude Code runs `/goal` itself: a Stop hook asks a model whether the goal
/// is met each time the agent would end its turn, and keeps the turn going
/// while it is not. In print mode the CLI says what happened only in its
/// transcript, so the adapter reads these from it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NativeGoalReport {
    /// A goal was set (`Goal set: …`).
    Set {
        /// The goal, as the harness keeps it.
        objective: String,
    },
    /// `/goal` with no argument answered with the goal it pursues.
    Active {
        /// The goal.
        objective: String,
    },
    /// The goal check found the goal not met yet and kept the agent working.
    NotMet {
        /// The goal the check named (`[<objective>]: `); the daemon ignores
        /// feedback for any other.
        objective: String,
        /// The check's reason, when it gave one.
        reason: Option<String>,
    },
    /// The agent paused the goal until the person's next message, because
    /// only the person can remove what blocks it.
    Paused {
        /// What the agent said it needs.
        reason: Option<String>,
    },
    /// The goal was removed (`/goal clear`), or there was none.
    Cleared,
    /// The harness dropped the goal after an error it cannot recover from (a
    /// context, auth or billing failure).
    Dropped {
        /// The harness's message.
        message: String,
    },
}
