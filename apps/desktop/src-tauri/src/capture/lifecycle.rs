//! Consent and the shortcut's life, as pure rules (ADR-154).
//!
//! Std only, so the tests run without Tauri. Every rule fails closed:
//!
//! - [`Gate`]: a capture keeps what the person allowed when it started *and*
//!   still allows when it ends. Turning capture off drops the result;
//!   turning app text off drops the text.
//! - [`ShortcutSlot`]: a chord is forgotten only once unregistering it
//!   worked, and a callback from an older registration does nothing.
//! - [`wants_capture`]: the second-launch flag exists for Wayland desktops
//!   without the GlobalShortcuts portal, and only as `rein --capture-window`.
//! - [`portal_outcome`]: the portal's answer counts only if it bound rein's
//!   own shortcut to a real trigger.

// Each platform uses only its own rules.
#![allow(dead_code)]

use std::fmt::Display;

use super::settings::{CaptureSettings, Os};

/// The command-line flag a second launch passes to capture (for a desktop
/// shortcut on Wayland desktops without the GlobalShortcuts portal).
pub const CAPTURE_FLAG: &str = "--capture-window";

/// Whether a second launch's arguments ask for a capture: exactly
/// `rein --capture-window`, on Linux under Wayland. macOS and Windows have
/// the OS hot-key API, so there the flag is refused; any other argument
/// (a file, a `rein://` link) makes it an ordinary launch.
pub fn wants_capture(argv: &[String], os: Os, wayland: bool) -> bool {
    os == Os::Linux && wayland && argv.len() == 2 && argv[1] == CAPTURE_FLAG
}

/// What a running capture was allowed when it started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    epoch: u64,
    text_epoch: u64,
    pub include_text: bool,
}

/// What the person allows now. Every revocation moves an epoch, so a ticket
/// from before it no longer passes.
#[derive(Debug, Default)]
pub struct Gate {
    enabled: bool,
    include_text: bool,
    /// Moves when capture is turned off.
    epoch: u64,
    /// Moves when app text is turned off (or capture is).
    text_epoch: u64,
}

/// What a finished capture may keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// Capture was turned off while it ran: nothing.
    Nothing,
    /// The picture; the text only when `text` is true.
    Picture { text: bool },
}

impl Gate {
    pub fn new(settings: &CaptureSettings) -> Self {
        let mut gate = Self::default();
        gate.update(settings);
        gate
    }

    /// Follows the saved choices; returns what was revoked.
    pub fn update(&mut self, settings: &CaptureSettings) -> Revoked {
        let revoked = Revoked {
            capture: self.enabled && !settings.enabled,
            text: self.enabled
                && self.include_text
                && (!settings.include_app_text || !settings.enabled),
        };
        if revoked.capture {
            self.epoch += 1;
        }
        if revoked.text {
            self.text_epoch += 1;
        }
        self.enabled = settings.enabled;
        self.include_text = settings.include_app_text;
        revoked
    }

    /// A capture may start: what it is allowed. None while capture is off.
    pub fn begin(&self) -> Option<Ticket> {
        self.enabled.then_some(Ticket {
            epoch: self.epoch,
            text_epoch: self.text_epoch,
            include_text: self.include_text,
        })
    }

    /// What a capture that started with `ticket` may keep now.
    pub fn keep(&self, ticket: Ticket) -> Keep {
        if !self.enabled || ticket.epoch != self.epoch {
            return Keep::Nothing;
        }
        Keep::Picture {
            text: ticket.include_text && self.include_text && ticket.text_epoch == self.text_epoch,
        }
    }
}

/// What one settings change took back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Revoked {
    pub capture: bool,
    pub text: bool,
}

/// The settings to run with after a save: `next` when it was saved;
/// otherwise only the parts of `next` that take something back (turning
/// capture or app text off count at once, saved or not), never the parts
/// that give more.
pub fn after_save(
    current: &CaptureSettings,
    next: &CaptureSettings,
    saved: bool,
) -> CaptureSettings {
    if saved {
        return next.clone();
    }
    CaptureSettings {
        enabled: current.enabled && next.enabled,
        include_app_text: current.include_app_text && next.include_app_text,
        shortcut: current.shortcut.clone(),
    }
}

