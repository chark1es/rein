//! Headless VT abstraction over `alacritty_terminal` (ADR-007).
//!
//! rein owns this trait so `alacritty_terminal` (pre-1.0, churning) stays
//! replaceable by `vt100`. It provides damage tracking, resize reflow and the
//! compact screen snapshot used on reconnect.
//!
//! The daemon feeds every PTY byte into [`TerminalModel::feed`]. The model keeps
//! one authoritative screen plus scrollback grid, so a reconnecting viewer gets
//! an ANSI snapshot that recreates what the current viewer sees — not a replay of
//! every byte the process ever wrote.
//!
//! Snapshot rules (ADR-007, T3 Code §4, ADR-197):
//! - a CAN first, so a viewer's parser abandons a sequence the output before
//!   the snapshot left open without acting on it;
//! - the primary grid is serialised next: scrollback, then the screen;
//! - under a full-screen program the shell's cursor and pen are placed,
//!   `ESC[?1049h` saves them, and the alternate screen follows, so the shell's
//!   scrollback survives and the program's exit restores it;
//! - then the state a program set: scroll region, input modes (cursor keys,
//!   keypad, mouse, focus, bracketed paste), wrap/origin/insert, cursor
//!   visibility and style, and the title;
//! - the cursor is placed last, followed by the pen (current colours) and the
//!   escape sequence or UTF-8 character the output stopped in the middle of;
//! - at most [`MAX_SCROLLBACK_LINES`] lines and [`MAX_SNAPSHOT_BYTES`] bytes,
//!   trimming the oldest lines first, then the full-screen program's lowest
//!   rows; the state is always kept.
//!
//! A snapshot is bytes, not text: the unfinished tail may end inside a UTF-8
//! character, which the next output chunk completes.

#![deny(missing_docs)]

mod pending;

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::Config;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{
    Color, CursorShape, CursorStyle, NamedColor, Processor, Rgb, StdSyncHandler as VteSyncHandler,
    Timeout,
};

use pending::Pending;
pub use pending::Query;

/// Crate name, used by skeleton tests and startup diagnostics.
pub const CRATE_NAME: &str = "rein-vt";

/// Maximum lines retained by the screen model and emitted in a snapshot.
///
/// This is T3 Code's `DEFAULT_HISTORY_LINE_LIMIT`, adopted unchanged: a terminal
/// is a working surface, not an archive; the protocol log remains the archive.
/// A wide terminal keeps fewer lines; see [`scrollback_lines`].
pub const MAX_SCROLLBACK_LINES: usize = 5_000;

/// Cells one terminal's scrollback may retain, in bytes (16 MiB).
///
/// `alacritty_terminal` stores every row at full width, so a line cap alone
/// let a 1,000-column terminal keep about 120 MB (t3code #9748 bounds history
/// by bytes for the same reason). This budgets the retained lines; the
/// backend also allocates up to 1,000 rows ahead as its ring grows, so the
/// allocation can be larger.
pub const SCROLLBACK_BUDGET_BYTES: usize = 16 * 1024 * 1024;

/// Maximum size of one serialised snapshot, in bytes (8 MiB).
///
/// A larger snapshot would make a reconnect slower than the relay's budget and
/// can exceed a client's WebSocket message limit once JSON-escaped.
pub const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;

/// Smallest accepted column count. `alacritty_terminal` needs two so a wide
/// character always has a cell to occupy.
pub const MIN_COLUMNS: u16 = 2;

/// Largest column count accepted from a viewer.
pub const MAX_COLUMNS: u16 = 1_000;

/// Smallest accepted row count.
pub const MIN_ROWS: u16 = 1;

/// Largest row count accepted from a viewer.
pub const MAX_ROWS: u16 = 500;

/// Longest title a snapshot restores, in bytes.
const MAX_TITLE_BYTES: usize = 4_096;

/// The cursor style the model reports while no program has set one.
///
/// No escape sequence selects a hollow block, so it tells "never set" apart
/// from an explicit steady block; the model is headless and never draws it.
const UNSET_CURSOR_STYLE: CursorStyle = CursorStyle {
    shape: CursorShape::HollowBlock,
    blinking: false,
};

/// Scrollback lines a terminal `cols` wide keeps within
/// [`SCROLLBACK_BUDGET_BYTES`], never more than [`MAX_SCROLLBACK_LINES`].
pub fn scrollback_lines(cols: u16) -> usize {
    let row_bytes = usize::from(clamp_cols(cols)) * std::mem::size_of::<Cell>();
    (SCROLLBACK_BUDGET_BYTES / row_bytes).min(MAX_SCROLLBACK_LINES)
}

/// A snapshot as text, for a channel that only carries strings.
///
/// A character still split at the very end is left out (see
/// [`snapshot_text_and_rest`]). Any other invalid byte becomes U+FFFD.
pub fn snapshot_text(bytes: Vec<u8>) -> String {
    snapshot_text_and_rest(bytes).0
}

/// A snapshot as text, and the leading bytes of a character still split at
/// its very end.
///
/// Text cannot carry those bytes. A sender that puts them in front of the
/// next output it sends as bytes lets the client decode the character whole.
pub fn snapshot_text_and_rest(bytes: Vec<u8>) -> (String, Vec<u8>) {
    match String::from_utf8(bytes) {
        Ok(text) => (text, Vec::new()),
        Err(error) => {
            let mut bytes = error.into_bytes();
            let mut end = bytes.len();
            for back in 1..=bytes.len().min(3) {
                let start = bytes.len() - back;
                if let Err(error) = std::str::from_utf8(&bytes[start..])
                    && error.valid_up_to() == 0
                    && error.error_len().is_none()
                {
                    end = start;
                    break;
                }
            }
            let rest = bytes.split_off(end);
            (String::from_utf8_lossy(&bytes).into_owned(), rest)
        }
    }
}

/// A headless terminal screen model.
///
/// The trait exists so the `alacritty_terminal` implementation can be replaced
/// by `vt100` without touching the daemon (ADR-007).
pub trait TerminalModel: Send {
    /// Consumes raw PTY bytes.
    fn feed(&mut self, bytes: &[u8]);

    /// Resizes the grid, reflowing wrapped lines where the backend supports it.
    ///
    /// Out-of-range values are clamped; a resize never panics.
    fn resize(&mut self, cols: u16, rows: u16);

    /// Serialises the screen, scrollback and terminal state as ANSI bytes.
    fn snapshot(&mut self) -> Vec<u8>;

    /// Current grid width in columns.
    fn cols(&self) -> u16;

    /// Current grid height in rows.
    fn rows(&self) -> u16;

    /// Cursor position as zero-based `(column, row)` in screen coordinates.
    fn cursor(&self) -> (u16, u16);

    /// The window title set with OSC 0/2, when the process set one.
    fn title(&self) -> Option<String>;

    /// Whether the alternate screen is active (a full-screen TUI).
    fn alternate_screen(&self) -> bool;
}

/// Receives OSC title events from `alacritty_terminal`.
///
/// The backend keeps the title in a private field and only exposes changes as
/// events, so the wrapper records them itself.
#[derive(Clone, Default)]
struct TitleListener {
    title: Arc<Mutex<Option<String>>>,
}

impl EventListener for TitleListener {
    fn send_event(&self, event: Event) {
        let title = match event {
            Event::Title(title) => Some(title),
            Event::ResetTitle => None,
            _ => return,
        };
        if let Ok(mut slot) = self.title.lock() {
            *slot = title;
        }
    }
}

