//! The escape sequence or UTF-8 character a viewer's parser is still inside.
//!
//! PTY output arrives in arbitrary `read()` pieces, so a chunk can end halfway
//! through `ESC[38;5;`, an OSC title or a multi-byte character. A snapshot
//! always ends in ground state, so a client that starts from it would print
//! the rest of that sequence as text. [`Pending`] keeps the bytes since the
//! viewer's parser last left ground state; a snapshot appends them so the
//! client's parser ends up exactly where a viewer that saw every byte is
//! (t3code #41420).
//!
//! The tail is replayed into xterm.js, so the scan mirrors xterm.js 6's parser
//! rather than the `vte` parser the model uses. The two differ where it
//! matters: xterm.js decodes UTF-8 before it parses, so an encoded C1 control
//! (U+009C, U+009B, …) ends or starts a sequence in every state, while a lone
//! byte in `0x80..=0x9F` is not UTF-8 and is dropped. `vte` keeps the encoded
//! C1 controls as string data, and a tail built from its view would replay an
//! OSC's end and the CSI after it as one unfinished title.
//!
//! Controls xterm.js executes inside a sequence (a line feed in the middle of
//! a CSI, say) are left out: the snapshot already shows their effect, and
//! replaying them would run them twice.
//!
//! The same scan follows the scroll region (DECSTBM), which
//! `alacritty_terminal` keeps private but a snapshot must restore, and whether
//! a program explicitly turned cursor blinking on or off (`?12h` / `?12l`).

/// Longest unfinished sequence a snapshot carries whole.
///
/// Past this only an introducer is kept that makes the client discard the
/// rest of the sequence, so one huge OSC 52 or DCS payload cannot grow every
/// resync (t3code #41420 uses the same 4,096-byte cap).
pub(crate) const MAX_PENDING_BYTES: usize = 4_096;

/// Most numbers a CSI may carry before it is no DECSTBM of ours.
const MAX_PARAMS: usize = 32;

/// Parser states, as in xterm.js's `EscapeSequenceParser` (after Paul
/// Williams' DEC parser).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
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

/// A complete query xterm can answer, named by the output where it started.
/// The ordinal counts *answers*, including each slot in a palette query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// First chunk of the control sequence.
    pub position: u64,
    /// First answer within that chunk.
    pub ordinal: u64,
    /// How many answers xterm expects for this query.
    pub count: u64,
    /// A read-only control sequence, safe to ask again on a restored screen.
    pub bytes: Vec<u8>,
    /// Cursor (column, row) at a cursor-position query, zero-based.
    pub cursor: Option<(u16, u16)>,
    pub(crate) end: usize,
}

#[derive(Clone, Debug, Default)]
struct Queries {
    seq: u64,
    offset: usize,
    utf8_start: u64,
    start: u64,
    previous: u64,
    ordinal: u64,
    found: Vec<Query>,
}

impl Queries {
    fn note(&mut self, bytes: Vec<u8>, count: u64) {
        if self.previous != self.start {
            self.previous = self.start;
            self.ordinal = 0;
        }
        self.found.push(Query {
            position: self.start,
            ordinal: self.ordinal,
            count,
            bytes,
            cursor: None,
            end: self.offset,
        });
        self.ordinal += count;
    }

    // Keep in step with registerTerminalQueryHooks in terminal-reply.ts.
    fn csi(&mut self, body: &[u8], last: u8) {
        let first = body
            .split(|b| *b == b';' || *b == b':')
            .next()
            .unwrap_or_default();
        let parameter = std::str::from_utf8(first.strip_prefix(b"?").unwrap_or(first))
            .ok()
            .and_then(|s| s.parse::<u32>().ok());
        let query = match last {
            b'c' => body
                .strip_prefix(b">")
                .unwrap_or(body)
                .iter()
                .all(parameter_byte),
            b'n' => {
                (parameter == Some(6) || (parameter == Some(5) && !body.starts_with(b"?")))
                    && body
                        .strip_prefix(b"?")
                        .unwrap_or(body)
                        .iter()
                        .all(parameter_byte)
            }
            b'p' => body
                .strip_prefix(b"?")
                .unwrap_or(body)
                .strip_suffix(b"$")
                .is_some_and(|p| p.iter().all(parameter_byte)),
            b't' => matches!(parameter, Some(14 | 16 | 18)) && body.iter().all(parameter_byte),
            _ => false,
        };
        if query {
            self.note([b"\x1b[".as_slice(), body, &[last]].concat(), 1);
        }
    }

