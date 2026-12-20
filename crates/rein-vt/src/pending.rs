//! The escape sequence or UTF-8 character the parser is still inside.
//!
//! PTY output arrives in arbitrary `read()` pieces, so the model's parser can
//! end a chunk halfway through `ESC[38;5;`, an OSC title or a multi-byte
//! character. A snapshot always ends in ground state, so a client that starts
//! from it would print the rest of that sequence as text. [`Pending`] mirrors
//! the state machine of the `vte` parser that `alacritty_terminal` uses and
//! keeps the bytes since it last left ground state; a snapshot appends them so
//! the client's parser ends up exactly where the model's is (t3code #41420).
//!
//! Controls the parser has already executed inside a sequence (a line feed in
//! the middle of a CSI, say) are left out: the snapshot already shows their
//! effect, and replaying them would run them twice.
//!
//! The same scan also follows the scroll region (DECSTBM), which
//! `alacritty_terminal` keeps private but a snapshot must restore.

/// Longest unfinished sequence a snapshot carries whole.
///
/// Past this only an introducer is kept that makes the client discard the
/// rest of the sequence, so one huge OSC 52 or DCS payload cannot grow every
/// resync (t3code #41420 uses the same 4,096-byte cap).
pub(crate) const MAX_PENDING_BYTES: usize = 4_096;

/// Most numbers a CSI may carry before `vte` ignores it.
const MAX_PARAMS: usize = 32;

/// Parser states, as in `vte` (after Paul Williams' DEC parser).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    /// The leading bytes of a UTF-8 character, waiting for the rest.
    Utf8,
    Escape,
    EscapeIntermediate,
    /// Every CSI sub-state: they all end on a byte in `0x40..=0x7E`.
    Csi,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsIgnore,
    DcsPassthrough,
    Osc,
    SosPmApc,
}

/// A scroll region that is not the whole screen: zero-based first line and
/// the line past the last one.
pub(crate) type Region = (usize, usize);

/// Tracks the unfinished tail of the output and the scroll region.
#[derive(Clone, Debug)]
pub(crate) struct Pending {
    state: State,
    /// Bytes since the parser last left ground state (or the start of the
    /// current UTF-8 character).
    bytes: Vec<u8>,
    /// Set once the sequence outgrew [`MAX_PENDING_BYTES`]: only the
    /// introducer stays, and later bytes of the same sequence are dropped.
    overflowed: bool,
    /// Screen height, which bounds the scroll region.
    rows: usize,
    region: Option<Region>,
}

impl Pending {
    /// A scanner in ground state for a screen `rows` lines high.
    pub(crate) fn new(rows: usize) -> Self {
        Self {
            state: State::Ground,
            bytes: Vec::new(),
            overflowed: false,
            rows,
            region: None,
        }
    }

    /// The bytes a client must parse after a snapshot to reach the model's
    /// parser state. Empty in ground state.
    pub(crate) fn tail(&self) -> &[u8] {
        if self.state == State::Ground {
            return &[];
        }
        &self.bytes
    }

    /// The scroll region, when it is not the whole screen.
    pub(crate) fn region(&self) -> Option<Region> {
        self.region
    }

    /// A resize resets the scroll region, as `alacritty_terminal` does.
    pub(crate) fn resize(&mut self, rows: usize) {
        self.rows = rows;
        self.region = None;
    }

    /// Scans bytes in the order the model's parser sees them.
    pub(crate) fn advance(&mut self, bytes: &[u8]) {
        let mut index = 0;
        while index < bytes.len() {
            if self.state == State::Ground {
                // Plain ASCII cannot leave ground state; skip it in one go.
                match bytes[index..]
                    .iter()
                    .position(|&byte| byte == 0x1B || byte >= 0x80)
                {
                    Some(offset) => index += offset,
                    None => return,
                }
            }
            self.byte(bytes[index]);
            index += 1;
        }
    }

