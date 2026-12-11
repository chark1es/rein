//! The account's "Sync skills and MCP servers" switch as a daemon tracks it
//! (ADR-135, ADR-136).
//!
//! rein-connect decides the switch; a daemon only remembers what it last
//! read or was told, per Connect session. Skills sync and MCP sync each keep
//! one [`LibrarySyncView`] and follow the same rules: a notice or an answer
//! older than the revision already known changes nothing, a new session
//! starts the view over, and every change moves an epoch that a running
//! sync compares right before each request it sends.
//!
//! Plain state, no I/O: the sync loops in `rein-skills` and `rein-mcp` hold
//! it under their own locks.

/// The account's switch as rein-connect has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LibrarySwitch {
    /// On or off.
    pub on: bool,
    /// Grows with every write of the switch; `None` from a relay that
    /// predates it (which always syncs).
    pub revision: Option<i64>,
}

impl LibrarySwitch {
    /// What a relay without the switch amounts to: always on.
    pub const ALWAYS_ON: Self = Self {
        on: true,
        revision: None,
    };
}

/// The switch as a daemon knows it, for the Connect session all of one
/// library's sync state belongs to now. Another session starts it over
/// ([`Self::reset`]): nothing one session said counts for another.
#[derive(Clone, Debug, Default)]
pub struct LibrarySyncView {
    /// The Connect session the sync state belongs to; `None` while signed
    /// out.
    pub session: Option<String>,
    /// `None` until the daemon asked or was told, or after connect refused.
    pub on: Option<bool>,
    /// The newest switch revision seen. A notice or answer older than it is
    /// ignored.
    pub revision: Option<i64>,
    /// Moves whenever what the daemon knows of the switch changes, and with
    /// every new session.
    pub epoch: u64,
}

impl LibrarySyncView {
    /// A view of `session` that knows nothing of its switch yet.
    pub fn of(session: Option<String>) -> Self {
        Self {
            session,
            ..Self::default()
        }
    }

    /// Takes what rein-connect said, unless it is older than what is
    /// known. Returns whether anything changed.
    pub fn accept(&mut self, switch: LibrarySwitch) -> bool {
        if let (Some(known), Some(said)) = (self.revision, switch.revision)
            && said < known
        {
            return false;
        }
        if self.on == Some(switch.on) && self.revision == switch.revision {
            return false;
        }
        self.on = Some(switch.on);
        self.revision = switch.revision.or(self.revision);
        self.epoch += 1;
        true
    }

    /// Makes this the view of `session`, knowing nothing of its switch yet.
    /// The epoch moves, so nothing a sync of the last session still holds
    /// counts.
    pub fn reset(&mut self, session: Option<String>) {
        self.session = session;
        self.on = None;
        self.revision = None;
        self.epoch += 1;
    }

    /// Whether this is the view of `session`.
    pub fn is_of(&self, session: &str) -> bool {
        self.session.as_deref() == Some(session)
    }

    /// Connect refused a sync as off: what the daemon knew is stale, and the
    /// switch is unknown until it is read again.
    pub fn refused(&mut self) {
        self.on = None;
        self.epoch += 1;
    }

    /// Whether the switch is known on and has not moved since `epoch` (nor
    /// has the session: a new one moves the epoch too).
    pub fn unchanged_since(&self, epoch: u64) -> bool {
        self.epoch == epoch && self.on == Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_revision_changes_nothing() {
        let mut view = LibrarySyncView::of(Some("a".into()));
        assert!(view.accept(LibrarySwitch {
            on: false,
            revision: Some(4),
        }));
        let epoch = view.epoch;
        assert!(!view.accept(LibrarySwitch {
            on: true,
            revision: Some(3),
        }));
        assert_eq!(view.on, Some(false));
        assert_eq!(view.epoch, epoch);
        assert!(view.accept(LibrarySwitch {
            on: true,
            revision: Some(5),
        }));
        assert!(view.unchanged_since(view.epoch));
    }

    #[test]
    fn a_new_session_starts_over() {
        let mut view = LibrarySyncView::of(Some("a".into()));
        view.accept(LibrarySwitch {
            on: true,
            revision: Some(9),
        });
        let epoch = view.epoch;
        view.reset(Some("b".into()));
        assert!(view.is_of("b"));
        assert_eq!(view.on, None);
        assert!(!view.unchanged_since(epoch));
    }
}