    fn string(&mut self, state: State, body: &[u8]) {
        match state {
            State::Osc => {
                let Some(split) = body.iter().position(|b| *b == b';') else {
                    return;
                };
                let (ident, data) = body.split_at(split);
                if !matches!(ident, b"4" | b"10" | b"11" | b"12") {
                    return;
                }
                let count = data
                    .split(|b| *b == b';')
                    .filter(|part| *part == b"?")
                    .count();
                if count == 0 {
                    return;
                }
                // A mixed OSC can set some colours and ask for others.
                // Rebuild only the reads, never replay an assignment.
                let mut words = data[1..].split(|b| *b == b';');
                let mut bytes = Vec::new();
                if ident == b"4" {
                    bytes.extend_from_slice(b"\x1b]4");
                    while let (Some(index), Some(value)) = (words.next(), words.next()) {
                        if value == b"?"
                            && !index.is_empty()
                            && index.iter().all(u8::is_ascii_digit)
                        {
                            bytes.push(b';');
                            bytes.extend_from_slice(index);
                            bytes.extend_from_slice(b";?");
                        }
                    }
                    bytes.push(7);
                } else {
                    let base = usize::from(ident[1] - b'0') + 10;
                    for (resource, word) in (base..=12).zip(words) {
                        if word == b"?" {
                            bytes.extend_from_slice(format!("\x1b]{resource};?\x07").as_bytes());
                        }
                    }
                }
                // Malformed queries still count toward subsequent ordinals.
                if bytes.iter().filter(|b| **b == b'?').count() != count {
                    bytes.clear();
                }
                self.note(bytes, count as u64);
            }
            State::DcsPassthrough if body.starts_with(b"$q") => {
                self.note([b"\x1bP".as_slice(), body, b"\x1b\\"].concat(), 1);
            }
            _ => {}
        }
    }
}

fn parameter_byte(byte: &u8) -> bool {
    byte.is_ascii_digit() || matches!(byte, b';' | b':')
}

/// Tracks the unfinished tail of the output and the state a snapshot restores
/// that the model keeps private.
#[derive(Clone, Debug)]
pub(crate) struct Pending {
    state: State,
    queries: Queries,
    /// Bytes since the parser last left ground state, without the controls
    /// it executed in place.
    bytes: Vec<u8>,
    /// Set once the sequence outgrew [`MAX_PENDING_BYTES`]: only a
    /// discarding introducer stays, and later bytes of it are dropped.
    overflowed: bool,
    /// The leading bytes of a UTF-8 character still being decoded, which
    /// xterm.js keeps between writes.
    utf8: Vec<u8>,
    /// Screen height, which bounds the scroll region.
    rows: usize,
    region: Option<Region>,
    /// `Some` once a program set cursor blinking with `?12h` / `?12l` and no
    /// DECSCUSR or reset has replaced it since.
    blink: Option<bool>,
}

impl Pending {
    /// A scanner in ground state for a screen `rows` lines high.
    pub(crate) fn new(rows: usize) -> Self {
        Self {
            state: State::Ground,
            queries: Queries::default(),
            bytes: Vec::new(),
            overflowed: false,
            utf8: Vec::new(),
            rows,
            region: None,
            blink: None,
        }
    }

    /// The bytes a client must parse after a snapshot to reach a live
    /// viewer's parser state. Empty in ground state with no split character.
    pub(crate) fn tail(&self) -> Vec<u8> {
        let mut tail = if self.state == State::Ground {
            Vec::new()
        } else {
            self.bytes.clone()
        };
        tail.extend_from_slice(&self.utf8);
        tail
    }

    /// The scroll region, when it is not the whole screen.
    pub(crate) fn region(&self) -> Option<Region> {
        self.region
    }

    /// The cursor blinking a program chose explicitly, if any.
    pub(crate) fn blink(&self) -> Option<bool> {
        self.blink
    }