    fn byte(&mut self, byte: u8) {
        match self.state {
            State::Ground => match byte {
                0x1B => self.escape(),
                0xC2..=0xF4 => {
                    self.bytes.clear();
                    self.bytes.push(byte);
                    self.overflowed = false;
                    self.state = State::Utf8;
                }
                // ASCII, or a byte that cannot start a character: the parser
                // prints or executes it and stays in ground state.
                _ => {}
            },
            State::Utf8 => self.utf8(byte),
            State::Escape => match byte {
                0x18 | 0x1A => self.ground(),
                0x1B => self.escape(),
                // Executed at once, without leaving the sequence.
                0x00..=0x1F => {}
                0x20..=0x2F => {
                    self.push(byte);
                    self.state = State::EscapeIntermediate;
                }
                b'P' => self.introduce(byte, State::DcsEntry),
                b'[' => self.introduce(byte, State::Csi),
                b']' => self.introduce(byte, State::Osc),
                b'X' | b'^' | b'_' => self.introduce(byte, State::SosPmApc),
                0x30..=0x7E => {
                    if byte == b'c' {
                        // RIS resets the scroll region with everything else.
                        self.region = None;
                    }
                    self.ground();
                }
                // DEL and bytes past ASCII are ignored here.
                _ => {}
            },
            State::EscapeIntermediate => match byte {
                0x18 | 0x1A => self.ground(),
                0x1B => self.escape(),
                0x00..=0x1F | 0x7F => {}
                0x20..=0x2F => self.push(byte),
                0x30..=0x7E => self.ground(),
                _ => {}
            },
            State::Csi => match byte {
                0x18 | 0x1A => self.ground(),
                0x1B => self.escape(),
                0x00..=0x1F | 0x7F => {}
                0x20..=0x3F => self.push(byte),
                0x40..=0x7E => {
                    self.csi_dispatch(byte);
                    self.ground();
                }
                _ => {}
            },
            State::DcsEntry | State::DcsParam | State::DcsIntermediate => {
                self.dcs_header(byte);
            }
            State::DcsIgnore | State::SosPmApc => match byte {
                0x18 | 0x1A => self.ground(),
                0x1B => self.escape(),
                // The parser drops everything else, and so does a client that
                // was put in the same state by the introducer.
                _ => {}
            },
            State::DcsPassthrough => match byte {
                0x18 | 0x1A | 0x9C => self.ground(),
                0x1B => self.escape(),
                0x00..=0x7E => self.push(byte),
                _ => {}
            },
            State::Osc => match byte {
                0x07 | 0x18 | 0x1A => self.ground(),
                // ESC ends the string (the parser dispatches it there) and
                // starts the escape that is normally `ESC \`.
                0x1B => self.escape(),
                0x00..=0x1F => {}
                _ => self.push(byte),
            },
        }
    }

    fn dcs_header(&mut self, byte: u8) {
        match byte {
            0x18 | 0x1A => self.ground(),
            0x1B => self.escape(),
            0x00..=0x1F | 0x7F => {}
            0x20..=0x2F => {
                self.push(byte);
                self.state = State::DcsIntermediate;
            }
            0x30..=0x3F => {
                self.push(byte);
                self.state = match (self.state, byte) {
                    (State::DcsIntermediate, _) => State::DcsIgnore,
                    (State::DcsParam, 0x3C..=0x3F) => State::DcsIgnore,
                    _ => State::DcsParam,
                };
            }
            0x40..=0x7E => {
                self.push(byte);
                self.state = State::DcsPassthrough;
            }
            _ => {}
        }
    }

    /// Follows `vte`'s UTF-8 handling: a valid prefix waits for more bytes,
    /// an invalid one is dropped (printed as U+FFFD) and the bytes after it
    /// are scanned again from ground state.
    fn utf8(&mut self, byte: u8) {
        self.bytes.push(byte);
        match std::str::from_utf8(&self.bytes) {
            Ok(_) => self.ground(),
            Err(error) => match error.error_len() {
                None => {}
                Some(invalid) => {
                    let rest: Vec<u8> = self.bytes[invalid..].to_vec();
                    self.ground();
                    for byte in rest {
                        self.byte(byte);
                    }
                }
            },
        }
    }