/// `alacritty_terminal`-backed screen model.
pub struct AlacrittyVt {
    term: Term<TitleListener>,
    parser: Processor<VteSyncHandler>,
    /// The sequence the parser is inside, and the scroll region.
    pending: Pending,
    title: Arc<Mutex<Option<String>>>,
    cols: u16,
    rows: u16,
}

impl AlacrittyVt {
    /// Creates a grid of `cols` × `rows` with the standard scrollback bound.
    pub fn new(cols: u16, rows: u16) -> Self {
        let cols = clamp_cols(cols);
        let rows = clamp_rows(rows);
        let dimensions = DimensionsPair::new(cols, rows);
        let listener = TitleListener::default();
        let title = Arc::clone(&listener.title);
        let term = Term::new(config(cols), &dimensions, listener);
        Self {
            term,
            parser: Processor::new(),
            pending: Pending::new(usize::from(rows)),
            title,
            cols,
            rows,
        }
    }

    /// Feeds numbered output and returns completed terminal queries. Split
    /// grid work only at cursor reports so later text cannot move the answer.
    pub fn feed_queries(&mut self, seq: u64, bytes: &[u8]) -> Vec<Query> {
        let mut queries = self.pending.queries(seq, bytes);
        let mut fed = 0;
        for query in &mut queries {
            if matches!(query.bytes.as_slice(), b"\x1b[6n" | b"\x1b[?6n") {
                self.feed_grid(&bytes[fed..query.end]);
                query.cursor = Some(self.cursor());
                fed = query.end;
            }
        }
        self.feed_grid(&bytes[fed..]);
        queries
    }

    fn feed_grid(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
        // A synchronized update (`ESC[?2026h`) makes the parser hold output
        // back until the program ends the frame. Nothing draws this model, and
        // a snapshot must contain every byte it was fed, or a viewer that
        // starts from it never sees what was held. So apply it at once.
        if self.parser.sync_timeout().pending_timeout() {
            self.parser.stop_sync(&mut self.term);
        }
    }

    fn cursor_point(&self) -> Point {
        self.term.grid().cursor.point
    }

    /// Copies the shell's grid from under a full-screen program.
    ///
    /// `alacritty_terminal` only exposes the active grid, so the primary grid
    /// is reached by swapping it in and back again. Swapping in again clears
    /// the alternate grid and copies the primary cursor into it, so the copy
    /// taken first is put back. The one lasting effect is that the primary
    /// grid's saved cursor becomes its cursor; entering the alternate screen
    /// set it so, and [`TerminalModel::resize`] keeps it so (see there), so
    /// the swap changes nothing.
    fn primary_under_alternate(&mut self) -> (Grid<Cell>, Grid<Cell>) {
        let alternate = self.term.grid().clone();
        self.term.swap_alt();
        let primary = self.term.grid().clone();
        self.term.swap_alt();
        *self.term.grid_mut() = alternate.clone();
        (primary, alternate)
    }

    /// Copies the current state so rendering can proceed while new bytes
    /// arrive.
    ///
    /// Takes `&mut self` because under a full-screen program the primary grid
    /// (the shell and its scrollback) is reached by swapping grids.
    pub fn capture(&mut self) -> SnapshotGrid {
        let mode = *self.term.mode();
        let (primary, alternate) = if mode.contains(TermMode::ALT_SCREEN) {
            let (primary, alternate) = self.primary_under_alternate();
            (primary, Some(alternate))
        } else {
            (self.term.grid().clone(), None)
        };
        let cursor_style = self.term.cursor_style();
        SnapshotGrid {
            primary,
            alternate,
            mode,
            cursor_style,
            blink: self.pending.blink(),
            title: TerminalModel::title(self),
            region: self.pending.region(),
            pending: self.pending.tail(),
        }
    }
}

/// The immutable terminal state at one output position.
pub struct SnapshotGrid {
    /// The shell's grid with its scrollback.
    primary: Grid<Cell>,
    /// The full-screen program's grid, while one is active.
    alternate: Option<Grid<Cell>>,
    mode: TermMode,
    cursor_style: CursorStyle,
    /// Cursor blinking a program set with `?12h` / `?12l`.
    blink: Option<bool>,
    title: Option<String>,
    /// The scroll region, when it is not the whole screen.
    region: Option<(usize, usize)>,
    /// The unfinished escape sequence or character at the end of the output.
    pending: Vec<u8>,
}

impl SnapshotGrid {
    /// Ask for viewer-specific state after restoring modes, before the
    /// unfinished tail. Use only the read-only queries from `feed_queries`.
    pub fn replay_queries(&mut self, mut bytes: Vec<u8>) {
        bytes.append(&mut self.pending);
        self.pending = bytes;
    }