/// The OS hot-key registrar, as the shortcut slot drives it.
pub trait Registrar {
    type Error: Display;
    /// Registers `accelerator`; its callbacks carry `generation`.
    fn register(&mut self, accelerator: &str, generation: u64) -> Result<(), Self::Error>;
    fn unregister(&mut self, accelerator: &str) -> Result<(), Self::Error>;
    /// Whether a chord whose unregister failed is still known to the
    /// registrar, so a later try can release it. global-hotkey 0.8 on macOS
    /// drops its handle *before* asking the OS, so there a retry "succeeds"
    /// without releasing anything, and the chord is uncertain until rein
    /// restarts.
    fn keeps_failed(&self) -> bool {
        true
    }
}

/// How applying a shortcut went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The new chord could not be registered (another app holds it).
    pub taken: bool,
    /// An older chord could not be released; it stays tracked and silent.
    pub stuck: bool,
    /// What went wrong, for the log.
    pub problems: Vec<String>,
}

/// Why the shortcut is not active although capture is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutError {
    /// Another app or the system already holds the chord.
    Taken,
    /// The desktop has no GlobalShortcuts portal, or it failed.
    PortalUnavailable,
    /// The desktop answered without binding rein's shortcut.
    Declined,
}

/// What Settings is told after the slot changed hands: whether the wanted
/// chord could be registered and, on its own, whether an older chord is
/// stuck. Neither hides the other: a stuck chord needs a restart, a taken
/// one another choice, and both can happen in one change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShortcutReport {
    pub error: Option<ShortcutError>,
    pub stuck: bool,
}

impl ShortcutReport {
    pub fn of(applied: &Applied) -> Self {
        Self {
            error: applied.taken.then_some(ShortcutError::Taken),
            stuck: applied.stuck,
        }
    }
}

/// The one chord rein holds, and any it could not let go of.
#[derive(Debug, Default)]
pub struct ShortcutSlot {
    current: Option<(String, u64)>,
    /// Chords whose unregister failed: still registered with the OS, so
    /// still tracked, but their callbacks are refused.
    stuck: Vec<(String, u64)>,
    /// Chords whose unregister failed with a registrar that forgot them
    /// (`Registrar::keeps_failed` is false): never retried, never adopted,
    /// and reported as stuck until rein restarts.
    lost: Vec<String>,
    generation: u64,
}

impl ShortcutSlot {
    /// Holds `want` (or nothing), releasing every other chord first.
    pub fn apply<R: Registrar>(&mut self, want: Option<&str>, registrar: &mut R) -> Applied {
        let mut applied = Applied::default();
        // Chords that would not let go before get another try; one that is
        // wanted again is still registered, so it is simply held again.
        let mut adopted = None;
        let mut still = Vec::new();
        let keeps_failed = registrar.keeps_failed();
        for (accelerator, generation) in std::mem::take(&mut self.stuck) {
            if Some(accelerator.as_str()) == want && adopted.is_none() {
                adopted = Some((accelerator, generation));
                continue;
            }
            if let Err(error) = registrar.unregister(&accelerator) {
                applied.problems.push(format!("{accelerator}: {error}"));
                still.push((accelerator, generation));
            }
        }
        self.stuck = still;
        if adopted.is_none() {
            if let Some((held, _)) = &self.current {
                if Some(held.as_str()) == want {
                    applied.stuck = self.stuck();
                    return applied;
                }
            }
        }
        if let Some((previous, generation)) = self.current.take() {
            if let Err(error) = registrar.unregister(&previous) {
                applied.problems.push(format!("{previous}: {error}"));
                if keeps_failed {
                    self.stuck.push((previous, generation));
                } else {
                    self.lost.push(previous);
                }
            }
        }
        if let Some(held) = adopted {
            self.current = Some(held);
        } else if let Some(want) = want {
            self.generation += 1;
            match registrar.register(want, self.generation) {
                Ok(()) => self.current = Some((want.to_owned(), self.generation)),
                Err(error) => {
                    applied.problems.push(format!("{want}: {error}"));
                    applied.taken = true;
                }
            }
        }
        applied.stuck = self.stuck();
        applied
    }

    /// Whether a callback registered as `generation` for `accelerator` is
    /// the live one.
    pub fn is_live(&self, accelerator: &str, generation: u64) -> bool {
        self.current
            .as_ref()
            .is_some_and(|(held, live)| held == accelerator && *live == generation)
    }

    /// The live registration's generation; 0 (never issued) when none is.
    pub fn live_generation(&self) -> u64 {
        self.current
            .as_ref()
            .map_or(0, |(_, generation)| *generation)
    }