    /// A resize resets the scroll region, as `alacritty_terminal` does.
    pub(crate) fn resize(&mut self, rows: usize) {
        self.rows = rows;
        self.region = None;
    }

    pub(crate) fn queries(&mut self, seq: u64, bytes: &[u8]) -> Vec<Query> {
        self.queries.seq = seq;
        self.advance(bytes);
        self.queries.seq = 0;
        std::mem::take(&mut self.queries.found)
    }

    /// Scans bytes in the order a viewer's terminal parses them.
    pub(crate) fn advance(&mut self, bytes: &[u8]) {
        let mut index = 0;
        while index < bytes.len() {
            if self.state == State::Ground && self.utf8.is_empty() {
                // Plain ASCII other than ESC cannot leave ground state; skip
                // it in one go.
                match bytes[index..]
                    .iter()
                    .position(|&byte| byte == 0x1B || byte >= 0x80)
                {
                    Some(offset) => index += offset,
                    None => return,
                }
            }
            self.queries.offset = index + 1;
            self.byte(bytes[index]);
            index += 1;
        }
    }

    /// Decodes one byte the way xterm.js's `Utf8ToUtf32` does.
    ///
    /// A wrong continuation discards the partial character and the byte is
    /// read afresh; an overlong form, a surrogate, U+FEFF or a code point past
    /// U+10FFFF is dropped; a byte that cannot start a character is skipped.
    fn byte(&mut self, byte: u8) {
        if let Some(&lead) = self.utf8.first() {
            if byte & 0xC0 == 0x80 {
                self.utf8.push(byte);
                if self.utf8.len() == utf8_len(lead) {
                    let raw = std::mem::take(&mut self.utf8);
                    if let Some(code) = decode(&raw) {
                        self.code_point(code, &raw);
                    }
                }
                return;
            }
            self.utf8.clear();
        }
        match byte {
            0x00..=0x7F => self.code_point(u32::from(byte), &[byte]),
            0xC0..=0xF7 => {
                self.queries.utf8_start = self.queries.seq;
                self.utf8.push(byte);
            }
            _ => {}
        }
    }

    /// Follows xterm.js's transition table for one decoded code point.
    fn code_point(&mut self, code: u32, raw: &[u8]) {
        if self.queries.seq != 0
            && !self.overflowed
            && ((matches!(self.state, State::Osc | State::DcsPassthrough)
                && matches!(code, 0x1B | 0x9C))
                || (self.state == State::Osc && code == 0x07))
        {
            self.queries
                .string(self.state, self.bytes.get(2..).unwrap_or_default());
        }
        // The transitions xterm.js takes from every state.
        match code {
            0x18 | 0x1A | 0x80..=0x8F | 0x91..=0x97 | 0x99 | 0x9A | 0x9C => {
                self.ground();
                return;
            }
            0x1B => {
                self.start(raw, State::Escape);
                return;
            }
            0x90 => {
                self.start(raw, State::DcsEntry);
                return;
            }
            0x9B => {
                self.start(raw, State::CsiEntry);
                return;
            }
            0x9D => {
                self.start(raw, State::Osc);
                return;
            }
            0x98 | 0x9E | 0x9F => {
                self.start(raw, State::SosPmApc);
                return;
            }
            _ => {}
        }
        // C0 controls xterm.js executes (or ignores) without leaving the
        // sequence; only a DCS payload keeps them as data.
        let executed = matches!(code, 0x00..=0x17 | 0x19 | 0x1C..=0x1F);
        match self.state {
            State::Ground => {}
            State::Escape => match code {
                _ if executed => {}
                0x7F => {}
                0x20..=0x2F => self.collect(raw, State::EscapeIntermediate),
                0x50 => self.collect(raw, State::DcsEntry),
                0x5B => self.collect(raw, State::CsiEntry),
                0x5D => self.collect(raw, State::Osc),
                0x58 | 0x5E | 0x5F => self.collect(raw, State::SosPmApc),
                0x30..=0x7E => {
                    if code == u32::from(b'c') {
                        // RIS resets the scroll region and the cursor style
                        // with everything else.
                        self.region = None;
                        self.blink = None;
                    }
                    self.ground();
                }
                _ => self.ground(),
            },
            State::EscapeIntermediate => match code {
                _ if executed => {}
                0x7F => {}
                0x20..=0x2F => self.push(raw),
                _ => self.ground(),
            },
            State::CsiEntry | State::CsiParam | State::CsiIntermediate => {
                self.csi(code, raw, executed);
            }
            State::CsiIgnore => {
                if (0x40..=0x7E).contains(&code) {
                    self.ground();
                }
            }
            State::DcsEntry | State::DcsParam | State::DcsIntermediate => {
                self.dcs_header(code, raw, executed);
            }
            // xterm.js drops everything else here, and so does a client the
            // introducer put in the same state.
            State::DcsIgnore => {}
            State::DcsPassthrough => {
                if code != 0x7F {
                    self.push(raw);
                }
            }
            State::Osc => match code {
                0x07 => self.ground(),
                _ if executed => {}
                _ => self.push(raw),
            },
            // A non-ASCII character aborts these strings in xterm.js.
            State::SosPmApc => {
                if code >= 0xA0 {
                    self.ground();
                }
            }
        }
    }