    /// Renders at most the requested bytes, trimming the oldest lines first.
    ///
    /// Under a full-screen program whose screen alone does not fit, the
    /// shell's lines all go and then the program's lowest rows, but the state
    /// after them (modes, cursor, the unfinished sequence) is always kept.
    pub fn render_capped(&self, max_bytes: usize) -> Vec<u8> {
        let max_bytes = max_bytes.min(MAX_SNAPSHOT_BYTES);
        let grid = &self.primary;
        let total_lines = (grid.bottommost_line().0 - grid.topmost_line().0 + 1) as usize;
        let keep = total_lines.min(MAX_SCROLLBACK_LINES);
        let rendered = self.render(keep, usize::MAX);
        if rendered.len() <= max_bytes {
            return rendered;
        }

        // The byte budget is the hard limit; trim the oldest lines until the
        // snapshot fits. A binary search keeps the number of renders small even
        // for a pathological grid. Under a full-screen program the shell's
        // lines may all go: the program's screen is what the viewer sees.
        let fewest = if self.alternate.is_some() { 0 } else { 1 };
        let mut low = fewest;
        let mut high = keep.max(fewest);
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if self.render(mid, usize::MAX).len() <= max_bytes {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let final_render = self.render(low, usize::MAX);
        if final_render.len() <= max_bytes {
            return final_render;
        }
        if let Some(alternate) = &self.alternate {
            // The program's screen alone is too large (a 1,000-column screen
            // with a colour per cell). Keep whole rows from the top, never
            // the state behind them.
            let mut low = 0;
            let mut high = alternate.screen_lines();
            while low < high {
                let mid = low + (high - low).div_ceil(2);
                if self.render(0, mid).len() <= max_bytes {
                    low = mid;
                } else {
                    high = mid - 1;
                }
            }
            let rows = self.render(0, low);
            if rows.len() <= max_bytes {
                return rows;
            }
        }
        // Even the state does not fit (a viewer asked for a tiny budget, or a
        // single line full of wide characters). Cut on a char boundary.
        truncate_on_char_boundary(final_render, max_bytes)
    }

    /// Renders the newest `lines` lines of the primary grid, the first
    /// `alternate_rows` rows of the alternate screen if one is active, and
    /// the terminal state.
    fn render(&self, lines: usize, alternate_rows: usize) -> Vec<u8> {
        let primary = &self.primary;
        let bottom = primary.bottommost_line();
        let last_column = primary.last_column();
        let screen = self.alternate.as_ref().unwrap_or(primary);
        let mut out = String::with_capacity(
            ((primary.columns() + 8) * (lines + screen.screen_lines())).max(64),
        );
        let mut style = Style::default();
        // xterm's `reset()` keeps its parser, so a viewer may still be inside
        // a sequence the output before this snapshot left open. CAN abandons
        // it without acting on it; ESC would end an OSC or DCS and run it.
        out.push('\x18');
        out.push_str("\x1b[0m");

        let start = Line(bottom.0 - lines as i32 + 1);
        let mut line = start;
        while line <= bottom {
            if line != start {
                out.push_str("\r\n");
            }
            render_line(primary, line, last_column, &mut style, &mut out);
            line += 1;
        }
        if lines > 0 {
            reset_style(&mut out, &mut style);
        }
        // When fewer lines than a screen fit the budget they sit at the top
        // of the client, so rows are counted from the first line sent.
        let offset = if lines > 0 { start.0.max(0) } else { 0 };

        if let Some(alternate) = &self.alternate {
            // Entering the alternate screen saves the cursor and the pen, and
            // leaving it restores the shell's screen with both as they were.
            if lines > 0 {
                let point = primary.cursor.point;
                push_cursor_up(&mut out, bottom.0 - point.line.0, point.column.0 + 1);
            }
            let pen = Style::of(&primary.cursor.template);
            if pen != Style::default() {
                write_sgr(&mut out, pen);
            }
            out.push_str("\x1b[?1049h");
            // xterm keeps the pen across the switch; the program's screen is
            // drawn from the default.
            reset_style(&mut out, &mut style);
            let last_column = alternate.last_column();
            for row in 0..alternate.screen_lines().min(alternate_rows) {
                let line = Line(row as i32);
                if line_is_blank(alternate, line, last_column) {
                    continue;
                }
                push_cup(&mut out, row as i32 + 1, 1);
                render_line(alternate, line, last_column, &mut style, &mut out);
            }
            reset_style(&mut out, &mut style);
            self.render_state(&mut out, alternate, Placement::Screen);
        } else {
            self.render_state(&mut out, primary, Placement::Primary { bottom, offset });
        }

        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(&self.pending);
        bytes
    }

    /// Appends the state a program set, then the cursor and the pen.
    ///
    /// Only modes xterm.js implements are restored.
    fn render_state(&self, out: &mut String, screen: &Grid<Cell>, placement: Placement) {
        let mode = self.mode;
        // The region and origin mode only line up with the screen when the
        // client shows the model's screen rows.
        let offset = match placement {
            Placement::Screen => 0,
            Placement::Primary { offset, .. } => offset,
        };
        let aligned = offset == 0;
        let region = self.region.filter(|_| aligned);
        if let Some((top, bottom)) = region {
            let _ = write!(out, "\x1b[{};{}r", top + 1, bottom);
        }
        // Both DECSTBM and DECOM move the cursor home, so they come before it.
        let origin = aligned && mode.contains(TermMode::ORIGIN);
        if origin {
            out.push_str("\x1b[?6h");
        }
        let origin_top = if origin {
            region.map_or(0, |(top, _)| top as i32)
        } else {
            0
        };
        let cursor = &screen.cursor;
        let column = cursor.point.column;
        let wrap_cell =
            (cursor.input_needs_wrap && mode.contains(TermMode::LINE_WRAP)).then(|| {
                let cell = &screen[cursor.point.line][column];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) && column.0 > 0 {
                    (column - 1, &screen[cursor.point.line][column - 1])
                } else {
                    (column, cell)
                }
            });
        let column = wrap_cell.map_or(column, |(column, _)| column);
        match placement {
            // The shell's screen without a region: the client's cursor sits
            // on the last line sent, so move from there. That holds whatever
            // the client's height; the daemon sizes the terminal to the
            // smallest viewer, and a taller one shows more lines above.
            Placement::Primary { bottom, .. } if region.is_none() && !origin => {
                push_cursor_up(out, bottom.0 - cursor.point.line.0, column.0 + 1);
            }
            _ => {
                let row = (cursor.point.line.0 - offset - origin_top).max(0) + 1;
                push_cup(out, row, column.0 + 1);
            }
        }
        if let Some((_, cell)) = wrap_cell {
            // The cursor waits past the last column for the next character to
            // wrap. Printing the last cell again puts the client in the same
            // state, which no cursor movement can.
            write_sgr(out, Style::of(cell));
            push_cell(out, cell);
            write_sgr(out, Style::default());
        }

        let mut set: Vec<u16> = Vec::new();
        let mut reset: Vec<u16> = Vec::new();
        if mode.contains(TermMode::APP_CURSOR) {
            set.push(1);
        }
        if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
            set.push(1000);
        }
        if mode.contains(TermMode::MOUSE_DRAG) {
            set.push(1002);
        }
        if mode.contains(TermMode::MOUSE_MOTION) {
            set.push(1003);
        }
        if mode.contains(TermMode::FOCUS_IN_OUT) {
            set.push(1004);
        }
        if mode.contains(TermMode::SGR_MOUSE) {
            set.push(1006);
        }
        if mode.contains(TermMode::BRACKETED_PASTE) {
            set.push(2004);
        }
        if !mode.contains(TermMode::LINE_WRAP) {
            reset.push(7);
        }
        if !mode.contains(TermMode::SHOW_CURSOR) {
            reset.push(25);
        }
        push_private_modes(out, &set, 'h');
        push_private_modes(out, &reset, 'l');
        if mode.contains(TermMode::APP_KEYPAD) {
            out.push_str("\x1b=");
        }
        if mode.contains(TermMode::INSERT) {
            out.push_str("\x1b[4h");
        }

        match self.cursor_style {
            CursorStyle {
                shape: CursorShape::HollowBlock,
                blinking,
            } => {
                // No program chose a shape. A client's own default may blink
                // or not, so only an explicit `?12h` or `?12l` is restored.
                match self.blink.or(blinking.then_some(true)) {
                    Some(true) => out.push_str("\x1b[?12h"),
                    Some(false) => out.push_str("\x1b[?12l"),
                    None => {}
                }
            }
            CursorStyle { shape, blinking } => {
                let steady = u8::from(!blinking);
                let decscusr = match shape {
                    CursorShape::Underline => Some(3 + steady),
                    CursorShape::Beam => Some(5 + steady),
                    CursorShape::Block => Some(1 + steady),
                    CursorShape::HollowBlock | CursorShape::Hidden => None,
                };
                if let Some(decscusr) = decscusr {
                    let _ = write!(out, "\x1b[{decscusr} q");
                }
            }
        }

        if let Some(title) = self.title.as_deref() {
            let title = printable_title(title);
            if !title.is_empty() {
                let _ = write!(out, "\x1b]2;{title}\x07");
            }
        }

        // The colours the program will draw its next characters in.
        let pen = Style::of(&screen.cursor.template);
        if pen != Style::default() {
            write_sgr(out, pen);
        }
    }
}

impl TerminalModel for AlacrittyVt {
    fn feed(&mut self, bytes: &[u8]) {
        self.feed_grid(bytes);
        self.pending.advance(bytes);
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let cols = clamp_cols(cols);
        let rows = clamp_rows(rows);
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        // Bound the scrollback for the new width first, so a widening resize
        // reflows only the lines it keeps.
        self.term.set_options(config(cols));
        // `resize` reflows wrapped lines for the primary grid and keeps the
        // alternate grid clipped, which is the behaviour a full-screen TUI
        // expects (ADR-007: reflow on resize). It also resets the scroll
        // region.
        self.term.resize(DimensionsPair::new(cols, rows));
        self.pending.resize(usize::from(rows));
        if self.alternate_screen() {
            // Reflow moves the shell's cursor and its saved cursor apart (a
            // cursor waiting to wrap is advanced, the saved copy is not).
            // Entering the alternate screen made them equal, and a capture
            // makes them equal again; doing it here, on every resize, means a
            // snapshot never changes how the terminal goes on.
            let _ = self.primary_under_alternate();
        }
    }

    fn snapshot(&mut self) -> Vec<u8> {
        self.capture().render_capped(MAX_SNAPSHOT_BYTES)
    }