    /// Whether any chord is still stuck with the OS.
    pub fn stuck(&self) -> bool {
        !self.stuck.is_empty() || !self.lost.is_empty()
    }
}

/// What the GlobalShortcuts portal made of rein's shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortalState {
    /// Nothing asked for (capture is off).
    Idle,
    /// Waiting for the desktop's answer.
    Pending,
    /// Bound; `trigger` is how the desktop describes it, and `chord` the
    /// keys that description names, as far as rein can tell.
    Bound { trigger: String, chord: Effective },
    /// The desktop answered without rein's shortcut, or the person said no.
    Declined,
    /// No portal, or it failed.
    Unavailable,
}

/// Reads the portal's answer: rein's shortcut id with a trigger the
/// desktop describes. Anything else is `Declined`.
pub fn portal_outcome<'a>(
    expected_id: &str,
    returned: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> PortalState {
    returned
        .into_iter()
        .find(|(id, _)| *id == expected_id)
        .and_then(|(_, trigger)| super::text::clean_label(trigger))
        .map_or(PortalState::Declined, |trigger| PortalState::Bound {
            chord: effective_chord(&trigger),
            trigger,
        })
}

/// The keys a desktop actually bound, read from its description of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effective {
    /// A chord in rein's form (`mod+shift+alt+c`; on Linux `mod` is Ctrl),
    /// which the view checks against its own commands and reserves.
    Chord(String),
    /// Keys no rein command can use (Super, or no Ctrl or Alt): nothing to
    /// reserve, and nothing they can take from rein.
    Outside,
    /// A description rein cannot read, so it cannot tell which keys the
    /// desktop took.
    Unknown,
}

/// Reads a portal's trigger description: `Ctrl+Alt+M`, `<Control><Alt>m`,
/// `Shift+Super+F5`. Anything it does not fully understand is `Unknown`.
pub fn effective_chord(description: &str) -> Effective {
    let mut tokens: Vec<String> = Vec::new();
    let mut rest = description.trim();
    // GTK accelerator form: modifiers in angle brackets, then the key.
    while let Some(after) = rest.strip_prefix('<') {
        let Some(end) = after.find('>') else {
            return Effective::Unknown;
        };
        tokens.push(after[..end].trim().to_ascii_lowercase());
        rest = after[end + 1..].trim_start();
    }
    if rest.is_empty() {
        return Effective::Unknown;
    }
    if tokens.is_empty() {
        // `Ctrl+Plus` names the plus key; a bare trailing `+` does too.
        let (head, key) = match rest.strip_suffix("++") {
            Some(head) => (head, "+"),
            None => match rest.rsplit_once('+') {
                Some((head, key)) => (head, key),
                None => ("", rest),
            },
        };
        tokens.extend(
            head.split('+')
                .map(|token| token.trim().to_ascii_lowercase())
                .filter(|token| !token.is_empty()),
        );
        rest = key;
    }
    let (mut ctrl, mut shift, mut alt, mut outside) = (false, false, false, false);
    for token in &tokens {
        let flag = match token.as_str() {
            "ctrl" | "control" | "primary" => &mut ctrl,
            "shift" => &mut shift,
            "alt" | "mod1" | "option" => &mut alt,
            "super" | "meta" | "logo" | "win" | "windows" | "hyper" | "mod4" => &mut outside,
            _ => return Effective::Unknown,
        };
        if std::mem::replace(flag, true) && !matches!(token.as_str(), "super" | "meta") {
            // The same modifier twice is not a chord rein understands.
            return Effective::Unknown;
        }
    }
    let key = rest.trim().to_ascii_lowercase();
    let key = match key.as_str() {
        "plus" => "+".to_owned(),
        "comma" => ",".to_owned(),
        "period" => ".".to_owned(),
        "slash" => "/".to_owned(),
        "space" => "space".to_owned(),
        _ => key,
    };
    let single = key.chars().count() == 1 && key.chars().all(|c| c.is_ascii_graphic());
    let function = key
        .strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n));
    if !(single || function || key == "space") {
        return Effective::Unknown;
    }
    if outside || (!ctrl && !alt) {
        return Effective::Outside;
    }
    let mut chord = Vec::new();
    if ctrl {
        chord.push("mod");
    }
    if shift {
        chord.push("shift");
    }
    if alt {
        chord.push("alt");
    }
    chord.push(&key);
    Effective::Chord(chord.join("+"))
}