    fn ground(&mut self) {
        self.state = State::Ground;
        self.bytes.clear();
        self.overflowed = false;
    }

    /// ESC starts a new sequence from any state, abandoning the old one.
    fn escape(&mut self) {
        self.bytes.clear();
        self.bytes.push(0x1B);
        self.overflowed = false;
        self.state = State::Escape;
    }

    fn introduce(&mut self, byte: u8, state: State) {
        self.push(byte);
        self.state = state;
    }

    fn push(&mut self, byte: u8) {
        if self.overflowed {
            return;
        }
        if self.bytes.len() < MAX_PENDING_BYTES {
            self.bytes.push(byte);
            return;
        }
        // Keep the introducer, plus a byte that makes the client discard
        // the rest of the sequence instead of acting on a fragment of it:
        // `?` twice sends a CSI or DCS to its ignore state, and a non-digit
        // aborts an OSC. Strings that are ignored anyway keep their
        // introducer only.
        let introducer = self.bytes.get(1).copied();
        self.bytes.truncate(2);
        match introducer {
            Some(b'[') | Some(b'P') => self.bytes.extend_from_slice(b"??"),
            Some(b']') => self.bytes.push(b'!'),
            _ => {}
        }
        // The state itself still follows the model's parser, which keeps
        // reading the sequence until it ends.
        self.overflowed = true;
    }

    /// Notes the CSIs that change the scroll region.
    fn csi_dispatch(&mut self, final_byte: u8) {
        if self.overflowed {
            return;
        }
        let body = self.bytes.get(2..).unwrap_or_default();
        match final_byte {
            // DECSTBM: no private marker or intermediates.
            b'r' => {
                let Some(params) = params(body) else {
                    return;
                };
                let top = params.first().copied().filter(|&top| top != 0).unwrap_or(1) as usize;
                let bottom = params
                    .get(1)
                    .copied()
                    .filter(|&bottom| bottom != 0)
                    .map_or(self.rows, usize::from);
                // `alacritty_terminal`'s `set_scrolling_region`.
                if top >= bottom {
                    return;
                }
                let start = (top - 1).min(self.rows);
                let end = bottom.min(self.rows);
                self.region = (start != 0 || end != self.rows).then_some((start, end));
            }
            // DECCOLM (`CSI ? 3 h` / `l`) resets the region.
            b'h' | b'l' => {
                let Some(modes) = body.strip_prefix(b"?") else {
                    return;
                };
                if params(modes).is_some_and(|modes| modes.contains(&3)) {
                    self.region = None;
                }
            }
            _ => {}
        }
    }
}