    fn cols(&self) -> u16 {
        self.cols
    }

    fn rows(&self) -> u16 {
        self.rows
    }

    fn cursor(&self) -> (u16, u16) {
        let point = self.cursor_point();
        (
            point.column.0.min(self.cols as usize - 1) as u16,
            point.line.0.clamp(0, self.rows as i32 - 1) as u16,
        )
    }

    fn title(&self) -> Option<String> {
        self.title.lock().ok().and_then(|slot| slot.clone())
    }

    fn alternate_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }
}

/// The backend configuration for a terminal `cols` wide.
fn config(cols: u16) -> Config {
    Config {
        scrolling_history: scrollback_lines(cols),
        default_cursor_style: UNSET_CURSOR_STYLE,
        ..Config::default()
    }
}

/// Grid dimensions for one terminal size.
struct DimensionsPair {
    cols: usize,
    rows: usize,
}

impl DimensionsPair {
    fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols: cols as usize,
            rows: rows as usize,
        }
    }
}

impl Dimensions for DimensionsPair {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

fn clamp_cols(cols: u16) -> u16 {
    cols.clamp(MIN_COLUMNS, MAX_COLUMNS)
}

fn clamp_rows(rows: u16) -> u16 {
    rows.clamp(MIN_ROWS, MAX_ROWS)
}

fn truncate_on_char_boundary(mut bytes: Vec<u8>, max: usize) -> Vec<u8> {
    if bytes.len() <= max {
        return bytes;
    }
    let Some(mut cut) = max.checked_sub("\x1b[0m".len()) else {
        return Vec::new();
    };
    // Never end inside a character: back up over continuation bytes.
    while cut > 0 && (0x80..0xC0).contains(&bytes[cut]) {
        cut -= 1;
    }
    bytes.truncate(cut);
    bytes.extend_from_slice(b"\x1b[0m");
    bytes
}

/// Moves the cursor to a one-based row and column.
fn push_cup(out: &mut String, row: i32, column: usize) {
    let _ = write!(out, "\x1b[{row};{column}H");
}

/// Moves the cursor `up` lines and to a one-based column.
fn push_cursor_up(out: &mut String, up: i32, column: usize) {
    if up > 0 {
        let _ = write!(out, "\x1b[{up}A");
    }
    let _ = write!(out, "\x1b[{column}G");
}

/// Where the cursor's row is counted from.
#[derive(Clone, Copy)]
enum Placement {
    /// The alternate screen, drawn from the client's top row.
    Screen,
    /// The shell's screen after `offset`'s lines were sent, ending at
    /// `bottom`.
    Primary { bottom: Line, offset: i32 },
}

/// One `CSI ? … h` or `l` for every listed DEC private mode.
fn push_private_modes(out: &mut String, modes: &[u16], action: char) {
    let Some((first, rest)) = modes.split_first() else {
        return;
    };
    let _ = write!(out, "\x1b[?{first}");
    for mode in rest {
        let _ = write!(out, ";{mode}");
    }
    out.push(action);
}

/// A title without controls, which would end or derail the OSC that carries
/// it, and no longer than [`MAX_TITLE_BYTES`].
fn printable_title(title: &str) -> String {
    let mut printable = String::new();
    for character in title.chars() {
        if character.is_control() {
            continue;
        }
        if printable.len() + character.len_utf8() > MAX_TITLE_BYTES {
            break;
        }
        printable.push(character);
    }
    printable
}

fn reset_style(out: &mut String, style: &mut Style) {
    out.push_str("\x1b[0m");
    *style = Style::default();
}

/// SGR state carried from cell to cell so a snapshot does not repeat escapes.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Style {
    fg: ColorKey,
    bg: ColorKey,
    flags: u16,
}