    /// The CSI states before the final byte.
    fn csi(&mut self, code: u32, raw: &[u8], executed: bool) {
        match code {
            _ if executed => {}
            0x7F => {}
            0x20..=0x2F => self.collect(raw, State::CsiIntermediate),
            0x30..=0x3B => {
                let next = if self.state == State::CsiIntermediate {
                    State::CsiIgnore
                } else {
                    State::CsiParam
                };
                self.collect(raw, next);
            }
            0x3C..=0x3F => {
                let next = if self.state == State::CsiEntry {
                    State::CsiParam
                } else {
                    State::CsiIgnore
                };
                self.collect(raw, next);
            }
            0x40..=0x7E => {
                self.csi_dispatch(code as u8);
                self.ground();
            }
            _ => self.ground(),
        }
    }

    /// The DCS states before the final byte.
    fn dcs_header(&mut self, code: u32, raw: &[u8], executed: bool) {
        match code {
            _ if executed => {}
            0x7F => {}
            0x20..=0x2F => self.collect(raw, State::DcsIntermediate),
            0x30..=0x3B => {
                let next = if self.state == State::DcsIntermediate {
                    State::DcsIgnore
                } else {
                    State::DcsParam
                };
                self.collect(raw, next);
            }
            0x3C..=0x3F => {
                let next = if self.state == State::DcsEntry {
                    State::DcsParam
                } else {
                    State::DcsIgnore
                };
                self.collect(raw, next);
            }
            0x40..=0x7E => self.collect(raw, State::DcsPassthrough),
            _ => self.ground(),
        }
    }

    fn ground(&mut self) {
        self.state = State::Ground;
        self.bytes.clear();
        self.overflowed = false;
    }

    /// ESC or a C1 introducer starts a new sequence from any state,
    /// abandoning (or ending) the old one.
    fn start(&mut self, raw: &[u8], state: State) {
        self.queries.start = if raw.len() == 1 {
            self.queries.seq
        } else {
            self.queries.utf8_start
        };
        self.bytes.clear();
        self.bytes.extend_from_slice(raw);
        self.overflowed = false;
        self.state = state;
    }

    fn collect(&mut self, raw: &[u8], state: State) {
        self.push(raw);
        self.state = state;
    }

    fn push(&mut self, raw: &[u8]) {
        if self.overflowed {
            return;
        }
        if self.bytes.len() + raw.len() <= MAX_PENDING_BYTES {
            self.bytes.extend_from_slice(raw);
            return;
        }
        // Keep the introducer (two bytes, `ESC [` or an encoded C1 control),
        // plus what makes the client discard the rest of the sequence instead
        // of acting on a fragment of it: `?` twice sends a CSI or DCS to its
        // ignore state, a non-digit aborts an OSC, and a second intermediate
        // makes an ESC sequence one no handler takes. Strings that are
        // ignored anyway keep their introducer only.
        match self.state {
            State::EscapeIntermediate => self.bytes.truncate(3),
            State::CsiEntry
            | State::CsiParam
            | State::CsiIntermediate
            | State::DcsEntry
            | State::DcsParam
            | State::DcsIntermediate
            | State::DcsPassthrough => {
                self.bytes.truncate(2);
                self.bytes.extend_from_slice(b"??");
            }
            State::Osc => {
                self.bytes.truncate(2);
                self.bytes.push(b'!');
            }
            _ => self.bytes.truncate(2),
        }
        // The state itself still follows the live parser, which keeps reading
        // the sequence until it ends.
        self.overflowed = true;
    }