/// The first number of each `;`-separated parameter, parsed as `vte` does;
/// `None` when the body carries anything but digits and separators, or more
/// numbers than `vte` accepts.
fn params(body: &[u8]) -> Option<Vec<u16>> {
    let mut values = 0usize;
    let mut params = Vec::new();
    let mut current: u16 = 0;
    let mut in_subparam = false;
    for &byte in body {
        match byte {
            b'0'..=b'9' => {
                current = current
                    .saturating_mul(10)
                    .saturating_add(u16::from(byte - b'0'));
            }
            b';' | b':' => {
                values += 1;
                if !in_subparam {
                    params.push(current);
                }
                in_subparam = byte == b':';
                current = 0;
            }
            _ => return None,
        }
    }
    values += 1;
    if !in_subparam {
        params.push(current);
    }
    (values <= MAX_PARAMS).then_some(params)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scanned(chunks: &[&[u8]]) -> Pending {
        let mut pending = Pending::new(24);
        for chunk in chunks {
            pending.advance(chunk);
        }
        pending
    }

    #[test]
    fn ground_state_has_no_tail() {
        assert!(
            scanned(&[b"plain text\r\n\x1b[31mred\x1b[0m"])
                .tail()
                .is_empty()
        );
        assert!(scanned(&[b"\x1b]0;title\x07after"]).tail().is_empty());
        assert!(scanned(&["日本語".as_bytes()]).tail().is_empty());
    }

    #[test]
    fn split_csi_keeps_its_parameters() {
        assert_eq!(scanned(&[b"text\x1b[38;5;"]).tail(), b"\x1b[38;5;");
        assert_eq!(scanned(&[b"\x1b", b"[1"]).tail(), b"\x1b[1");
        assert_eq!(scanned(&[b"\x1b[1", b"m"]).tail(), b"");
    }

    #[test]
    fn controls_executed_inside_a_sequence_are_not_replayed() {
        assert_eq!(scanned(&[b"\x1b[3\r\n1"]).tail(), b"\x1b[31");
    }

    #[test]
    fn split_utf8_keeps_its_leading_bytes() {
        let e_acute = "é".as_bytes();
        assert_eq!(scanned(&[b"caf", &e_acute[..1]]).tail(), &e_acute[..1]);
        let han = "語".as_bytes();
        assert_eq!(scanned(&[&han[..2]]).tail(), &han[..2]);
        assert!(scanned(&[&han[..2], &han[2..]]).tail().is_empty());
        // An invalid continuation drops the character; the byte after it is
        // scanned again and here starts an escape.
        assert_eq!(scanned(&[&han[..1], b"\x1b["]).tail(), b"\x1b[");
    }

    #[test]
    fn unterminated_strings_are_kept() {
        assert_eq!(scanned(&[b"\x1b]0;ti"]).tail(), b"\x1b]0;ti");
        assert_eq!(scanned(&[b"\x1bPq#0"]).tail(), b"\x1bPq#0");
        // The ESC of `ESC \` already ended the title.
        assert_eq!(scanned(&[b"\x1b]0;title\x1b"]).tail(), b"\x1b");
        assert!(scanned(&[b"\x1b]0;title\x1b\\"]).tail().is_empty());
        assert!(scanned(&[b"\x1b]0;title\x18"]).tail().is_empty());
    }

    #[test]
    fn an_oversized_sequence_keeps_only_a_discarding_introducer() {
        let mut long = b"\x1b]52;c;".to_vec();
        long.extend(std::iter::repeat_n(b'A', MAX_PENDING_BYTES * 2));
        assert_eq!(scanned(&[&long]).tail(), b"\x1b]!");
        let mut dcs = b"\x1bPq".to_vec();
        dcs.extend(std::iter::repeat_n(b'#', MAX_PENDING_BYTES));
        assert_eq!(scanned(&[&dcs]).tail(), b"\x1bP??");
        // The terminator still ends it.
        assert!(scanned(&[&long, b"\x07"]).tail().is_empty());
        // At the limit the sequence is still whole.
        let mut at_limit = b"\x1b]".to_vec();
        at_limit.resize(MAX_PENDING_BYTES, b'0');
        assert_eq!(scanned(&[&at_limit]).tail(), &at_limit[..]);
    }

    #[test]
    fn scroll_region_follows_decstbm_resize_and_reset() {
        assert_eq!(scanned(&[b"\x1b[2;10r"]).region(), Some((1, 10)));
        assert_eq!(scanned(&[b"\x1b[2;", b"10r"]).region(), Some((1, 10)));
        assert_eq!(scanned(&[b"\x1b[2;10r\x1b[r"]).region(), None);
        assert_eq!(scanned(&[b"\x1b[1;24r"]).region(), None);
        assert_eq!(scanned(&[b"\x1b[5;99r"]).region(), Some((4, 24)));
        // Invalid, private or with intermediates: not DECSTBM.
        assert_eq!(scanned(&[b"\x1b[10;2r"]).region(), None);
        assert_eq!(scanned(&[b"\x1b[?2;10r"]).region(), None);
        assert_eq!(scanned(&[b"\x1b[2;10 r"]).region(), None);
        assert_eq!(scanned(&[b"\x1b[2;10r\x1bc"]).region(), None);
        assert_eq!(scanned(&[b"\x1b[2;10r\x1b[?1;3h"]).region(), None);
        let mut pending = scanned(&[b"\x1b[2;10r"]);
        pending.resize(30);
        assert_eq!(pending.region(), None);
    }
}