impl Style {
    /// The attributes of `cell` that a snapshot reproduces.
    fn of(cell: &Cell) -> Self {
        Self {
            fg: cell.fg.into(),
            bg: cell.bg.into(),
            flags: cell.flags.bits() & SNAPSHOT_FLAGS.bits(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ColorKey {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl From<Color> for ColorKey {
    fn from(color: Color) -> Self {
        match color {
            Color::Named(name) => match name {
                NamedColor::Black => Self::Indexed(0),
                NamedColor::Red => Self::Indexed(1),
                NamedColor::Green => Self::Indexed(2),
                NamedColor::Yellow => Self::Indexed(3),
                NamedColor::Blue => Self::Indexed(4),
                NamedColor::Magenta => Self::Indexed(5),
                NamedColor::Cyan => Self::Indexed(6),
                NamedColor::White => Self::Indexed(7),
                NamedColor::BrightBlack => Self::Indexed(8),
                NamedColor::BrightRed => Self::Indexed(9),
                NamedColor::BrightGreen => Self::Indexed(10),
                NamedColor::BrightYellow => Self::Indexed(11),
                NamedColor::BrightBlue => Self::Indexed(12),
                NamedColor::BrightMagenta => Self::Indexed(13),
                NamedColor::BrightCyan => Self::Indexed(14),
                NamedColor::BrightWhite => Self::Indexed(15),
                _ => Self::Default,
            },
            Color::Indexed(index) => Self::Indexed(index),
            Color::Spec(Rgb { r, g, b }) => Self::Rgb(r, g, b),
        }
    }
}

/// Attributes that a snapshot reproduces. Cursor, selection and hyperlink
/// state belong to the client view and are not serialised.
const SNAPSHOT_FLAGS: Flags = Flags::BOLD
    .union(Flags::DIM)
    .union(Flags::ITALIC)
    .union(Flags::ALL_UNDERLINES)
    .union(Flags::INVERSE)
    .union(Flags::HIDDEN)
    .union(Flags::STRIKEOUT);

fn render_line(
    grid: &Grid<Cell>,
    line: Line,
    last_column: Column,
    style: &mut Style,
    out: &mut String,
) {
    let row = &grid[line];
    let mut cells: Vec<(usize, &Cell)> = Vec::with_capacity(last_column.0 + 1);
    for column in 0..=last_column.0 {
        let cell = &row[Column(column)];
        // Spacer cells exist so a wide character can span two columns. The
        // leading cell already carries the character; emitting the spacer would
        // duplicate it on the client.
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        cells.push((column, cell));
    }

    // Trim trailing blanks unless they carry a background or decoration; a
    // terminal snapshot should not carry a wall of spaces (nor pay for it in
    // the 8 MiB budget).
    let keep = cells
        .iter()
        .rposition(|(_, cell)| !is_blank(cell))
        .map_or(0, |index| index + 1);

    for (_, cell) in cells.iter().take(keep) {
        let next = Style::of(cell);
        if next != *style {
            write_sgr(out, next);
            *style = next;
        }
        push_cell(out, cell);
    }

    // Keep the style across an all-blank line so the next line's first SGR is
    // still accurate.
    if keep == 0 && *style != Style::default() {
        write_sgr(out, Style::default());
        *style = Style::default();
    }
}

/// The character in `cell`, with any combining marks.
fn push_cell(out: &mut String, cell: &Cell) {
    out.push(cell.c);
    if let Some(extra) = cell.zerowidth() {
        for character in extra {
            out.push(*character);
        }
    }
}

/// Whether `line` renders as nothing at all.
fn line_is_blank(grid: &Grid<Cell>, line: Line, last_column: Column) -> bool {
    let row = &grid[line];
    (0..=last_column.0).all(|column| {
        let cell = &row[Column(column)];
        cell.flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            || is_blank(cell)
    })
}

fn is_blank(cell: &Cell) -> bool {
    cell.c == ' '
        && cell.zerowidth().is_none()
        && cell.fg == Color::Named(NamedColor::Foreground)
        && cell.bg == Color::Named(NamedColor::Background)
        && !cell.flags.intersects(SNAPSHOT_FLAGS)
}

fn write_sgr(out: &mut String, style: Style) {
    out.push_str("\x1b[0");
    if style.flags & Flags::BOLD.bits() != 0 {
        out.push_str(";1");
    }
    if style.flags & Flags::DIM.bits() != 0 {
        out.push_str(";2");
    }
    if style.flags & Flags::ITALIC.bits() != 0 {
        out.push_str(";3");
    }
    if style.flags & Flags::ALL_UNDERLINES.bits() != 0 {
        out.push_str(";4");
    }
    if style.flags & Flags::INVERSE.bits() != 0 {
        out.push_str(";7");
    }
    if style.flags & Flags::HIDDEN.bits() != 0 {
        out.push_str(";8");
    }
    if style.flags & Flags::STRIKEOUT.bits() != 0 {
        out.push_str(";9");
    }
    write_color(out, style.fg, true);
    write_color(out, style.bg, false);
    out.push('m');
}

fn write_color(out: &mut String, color: ColorKey, foreground: bool) {
    match color {
        ColorKey::Default => {}
        ColorKey::Indexed(index) => {
            out.push_str(&format!(";{};5;{index}", if foreground { 38 } else { 48 }));
        }
        ColorKey::Rgb(r, g, b) => {
            out.push_str(&format!(
                ";{};2;{r};{g};{b}",
                if foreground { 38 } else { 48 }
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(model: &mut AlacrittyVt, text: &str) {
        model.feed(text.as_bytes());
    }

    fn text(model: &mut AlacrittyVt) -> String {
        String::from_utf8_lossy(&model.snapshot()).into_owned()
    }

    /// A model the size of `model` that was fed only its snapshot, as a
    /// client's terminal is.
    fn replayed(model: &mut AlacrittyVt) -> AlacrittyVt {
        let mut copy = AlacrittyVt::new(model.cols(), model.rows());
        copy.feed(&model.snapshot());
        copy
    }

    /// Feeds `prefix` to a model, starts a client from its snapshot, then
    /// feeds `rest` to both: the client must end up exactly where the model
    /// is, as if it had seen every byte.
    fn assert_continues(cols: u16, rows: u16, prefix: &[&[u8]], rest: &[u8]) -> AlacrittyVt {
        let mut model = AlacrittyVt::new(cols, rows);
        for chunk in prefix {
            model.feed(chunk);
        }
        let mut client = replayed(&mut model);
        model.feed(rest);
        client.feed(rest);
        assert_eq!(text(&mut client), text(&mut model));
        assert_eq!(client.cursor(), model.cursor());
        assert_eq!(*client.term.mode(), *model.term.mode());
        client
    }

    fn cell_with(model: &AlacrittyVt, character: char) -> Cell {
        let grid = model.term.grid();
        for line in grid.topmost_line().0..=grid.bottommost_line().0 {
            for column in 0..grid.columns() {
                let cell = &grid[Line(line)][Column(column)];
                if cell.c == character {
                    return cell.clone();
                }
            }
        }
        panic!("no {character:?} on the screen");
    }

    #[test]
    fn query_positions_follow_the_parser_across_chunks_and_count_each_palette_slot() {
        let mut model = AlacrittyVt::new(80, 24);
        let first = model.feed_queries(7, b"ab\x1b]4;1;?;2;?\x07\x1b[6");
        assert_eq!(first[0].count, 2);
        let next = model.feed_queries(8, b"nmore\x1b[5n\x1b[6\x18n\x1b]2;title\x07\xc2");
        assert_eq!(next.len(), 2);
        assert_eq!((next[0].position, next[0].ordinal), (7, 2));
        assert_eq!(next[0].cursor, Some((2, 0)));
        assert_eq!((next[1].position, next[1].ordinal), (8, 0));
        // CAN cancelled the CSI, so the following "n" printed after "abmore".
        assert_eq!(model.cursor(), (7, 0));
        let c1 = model.feed_queries(9, b"\x9bc");
        assert_eq!((c1[0].position, c1[0].ordinal), (8, 1));
        assert_eq!(c1[0].bytes, b"\x1b[c");
        let mixed = model.feed_queries(10, b"\x1b]4;1;red;2;?\x07\x1b]10;blue;?\x07");
        assert_eq!(mixed[0].bytes, b"\x1b]4;2;?\x07");
        assert_eq!(mixed[1].bytes, b"\x1b]11;?\x07");
    }

    #[test]
    fn snapshot_contains_visible_text_and_cursor() {
        let mut model = AlacrittyVt::new(40, 10);
        feed(&mut model, "hello\r\nworld");
        let snapshot = text(&mut model);
        assert!(snapshot.contains("hello"));
        assert!(snapshot.contains("world"));
        // Cursor is on row 2 (zero-based 1), column 5.
        assert_eq!(replayed(&mut model).cursor(), (5, 1));
    }

    #[test]
    fn scrollback_survives_into_the_snapshot() {
        let mut model = AlacrittyVt::new(20, 3);
        for index in 0..12 {
            feed(&mut model, &format!("line-{index}\r\n"));
        }
        let snapshot = text(&mut model);
        assert!(snapshot.contains("line-0"), "oldest line is kept");
        assert!(snapshot.contains("line-11"));
        assert!(snapshot.lines().count() <= MAX_SCROLLBACK_LINES + 8);
    }

    #[test]
    fn cursor_lands_on_its_screen_row_when_there_is_scrollback() {
        // `clear` pushes the screen into scrollback and homes the cursor.
        let mut model = AlacrittyVt::new(20, 5);
        for index in 0..10 {
            feed(&mut model, &format!("line-{index}\r\n"));
        }
        feed(&mut model, "\x1b[H\x1b[2Jprompt$ ");
        assert_eq!(model.cursor(), (8, 0));
        let client = replayed(&mut model);
        assert_eq!(client.cursor(), (8, 0));
    }

    #[test]
    fn resize_reflows_long_lines() {
        let mut model = AlacrittyVt::new(40, 6);
        feed(&mut model, "abcdefghijklmnopqrstuvwxyz0123456789");
        assert_eq!(model.cols(), 40);
        model.resize(12, 6);
        let narrow = text(&mut model);
        assert!(narrow.contains("abcdefghijkl"));
        assert!(!narrow.contains("abcdefghijklmnopqrstuvwxyz0123456789"));
        model.resize(40, 6);
        let wide = text(&mut model);
        assert!(wide.contains("abcdefghijklmnopqrstuvwxyz0123456789"));
    }

    #[test]
    fn colours_and_attributes_are_preserved() {
        let mut model = AlacrittyVt::new(30, 4);
        feed(&mut model, "\x1b[31mred\x1b[0m \x1b[1;44mbold\x1b[0m");
        let snapshot = text(&mut model);
        assert!(snapshot.contains("38;5;1"), "{snapshot:?}");
        assert!(snapshot.contains("48;5;4"), "{snapshot:?}");
        assert!(snapshot.contains(";1m") || snapshot.contains(";1;"));
    }

    #[test]
    fn alternate_screen_keeps_the_shell_scrollback() {
        let mut model = AlacrittyVt::new(30, 4);
        for index in 0..10 {
            feed(&mut model, &format!("shell-{index}\r\n"));
        }
        feed(&mut model, "$ vim");
        feed(&mut model, "\x1b[?1049h\x1b[2;3Hfull-screen");
        assert!(model.alternate_screen());
        let snapshot = text(&mut model);
        assert!(snapshot.contains("shell-0"), "{snapshot:?}");
        let primary = snapshot.find("shell-9").unwrap();
        let switch = snapshot.find("\x1b[?1049h").unwrap();
        let program = snapshot.find("full-screen").unwrap();
        assert!(primary < switch && switch < program, "{snapshot:?}");

        let mut client = replayed(&mut model);
        assert!(client.alternate_screen());
        assert_eq!(client.cursor(), model.cursor());
        // Leaving the program brings back the shell's screen and cursor.
        feed(&mut model, "\x1b[?1049l");
        feed(&mut client, "\x1b[?1049l");
        let restored = text(&mut client);
        assert!(restored.contains("shell-0") && restored.contains("$ vim"));
        assert!(!restored.contains("full-screen"));
        assert_eq!(restored, text(&mut model));
        assert_eq!(client.cursor(), model.cursor());
    }

    #[test]
    fn a_snapshot_under_a_full_screen_program_changes_nothing() {
        let script = |model: &mut AlacrittyVt| {
            feed(model, "shell\r\nprompt$ ");
            feed(model, "\x1b[?1049h\x1b[3;4Hprogram\x1b7\x1b[1;1H");
        };
        let mut watched = AlacrittyVt::new(30, 6);
        let mut untouched = AlacrittyVt::new(30, 6);
        script(&mut watched);
        script(&mut untouched);
        let _ = watched.snapshot();
        let _ = watched.snapshot();
        assert_eq!(watched.cursor(), untouched.cursor());
        for model in [&mut watched, &mut untouched] {
            feed(model, "more\x1b8!");
        }
        assert_eq!(text(&mut watched), text(&mut untouched));
        for model in [&mut watched, &mut untouched] {
            feed(model, "\x1b[?1049lafter");
        }
        assert_eq!(text(&mut watched), text(&mut untouched));
        assert_eq!(watched.cursor(), untouched.cursor());
    }

    #[test]
    fn a_snapshot_after_a_resize_under_a_full_screen_program_changes_nothing() {
        // Reflow advances the shell's cursor off the old margin but leaves
        // its saved cursor waiting to wrap; a capture must not tell them
        // apart from a model nobody watched.
        let script = |model: &mut AlacrittyVt| {
            feed(model, "12345");
            feed(model, "\x1b[?1049hprogram");
            model.resize(8, 4);
        };
        let mut watched = AlacrittyVt::new(5, 4);
        let mut untouched = AlacrittyVt::new(5, 4);
        script(&mut watched);
        script(&mut untouched);
        let _ = watched.snapshot();
        for model in [&mut watched, &mut untouched] {
            feed(model, "\x1b[?1049l\x1b8X");
        }
        assert_eq!(text(&mut watched), text(&mut untouched));
        assert_eq!(watched.cursor(), untouched.cursor());
        // A resize back and another snapshot change nothing either.
        for model in [&mut watched, &mut untouched] {
            feed(model, "\x1b[?1049hagain");
            model.resize(5, 4);
        }
        let _ = watched.snapshot();
        for model in [&mut watched, &mut untouched] {
            feed(model, "\x1b[?1049l\x1b8Y");
        }
        assert_eq!(text(&mut watched), text(&mut untouched));
        assert_eq!(watched.cursor(), untouched.cursor());
    }

    #[test]
    fn a_taller_viewer_gets_the_cursor_on_the_shell_s_line() {
        // The daemon sizes the terminal to the smallest viewer; a desktop
        // taller than the phone shows more lines above the screen.
        let mut model = AlacrittyVt::new(20, 3);
        feed(&mut model, "a\r\nb\r\nc\r\nd\r\nprompt$ ");
        for rows in [3, 5, 8] {
            let mut client = AlacrittyVt::new(20, rows);
            client.feed(&model.snapshot());
            let (column, row) = client.cursor();
            assert_eq!(column, 8, "rows={rows}");
            let grid = client.term.grid();
            let line: String = (0..grid.columns())
                .map(|column| grid[Line(i32::from(row))][Column(column)].c)
                .collect();
            assert_eq!(line.trim_end(), "prompt$", "rows={rows}");
        }
        // More history than the tall viewer's height scrolls it to the bottom.
        let mut long = AlacrittyVt::new(20, 3);
        for index in 0..20 {
            feed(&mut long, &format!("line-{index}\r\n"));
        }
        feed(&mut long, "prompt$ ");
        let mut client = AlacrittyVt::new(20, 6);
        client.feed(&long.snapshot());
        assert_eq!(client.cursor(), (8, 5));

        // Under a full-screen program, leaving it returns to the prompt.
        feed(&mut model, "\x1b[?1049h\x1b[2;2Hprogram");
        for rows in [3, 5] {
            let mut client = AlacrittyVt::new(20, rows);
            client.feed(&model.snapshot());
            client.feed(b"\x1b[?1049lX");
            let (column, row) = client.cursor();
            let grid = client.term.grid();
            let line: String = (0..grid.columns())
                .map(|column| grid[Line(i32::from(row))][Column(column)].c)
                .collect();
            assert_eq!(line.trim_end(), "prompt$ X", "rows={rows}");
            assert_eq!(column, 9, "rows={rows}");
        }
    }

    #[test]
    fn leaving_a_full_screen_program_restores_the_shell_s_pen() {
        let client = assert_continues(
            20,
            4,
            &[b"plain\r\n\x1b[31m", b"\x1b[?1049h\x1b[32mgreen"],
            b"\x1b[?1049lX",
        );
        assert_eq!(
            ColorKey::from(cell_with(&client, 'X').fg),
            ColorKey::Indexed(1)
        );
        // The program's screen is drawn from the default pen, not the shell's.
        let mut model = AlacrittyVt::new(20, 4);
        feed(&mut model, "\x1b[31m\x1b[?1049h\x1b[0mplain");
        let mut client = replayed(&mut model);
        assert_eq!(
            cell_with(&client, 'p').fg,
            Color::Named(NamedColor::Foreground)
        );
        feed(&mut model, "\x1b[?1049lX");
        feed(&mut client, "\x1b[?1049lX");
        assert_eq!(
            ColorKey::from(cell_with(&client, 'X').fg),
            ColorKey::Indexed(1)
        );
        assert_eq!(text(&mut client), text(&mut model));
    }

    #[test]
    fn a_snapshot_starts_by_cancelling_an_open_sequence() {
        // A viewer's xterm keeps its parser across `reset()`. Had the output
        // before the snapshot left a DECRQSS open, a leading ESC would end
        // it and xterm would answer; CAN abandons it.
        let mut model = AlacrittyVt::new(20, 3);
        assert!(model.snapshot().starts_with(b"\x18\x1b[0m"));
        feed(&mut model, "\x1bP$qm");
        let snapshot = model.snapshot();
        assert!(snapshot.starts_with(b"\x18"));
        assert!(snapshot.ends_with(b"\x1bP$qm"));
        // xterm.js aborts an open OSC or DCS on CAN without running it; the
        // UI's terminal-reply tests check that against a real xterm.
    }

    #[test]
    fn modes_survive_a_snapshot() {
        let mut model = AlacrittyVt::new(40, 12);
        feed(&mut model, "shell\r\n");
        feed(
            &mut model,
            "\x1b[?1049h\x1b[?1;1002;1006;2004;1004h\x1b=\x1b[2;10r\x1b[4h\x1b[?7l\x1b[?25l\
             \x1b[5 q\x1b]2;editor title\x07\x1b[5;7Hbody",
        );
        let mode = *model.term.mode();
        for expected in [
            TermMode::ALT_SCREEN,
            TermMode::APP_CURSOR,
            TermMode::MOUSE_DRAG,
            TermMode::SGR_MOUSE,
            TermMode::BRACKETED_PASTE,
            TermMode::FOCUS_IN_OUT,
            TermMode::APP_KEYPAD,
            TermMode::INSERT,
        ] {
            assert!(mode.contains(expected), "{expected:?}");
        }
        assert!(!mode.contains(TermMode::LINE_WRAP));
        assert!(!mode.contains(TermMode::SHOW_CURSOR));

        let mut client = replayed(&mut model);
        assert_eq!(*client.term.mode(), mode);
        assert_eq!(client.pending.region(), Some((1, 10)));
        assert_eq!(client.term.cursor_style(), model.term.cursor_style());
        assert_eq!(client.title(), model.title());
        assert_eq!(client.cursor(), model.cursor());
        // A snapshot of the client recreates the same terminal again.
        assert_eq!(client.snapshot(), model.snapshot());
    }

    #[test]
    fn the_other_mouse_and_cursor_modes_survive_a_snapshot() {
        for setup in [
            "\x1b[?1000h",
            "\x1b[?1003h",
            "\x1b[2 q",
            "\x1b[?12h",
            "\x1b[?12l",
            "\x1b[4 q\x1b[?12h",
            "\x1b[4 q\x1b[?12l",
        ] {
            let mut model = AlacrittyVt::new(20, 4);
            feed(&mut model, setup);
            let client = replayed(&mut model);
            assert_eq!(*client.term.mode(), *model.term.mode(), "{setup:?}");
            assert_eq!(
                client.term.cursor_style(),
                model.term.cursor_style(),
                "{setup:?}"
            );
        }
        // A fresh terminal adds no state at all.
        let mut fresh = AlacrittyVt::new(20, 4);
        assert_eq!(
            fresh.snapshot(),
            b"\x18\x1b[0m\r\n\r\n\r\n\x1b[0m\x1b[3A\x1b[1G"
        );
        // xterm.js 6 does not implement UTF-8 mouse encoding, so it is not
        // written.
        let mut utf8_mouse = AlacrittyVt::new(20, 4);
        feed(&mut utf8_mouse, "\x1b[?1000;1005h");
        let snapshot = text(&mut utf8_mouse);
        assert!(snapshot.contains("\x1b[?1000h") && !snapshot.contains("1005"));
    }

    #[test]
    fn an_explicitly_steady_cursor_stays_steady() {
        // Without a shape, `?12l` is the program's choice; a client whose
        // own default blinks must be told.
        let mut steady = AlacrittyVt::new(20, 4);
        feed(&mut steady, "\x1b[?12l");
        assert!(text(&mut steady).contains("\x1b[?12l"));
        let mut blinking = AlacrittyVt::new(20, 4);
        feed(&mut blinking, "\x1b[?12l\x1b[?12h");
        let snapshot = text(&mut blinking);
        assert!(snapshot.contains("\x1b[?12h") && !snapshot.contains("\x1b[?12l"));
        // Unset, the client keeps its own default.
        let mut unset = AlacrittyVt::new(20, 4);
        feed(&mut unset, "\x1b[?12l\x1b[0 q");
        assert!(!text(&mut unset).contains("?12"));
    }

    #[test]
    fn the_title_survives_without_its_controls() {
        let mut model = AlacrittyVt::new(20, 4);
        feed(&mut model, "\x1b]2;a\u{9c}b\x07");
        assert_eq!(model.title().as_deref(), Some("a\u{9c}b"));
        assert!(text(&mut model).contains("\x1b]2;ab\x07"));
        let client = replayed(&mut model);
        assert_eq!(client.title().as_deref(), Some("ab"));
    }

    #[test]
    fn origin_mode_places_the_cursor_inside_the_region() {
        let client = assert_continues(30, 10, &[b"\x1b[3;8r\x1b[?6h\x1b[2;4H"], b"x\x1b[1;1Hy");
        assert_eq!(client.pending.region(), Some((2, 8)));
        assert_eq!(client.cursor(), (1, 2));
    }

    #[test]
    fn the_scroll_region_keeps_scrolling_only_its_lines() {
        let mut lines = String::new();
        for index in 0..8 {
            lines.push_str(&format!("\x1b[{};1Hrow-{index}", index + 1));
        }
        let setup = format!("{lines}\x1b[2;5r\x1b[5;1H");
        assert_continues(20, 8, &[setup.as_bytes()], b"\r\nscrolled\r\nagain");
    }

    #[test]
    fn a_split_csi_continues_on_the_client() {
        let client = assert_continues(30, 4, &[b"a\x1b[38;5;"], b"196mX");
        assert_eq!(cell_with(&client, 'X').fg, Color::Indexed(196));
        let grid = client.term.grid();
        let first_line: String = (0..grid.columns())
            .map(|column| grid[Line(0)][Column(column)].c)
            .collect();
        assert_eq!(first_line.trim_end(), "aX");
    }

    #[test]
    fn a_line_feed_inside_a_csi_runs_once() {
        assert_continues(30, 4, &[b"ab\x1b[3\r\n"], b"1mX");
    }

    #[test]
    fn a_split_character_continues_on_the_client() {
        let e_acute = "é".as_bytes();
        let mut model = AlacrittyVt::new(20, 3);
        model.feed(b"caf");
        model.feed(&e_acute[..1]);
        assert!(model.snapshot().ends_with(&e_acute[..1]));
        let mut client = assert_continues(20, 3, &[b"caf", &e_acute[..1]], &e_acute[1..]);
        assert!(text(&mut client).contains("café"));
    }

    #[test]
    fn an_unterminated_title_continues_on_the_client() {
        let mut client = assert_continues(30, 4, &[b"\x1b]0;"], b"new title\x07after");
        assert_eq!(client.title().as_deref(), Some("new title"));
        let snapshot = text(&mut client);
        assert!(snapshot.contains("after"));
        assert!(!snapshot.contains("new titleafter"));
    }

    #[test]
    fn a_pending_wrap_survives_a_snapshot() {
        let mut client = assert_continues(10, 3, &[b"0123456789"], b"X");
        let snapshot = text(&mut client);
        assert!(snapshot.contains("0123456789\r\nX"), "{snapshot:?}");
        assert_continues(10, 3, &[b"\x1b[31m01234567\xe7\x95\x8c"], b"Y");
    }

    #[test]
    fn the_pen_survives_a_snapshot() {
        let client = assert_continues(20, 3, &[b"plain \x1b[1;31m"], b"X");
        let cell = cell_with(&client, 'X');
        // Named colours travel as their palette index.
        assert!(ColorKey::from(cell.fg) == ColorKey::Indexed(1));
        assert!(cell.flags.contains(Flags::BOLD));
    }

    #[test]
    fn a_synchronized_frame_is_in_the_snapshot() {
        let mut model = AlacrittyVt::new(30, 4);
        feed(&mut model, "\x1b[?2026hframe");
        assert!(text(&mut model).contains("frame"));
        feed(&mut model, " done\x1b[?2026l");
        assert!(text(&mut model).contains("frame done"));
    }

    #[test]
    fn malformed_and_partial_sequences_do_not_panic() {
        let mut model = AlacrittyVt::new(30, 4);
        model.feed(b"\x1b[");
        model.feed(b"38;5;");
        model.feed(b"not utf8 \xff\xfe");
        model.feed(b"\x1b[999999;999999H");
        assert!(!model.snapshot().is_empty());
    }

    #[test]
    fn resize_clamps_absurd_dimensions() {
        let mut model = AlacrittyVt::new(0, 0);
        assert_eq!(model.cols(), MIN_COLUMNS);
        assert_eq!(model.rows(), MIN_ROWS);
        model.resize(u16::MAX, u16::MAX);
        assert_eq!(model.cols(), MAX_COLUMNS);
        assert_eq!(model.rows(), MAX_ROWS);
    }

    #[test]
    fn scrollback_is_bounded_by_memory() {
        assert_eq!(scrollback_lines(80), MAX_SCROLLBACK_LINES);
        let wide = scrollback_lines(MAX_COLUMNS);
        assert!(wide < MAX_SCROLLBACK_LINES);
        assert!(
            wide * usize::from(MAX_COLUMNS) * std::mem::size_of::<Cell>()
                <= SCROLLBACK_BUDGET_BYTES
        );

        let mut model = AlacrittyVt::new(MAX_COLUMNS, 10);
        for index in 0..10_000 {
            feed(&mut model, &format!("line {index}\r\n"));
        }
        assert_eq!(model.term.grid().history_size(), wide);

        // A resize to a wider terminal trims what it no longer has room for.
        let mut model = AlacrittyVt::new(80, 10);
        for index in 0..6_000 {
            feed(&mut model, &format!("line {index}\r\n"));
        }
        assert_eq!(model.term.grid().history_size(), MAX_SCROLLBACK_LINES);
        model.resize(MAX_COLUMNS, 10);
        assert!(model.term.grid().history_size() <= wide);
        assert!(text(&mut model).contains("line 5999"));
    }

    #[test]
    fn snapshot_is_capped_at_the_line_and_byte_budget() {
        let mut model = AlacrittyVt::new(200, 40);
        // More than 5000 lines of coloured output.
        for index in 0..6_500 {
            feed(
                &mut model,
                &format!(
                    "\x1b[3{index_mod};1mline {index} \x1b[0m padding padding padding\r\n",
                    index_mod = index % 8
                ),
            );
        }
        let snapshot = text(&mut model);
        assert!(snapshot.len() <= MAX_SNAPSHOT_BYTES);
        assert!(snapshot.lines().count() <= MAX_SCROLLBACK_LINES + 4);
        assert!(snapshot.contains("line 6499"));
    }

    #[test]
    fn captured_grid_is_stable_and_obeys_even_a_one_line_budget() {
        let mut model = AlacrittyVt::new(80, 1);
        feed(&mut model, "oldest\r\nmiddle\r\nnewest日本語");
        let grid = model.capture();
        feed(&mut model, "\r\nlater");
        let snapshot = String::from_utf8(grid.render_capped(34)).unwrap();
        assert!(snapshot.len() <= 34);
        assert!(snapshot.contains("newest日本語"));
        assert!(!snapshot.contains("oldest"));
        assert!(!snapshot.contains("later"));
        for budget in 0..34 {
            let capped = grid.render_capped(budget);
            assert!(capped.len() <= budget);
            assert!(std::str::from_utf8(&capped).is_ok());
        }
    }

    #[test]
    fn a_full_screen_program_keeps_its_screen_when_the_budget_is_small() {
        let mut model = AlacrittyVt::new(40, 4);
        for index in 0..500 {
            feed(&mut model, &format!("shell line {index}\r\n"));
        }
        feed(&mut model, "\x1b[?1049h\x1b[?1000hprogram");
        let grid = model.capture();
        let full = grid.render_capped(MAX_SNAPSHOT_BYTES);
        let budget = full.len() / 4;
        let capped = String::from_utf8(grid.render_capped(budget)).unwrap();
        assert!(capped.len() <= budget);
        assert!(capped.contains("program") && capped.contains("\x1b[?1000h"));
        assert!(capped.contains("shell line 499"));
        assert!(!capped.contains("shell line 0\r"));
    }

    #[test]
    fn a_full_screen_program_larger_than_the_budget_keeps_its_state() {
        let mut model = AlacrittyVt::new(80, 8);
        feed(&mut model, "shell\r\n");
        feed(&mut model, "\x1b[?1049h\x1b[?1000;2004h");
        // Every cell its own colour, so each row is large.
        for row in 0..8 {
            let mut line = format!("\x1b[{};1H\x1b[0mR{row}", row + 1);
            for column in 2..80 {
                line.push_str(&format!("\x1b[38;2;{row};{column};9mx"));
            }
            feed(&mut model, &line);
        }
        feed(&mut model, "\x1b[4;6H\x1b]0;unfinished");
        let grid = model.capture();
        let state = grid.render(0, 0);
        let screen = grid.render(0, usize::MAX);
        assert!(screen.len() > state.len() + 1_000);
        let budget = state.len() + (screen.len() - state.len()) / 2;
        let capped = grid.render_capped(budget);
        assert!(capped.len() <= budget);
        let capped_text = String::from_utf8(capped.clone()).unwrap();
        // The first rows are whole, the last are gone, and the state after
        // them survives: mouse, paste, the cursor and the unfinished title.
        assert!(capped_text.contains("R0") && !capped_text.contains("R7"));
        assert!(capped_text.contains("\x1b[?1000;2004h"));
        assert!(capped.ends_with(b"\x1b]0;unfinished"));
        let mut client = AlacrittyVt::new(80, 8);
        client.feed(&capped);
        assert_eq!(client.cursor(), model.cursor());
        assert_eq!(*client.term.mode(), *model.term.mode());
        client.feed(b"\x07");
        assert_eq!(client.title().as_deref(), Some("unfinished"));
    }

    #[test]
    fn wide_characters_are_not_duplicated() {
        let mut model = AlacrittyVt::new(20, 4);
        feed(&mut model, "日本語");
        let snapshot = text(&mut model);
        assert!(snapshot.contains("日本語"));
    }

    /// The app counts characters with its own table, made from the crate this
    /// grid uses. The same samples are in `terminal-width.test.ts`.
    #[test]
    fn counts_characters_the_way_the_app_does() {
        for (character, cells) in [
            ('a', 1),
            ('é', 1),
            ('┃', 1),
            ('日', 2),
            ('한', 2),
            ('😀', 2),
            ('✅', 2),
            ('🚀', 2),
            ('\u{1fae0}', 2),
            ('⚠', 1),
            ('\u{1f1e8}', 1),
            ('\u{1f3fd}', 2),
            ('\u{301}', 0),
            ('\u{200d}', 0),
            ('\u{fe0f}', 0),
            ('\u{20000}', 2),
            ('\u{e0100}', 0),
        ] {
            let mut model = AlacrittyVt::new(20, 4);
            feed(&mut model, &format!("x{character}"));
            assert_eq!(model.cursor().0, 1 + cells, "{character:?}");
        }
    }

    #[test]
    fn snapshot_text_drops_only_a_split_character_at_the_end() {
        let han = "語".as_bytes();
        let mut bytes = b"ok \xff ".to_vec();
        bytes.extend_from_slice(&han[..2]);
        assert_eq!(snapshot_text(bytes), "ok \u{fffd} ");
        assert_eq!(snapshot_text("日本語".as_bytes().to_vec()), "日本語");
        assert_eq!(snapshot_text(b"\x1b]0;ti".to_vec()), "\x1b]0;ti");
        let mut split = b"caf".to_vec();
        split.push("é".as_bytes()[0]);
        assert_eq!(
            snapshot_text_and_rest(split),
            ("caf".to_owned(), "é".as_bytes()[..1].to_vec())
        );
        assert_eq!(
            snapshot_text_and_rest(b"ok".to_vec()),
            ("ok".to_owned(), Vec::new())
        );
    }
}