/// Whether a new bind is needed: not when the same trigger is already bound
/// or waiting, so turning app text on or off never asks the desktop again.
pub fn needs_rebind(bound_trigger: Option<&str>, state: &PortalState, want: &str) -> bool {
    let live = matches!(state, PortalState::Pending | PortalState::Bound { .. });
    !(live && bound_trigger == Some(want))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn the_flag_works_only_alone_and_only_on_wayland() {
        assert!(wants_capture(
            &argv(&["rein", "--capture-window"]),
            Os::Linux,
            true
        ));
        // Mixed with anything else, it is an ordinary launch.
        for mixed in [
            &["rein", "--capture-window", "rein://x"][..],
            &["rein", "rein://x", "--capture-window"],
            &["rein", "--capture-window", "--capture-window"],
            &["rein", "--capture-window=1"],
            &["--capture-window"],
            &["rein"],
        ] {
            assert!(!wants_capture(&argv(mixed), Os::Linux, true), "{mixed:?}");
        }
        // X11, macOS and Windows refuse it.
        let alone = argv(&["rein", "--capture-window"]);
        assert!(!wants_capture(&alone, Os::Linux, false));
        assert!(!wants_capture(&alone, Os::Mac, true));
        assert!(!wants_capture(&alone, Os::Windows, true));
    }

    fn settings(enabled: bool, text: bool) -> CaptureSettings {
        CaptureSettings {
            enabled,
            include_app_text: text,
            ..CaptureSettings::default()
        }
    }

    #[test]
    fn turning_capture_off_drops_a_capture_in_flight() {
        let mut gate = Gate::new(&settings(true, true));
        let ticket = gate.begin().unwrap();
        let revoked = gate.update(&settings(false, true));
        assert!(revoked.capture && revoked.text);
        assert_eq!(gate.keep(ticket), Keep::Nothing);
        // On again before it finished: still nothing for the old ticket.
        gate.update(&settings(true, true));
        assert_eq!(gate.keep(ticket), Keep::Nothing);
        assert_eq!(
            gate.keep(gate.begin().unwrap()),
            Keep::Picture { text: true }
        );
        assert_eq!(Gate::new(&settings(false, true)).begin(), None);
    }

    #[test]
    fn turning_app_text_off_drops_the_text_only() {
        let mut gate = Gate::new(&settings(true, true));
        let ticket = gate.begin().unwrap();
        let revoked = gate.update(&settings(true, false));
        assert_eq!(
            revoked,
            Revoked {
                capture: false,
                text: true
            }
        );
        assert_eq!(gate.keep(ticket), Keep::Picture { text: false });
        // Turned back on: the old ticket's text stays dropped.
        gate.update(&settings(true, true));
        assert_eq!(gate.keep(ticket), Keep::Picture { text: false });
        // A capture that never asked for text gets none.
        let mut gate = Gate::new(&settings(true, false));
        let plain = gate.begin().unwrap();
        gate.update(&settings(true, true));
        assert_eq!(gate.keep(plain), Keep::Picture { text: false });
    }

    #[test]
    fn a_failed_save_still_takes_back_but_never_gives_more() {
        let on = settings(true, true);
        assert_eq!(
            after_save(&on, &settings(false, true), false),
            settings(false, true)
        );
        assert_eq!(
            after_save(&on, &settings(true, false), false),
            settings(true, false)
        );
        let off = settings(false, false);
        assert_eq!(after_save(&off, &settings(true, false), false), off);
        let mut moved = on.clone();
        moved.shortcut = "mod+shift+k".to_owned();
        assert_eq!(after_save(&on, &moved, false), on);
        assert_eq!(after_save(&on, &moved, true), moved);
    }

    #[derive(Default)]
    struct FakeRegistrar {
        held: Vec<String>,
        refuse_register: Vec<String>,
        refuse_unregister: Vec<String>,
    }

    impl Registrar for FakeRegistrar {
        type Error = &'static str;
        fn register(&mut self, accelerator: &str, _generation: u64) -> Result<(), &'static str> {
            if self.refuse_register.iter().any(|item| item == accelerator) {
                return Err("taken");
            }
            self.held.push(accelerator.to_owned());
            Ok(())
        }
        fn unregister(&mut self, accelerator: &str) -> Result<(), &'static str> {
            if self
                .refuse_unregister
                .iter()
                .any(|item| item == accelerator)
            {
                return Err("busy");
            }
            self.held.retain(|item| item != accelerator);
            Ok(())
        }
    }

    #[test]
    fn a_chord_is_forgotten_only_once_it_is_released() {
        let mut os = FakeRegistrar::default();
        let mut slot = ShortcutSlot::default();
        assert_eq!(slot.apply(Some("A"), &mut os), Applied::default());
        assert!(slot.is_live("A", 1));
        assert_eq!(slot.live_generation(), 1);
        // A will not let go: B is registered, A stays tracked but silent.
        os.refuse_unregister.push("A".to_owned());
        let applied = slot.apply(Some("B"), &mut os);
        assert!(applied.stuck && !applied.taken);
        assert_eq!(applied.problems.len(), 1);
        assert!(slot.is_live("B", 2));
        assert!(
            !slot.is_live("A", 1),
            "the old registration's callbacks are refused"
        );
        assert!(slot.stuck());
        // Turning capture off: B goes, A is retried and still stuck.
        let applied = slot.apply(None, &mut os);
        assert!(applied.stuck);
        assert!(!slot.is_live("B", 2));
        assert_eq!(slot.live_generation(), 0);
        assert_eq!(os.held, vec!["A".to_owned()]);
        // Once the OS lets go, the slot is clean.
        os.refuse_unregister.clear();
        assert_eq!(slot.apply(None, &mut os), Applied::default());
        assert!(os.held.is_empty() && !slot.stuck());
    }

    #[test]
    fn a_stuck_chord_wanted_again_is_held_again() {
        let mut os = FakeRegistrar::default();
        let mut slot = ShortcutSlot::default();
        slot.apply(Some("A"), &mut os);
        os.refuse_unregister.push("A".to_owned());
        slot.apply(None, &mut os);
        assert!(slot.stuck() && !slot.is_live("A", 1));
        let applied = slot.apply(Some("A"), &mut os);
        assert!(!applied.taken && !applied.stuck);
        assert!(slot.is_live("A", 1));
    }

    /// global-hotkey 0.8 on macOS: a failed unregister forgets the chord,
    /// and unregistering a chord it does not know "succeeds".
    #[derive(Default)]
    struct ForgetfulRegistrar {
        known: Vec<String>,
        refuse_unregister: Vec<String>,
    }

    impl Registrar for ForgetfulRegistrar {
        type Error = &'static str;
        fn register(&mut self, accelerator: &str, _generation: u64) -> Result<(), &'static str> {
            self.known.push(accelerator.to_owned());
            Ok(())
        }
        fn unregister(&mut self, accelerator: &str) -> Result<(), &'static str> {
            let Some(index) = self.known.iter().position(|item| item == accelerator) else {
                return Ok(());
            };
            self.known.remove(index);
            if self
                .refuse_unregister
                .iter()
                .any(|item| item == accelerator)
            {
                return Err("busy");
            }
            Ok(())
        }
        fn keeps_failed(&self) -> bool {
            false
        }
    }

    #[test]
    fn a_registrar_that_forgets_a_failed_chord_leaves_it_stuck_until_restart() {
        let mut os = ForgetfulRegistrar::default();
        let mut slot = ShortcutSlot::default();
        slot.apply(Some("A"), &mut os);
        os.refuse_unregister.push("A".to_owned());
        assert!(slot.apply(None, &mut os).stuck);
        // The OS would let go now, but the registrar no longer knows A, so a
        // retry would only pretend: still stuck, every time.
        os.refuse_unregister.clear();
        assert!(slot.apply(None, &mut os).stuck);
        assert!(slot.apply(Some("B"), &mut os).stuck);
        assert!(slot.stuck());
        // Wanting A again registers it afresh rather than adopting a
        // registration nobody holds.
        let applied = slot.apply(Some("A"), &mut os);
        assert!(applied.stuck && !applied.taken);
        assert!(slot.is_live("A", 3));
    }

    #[test]
    fn a_stuck_chord_and_a_taken_replacement_are_both_reported() {
        let mut os = FakeRegistrar::default();
        let mut slot = ShortcutSlot::default();
        slot.apply(Some("A"), &mut os);
        // macOS cannot release A, and B belongs to another app.
        os.refuse_unregister.push("A".to_owned());
        os.refuse_register.push("B".to_owned());
        let report = ShortcutReport::of(&slot.apply(Some("B"), &mut os));
        assert_eq!(
            report,
            ShortcutReport {
                error: Some(ShortcutError::Taken),
                stuck: true,
            }
        );
        // B freed up: the taken error goes, the stuck A is still reported.
        os.refuse_register.clear();
        let report = ShortcutReport::of(&slot.apply(Some("B"), &mut os));
        assert_eq!(
            report,
            ShortcutReport {
                error: None,
                stuck: true,
            }
        );
    }

    #[test]
    fn a_taken_chord_is_reported_and_never_live() {
        let mut os = FakeRegistrar {
            refuse_register: vec!["A".to_owned()],
            ..FakeRegistrar::default()
        };
        let mut slot = ShortcutSlot::default();
        let applied = slot.apply(Some("A"), &mut os);
        assert!(applied.taken && !applied.stuck);
        assert!(!slot.is_live("A", 1));
        // The same chord again tries again rather than claiming it is held.
        os.refuse_register.clear();
        assert_eq!(slot.apply(Some("A"), &mut os), Applied::default());
        assert!(slot.is_live("A", 2));
    }

    #[test]
    fn the_portal_must_bind_reins_own_shortcut() {
        assert_eq!(
            portal_outcome("capture-window", [("capture-window", "Ctrl+Shift+Alt+C")]),
            PortalState::Bound {
                trigger: "Ctrl+Shift+Alt+C".to_owned(),
                chord: Effective::Chord("mod+shift+alt+c".to_owned()),
            }
        );
        assert_eq!(portal_outcome("capture-window", []), PortalState::Declined);
        assert_eq!(
            portal_outcome("capture-window", [("other", "Ctrl+K")]),
            PortalState::Declined
        );
        assert_eq!(
            portal_outcome("capture-window", [("capture-window", " \u{200B} ")]),
            PortalState::Declined
        );
    }

    #[test]
    fn the_effective_chord_is_read_from_what_the_desktop_bound() {
        let chord = |value: &str| Effective::Chord(value.to_owned());
        // A reassignment onto rein's model picker chord is read as that chord,
        // so the view can see the clash.
        assert_eq!(effective_chord("Ctrl+Alt+M"), chord("mod+alt+m"));
        assert_eq!(
            effective_chord("Shift+Ctrl+Alt+C"),
            chord("mod+shift+alt+c")
        );
        assert_eq!(
            effective_chord("<Control><Shift><Alt>c"),
            chord("mod+shift+alt+c")
        );
        assert_eq!(effective_chord("<Primary>F5"), chord("mod+f5"));
        assert_eq!(effective_chord("Ctrl++"), chord("mod++"));
        assert_eq!(effective_chord("Ctrl+Alt+Plus"), chord("mod+alt++"));
        // Super, or neither Ctrl nor Alt: nothing rein's commands can use.
        assert_eq!(effective_chord("Super+Shift+C"), Effective::Outside);
        assert_eq!(effective_chord("Meta+Ctrl+C"), Effective::Outside);
        assert_eq!(effective_chord("Shift+F5"), Effective::Outside);
        // Anything rein cannot fully read cannot be checked.
        for unreadable in [
            "",
            "Press the Print key",
            "Ctrl+Ctrl+C",
            "Hyper+",
            "<Control",
            "Ctrl+Alt+PageDown",
            "Fn+Ctrl+C",
        ] {
            assert_eq!(
                effective_chord(unreadable),
                Effective::Unknown,
                "{unreadable}"
            );
        }
    }

    #[test]
    fn an_unchanged_trigger_is_not_bound_again() {
        let bound = PortalState::Bound {
            trigger: "x".to_owned(),
            chord: Effective::Unknown,
        };
        assert!(!needs_rebind(Some("CTRL+ALT+c"), &bound, "CTRL+ALT+c"));
        assert!(!needs_rebind(
            Some("CTRL+ALT+c"),
            &PortalState::Pending,
            "CTRL+ALT+c"
        ));
        assert!(needs_rebind(Some("CTRL+ALT+c"), &bound, "CTRL+ALT+d"));
        assert!(needs_rebind(
            Some("CTRL+ALT+c"),
            &PortalState::Declined,
            "CTRL+ALT+c"
        ));
        assert!(needs_rebind(
            Some("CTRL+ALT+c"),
            &PortalState::Unavailable,
            "CTRL+ALT+c"
        ));
        assert!(needs_rebind(None, &PortalState::Idle, "CTRL+ALT+c"));
    }
}