    /// Notes the CSIs that change state a snapshot restores itself.
    fn csi_dispatch(&mut self, final_byte: u8) {
        if self.overflowed {
            return;
        }
        let body = self.bytes.get(2..).unwrap_or_default();
        if self.queries.seq != 0 && matches!(final_byte, b'c' | b'n' | b'p' | b't') {
            self.queries.csi(body, final_byte);
        }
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
            // DECCOLM (`?3`) resets the region; `?12` sets blinking.
            b'h' | b'l' => {
                let Some(modes) = body.strip_prefix(b"?").and_then(params) else {
                    return;
                };
                if modes.contains(&3) {
                    self.region = None;
                }
                if modes.contains(&12) {
                    self.blink = Some(final_byte == b'h');
                }
            }
            // DECSCUSR sets the whole cursor style, which the model reports.
            b'q' => {
                if let Some(number) = body.strip_suffix(b" ")
                    && number.iter().all(u8::is_ascii_digit)
                {
                    self.blink = None;
                }
            }
            _ => {}
        }
    }
}

/// The length of the UTF-8 character `lead` starts, as xterm.js reads it.
fn utf8_len(lead: u8) -> usize {
    match lead {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}

/// The code point of a complete UTF-8 character, or `None` where xterm.js
/// drops it.
fn decode(raw: &[u8]) -> Option<u32> {
    let rest = |byte: &u8| u32::from(byte & 0x3F);
    match raw {
        [lead, b1] => {
            let code = (u32::from(lead & 0x1F) << 6) | rest(b1);
            (code >= 0x80).then_some(code)
        }
        [lead, b1, b2] => {
            let code = (u32::from(lead & 0x0F) << 12) | (rest(b1) << 6) | rest(b2);
            (code >= 0x800 && !(0xD800..=0xDFFF).contains(&code) && code != 0xFEFF).then_some(code)
        }
        [lead, b1, b2, b3] => {
            let code =
                (u32::from(lead & 0x07) << 18) | (rest(b1) << 12) | (rest(b2) << 6) | rest(b3);
            (0x1_0000..=0x10_FFFF).contains(&code).then_some(code)
        }
        _ => None,
    }
}

/// The first number of each `;`-separated parameter; `None` when the body
/// carries anything but digits and separators, or more numbers than a
/// terminal accepts.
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
        // A DCS payload keeps them: they are its data.
        assert_eq!(scanned(&[b"\x1bPq#\r\n"]).tail(), b"\x1bPq#\r\n");
    }

    #[test]
    fn split_utf8_keeps_its_leading_bytes() {
        let e_acute = "é".as_bytes();
        assert_eq!(scanned(&[b"caf", &e_acute[..1]]).tail(), &e_acute[..1]);
        let han = "語".as_bytes();
        assert_eq!(scanned(&[&han[..2]]).tail(), &han[..2]);
        assert!(scanned(&[&han[..2], &han[2..]]).tail().is_empty());
        // A wrong continuation drops the character; the byte after it is
        // read afresh and here starts an escape.
        assert_eq!(scanned(&[&han[..1], b"\x1b["]).tail(), b"\x1b[");
        // Inside a title the split character follows the title's bytes.
        assert_eq!(
            scanned(&[b"\x1b]2;caf", &e_acute[..1]]).tail(),
            b"\x1b]2;caf\xc3"
        );
    }

    #[test]
    fn unterminated_strings_are_kept() {
        assert_eq!(scanned(&[b"\x1b]0;ti"]).tail(), b"\x1b]0;ti");
        assert_eq!(scanned(&[b"\x1bPq#0"]).tail(), b"\x1bPq#0");
        // The ESC of `ESC \` already ended the title.
        assert_eq!(scanned(&[b"\x1b]0;title\x1b"]).tail(), b"\x1b");
        assert!(scanned(&[b"\x1b]0;title\x1b\\"]).tail().is_empty());
        assert!(scanned(&[b"\x1b]0;title\x18"]).tail().is_empty());
        assert_eq!(
            scanned(&[b"\x1b]0;caf\xc3\xa9"]).tail(),
            "\x1b]0;café".as_bytes()
        );
    }

    #[test]
    fn encoded_c1_controls_end_and_start_sequences_as_in_xterm() {
        // U+009C ends the title and U+009B starts a cursor-position query, so
        // the query already ran: nothing is left to replay.
        assert!(
            scanned(&["\x1b]2;foo\u{9c}\u{9b}6n".as_bytes()])
                .tail()
                .is_empty()
        );
        // The same, with each control split inside its UTF-8 bytes.
        assert!(
            scanned(&[b"\x1b]2;foo\xc2", b"\x9c\xc2", b"\x9b6n"])
                .tail()
                .is_empty()
        );
        // An unfinished C1 CSI keeps its encoded introducer.
        assert_eq!(
            scanned(&["\x1b]2;foo\u{9c}\u{9b}6".as_bytes()]).tail(),
            "\u{9b}6".as_bytes()
        );
        // A split C1 control inside a title is still pending as bytes.
        assert_eq!(scanned(&[b"\x1b]2;foo\xc2"]).tail(), b"\x1b]2;foo\xc2");
        // A lone 0x9C byte is not UTF-8: xterm.js drops it and the title
        // goes on.
        assert_eq!(scanned(&[b"\x1b]2;a\x9cb"]).tail(), b"\x1b]2;ab");
        // Other C1 controls end the sequence.
        assert!(scanned(&["\x1b[3\u{85}".as_bytes()]).tail().is_empty());
        // A non-ASCII character aborts an APC, as in xterm.js.
        assert!(scanned(&["\x1b_abc日".as_bytes()]).tail().is_empty());
        // Inside a CSI it aborts the CSI.
        assert!(scanned(&["\x1b[3日".as_bytes()]).tail().is_empty());
    }

    #[test]
    fn an_oversized_sequence_keeps_only_a_discarding_introducer() {
        let mut long = b"\x1b]52;c;".to_vec();
        long.extend(std::iter::repeat_n(b'A', MAX_PENDING_BYTES * 2));
        assert_eq!(scanned(&[&long]).tail(), b"\x1b]!");
        let mut dcs = b"\x1bPq".to_vec();
        dcs.extend(std::iter::repeat_n(b'#', MAX_PENDING_BYTES));
        assert_eq!(scanned(&[&dcs]).tail(), b"\x1bP??");
        let mut csi = b"\x1b[".to_vec();
        csi.extend(std::iter::repeat_n(b'1', MAX_PENDING_BYTES));
        assert_eq!(scanned(&[&csi]).tail(), b"\x1b[??");
        // An ESC sequence keeps a second intermediate, which no handler
        // takes: `ESC (` alone would let a later `0` select line drawing.
        let mut charset = b"\x1b(".to_vec();
        charset.extend(std::iter::repeat_n(b' ', MAX_PENDING_BYTES));
        assert_eq!(scanned(&[&charset]).tail(), b"\x1b( ");
        // The terminator still ends it.
        assert!(scanned(&[&long, b"\x07"]).tail().is_empty());
        assert!(scanned(&[&charset, b"0"]).tail().is_empty());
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

    #[test]
    fn explicit_blinking_is_told_apart_from_unset() {
        assert_eq!(scanned(&[b""]).blink(), None);
        assert_eq!(scanned(&[b"\x1b[?12h"]).blink(), Some(true));
        assert_eq!(scanned(&[b"\x1b[?12l"]).blink(), Some(false));
        assert_eq!(scanned(&[b"\x1b[?25;12l"]).blink(), Some(false));
        // DECSCUSR and RIS replace it.
        assert_eq!(scanned(&[b"\x1b[?12l\x1b[2 q"]).blink(), None);
        assert_eq!(scanned(&[b"\x1b[?12l\x1b[ q"]).blink(), None);
        assert_eq!(scanned(&[b"\x1b[?12l\x1bc"]).blink(), None);
    }
}
