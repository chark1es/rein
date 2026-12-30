//! One PTY session: process, screen model, output fan-out and per-viewer flow
//! control (ADR-007).
//!
//! A [`Session`] owns the PTY master, the child process, the headless VT grid
//! and every attached viewer. The reader thread is the only producer of output;
//! it feeds the grid and broadcasts numbered chunks. Each viewer has an
//! independent credit window, so a slow phone never blocks a desktop viewer or
//! the PTY itself. A viewer that falls outside the broadcast ring is resynced
//! from a fresh snapshot instead of replaying history.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use chrono::Utc;
use portable_pty::{Child, ChildKiller, MasterPty, PtySize};
use rein_protocol::{
    BINARY_HEADER_LEN, BinaryFrame, BinaryKind, CREDIT_MAX_BYTES, CREDIT_MAX_CHUNKS, HostId,
    SNAPSHOT_PART_HEADER_LEN, TerminalExit, TerminalExitNotice, TerminalId, TerminalInfo, ThreadId,
};
use rein_vt::{AlacrittyVt, TerminalModel};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, broadcast, mpsc, watch};

use crate::server::Outbound;

/// Capacity of the per-session broadcast ring.
///
/// The ring is deliberately larger than the credit window: a viewer pauses on
/// credit, not on the ring, so a normal slow reader never resyncs. Only a viewer
/// that stops acknowledging until the ring wraps falls back to a snapshot.
pub const OUTPUT_RING_CAPACITY: usize = 256;

/// Largest output chunk emitted to a viewer.
///
/// It matches the per-viewer byte window, so one chunk always fits it.
pub const OUTPUT_CHUNK_BYTES: usize = 64 * 1024;

/// How long the first byte of an output batch waits for more (ADR-192).
///
/// A console delivers a burst as many small reads (ConPTY's are a few hundred
/// bytes). Each would otherwise be its own chunk, frame and ack, and the
/// eight-chunk credit window would then carry only a few KiB per round trip.
pub const OUTPUT_BATCH_DELAY: Duration = Duration::from_millis(2);

/// Collects PTY reads into output chunks of up to [`OUTPUT_CHUNK_BYTES`].
///
/// A read that arrives after a quiet spell (nothing held, and nothing emitted
/// for [`OUTPUT_BATCH_DELAY`]) is emitted at once, so a keystroke echo or a
/// prompt redraw never waits; only output that keeps coming is batched. This
/// matters on Windows, where a condvar timeout rounds up to the ~16 ms timer
/// tick. A held batch is emitted [`OUTPUT_BATCH_DELAY`] after its first byte,
/// as soon as it holds a full chunk, or at once when a read carries a
/// cursor-position query (a program waits for that answer, so holding it only
/// adds delay).
/// Batching happens once, at the source, so every viewer sees the same chunk
/// sequence and query positions stay shared (ADR-007).
///
/// Emitting runs under the batch lock, so the reader and the deadline thread
/// can never reorder two batches. Lock order: batch -> screen.
#[derive(Default)]
struct OutputBatch {
    state: Mutex<BatchState>,
    wake: Condvar,
}

#[derive(Default)]
struct BatchState {
    data: Vec<u8>,
    /// When the first byte of `data` arrived.
    since: Option<Instant>,
    /// When output was last emitted.
    last_emit: Option<Instant>,
    /// Emit every read at once: the stream ended, or no deadline thread runs.
    immediate: bool,
}

impl OutputBatch {
    /// Adds one read, emitting what is due.
    fn push(&self, read: &[u8], emit: &mut dyn FnMut(&[u8])) {
        self.push_at(read, Instant::now(), emit);
    }

    fn push_at(&self, read: &[u8], now: Instant, emit: &mut dyn FnMut(&[u8])) {
        if read.is_empty() {
            return;
        }
        let mut state = lock(&self.state);
        // After a quiet spell the read goes out at once (the leading edge).
        let quiet = state.data.is_empty()
            && state
                .last_emit
                .is_none_or(|last| now.saturating_duration_since(last) >= OUTPUT_BATCH_DELAY);
        if state.data.is_empty() && !quiet {
            state.since = Some(now);
            self.wake.notify_one();
        }
        state.data.extend_from_slice(read);
        while state.data.len() >= OUTPUT_CHUNK_BYTES {
            let rest = state.data.split_off(OUTPUT_CHUNK_BYTES);
            let full = std::mem::replace(&mut state.data, rest);
            emit(&full);
            state.last_emit = Some(now);
            state.since = (!state.data.is_empty()).then_some(now);
        }
        if quiet || state.immediate || contains_cursor_query(read) {
            Self::emit_all(&mut state, now, emit);
        }
    }

    /// Emits whatever is held.
    fn flush(&self, emit: &mut dyn FnMut(&[u8])) {
        Self::emit_all(&mut lock(&self.state), Instant::now(), emit);
    }

    /// Emits whatever is held, and every later read at once.
    fn finish(&self, emit: &mut dyn FnMut(&[u8])) {
        let mut state = lock(&self.state);
        state.immediate = true;
        Self::emit_all(&mut state, Instant::now(), emit);
        self.wake.notify_one();
    }

    fn emit_all(state: &mut BatchState, now: Instant, emit: &mut dyn FnMut(&[u8])) {
        state.since = None;
        if !state.data.is_empty() {
            let data = std::mem::take(&mut state.data);
            emit(&data);
            state.last_emit = Some(now);
        }
    }

    /// Emits the held batch if its deadline has passed at `now`; otherwise
    /// returns how long is left. `None` means nothing is held.
    fn emit_due(
        state: &mut BatchState,
        now: Instant,
        emit: &mut dyn FnMut(&[u8]),
    ) -> Option<Duration> {
        let due = state.since? + OUTPUT_BATCH_DELAY;
        if now >= due {
            Self::emit_all(state, now, emit);
            Some(Duration::ZERO)
        } else {
            Some(due - now)
        }
    }

    /// Emits each batch when its deadline passes, until [`OutputBatch::finish`].
    fn run_deadlines(&self, emit: &mut dyn FnMut(&[u8])) {
        let mut state = lock(&self.state);
        loop {
            if state.immediate {
                return;
            }
            match Self::emit_due(&mut state, Instant::now(), emit) {
                None => {
                    state = self
                        .wake
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                Some(Duration::ZERO) => {}
                Some(left) => {
                    state = self
                        .wake
                        .wait_timeout(state, left)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            }
        }
    }
}

/// Whether a read carries a cursor-position query (`ESC [ 6 n`).
///
/// A query split across reads is still emitted by the batch deadline.
fn contains_cursor_query(data: &[u8]) -> bool {
    data.windows(4).any(|window| window == b"\x1b[6n")
}

/// The most chunks a viewer on a fast, distant link may leave unacknowledged.
/// Below [`OUTPUT_RING_CAPACITY`], so a full window never costs a resync.
const WINDOW_MAX_CHUNKS: usize = 64;

/// The most bytes a viewer on a fast, distant link may leave unacknowledged.
const WINDOW_MAX_BYTES: usize = 1024 * 1024;

/// The longest a viewer's output may queue on its link. Every other frame on
/// the socket waits behind it, and so does the terminal's next redraw.
const WINDOW_MAX_QUEUE: Duration = Duration::from_millis(60);

/// How long the shell is given to act on the closing hangup.
///
/// The wait ends as soon as the shell exits; this bound only applies to a
/// shell that ignores SIGHUP.
const HANGUP_GRACE: Duration = Duration::from_secs(2);

/// How long a job's TERM handler may take before its group is killed.
const TERM_GRACE: Duration = Duration::from_millis(150);

/// How long a Windows console may take to flush its last output after the
/// shell exits before the exit is published anyway.
#[cfg_attr(not(windows), allow(dead_code))]
const CONSOLE_DRAIN_LIMIT: Duration = Duration::from_secs(5);

/// How long the PTY must stay quiet after a Unix shell exits before its exit
/// is published, so the shell's last output is read first.
#[cfg_attr(not(unix), allow(dead_code))]
const EXIT_DRAIN_QUIET: Duration = Duration::from_millis(100);

/// The longest a Unix shell's exit waits for that quiet. A job the shell left
/// running may keep writing; the exit is published anyway.
#[cfg_attr(not(unix), allow(dead_code))]
const EXIT_DRAIN_LIMIT: Duration = Duration::from_millis(500);

/// How many bytes of input may wait for a terminal's writer thread,
/// including the write in progress. More is refused with
/// [`ViewerInputError::Backpressure`]; one larger write is still taken while
/// nothing else waits.
pub const INPUT_QUEUE_BYTES: usize = 1024 * 1024;

/// What xterm.js answers to a primary device attributes query (`ESC [ c`):
/// a VT100 with advanced video. The daemon gives the same answer while no
/// viewer has attached, so a program sees what it will see later.
const DEVICE_ATTRIBUTES_REPLY: &[u8] = b"\x1b[?1;2c";

/// One viewer of one terminal.
pub type ViewerId = u64;

/// One numbered output chunk.
#[derive(Debug)]
pub struct OutputChunk {
    /// Per-terminal sequence, starting at 1.
    pub seq: u64,
    /// Raw PTY bytes.
    pub data: Vec<u8>,
}

/// A consistent view of the screen at one sequence.
pub struct Snapshot {
    /// ANSI that recreates the screen, scrollback and terminal state.
    ///
    /// Bytes, not text: it ends with the escape sequence or UTF-8 character
    /// the output stopped inside, which the next chunk completes (ADR-197).
    pub ansi: Vec<u8>,
    /// Last chunk sequence contained in `ansi`.
    pub seq: u64,
    /// Effective columns.
    pub cols: u16,
    /// Effective rows.
    pub rows: u16,
}

impl Snapshot {
    /// The snapshot as text, as a client that only takes strings gets it.
    pub fn text(&self) -> String {
        rein_vt::snapshot_text(self.ansi.clone())
    }
}

/// The snapshot position, then each answer's original position and ordinal.
type ReplayedQueries = (u64, Vec<AnswerRange>);

struct AnswerRange {
    position: u64,
    ordinal: u64,
    count: u64,
}

/// How output is framed for one attached viewer.
pub struct Viewer {
    /// Connection outbound queue.
    pub tx: mpsc::Sender<Outbound>,
    /// Maximum binary payload, excluding the frame header.
    payload_limit: usize,
    snapshot_parts: bool,
    pub(crate) paste_budget: Arc<Semaphore>,
    pub(crate) input_allowed: Box<dyn Fn() -> bool + Send + Sync>,
    /// Outstanding credit.
    pub credit: Mutex<Credit>,
    /// Wakes the viewer when an ack frees credit or the viewer is detached.
    pub notify: Notify,
    /// Set when the viewer is detached.
    pub closed: AtomicBool,
    /// The exit notice, held until this viewer was sent the output position
    /// it follows.
    exit: Mutex<Option<(u64, String)>>,
    /// Bytes sent in front of the next output chunk: the start of a character
    /// an inline (text) attach snapshot could not carry (ADR-197).
    lead: Mutex<Vec<u8>>,
    replayed: Mutex<VecDeque<ReplayedQueries>>,
    legacy_seen: Mutex<AnsweredQueries>,
}

impl Viewer {
    /// Creates a viewer with a full credit window.
    pub fn new(tx: mpsc::Sender<Outbound>) -> Self {
        Self::for_connection(tx, Some(rein_transport::DEFAULT_MAX_FRAME_BYTES), false)
    }

    pub(crate) fn for_connection(
        tx: mpsc::Sender<Outbound>,
        frame_limit: Option<usize>,
        snapshot_parts: bool,
    ) -> Self {
        Self {
            payload_limit: frame_limit.map_or(rein_vt::MAX_SNAPSHOT_BYTES, |limit| {
                limit - BINARY_HEADER_LEN
            }),
            snapshot_parts,
            tx,
            paste_budget: Arc::new(Semaphore::new(INPUT_QUEUE_BYTES)),
            input_allowed: Box::new(|| true),
            credit: Mutex::new(Credit::default()),
            notify: Notify::new(),
            closed: AtomicBool::new(false),
            exit: Mutex::new(None),
            lead: Mutex::new(Vec::new()),
            replayed: Mutex::default(),
            legacy_seen: Mutex::default(),
        }
    }

    /// Puts `bytes` in front of the next output chunk this viewer is sent.
    pub(super) fn lead_next_chunk(&self, bytes: Vec<u8>) {
        *lock(&self.lead) = bytes;
    }

    /// Hands the viewer task the exit notice that follows output `seq`.
    fn queue_exit(&self, seq: u64, frame: String) {
        *lock(&self.exit) = Some((seq, frame));
        self.notify.notify_waiters();
    }

    /// Takes the exit notice once output through `sent` reached the viewer.
    fn take_exit(&self, sent: u64) -> Option<String> {
        let mut exit = lock(&self.exit);
        if exit.as_ref().is_some_and(|(seq, _)| *seq <= sent) {
            return exit.take().map(|(_, frame)| frame);
        }
        None
    }

    /// The largest resync snapshot this viewer is sent.
    ///
    /// A viewer that takes parts gets the full snapshot; any other viewer gets
    /// the newest lines that fit one binary frame, because a paired session
    /// closes on a larger frame (ADR-192).
    pub(super) fn snapshot_limit(&self) -> usize {
        if self.snapshot_parts {
            rein_vt::MAX_SNAPSHOT_BYTES
        } else {
            self.payload_limit
        }
    }

    /// Whether a resync `snapshot` goes to this viewer as binary parts.
    pub(super) fn needs_parts(&self, snapshot: &Snapshot) -> bool {
        self.snapshot_parts && snapshot.ansi.len() > self.payload_limit
    }

    /// Whether an attach `snapshot` follows the reply in binary parts.
    ///
    /// The inline reply is JSON text, so a snapshot that is not valid UTF-8
    /// (it ends inside a character, ADR-197) goes in parts to a viewer that
    /// takes them, even when one part holds it.
    pub(super) fn attach_needs_parts(&self, snapshot: &Snapshot) -> bool {
        self.needs_parts(snapshot)
            || (self.snapshot_parts && std::str::from_utf8(&snapshot.ansi).is_err())
    }

    /// Hands a snapshot to the connection, in parts when `parts` is set.
    ///
    /// Only the last part records the snapshot as sent, and a detached viewer
    /// stops even if it was waiting for an outbound slot. Returns `false` when
    /// the viewer or its connection is gone.
    pub(super) async fn send_snapshot(
        &self,
        stream_id: u32,
        snapshot: &Snapshot,
        parts: bool,
    ) -> bool {
        if !parts {
            debug_assert!(snapshot.ansi.len() <= self.payload_limit);
            let Ok(permit) = self.tx.reserve().await else {
                return false;
            };
            if self.closed.load(Ordering::SeqCst) {
                return false;
            }
            // The viewer can now answer the queries replayed in this
            // snapshot, as well as any raw output that follows.
            self.record_snapshot_sent(snapshot.seq);
            permit.send(Outbound::Binary(snapshot_frame(stream_id, snapshot)));
            return true;
        }
        let data = snapshot.ansi.as_slice();
        let size = self.payload_limit - SNAPSHOT_PART_HEADER_LEN;
        for (index, slice) in data.chunks(size).enumerate() {
            let Ok(permit) = self.tx.reserve().await else {
                return false;
            };
            if self.closed.load(Ordering::SeqCst) {
                return false;
            }
            let offset = index * size;
            if offset + slice.len() == data.len() {
                self.record_snapshot_sent(snapshot.seq);
                // The whole snapshot holds the window until the viewer acks
                // it, so a viewer that keeps lagging cannot queue one large
                // replay after another. Its ack says nothing about the link:
                // it also covers drawing up to 8 MiB.
                lock(&self.credit).hold_window(snapshot.seq);
            }
            permit.send(Outbound::Binary(snapshot_part_frame(
                stream_id, snapshot, offset, slice,
            )));
        }
        true
    }

    /// Marks the viewer closed and wakes its task.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// Resets the window after an attach snapshot.
    ///
    /// The snapshot replaces all output, so it becomes the latest position
    /// this viewer has, and the viewer starts parsing raw output at the next
    /// chunk. A query that started in a chunk the snapshot already folded in
    /// is invisible to this parser, so it never asks for that query's answer;
    /// its own answers name the chunk where their query started, which every
    /// other viewer that parsed that chunk also names.
    pub fn reset_credit(&self, seq: u64) {
        let mut credit = lock(&self.credit);
        credit.clear_window();
        credit.snapshot_at(seq);
        self.notify.notify_waiters();
    }

    /// Clears the window before a resync snapshot is handed over.
    ///
    /// The sent bound and the reply bound stay put until the snapshot really
    /// reaches the outbound channel (see [`Viewer::record_snapshot_sent`]).
    pub fn begin_resync(&self) {
        let mut credit = lock(&self.credit);
        credit.clear_window();
        // The snapshot is sent as bytes and replaces what came before.
        lock(&self.lead).clear();
    }

    /// Records that a resync snapshot reached the outbound channel.
    pub fn record_snapshot_sent(&self, seq: u64) {
        let mut credit = lock(&self.credit);
        credit.snapshot_at(seq);
    }

    /// Records a sent chunk so a later ack can free its credit.
    ///
    /// The sent bound advances only when the frame has been handed to the
    /// outbound channel, so a reply cannot name output the viewer never got.
    /// A chunk at or below the acked position was already sent and freed, so
    /// recording it again would consume credit that no future ack frees.
    ///
    /// A chunk above the last snapshot bound is also recorded as raw: those
    /// are the bytes this viewer's parser saw as output, and only a position
    /// it parsed that way is answerable without asking another viewer.
    pub fn record_sent(&self, seq: u64, bytes: usize) {
        lock(&self.credit).record_sent(seq, bytes, Instant::now());
    }

    /// The latest output position actually sent to this viewer.
    ///
    /// Replies are validated against this exact value, not against credit: a
    /// viewer may only answer a query from output it was sent.
    pub fn sent_through(&self) -> u64 {
        lock(&self.credit).sent_through
    }

    /// The last output position folded into a snapshot this viewer was handed.
    ///
    /// Positions at or below it that are not in [`Viewer::raw_contains`] only
    /// reached this viewer as rendered state; see [`Viewer::snapshot_through`].
    pub fn snapshot_through(&self) -> u64 {
        lock(&self.credit).snapshot_through
    }

    /// Whether this viewer was sent `seq` as that chunk's raw bytes.
    ///
    /// A chunk that reached this viewer only inside a snapshot is not raw. A
    /// chunk it parsed raw before a later snapshot stays raw: its parser saw
    /// those bytes, so it can still answer a query that started there.
    /// Positions above the last snapshot bound are raw by definition, because
    /// the only way to receive them is as output.
    pub fn raw_contains(&self, seq: u64) -> bool {
        lock(&self.credit).raw_contains(seq)
    }

    /// Frees credit acknowledged by `up_to`.
    pub fn ack(&self, up_to: u64) {
        lock(&self.credit).ack(up_to, Instant::now());
        self.notify.notify_waiters();
    }

    /// Waits until `bytes` fit in the credit window.
    ///
    /// Returns `false` when the viewer was detached while waiting.
    pub async fn wait_for_credit(&self, bytes: usize) -> bool {
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return false;
            }
            // `enable` registers interest before the credit check, so an ack
            // that lands between the check and the await is not lost.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if lock(&self.credit).fits(bytes) {
                return true;
            }
            notified.await;
        }
    }
}

/// One chunk a viewer has not acknowledged.
#[derive(Debug)]
struct Sent {
    seq: u64,
    bytes: usize,
    /// When it was sent and what was in flight then, itself included. `None`
    /// for a snapshot, whose ack does not measure the link.
    measure: Option<(Instant, InFlight)>,
}

/// How much is on its way to a viewer.
#[derive(Clone, Copy, Debug)]
struct InFlight {
    chunks: usize,
    bytes: usize,
}

/// How much one viewer may leave unacknowledged (ADR-258).
///
/// It starts at [`CREDIT_MAX_CHUNKS`] and [`CREDIT_MAX_BYTES`]. What was in
/// flight when a chunk was sent, over the time until its ack, is a rate the
/// link and the viewer carry. The window holds that rate for one round trip,
/// which keeps a distant viewer's link busy, plus a queue of at most another
/// round trip or [`WINDOW_MAX_QUEUE`]. A slow link's acks come late because
/// its queue is long, so its window stays, or shrinks back, small.
#[derive(Debug)]
struct Window {
    chunks: usize,
    bytes: usize,
    /// The shortest send-to-ack time since the link was last quiet.
    round_trip: Option<Duration>,
    /// When the last ack that measured the link arrived.
    acked_at: Option<Instant>,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            chunks: CREDIT_MAX_CHUNKS as usize,
            bytes: CREDIT_MAX_BYTES as usize,
            round_trip: None,
            acked_at: None,
        }
    }
}

impl Window {
    /// Adjusts the window from the ack of a chunk sent `elapsed` ago with
    /// `in_flight` on the way.
    fn measured(&mut self, in_flight: InFlight, elapsed: Duration, now: Instant) {
        // A clock too coarse to see a local ack still yields a rate.
        let elapsed = elapsed.max(Duration::from_micros(1));
        let round_trip = self.round_trip.map_or(elapsed, |best| best.min(elapsed));
        self.round_trip = Some(round_trip);
        self.acked_at = Some(now);
        let hold = round_trip + round_trip.min(WINDOW_MAX_QUEUE);
        let share = hold.as_secs_f64() / elapsed.as_secs_f64();
        let adjust = |limit: usize, sent: usize, floor: usize, ceiling: usize| {
            let carried = (sent as f64 * share).ceil() as usize;
            let limit = if carried > sent {
                limit.max(carried)
            } else {
                limit.min(carried)
            };
            limit.clamp(floor, ceiling)
        };
        self.chunks = adjust(
            self.chunks,
            in_flight.chunks,
            CREDIT_MAX_CHUNKS as usize,
            WINDOW_MAX_CHUNKS,
        );
        self.bytes = adjust(
            self.bytes,
            in_flight.bytes,
            CREDIT_MAX_BYTES as usize,
            WINDOW_MAX_BYTES,
        );
    }
}

/// Outstanding chunk credit for one viewer.
#[derive(Debug, Default)]
pub struct Credit {
    outstanding: VecDeque<Sent>,
    bytes: usize,
    window: Window,
    /// Latest output position sent to this viewer.
    sent_through: u64,
    /// Last output position folded into a snapshot this viewer was handed.
    ///
    /// A position at or below this and outside [`Credit::raw`] reached the
    /// viewer only as rendered state; see [`Viewer::snapshot_through`].
    snapshot_through: u64,
    /// Inclusive ranges of positions sent as raw output, oldest first.
    ///
    /// A range covers chunks this viewer's parser really saw. A snapshot
    /// replaces the bytes above the last raw position it folds in, but it does
    /// not unsee a chunk the viewer already parsed, so those ranges survive it:
    /// the exact rule is that a position is snapshot-only when it lies in the
    /// gap between the last raw position before each snapshot and that
    /// snapshot's sequence.
    raw: Vec<(u64, u64)>,
    /// Highest position the viewer acknowledged.
    ///
    /// An ack can overtake the send that records the same chunk, so this also
    /// tells a late record that the chunk is already accounted for.
    acked_through: u64,
}

/// How many raw ranges a viewer's credit remembers.
///
/// A stream that keeps up needs one range; each snapshot that skips output
/// starts another. The cap only matters for a viewer that resyncs hundreds of
/// times. Forgetting the oldest range makes those old raw positions look
/// snapshot-only for this viewer: its claim there is given up to another
/// viewer that has the position raw, or accepted when none does. Either way
/// the shared `(position, ordinal)` record still allows one write, so the
/// bound never causes a second answer.
const RAW_RANGES_MAX: usize = 32;

impl Credit {
    /// Forgets what is outstanding, and what was learnt about the link: a
    /// snapshot replaces that output, and only a viewer that fell behind (or
    /// just attached) gets one.
    fn clear_window(&mut self) {
        self.outstanding.clear();
        self.bytes = 0;
        self.window = Window::default();
    }

    /// Whether `bytes` more fit in the window.
    ///
    /// A window that has grown may be overshot by the last chunk: chunks of a
    /// bulk stream are as large as the starting window, so one that grew by
    /// less than a whole chunk would never carry two, nor grow further.
    fn fits(&self, bytes: usize) -> bool {
        let grown = self.window.bytes > CREDIT_MAX_BYTES as usize;
        self.outstanding.len() < self.window.chunks
            && (self.bytes + bytes <= self.window.bytes
                || (grown && self.bytes < self.window.bytes))
    }

    /// See [`Viewer::record_sent`].
    fn record_sent(&mut self, seq: u64, bytes: usize, now: Instant) {
        self.sent_through = self.sent_through.max(seq);
        if seq > self.snapshot_through {
            self.record_raw(seq);
        }
        if seq <= self.acked_through {
            return;
        }
        // The link can change while a terminal is quiet, so output after a
        // pause measures it again.
        if self.outstanding.is_empty()
            && self
                .window
                .acked_at
                .is_some_and(|acked| now.saturating_duration_since(acked) > WINDOW_MAX_QUEUE)
        {
            self.window = Window::default();
        }
        self.bytes += bytes;
        let in_flight = InFlight {
            chunks: self.outstanding.len() + 1,
            bytes: self.bytes,
        };
        self.outstanding.push_back(Sent {
            seq,
            bytes,
            measure: Some((now, in_flight)),
        });
    }

    /// Fills the window with the snapshot at `seq` until it is acknowledged.
    fn hold_window(&mut self, seq: u64) {
        self.sent_through = self.sent_through.max(seq);
        if seq <= self.acked_through {
            return;
        }
        let bytes = self.window.bytes;
        self.bytes += bytes;
        self.outstanding.push_back(Sent {
            seq,
            bytes,
            measure: None,
        });
    }

    /// See [`Viewer::ack`].
    fn ack(&mut self, up_to: u64, now: Instant) {
        // An ack can name output that was never sent: a stale or bogus
        // acknowledgement must not mark later chunks free, because nothing
        // would then account for their credit. Clamp it to the sent bound.
        let up_to = up_to.min(self.sent_through);
        // Remember the position so a late record of the same chunk is skipped
        // instead of holding credit that no future ack would free.
        self.acked_through = self.acked_through.max(up_to);
        // One ack can cover several chunks; the newest waited least for the
        // viewer to get round to acknowledging, so it measures the link.
        let mut newest = None;
        while let Some(sent) = self.outstanding.front() {
            if sent.seq > self.acked_through {
                break;
            }
            self.bytes = self.bytes.saturating_sub(sent.bytes);
            newest = sent.measure;
            self.outstanding.pop_front();
        }
        if let Some((at, in_flight)) = newest {
            let elapsed = now.saturating_duration_since(at);
            self.window.measured(in_flight, elapsed, now);
        }
    }

    /// Applies a snapshot at `seq`: it becomes the latest position, and the
    /// parser restarts at the next raw chunk.
    ///
    /// Raw ranges are left alone: a chunk this viewer parsed before the
    /// snapshot stays parsed, and only the positions the snapshot replaced are
    /// snapshot-only.
    fn snapshot_at(&mut self, seq: u64) {
        self.sent_through = self.sent_through.max(seq);
        self.snapshot_through = self.snapshot_through.max(seq);
    }

    /// Records `seq` as raw output, merging it into the last range.
    fn record_raw(&mut self, seq: u64) {
        if let Some(last) = self.raw.last_mut() {
            if seq <= last.1 {
                return;
            }
            if seq == last.1 + 1 {
                last.1 = seq;
                return;
            }
        }
        if self.raw.len() >= RAW_RANGES_MAX {
            self.raw.remove(0);
        }
        self.raw.push((seq, seq));
    }

    /// Whether `seq` lies in a range this viewer received as raw output.
    fn raw_contains(&self, seq: u64) -> bool {
        self.raw
            .iter()
            .any(|(first, last)| (*first..=*last).contains(&seq))
    }
}

/// One attached viewer with its requested viewport.
#[derive(Clone)]
pub struct ViewerEntry {
    /// Flow-control state.
    pub viewer: Arc<Viewer>,
    /// Requested columns.
    pub cols: u16,
    /// Requested rows.
    pub rows: u16,
    /// Whether this client names the output position on every marked reply
    /// with protocol 2 numbering: the chunk where the query **starts**.
    ///
    /// A client that does not declare it is legacy (an older build, or one
    /// that still numbers by the chunk where the query ended). While one is
    /// attached the terminal uses the legacy single-owner rule for every
    /// reply; only when every attached viewer declares positions is each
    /// answer decided by its `(position, ordinal)` through [`AnsweredQueries`].
    pub reply_positions: bool,
    /// Whether this viewer owns every reply while a legacy client is attached.
    ///
    /// The first viewer to send a marked reply takes the role; it passes to
    /// another viewer only when it detaches.
    pub legacy_owner: bool,
}

/// A PTY session.
pub struct Session {
    pub(super) workload: Mutex<Option<super::workload::Workload>>,
    id: TerminalId,
    stream_id: u32,
    thread_id: Option<ThreadId>,
    host: HostId,
    cwd: String,
    shell: String,
    screen: Mutex<Screen>,
    /// PTY reads waiting to become one output chunk.
    batch: OutputBatch,
    output: broadcast::Sender<Arc<OutputChunk>>,
    viewers: Mutex<HashMap<ViewerId, ViewerEntry>>,
    answers: Mutex<AnsweredQueries>,
    /// Input waiting for the writer thread, which owns the PTY writer.
    input: Arc<InputQueue>,
    /// The PTY writer until [`Session::start_reader`] hands it to the writer
    /// thread.
    pending_writer: Mutex<Option<Box<dyn Write + Send>>>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    /// An independent killer for the shell.
    ///
    /// On Windows `finish` can hold the child lock inside `wait()` until the
    /// shell exits, and the close path must still end the shell. The cloned
    /// killer owns its own process handle (on Windows) or pid, so it works
    /// while that lock is busy. On Unix it is the fallback for a pid signal
    /// taken under the reap lock.
    killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
    /// The PTY master, dropped by the close path.
    ///
    /// On Windows a killed ConPTY client does not close the pseudoconsole: the
    /// master keeps it open and the reader thread (which holds the session
    /// alive) would block in `read` forever. Dropping the master closes the
    /// console, and the close path drops the writer with it, which releases
    /// the reader so `finish` can report the exit.
    pty: Mutex<Option<Box<dyn MasterPty + Send>>>,
    /// The spawned shell's own pid, for the initial hangup.
    ///
    /// `process_group` comes from `tcgetpgrp`, which reports whatever holds
    /// the terminal in the foreground; during startup that can be a job the
    /// shell already started, so the hangup must not use it.
    shell_pid: Option<i32>,
    process_group: Option<i32>,
    exit: Mutex<Option<TerminalExit>>,
    /// Whether the exit notice was already sent to the viewers.
    ///
    /// The close path may reap and publish the shell before the reader thread
    /// reaches its own reap, so both paths can find an exit to report; this
    /// keeps the notice to exactly one.
    exit_notified: AtomicBool,
    /// Status captured when the shell was reaped.
    ///
    /// `finish` runs on the reader thread and may reach `wait` after another
    /// path already reaped the child, so the captured status is reused instead
    /// of reporting the failed second wait as `-1`.
    reaped_status: Mutex<Option<portable_pty::ExitStatus>>,
    /// Serializes the real reap and every pid-targeted close signal.
    ///
    /// **Lock order: `reap` -> `child` -> `reaped_status` -> `exit`.** A
    /// blocking `waitid` never runs under this lock; only the reap and the
    /// exit publication do, and each pid-targeted signal does too.
    ///
    /// The shell's pid is only freed by a real reap (`wait`/`waitpid`). Every
    /// reap the session performs itself holds this lock and publishes the exit
    /// before releasing it, so a close that holds the lock and sees no
    /// published exit knows the pid is still this session's live process or
    /// its unreaped zombie, never a pid another process reused. (portable-pty's
    /// `child.kill()` polls `try_wait` internally; that call is itself part of
    /// the locked pid step, and no pid signal follows it.) The reader thread
    /// first waits for the shell **without reaping** it (`waitid` with
    /// `WNOWAIT`), so a close that signals during that wait reaches the
    /// zombie, not a freed pid.
    reap: Mutex<()>,
    /// Set while the reader thread waits for the shell without reaping it.
    ///
    /// A test hook: the close test must wait for that pause, which no longer
    /// holds the child lock.
    #[cfg(all(test, unix))]
    awaiting_shell_exit: AtomicBool,
    /// Where the close path sends its signals.
    ///
    /// Production uses [`SystemSignals`]; unit tests substitute a recorder so
    /// a close never signals a real pid.
    signals: Arc<dyn CloseSignals>,
    alive: AtomicBool,
    /// Since when no viewer is attached, or `None` while one is. A terminal
    /// nobody views is closed after a grace period (ADR-123).
    unviewed_since: Mutex<Option<Instant>>,
    /// The published exit, for a waiter that is not a viewer (a project
    /// action, ADR-147).
    exited: watch::Sender<Option<TerminalExit>>,
    /// Keep the terminal after its shell exits as long as a running one
    /// (a failed project action's output stays reachable, ADR-147).
    keep_exited: AtomicBool,
    /// Runs one command rather than a shell a person types in (a project
    /// action, ADR-147): while it lives, it is working.
    command: bool,
    /// The thread settled, so once nobody views the terminal it closes after
    /// the short grace, unless somebody comes back to it first (ADR-258).
    winding_down: AtomicBool,
    /// Whether a viewer has taken an attach snapshot. Set under the screen
    /// lock, so startup answers stop at exactly the first snapshot cut.
    viewed: AtomicBool,
    /// When the session started, the base of [`Session::last_read_ms`].
    started: Instant,
    /// Milliseconds after `started` of the last PTY read.
    #[cfg_attr(not(unix), allow(dead_code))]
    last_read_ms: AtomicU64,
}

struct Screen {
    vt: AlacrittyVt,
    seq: u64,
    /// Completed queries by ending chunk, including ones split across chunks.
    queries: VecDeque<(u64, rein_vt::Query)>,
    query_bytes: usize,
}

pub(super) struct CapturedSnapshot {
    grid: rein_vt::SnapshotGrid,
    seq: u64,
    cols: u16,
    rows: u16,
}

impl Screen {
    /// `&mut` because the model briefly swaps grids to copy the shell's
    /// screen from under a full-screen program (rein-vt `capture`).
    fn capture(&mut self) -> CapturedSnapshot {
        CapturedSnapshot {
            grid: self.vt.capture(),
            seq: self.seq,
            cols: self.vt.cols(),
            rows: self.vt.rows(),
        }
    }
}

impl CapturedSnapshot {
    pub(super) fn render(self, max_bytes: usize) -> Snapshot {
        Snapshot {
            ansi: self.grid.render_capped(max_bytes),
            seq: self.seq,
            cols: self.cols,
            rows: self.rows,
        }
    }
}

impl Session {
    /// Builds a session around a spawned PTY.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: TerminalId,
        stream_id: u32,
        thread_id: Option<ThreadId>,
        host: HostId,
        cwd: String,
        shell: String,
        cols: u16,
        rows: u16,
        master: Box<dyn MasterPty + Send>,
        child: Box<dyn Child + Send + Sync>,
        writer: Box<dyn Write + Send>,
    ) -> Self {
        #[cfg(unix)]
        let process_group = master.process_group_leader();
        #[cfg(not(unix))]
        let process_group = None;
        // The child is the shell itself when it is spawned; `tcgetpgrp` above
        // can already point at a startup job in the foreground.
        let shell_pid = child.process_id().map(|pid| pid as i32);
        // Keep a handle that can end the shell without taking the child lock,
        // which the reader thread may hold in `wait()` until the shell exits.
        let killer = child.clone_killer();
        let (output, _) = broadcast::channel(OUTPUT_RING_CAPACITY);
        Self {
            workload: Mutex::new(None),
            id,
            stream_id,
            thread_id,
            host,
            cwd,
            shell,
            screen: Mutex::new(Screen {
                vt: AlacrittyVt::new(cols, rows),
                queries: VecDeque::new(),
                query_bytes: 0,
                seq: 0,
            }),
            batch: OutputBatch::default(),
            output,
            viewers: Mutex::new(HashMap::new()),
            answers: Mutex::new(AnsweredQueries::default()),
            input: Arc::new(InputQueue::default()),
            pending_writer: Mutex::new(Some(writer)),
            child: Mutex::new(child),
            killer: Mutex::new(Some(killer)),
            pty: Mutex::new(Some(master)),
            shell_pid,
            process_group,
            exit: Mutex::new(None),
            exit_notified: AtomicBool::new(false),
            reaped_status: Mutex::new(None),
            reap: Mutex::new(()),
            #[cfg(all(test, unix))]
            awaiting_shell_exit: AtomicBool::new(false),
            signals: Arc::new(SystemSignals),
            alive: AtomicBool::new(true),
            unviewed_since: Mutex::new(Some(Instant::now())),
            exited: watch::Sender::new(None),
            keep_exited: AtomicBool::new(false),
            command: false,
            winding_down: AtomicBool::new(false),
            viewed: AtomicBool::new(false),
            started: Instant::now(),
            last_read_ms: AtomicU64::new(0),
        }
    }

    /// Marks the session as one command's, before anything shares it.
    pub(super) fn for_command(mut self) -> Self {
        self.command = true;
        self
    }

    /// Terminal id.
    pub fn id(&self) -> &TerminalId {
        &self.id
    }

    /// The thread it was opened from.
    pub fn thread_id(&self) -> Option<&ThreadId> {
        self.thread_id.as_ref()
    }

    /// Where the shell started.
    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    /// The executable that was spawned.
    pub fn shell(&self) -> &str {
        &self.shell
    }

    /// Whether it runs one command rather than a person's shell.
    pub fn is_command(&self) -> bool {
        self.command
    }

    /// Binary stream id used in the frame header.
    pub fn stream_id(&self) -> u32 {
        self.stream_id
    }

    /// Subscribes to live output.
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<OutputChunk>> {
        self.output.subscribe()
    }

    /// A consistent ANSI snapshot and the sequence it replaces.
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot_capped(rein_vt::MAX_SNAPSHOT_BYTES)
    }

    /// Capture the sequence with the grid, then release the reader's lock
    /// before rendering or searching for the largest suffix that fits.
    pub fn snapshot_capped(&self, max_bytes: usize) -> Snapshot {
        let captured = lock(&self.screen).capture();
        captured.render(max_bytes)
    }

    /// Capture the skipped questions at the same cut as the screen. A
    /// cursor report belongs to the cursor *at the query*. Colours and
    /// modes belong to the viewer, so ask xterm after restoring the grid.
    fn resync(&self, viewer: &Viewer, after: u64) -> Snapshot {
        let (mut captured, skipped) = {
            let mut screen = lock(&self.screen);
            let skipped = screen
                .queries
                .iter()
                .filter(|(end, _)| *end > after)
                .map(|(_, query)| query.clone())
                .collect::<Vec<_>>();
            (screen.capture(), skipped)
        };
        let positioned = lock(&self.viewers)
            .values()
            .all(|entry| entry.reply_positions);
        let mut replay = Vec::new();
        let mut aliases = Vec::new();
        for query in skipped {
            if query.bytes.is_empty() {
                continue;
            }
            let answered = {
                let answers = lock(&self.answers);
                (0..query.count)
                    .all(|index| answers.is_answered(query.position, query.ordinal + index))
            };
            if answered {
                continue;
            }
            if positioned
                && let Some(data) = query_answer(&query).or_else(|| {
                    // DEC's private cursor report includes a question mark.
                    query
                        .cursor
                        .map(|(col, row)| format!("\x1b[?{};{}R", row + 1, col + 1).into_bytes())
                })
            {
                // A raw answer may already be in flight. The writer, not
                // this check, makes the final decision about which wins.
                if self
                    .input
                    .push(InputItem {
                        source: InputSource::Recovered(query.position, query.ordinal),
                        data,
                    })
                    .is_ok()
                {
                    continue;
                }
            }
            aliases.push(AnswerRange {
                position: query.position,
                ordinal: query.ordinal,
                count: query.count,
            });
            replay.extend_from_slice(&query.bytes);
        }
        if !replay.is_empty() {
            // Snapshot answers start at ordinal zero. Translate them back
            // before arbitration with viewers that received raw output.
            let mut batches = lock(&viewer.replayed);
            batches.push_back((captured.seq, aliases));
            while batches.len() > ANSWERED_CHUNKS {
                batches.pop_front();
            }
            captured.grid.replay_queries(replay);
        }
        captured.render(viewer.snapshot_limit())
    }

    /// The viewer is registered before capture, so later exits will arrive
    /// through its ordered notice. Only include an exit whose output has
    /// already been flushed, even if a close has reaped the process earlier.
    pub(super) fn capture_for_attach(&self) -> (TerminalInfo, CapturedSnapshot) {
        let exit = self.exited.borrow().clone();
        let mut screen = lock(&self.screen);
        // From here on viewers answer raw output. On a gap, resync
        // recovers the queries the viewer would otherwise miss.
        self.viewed.store(true, Ordering::SeqCst);
        (self.info_at(&screen, exit), screen.capture())
    }

    /// The shell's pid while it has not exited (ADR-158).
    pub fn running_shell_pid(&self) -> Option<u32> {
        if lock(&self.exit).is_some() {
            return None;
        }
        self.shell_pid.and_then(|pid| u32::try_from(pid).ok())
    }

    /// Current metadata.
    pub fn info(&self) -> TerminalInfo {
        let screen = lock(&self.screen);
        let exit = lock(&self.exit).clone();
        self.info_at(&screen, exit)
    }

    fn info_at(&self, screen: &Screen, exit: Option<TerminalExit>) -> TerminalInfo {
        let viewers = lock(&self.viewers).len() as u32;
        TerminalInfo {
            terminal_id: self.id.clone(),
            stream_id: self.stream_id,
            thread_id: self.thread_id.clone(),
            host: self.host.clone(),
            cwd: self.cwd.clone(),
            shell: self.shell.clone(),
            cols: screen.vt.cols(),
            rows: screen.vt.rows(),
            alive: self.alive.load(Ordering::SeqCst),
            viewers,
            exit,
        }
    }

    /// Receives PTY bytes, updates the grid and fans the chunk out.
    fn push_output(&self, data: &[u8]) {
        let (chunk, replies) = {
            let mut screen = lock(&self.screen);
            screen.seq += 1;
            let seq = screen.seq;
            let queries = screen.vt.feed_queries(seq, data);
            let mut replies = Vec::new();
            if self.viewed.load(Ordering::SeqCst) {
                for query in queries {
                    screen.query_bytes += query.bytes.len();
                    screen.queries.push_back((seq, query));
                    while screen.queries.len() > 256 || screen.query_bytes > OUTPUT_CHUNK_BYTES {
                        if let Some((_, oldest)) = screen.queries.pop_front() {
                            screen.query_bytes -= oldest.bytes.len();
                        }
                    }
                }
            } else {
                // No viewer will see these raw. A shell may block on a
                // startup query (fish DA1, or ConPTY inheriting the cursor).
                replies.extend(queries.iter().filter_map(query_answer));
            }
            let chunk = Arc::new(OutputChunk {
                seq: screen.seq,
                data: data.to_vec(),
            });
            (chunk, replies)
        };
        for reply in replies {
            if self
                .input
                .push(InputItem {
                    source: InputSource::Daemon,
                    data: reply,
                })
                .is_err()
            {
                tracing::debug!(terminal_id = %self.id, "could not answer a startup query");
            }
        }
        // `Err` only means no viewer is attached right now; the grid already
        // has the bytes, so the next attach gets them in a snapshot.
        let _ = self.output.send(chunk);
    }

    /// Spawns the blocking reader thread for this session, and the writer
    /// thread that writes its input.
    pub fn start_reader(self: &Arc<Self>, mut reader: Box<dyn Read + Send>) {
        self.start_writer();
        // Taken before the reader starts: its `finish` may hold the child
        // lock inside `wait()`.
        #[cfg(windows)]
        let process = self.process_handle();
        // The deadline thread emits a batch while the reader is blocked in
        // `read`. It ends when `finish` ends batching.
        let session = Arc::clone(self);
        let name = format!("rein-pty-batch-{}", session.stream_id);
        let deadlines = std::thread::Builder::new().name(name).spawn(move || {
            session
                .batch
                .run_deadlines(&mut |data| session.push_output(data));
        });
        if let Err(error) = deadlines {
            tracing::warn!(terminal_id = %self.id, %error, "could not start PTY output batching");
            lock(&self.batch.state).immediate = true;
        }
        let session = Arc::clone(self);
        let name = format!("rein-pty-{}", session.stream_id);
        let spawned = std::thread::Builder::new().name(name).spawn(move || {
            let mut buffer = vec![0u8; OUTPUT_CHUNK_BYTES];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        session.note_read();
                        session
                            .batch
                            .push(&buffer[..read], &mut |data| session.push_output(data));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            session.finish();
        });
        match spawned {
            Err(error) => {
                tracing::warn!(terminal_id = %self.id, %error, "could not start PTY reader");
                self.finish();
            }
            #[cfg(windows)]
            Ok(_) => match process {
                Some(process) => self.start_exit_watcher(process),
                None => {
                    tracing::warn!(terminal_id = %self.id, "no process handle to watch for the shell's exit");
                }
            },
            #[cfg(unix)]
            Ok(_) => self.start_exit_watcher(),
            #[cfg(not(any(unix, windows)))]
            Ok(_) => {}
        }
    }

    /// Starts the thread that writes queued input to the PTY.
    ///
    /// A blocking write to a PTY whose program is not reading (a long paste
    /// into a busy `npm install`) waits until the program reads. Before, that
    /// write ran on the connection's task under the session's writer lock,
    /// so it froze every thread, ack and terminal on the connection and every
    /// other viewer's input (t3code #37103). Now only this thread waits, and
    /// [`Session::write_viewer_input`] only queues.
    ///
    /// The thread is the only writer, so input reaches the shell in the order
    /// it was queued, and each marked reply is accepted, written and recorded
    /// in one step here ([`write_from_viewer`]). It holds the session only
    /// weakly while it waits and ends when the input closes.
    fn start_writer(self: &Arc<Self>) {
        let Some(writer) = lock(&self.pending_writer).take() else {
            return;
        };
        let session = Arc::downgrade(self);
        let input = Arc::clone(&self.input);
        let name = format!("rein-pty-input-{}", self.stream_id);
        let spawned = std::thread::Builder::new().name(name).spawn(move || {
            let writer = Mutex::new(Some(writer));
            while let Some(item) = input.next() {
                let Some(session) = session.upgrade() else {
                    break;
                };
                let bytes = item.data.len();
                let written = session.write_queued(&writer, item);
                input.done(bytes);
                drop(session);
                if let Err(error) = written {
                    input.close(&error.to_string());
                    break;
                }
            }
            // Dropping the writer here closes the PTY's input pipe.
        });
        if let Err(error) = spawned {
            tracing::warn!(terminal_id = %self.id, %error, "could not start PTY input");
            self.input.close("terminal input could not start");
        }
    }

    // A legacy reply names no ordinal. Match the first compatible slot
    // delivered to this viewer. Count its own replies separately so a
    // late duplicate cannot claim the next same-shaped query.
    fn legacy_answer(&self, owner: &Viewer, data: &[u8]) -> Option<QueryReply> {
        let screen = lock(&self.screen);
        let credit = lock(&owner.credit);
        let replayed = lock(&owner.replayed);
        let mut seen = lock(&owner.legacy_seen);
        for (end, query) in &screen.queries {
            let delivered = credit.raw_contains(*end)
                || replayed.iter().any(|(seq, ranges)| {
                    *seq <= credit.snapshot_through
                        && ranges.iter().any(|range| {
                            range.position == query.position && range.ordinal == query.ordinal
                        })
                });
            if delivered && let Some(index) = legacy_slot(query, data, &seen) {
                let ordinal = query.ordinal + index;
                seen.accept(query.position, ordinal);
                return Some(QueryReply::At {
                    position: query.position,
                    ordinal,
                });
            }
        }
        None
    }

    /// Keep a bounded set of recent answers to a legacy owner's open queries.
    /// Hold the viewer table through parking so detach either wakes this
    /// reply or happens first and ordinary arbitration can write it now.
    fn defer_legacy_reply(
        &self,
        id: ViewerId,
        viewer: &Arc<Viewer>,
        position: u64,
        ordinal: u64,
        data: &[u8],
        deadline: Option<Instant>,
    ) -> bool {
        let now = Instant::now();
        if deadline.is_some_and(|limit| now >= limit) {
            return true;
        }
        let viewers = lock(&self.viewers);
        if !viewers
            .iter()
            .any(|(other, entry)| *other != id && entry.legacy_owner)
        {
            return false;
        }
        if data.len() <= FALLBACK_BYTES
            && position != 0
            && position <= viewer.sent_through()
            && viewers
                .get(&id)
                .is_some_and(|entry| Arc::ptr_eq(&entry.viewer, viewer))
        {
            let answers = lock(&self.answers);
            let mut input = lock(&self.input.state);
            if input.closed.is_some() {
                return true;
            }
            let pending = &mut input.fallbacks;
            pending.retain(|reply| {
                reply.deadline > now && !answers.is_answered(reply.position, reply.ordinal)
            });
            if !answers.is_answered(position, ordinal)
                && !pending
                    .iter()
                    .any(|reply| reply.position == position && reply.ordinal == ordinal)
            {
                let mut bytes = pending.iter().map(|reply| reply.data.len()).sum::<usize>();
                while pending.len() >= 16 || bytes + data.len() > FALLBACK_BYTES {
                    let Some(oldest) = pending.pop_front() else {
                        break;
                    };
                    bytes -= oldest.data.len();
                }
                pending.push_back(ReplyFallback {
                    deadline: deadline.unwrap_or(now + Duration::from_secs(5)),
                    id,
                    owner: Arc::downgrade(viewer),
                    position,
                    ordinal,
                    data: data.to_vec(),
                });
            }
        }
        true
    }

    /// Writes one queued input on the writer thread.
    ///
    /// Detach drops waiting viewer frames. Only a failed write is an
    /// error, and it closes the input: the PTY no longer takes any.
    fn write_queued(
        &self,
        writer: &Mutex<Option<Box<dyn Write + Send>>>,
        item: InputItem,
    ) -> std::io::Result<()> {
        match item.source {
            InputSource::Recovered(position, ordinal) => {
                if lock(&self.answers).is_answered(position, ordinal) {
                    return Ok(());
                }
                let mut writer = lock(writer);
                let Some(writer) = writer.as_mut() else {
                    return Ok(());
                };
                writer.write_all(&item.data)?;
                writer.flush()?;
                lock(&self.answers).accept(position, ordinal);
                Ok(())
            }
            InputSource::Daemon => {
                let mut writer = lock(writer);
                let Some(writer) = writer.as_mut() else {
                    return Ok(());
                };
                writer.write_all(&item.data)?;
                writer.flush()
            }
            InputSource::Viewer {
                id,
                owner,
                reply,
                deadline,
            } => {
                // Filter after assembly (a control can straddle frames) and
                // off the connection task. Keys, mouse and replies are raw.
                let cleaned;
                let (data, reply) = if matches!(reply, QueryReply::Paste { .. })
                    || (reply == QueryReply::No && item.data.starts_with(PASTE_START))
                {
                    cleaned = clean_paste(&item.data);
                    (cleaned.as_slice(), QueryReply::No)
                } else {
                    (item.data.as_slice(), reply)
                };
                let Some(viewer) = owner.upgrade() else {
                    return Ok(());
                };
                let reply = if reply == QueryReply::Unpositioned {
                    let Some(matched) = self.legacy_answer(&viewer, data) else {
                        return Ok(());
                    };
                    matched
                } else {
                    reply
                };
                if let QueryReply::At { position, ordinal } = reply
                    && self.defer_legacy_reply(id, &viewer, position, ordinal, data, deadline)
                {
                    return Ok(());
                }
                match write_from_viewer(
                    writer,
                    &self.viewers,
                    &self.answers,
                    id,
                    &viewer,
                    data,
                    reply,
                ) {
                    Ok(_)
                    | Err(
                        ViewerInputError::NotAttached
                        | ViewerInputError::Backpressure
                        | ViewerInputError::PasteTooLarge,
                    ) => Ok(()),
                    Err(ViewerInputError::Io(error)) => Err(error),
                }
            }
        }
    }

    /// Records that the PTY was just read.
    fn note_read(&self) {
        let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_read_ms.store(elapsed, Ordering::SeqCst);
    }

    /// When the PTY was last read.
    #[cfg(unix)]
    fn last_read(&self) -> Instant {
        self.started + Duration::from_millis(self.last_read_ms.load(Ordering::SeqCst))
    }

    /// Watches the shell's process on Unix, apart from the PTY.
    ///
    /// The reader only reaches EOF once every process holding the PTY has
    /// closed it, so a job the shell left running (`python -m http.server &`,
    /// then `exit`) hid the exit until the terminal was closed: no exit
    /// notice, `alive` stayed true, and a project action waiting on its
    /// command never finished (t3code #54308). This thread waits for the
    /// shell itself with `waitid(WNOWAIT)`, which keeps it reapable, gives
    /// the reader a moment to read the shell's last output, then publishes
    /// the exit through [`Session::finish`]. Publishing the exit ends the
    /// terminal's workload, which ends the jobs it left, as closing the
    /// terminal does. Whichever of this thread and the reader gets there
    /// first publishes; the other finds the exit already published.
    ///
    /// On Linux the kernel also hangs up the terminal when the shell, its
    /// session leader, exits, which usually ends the reader too; this does
    /// not depend on that.
    #[cfg(unix)]
    fn start_exit_watcher(self: &Arc<Self>) {
        if self.shell_pid.is_none() {
            return;
        }
        let session = Arc::clone(self);
        let name = format!("rein-pty-exit-{}", session.stream_id);
        let spawned = std::thread::Builder::new().name(name).spawn(move || {
            // A failed wait publishes nothing: `finish` would then reap a
            // shell that may still run, under the reap lock a close needs.
            // The reader's end of file still publishes the exit.
            if session.wait_for_shell_without_reaping() {
                session.drain_after_exit(Instant::now());
                session.finish();
            }
        });
        if let Err(error) = spawned {
            tracing::warn!(terminal_id = %self.id, %error, "could not watch the shell's exit");
        }
    }

    /// Waits until the reader has finished, or the PTY was quiet for
    /// [`EXIT_DRAIN_QUIET`] since the shell `exited`, or
    /// [`EXIT_DRAIN_LIMIT`] passed.
    #[cfg(unix)]
    fn drain_after_exit(&self, exited: Instant) {
        let limit = exited + EXIT_DRAIN_LIMIT;
        loop {
            if !self.is_alive() {
                return;
            }
            let now = Instant::now();
            let quiet_since = self.last_read().max(exited);
            if now >= limit || now.saturating_duration_since(quiet_since) >= EXIT_DRAIN_QUIET {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A duplicate of the shell's process handle (Windows).
    ///
    /// The child owns the original and lives as long as this session; the
    /// duplicate lets a wait run without the child lock.
    #[cfg(windows)]
    fn process_handle(&self) -> Option<std::os::windows::io::OwnedHandle> {
        use std::os::windows::io::BorrowedHandle;
        let raw = lock(&self.child).as_raw_handle()?;
        unsafe { BorrowedHandle::borrow_raw(raw) }
            .try_clone_to_owned()
            .ok()
    }

    /// Watches the shell's process on Windows, apart from the output pipe.
    ///
    /// A ConPTY keeps its output pipe open after the shell exits, so the
    /// reader never reaches EOF on its own and an exit published only there
    /// would wait for a viewer or a close. This thread waits on a duplicate
    /// of the shell's process handle, keeps the exit status, then closes the
    /// console: the console flushes what the shell wrote last, the reader
    /// drains it and reaches EOF, and [`Session::finish`] publishes the exit
    /// after the last byte. A console that does not close its pipe within
    /// [`CONSOLE_DRAIN_LIMIT`] gets its exit published anyway.
    #[cfg(windows)]
    fn start_exit_watcher(self: &Arc<Self>, handle: std::os::windows::io::OwnedHandle) {
        let session = Arc::clone(self);
        let name = format!("rein-pty-exit-{}", session.stream_id);
        let spawned = std::thread::Builder::new().name(name).spawn(move || {
            let status = wait_for_process(&handle);
            session.shell_exited(status);
        });
        if let Err(error) = spawned {
            tracing::warn!(terminal_id = %self.id, %error, "could not watch the shell's exit");
        }
    }

    /// The shell exited (Windows): keep its status, close the console so the
    /// reader drains the rest, and publish the exit.
    #[cfg(windows)]
    fn shell_exited(&self, status: Option<portable_pty::ExitStatus>) {
        {
            let _reap = lock(&self.reap);
            if lock(&self.exit).is_some() {
                return;
            }
            if let Some(status) = status {
                lock(&self.reaped_status).get_or_insert(status);
            }
        }
        self.close_pty();
        let deadline = Instant::now() + CONSOLE_DRAIN_LIMIT;
        while self.is_alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // A no-op once the reader has finished; otherwise it publishes the
        // status kept above.
        self.finish();
    }

    /// Reaps the child, records the exit status and tells attached viewers.
    fn finish(&self) {
        // The last output gets its sequence before the exit is published, and
        // any read after this (a console still draining) goes out at once.
        self.batch.finish(&mut |data| self.push_output(data));
        if !self.alive.swap(false, Ordering::SeqCst) {
            return;
        }
        // Wait for the shell to exit **without reaping it**. The zombie keeps
        // its pid, so a close that runs between this wait and the reap below
        // may signal that pid and only ever reaches this session's own
        // process. `wait` frees the pid the moment it returns, which is why
        // the reap itself must be under the lock the close shares.
        #[cfg(unix)]
        self.await_shell_exit_without_reaping();
        // The reap and the exit publication are one step under the reap lock,
        // so no close can observe a freed pid as unpublished.
        match self.reap_and_publish() {
            Some(exit) => self.notify_exit_once(exit),
            None => {
                // A close reaped and published the shell first. It sends the
                // notice; this only covers the window where it has not yet.
                if let Some(exit) = lock(&self.exit).clone() {
                    self.notify_exit_once(exit);
                }
            }
        }
    }

    /// Waits until the shell exits while leaving it reapable (Unix).
    ///
    /// `waitid` with `WNOWAIT` is POSIX and exists on every Unix target rein
    /// builds (Linux and macOS), so no `pidfd` fallback is needed: it reports
    /// the exit and keeps the child a zombie until [`Session::reap_and_publish`]
    /// reaps it. `EINTR` is retried; `ECHILD` means nothing of ours is left to
    /// wait for (another path already reaped it, or the pid is not our child),
    /// so the reap step below sorts out the status.
    #[cfg(unix)]
    fn await_shell_exit_without_reaping(&self) {
        #[cfg(test)]
        self.awaiting_shell_exit.store(true, Ordering::SeqCst);
        let _ = self.wait_for_shell_without_reaping();
        #[cfg(test)]
        self.awaiting_shell_exit.store(false, Ordering::SeqCst);
    }

    /// The wait of [`Session::await_shell_exit_without_reaping`], which the
    /// exit watcher shares.
    ///
    /// Returns whether the shell is known to have exited: `waitid` reported
    /// it, or another path already reaped or published it. `false` means the
    /// wait failed (no pid, or an error such as `ECHILD`), and the shell may
    /// still run.
    #[cfg(unix)]
    fn wait_for_shell_without_reaping(&self) -> bool {
        let Some(pid) = self
            .shell_pid
            .and_then(|pid| libc::pid_t::try_from(pid).ok())
        else {
            // A spawned Unix child always reports its pid; only test doubles
            // and the no-pid fallback reach the reap without this wait.
            return false;
        };
        // A close that already reaped and published the shell freed its pid;
        // waiting on that pid could block on an unrelated child that reused
        // it. Each lock is taken on its own, in the documented order.
        {
            let _reap = lock(&self.reap);
            if lock(&self.reaped_status).is_some() {
                return true;
            }
            if lock(&self.exit).is_some() {
                return true;
            }
        }
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        loop {
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            if result == 0 {
                return true;
            }
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return false;
        }
    }

    /// Reaps the shell and publishes its exit under the reap lock.
    ///
    /// Returns the exit it published, or `None` when another path published
    /// one first. Lock order: `reap` -> `child` -> `reaped_status` -> `exit`.
    fn reap_and_publish(&self) -> Option<TerminalExit> {
        let _reap = lock(&self.reap);
        if lock(&self.exit).is_some() {
            return None;
        }
        let status = {
            // A status captured by an earlier reap (the close path on Windows,
            // or a child that refuses a second `wait`) is reused, so the exit
            // report is not lost to a failed wait.
            let mut child = lock(&self.child);
            let captured = lock(&self.reaped_status).take();
            match captured {
                Some(status) => Some(status),
                None => child.wait().ok(),
            }
        };
        let exit = terminal_exit(status);
        *lock(&self.exit) = Some(exit.clone());
        Some(exit)
    }

    /// Reaps the shell if it has already exited, without blocking.
    ///
    /// The caller holds the reap lock and the child lock; the exit is
    /// published before the lock is released, so a later pid-targeted signal
    /// sees the confirmation and skips. Returns the published exit.
    #[cfg(unix)]
    fn reap_exited(&self, child: &mut Box<dyn Child + Send + Sync>) -> Option<TerminalExit> {
        if lock(&self.exit).is_some() {
            return None;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                *lock(&self.reaped_status) = Some(status.clone());
                let exit = terminal_exit(Some(status));
                *lock(&self.exit) = Some(exit.clone());
                Some(exit)
            }
            // Still running, or a wait that could not answer.
            Ok(None) | Err(_) => None,
        }
    }

    /// Sends the exit notice to attached viewers exactly once.
    fn notify_exit_once(&self, exit: TerminalExit) {
        if self.exit_notified.swap(true, Ordering::SeqCst) {
            return;
        }
        lock(&self.workload).take();
        // A close can publish the exit while the reader still holds a batch;
        // emit it first so the notice follows every byte the shell wrote.
        self.batch.flush(&mut |data| self.push_output(data));
        self.exited.send_replace(Some(exit.clone()));
        let notice = TerminalExitNotice {
            terminal_id: self.id.clone(),
            thread_id: self.thread_id.clone(),
            exit,
        };
        let frame =
            serde_json::to_string(&rein_protocol::ServerFrame::TerminalEvent { event: notice })
                .unwrap_or_default();
        let last = lock(&self.screen).seq;
        // Each viewer task sends the notice after the last output it is sent,
        // waiting for credit and a free outbound slot like any chunk: a full
        // queue cannot drop it, and it cannot overtake output (ADR-192).
        let viewers = lock(&self.viewers);
        for entry in viewers.values() {
            entry.viewer.queue_exit(last, frame.clone());
        }
    }

    /// Adds a viewer and recomputes the effective size.
    ///
    /// Attaching twice on one connection replaces the old viewer entry; the
    /// previous task is closed so it cannot outlive its successor. A client
    /// that does not declare positioned replies keeps the terminal in the
    /// legacy single-owner mode for as long as it is attached.
    pub fn add_viewer(
        &self,
        id: ViewerId,
        cols: u16,
        rows: u16,
        reply_positions: bool,
        viewer: Arc<Viewer>,
    ) {
        let previous = {
            let mut viewers = lock(&self.viewers);
            *lock(&self.unviewed_since) = None;
            self.winding_down.store(false, Ordering::SeqCst);
            let previous = viewers.insert(
                id,
                ViewerEntry {
                    viewer,
                    cols,
                    rows,
                    reply_positions,
                    legacy_owner: false,
                },
            );
            // Attaching a legacy client must not take the reply role away from
            // an owner that is still attached: a viewer may attach while an
            // answer is in flight. The role moves only when its owner is gone
            // (including a replaced viewer) or legacy mode ends.
            let owner_replaced = previous.as_ref().is_some_and(|entry| entry.legacy_owner);
            let any_legacy = viewers.values().any(|entry| !entry.reply_positions);
            let handoff = owner_replaced || !any_legacy;
            if handoff {
                clear_legacy_owners(&mut viewers);
            }
            // The old task's remove_viewer_if must leave its replacement
            // alone. Close its paste here, before the new viewer can type.
            if previous.is_some() {
                self.input.detach_viewer(id, handoff);
            }
            previous
        };
        if let Some(previous) = previous {
            previous.viewer.close();
            if (previous.cols, previous.rows) != (cols, rows) {
                self.apply_smallest_size();
            }
        } else {
            self.apply_smallest_size();
        }
    }

    /// Removes one viewer and recomputes the effective size.
    pub fn remove_viewer(&self, id: ViewerId) {
        self.remove_viewer_matching(id, None);
    }

    /// Removes `id` only when it still maps to `viewer`.
    ///
    /// A run task that was replaced by a newer attach must not remove its
    /// successor's viewer entry when it eventually exits.
    pub fn remove_viewer_if(&self, id: ViewerId, viewer: &Arc<Viewer>) {
        self.remove_viewer_matching(id, Some(viewer));
    }

    fn remove_viewer_matching(&self, id: ViewerId, expected: Option<&Arc<Viewer>>) {
        let removed = {
            let mut viewers = lock(&self.viewers);
            let matches = match viewers.get(&id) {
                Some(entry) => expected.is_none_or(|viewer| Arc::ptr_eq(&entry.viewer, viewer)),
                None => false,
            };
            if !matches {
                return;
            }
            // Dropping the entry may drop the legacy owner for replies with
            // no position. The role passes on only when its owner leaves or
            // when the last legacy client does; a legacy viewer attaching or
            // detaching elsewhere must not move it while a query is in flight.
            let removed = viewers.remove(&id);
            if viewers.is_empty() {
                *lock(&self.unviewed_since) = Some(Instant::now());
            }
            if let Some(entry) = &removed {
                let owner_gone = entry.legacy_owner;
                let legacy_gone = !viewers.values().any(|entry| !entry.reply_positions);
                let handoff = owner_gone || legacy_gone;
                if handoff {
                    clear_legacy_owners(&mut viewers);
                }
                self.input.detach_viewer(id, handoff);
            }
            removed
        };
        let Some(removed) = removed else {
            return;
        };
        removed.viewer.close();
        self.apply_smallest_size();
    }

    /// Closes every viewer (daemon shutdown or terminal close).
    pub fn close_viewers(&self) {
        let viewers = std::mem::take(&mut *lock(&self.viewers));
        for entry in viewers.into_values() {
            entry.viewer.close();
        }
    }

    /// Updates one viewer's requested viewport.
    pub fn resize_viewer(&self, id: ViewerId, cols: u16, rows: u16) -> bool {
        let mut changed = false;
        {
            let mut viewers = lock(&self.viewers);
            if let Some(entry) = viewers.get_mut(&id)
                && (entry.cols != cols || entry.rows != rows)
            {
                entry.cols = cols;
                entry.rows = rows;
                changed = true;
            }
        }
        if changed {
            self.apply_smallest_size();
        }
        changed
    }

    /// Applies the smallest attached viewport to the PTY and the grid.
    fn apply_smallest_size(&self) {
        // Serialize the choice with both writes. A concurrent change may
        // update the viewer list now, but it will recompute the minimum
        // after this resize. Never hold viewers while taking the screen.
        let pty = lock(&self.pty);
        let target = {
            let viewers = lock(&self.viewers);
            let cols = viewers.values().map(|entry| entry.cols).min();
            let rows = viewers.values().map(|entry| entry.rows).min();
            cols.zip(rows)
        };
        let Some((cols, rows)) = target else {
            return;
        };
        self.resize_locked(pty.as_deref(), cols, rows);
    }

    /// Resizes the PTY and the screen model.
    pub fn resize(&self, cols: u16, rows: u16) {
        self.resize_locked(lock(&self.pty).as_deref(), cols, rows);
    }

    fn resize_locked(&self, pty: Option<&(dyn MasterPty + Send)>, cols: u16, rows: u16) {
        let (cols, rows) = {
            let mut screen = lock(&self.screen);
            screen.vt.resize(cols, rows);
            (screen.vt.cols(), screen.vt.rows())
        };
        let Some(pty) = pty else {
            // The close path already dropped the master.
            return;
        };
        if let Err(error) = pty.resize(PtySize {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        }) {
            tracing::warn!(terminal_id = %self.id, %error, "could not resize PTY");
        }
    }

    /// Writes one attached viewer's input to the PTY.
    ///
    /// Viewers share one PTY, so a query must be answered once. A marked reply
    /// that names the output chunk where its query started (and the query's
    /// index in that chunk) is written by the first viewer to send it, from
    /// any viewer; an exact duplicate, or an answer for a chunk the record has
    /// forgotten, is dropped. The identity is a property of the output stream,
    /// so a viewer that stalled for a while names answers exactly as one that
    /// kept up. A position the daemon never sent to that viewer is ignored, so
    /// a bogus claim cannot suppress a real answer. A position the viewer only
    /// received inside a snapshot yields to another viewer that received it
    /// raw, but only when that viewer can actually write the answer: with a
    /// legacy client attached, the reply owner is the only one written, and a
    /// non-owner's copy must not leave the query unanswered. A snapshot-only
    /// position is still answerable when nobody else can write it, because
    /// xterm can complete the query with the snapshot's own bytes and the
    /// shell must still get one answer.
    ///
    /// This only queues the input; the writer thread writes it (see
    /// [`Session::start_writer`]). There the acceptance decision, the PTY
    /// write and the record update are one step on the only writer: two
    /// connections cannot be accepted in one order and have their bytes reach
    /// the shell in another, and a write that fails records nothing. A full
    /// queue refuses the input with [`ViewerInputError::Backpressure`].
    pub fn write_viewer_input(
        &self,
        viewer_id: ViewerId,
        data: &[u8],
        reply: QueryReply,
    ) -> Result<(), ViewerInputError> {
        // Take the screen before the viewers lock, as capture_for_attach
        // does. A carried query starts at or before the snapshot cut and
        // finishes after it. No more than one can cross that cut.
        let carried = match reply {
            QueryReply::At { position, ordinal } if ordinal >= SNAPSHOT_ORDINAL_BASE => {
                let offset = ordinal - SNAPSHOT_ORDINAL_BASE;
                lock(&self.screen)
                    .queries
                    .iter()
                    .find(|(end, query)| {
                        query.position <= position && position < *end && offset < query.count
                    })
                    .map(|(_, query)| QueryReply::At {
                        position: query.position,
                        ordinal: query.ordinal + offset,
                    })
            }
            _ => None,
        };
        // Keep detach ordered against opening a paste slot.
        let viewers = lock(&self.viewers);
        let Some(entry) = viewers.get(&viewer_id) else {
            return Err(ViewerInputError::NotAttached);
        };
        if reply == QueryReply::Unpositioned && entry.reply_positions {
            return Ok(());
        }
        // Resolve an alias exactly once before queueing. The writer still
        // validates attachment and arbitrates against every raw answer.
        let reply = match reply {
            QueryReply::At { position, ordinal } if position <= entry.viewer.snapshot_through() => {
                if ordinal >= SNAPSHOT_ORDINAL_BASE {
                    carried.unwrap_or(reply)
                } else {
                    let replayed = lock(&entry.viewer.replayed);
                    if let Some((_, ranges)) = replayed.iter().find(|(seq, _)| *seq == position) {
                        let mut offset = ordinal;
                        let Some(range) = ranges.iter().find(|range| {
                            if offset < range.count {
                                return true;
                            }
                            offset -= range.count;
                            false
                        }) else {
                            return Ok(());
                        };
                        QueryReply::At {
                            position: range.position,
                            ordinal: range.ordinal + offset,
                        }
                    } else {
                        reply
                    }
                }
            }
            _ => reply,
        };
        // Typing after the thread settled means the terminal is still wanted.
        if matches!(reply, QueryReply::No | QueryReply::Paste { .. }) {
            self.winding_down.store(false, Ordering::SeqCst);
        }
        let owner = Arc::downgrade(&entry.viewer);
        let result = if let QueryReply::Paste { id, part } = reply
            && part != PastePart::Single
        {
            self.input.paste(viewer_id, owner, id, part, data)
        } else {
            self.input.push(InputItem {
                source: InputSource::Viewer {
                    deadline: None,
                    id: viewer_id,
                    owner,
                    reply,
                },
                data: data.to_vec(),
            })
        };
        if result.is_ok()
            && (matches!(
                reply,
                QueryReply::Paste {
                    part: PastePart::Begin,
                    ..
                }
            ) || data.starts_with(PASTE_START))
        {
            self.input.schedule_expiry();
        }
        result
    }

    /// Whether a viewer is attached.
    pub fn has_viewer(&self, id: ViewerId) -> bool {
        lock(&self.viewers).contains_key(&id)
    }

    /// How long the terminal has had no viewer at `now`, or `None` while one
    /// is attached.
    pub fn unviewed_for(&self, now: Instant) -> Option<Duration> {
        let _viewers = lock(&self.viewers);
        lock(&self.unviewed_since).map(|since| now.saturating_duration_since(since))
    }

    /// Notes that an unviewed terminal is still working at `now`, so its
    /// grace starts over: what a long command printed stays as long after it
    /// ends as if the person had just left (ADR-258).
    pub(super) fn note_working(&self, now: Instant) {
        let _viewers = lock(&self.viewers);
        if let Some(since) = lock(&self.unviewed_since).as_mut() {
            *since = now;
            self.winding_down.store(false, Ordering::SeqCst);
        }
    }

    /// The thread settled: see [`Session::winding_down`].
    pub(super) fn wind_down(&self) {
        self.winding_down.store(true, Ordering::SeqCst);
    }

    /// Whether the thread settled and nobody came back to the terminal since.
    pub(super) fn is_winding_down(&self) -> bool {
        self.winding_down.load(Ordering::SeqCst)
    }

    /// Whether the terminal's foreground belongs to a job of the shell rather
    /// than to the shell at its prompt. Always `false` on Windows, which has
    /// no foreground process group.
    pub(super) fn foreground_job(&self) -> bool {
        #[cfg(unix)]
        {
            let Some(shell) = self.shell_pid else {
                return false;
            };
            lock(&self.pty)
                .as_ref()
                .and_then(|pty| pty.process_group_leader())
                .is_some_and(|leader| leader != shell)
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// Resolves with the shell's exit once it is published.
    pub fn exit_watch(&self) -> watch::Receiver<Option<TerminalExit>> {
        self.exited.subscribe()
    }

    /// Keeps the terminal after its shell exits as long as a running one.
    pub fn keep_after_exit(&self) {
        self.keep_exited.store(true, Ordering::SeqCst);
    }

    /// Whether the terminal stays as long as a running one after it exits.
    pub fn kept_after_exit(&self) -> bool {
        self.keep_exited.load(Ordering::SeqCst)
    }

    /// Whether the child is still running.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Hangs up, waits for the shell to exit, then terminates with a grace
    /// period so shells and their jobs can save state.
    ///
    /// The order is: SIGHUP to the shell's own pid, wait until the shell exits
    /// (bounded, so a shell that ignores the hangup cannot delay shutdown
    /// forever), SIGTERM to the shell's process group, a grace period for TERM
    /// handlers to clean up, then the handle kill and SIGKILL for the group.
    /// The hangup targets the spawned child rather than the cached foreground
    /// group: a shell that starts a job while it boots puts that job in the
    /// foreground, and the job would receive the hangup instead of the shell.
    ///
    /// Every pid-targeted signal — the opening hangup, the primary
    /// `child.kill()` (a SIGHUP by pid on Unix) and the pid fallbacks — runs
    /// under the [`Session::reap`] lock, after checking that the exit is not
    /// published. The shell's pid is only freed by a reap, and every reap
    /// publishes the exit under that same lock, so while a signal is sent the
    /// pid is still this session's live process or its unreaped zombie. The
    /// reader thread waits for the shell with `waitid(WNOWAIT)` before it
    /// reaps, so the pid cannot be reused while the close might signal it.
    /// The group TERM and KILL still go out on purpose after a reap: they end
    /// the shell's jobs, which can outlive it, and accept the small reuse risk
    /// of the group id (often the shell's own pid) for that.
    ///
    /// Waiting for the shell rather than a fixed delay is what makes the
    /// hangup reliable under load: an interactive shell forwards SIGHUP to its
    /// jobs before it exits, and a loaded machine can take longer than any
    /// fixed pause. The wait only runs when the platform actually delivered a
    /// hangup, so closing a terminal on Windows still takes no two seconds.
    /// Windows has no POSIX sessions or signals: the ConPTY closes when the PTY
    /// is dropped, which ends the console processes attached to it, and the
    /// SIGHUP/SIGTERM steps are no-ops there. Its handle kill owns a process
    /// handle rather than a bare pid, so it is untouched by this rule.
    pub async fn kill_with_grace(&self) {
        // Own the guard before signalling. The shell's exit notification can
        // arrive during either grace period and must not kill its jobs early.
        let workload = lock(&self.workload).take();
        if let Some(workload) = &workload {
            workload.prepare_close();
        }
        // Hang up first and wait, so the shell can run its hangup path and
        // its jobs hear SIGHUP; only then fall back to TERM and KILL for the
        // shell's group.
        let hung_up = hangup_pid(self.shell_pid, self.process_group)
            .and_then(|pid| self.signal_shell_pid(|| self.signals.hangup(pid)))
            .unwrap_or(false);
        if hung_up {
            self.wait_for_shell_exit(HANGUP_GRACE).await;
        }
        // Keep the grace period after TERM so a job's cleanup handler can run
        // before the group is killed, but only while the group still has a
        // member: a group that already ended has nothing left to clean up,
        // and a shutdown closes every terminal against one quit budget.
        // Windows sends no TERM and has no group to wait for.
        if let Some(pgid) = self.process_group {
            self.signals.group(pgid, Signal::Term);
            let deadline = Instant::now() + TERM_GRACE;
            while self.signals.group_alive(pgid) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        // The cloned killer holds its own process handle on Windows and its
        // own pid on Unix, so the close never waits for the child lock the
        // reader thread may take inside `finish`'s reap.
        self.end_shell();
        drop(workload);
        if let Some(pgid) = self.process_group {
            self.signals.group(pgid, Signal::Kill);
        }
        // The master must go too. On Windows the killed ConPTY client leaves
        // the pseudoconsole open, so the reader thread would stay in `read`
        // and keep this session alive; closing the master ends the console and
        // lets `finish` report the exit. On Unix it releases a blocked master
        // read after the kill.
        self.close_pty();
    }

    /// Sends one pid-targeted signal while holding the reap lock.
    ///
    /// Returns `None` when the exit is already published: the pid may belong
    /// to another process now, so nothing may be sent to it. Otherwise the
    /// lock is held across the signal, and no reap can free the pid until the
    /// signal has gone out.
    ///
    /// Lock order: `reap` -> `exit`. The caller must not hold the child lock.
    fn signal_shell_pid(&self, signal: impl FnOnce() -> bool) -> Option<bool> {
        #[cfg(unix)]
        {
            let _reap = lock(&self.reap);
            if lock(&self.exit).is_some() {
                return None;
            }
            Some(signal())
        }
        #[cfg(not(unix))]
        {
            // Windows: the handle kill owns a process handle, and the pid
            // signals are no-ops, so there is no pid reuse to guard against.
            Some(signal())
        }
    }

    /// Ends the shell after the grace period.
    ///
    /// On Unix the primary kill and its pid fallback are one critical section
    /// against the reap: no reap can run between them, and a shell that already
    /// exited is reaped and published here instead of signalled.
    fn end_shell(&self) {
        #[cfg(windows)]
        {
            // A handle kill that fails (the child was already reaped, or
            // Windows refused it) gets the same fallback as a busy lock.
            match try_lock(&self.child) {
                Some(mut child) => {
                    if child.kill().is_err() {
                        self.kill_after_busy_handle();
                    }
                }
                None => self.kill_after_busy_handle(),
            }
        }
        #[cfg(unix)]
        {
            let published = {
                let _reap = lock(&self.reap);
                if lock(&self.exit).is_some() {
                    None
                } else {
                    // Reap a shell that has already exited so its pid is not
                    // signalled and its status is kept for the exit report.
                    let mut child = try_lock(&self.child);
                    let reaped = child.as_mut().and_then(|child| self.reap_exited(child));
                    if reaped.is_none() {
                        // Still running (or the lock is busy): the pid is safe
                        // to signal because no reap can run without this lock.
                        //
                        // portable-pty's `child.kill()` is a SIGHUP by pid on
                        // Unix and polls `try_wait` for a moment inside the
                        // call, which can reap a shell that exits during it.
                        // That reap is published below before this lock is
                        // released, so every reap still publishes its exit
                        // first. The fallback stays in the same critical
                        // section.
                        let kill_failed = match child.as_mut() {
                            Some(child) => child.kill().is_err(),
                            None => true,
                        };
                        if kill_failed {
                            // On Unix the handle kill is SIGHUP, which a shell
                            // may catch and ignore; the SIGKILL by pid below is
                            // the hard stop there.
                            kill_through_handle(&self.killer);
                            self.signals.pid(self.shell_pid, Signal::Kill);
                        }
                        // A reap inside `kill()` leaves the status cached by
                        // the child handle; publish it now, under the lock.
                        child.as_mut().and_then(|child| self.reap_exited(child))
                    } else {
                        reaped
                    }
                }
            };
            if let Some(exit) = published {
                self.notify_exit_once(exit);
            }
        }
    }

    /// Ends the shell on Windows when the child handle is busy or refused the
    /// kill.
    ///
    /// The handle kill owns a duplicated process handle and cannot signal an
    /// unrelated process, so it is kept even after a reap. Only Windows uses
    /// this; on Unix the pid-targeted path is guarded by the reap lock.
    #[cfg(windows)]
    fn kill_after_busy_handle(&self) {
        let reaped = lock(&self.reaped_status).is_some() || !self.is_alive();
        kill_through_handle(&self.killer);
        if !reaped {
            self.signals.pid(self.shell_pid, Signal::Kill);
        }
    }

    /// Drops the PTY master and writer, which close the pipes they own.
    ///
    /// On Windows a killed ConPTY client does not close the pseudoconsole by
    /// itself: the master keeps it open and the reader thread, which holds the
    /// session alive, would block in `read` forever. Dropping the master closes
    /// the console, and dropping the writer closes the input pipe the close path
    /// no longer needs; both ends must go for the console host to finish and the
    /// blocked read to return, so `finish` can report the exit. On Unix the drop
    /// releases a blocked master read after the kill.
    ///
    /// The writer belongs to the writer thread: closing the input wakes it,
    /// and it drops the writer at once. A write still blocked on a program
    /// that stopped reading returns as soon as the PTY is gone.
    fn close_pty(&self) {
        drop(lock(&self.pty).take());
        self.input.close("terminal input is closed");
        drop(lock(&self.pending_writer).take());
    }

    /// Waits until the shell exits, or `limit` passes.
    ///
    /// On Unix a shell that already exited is reaped and published under the
    /// reap lock; a running one is only checked with `try_wait`, so the pid is
    /// never freed without the exit becoming visible in the same critical
    /// section. The child lock is only ever tried, never waited for, so a
    /// shell that is busy being reaped is still running as far as the deadline
    /// is concerned and the caller moves on to TERM and KILL.
    async fn wait_for_shell_exit(&self, limit: Duration) {
        let deadline = Instant::now() + limit;
        loop {
            #[cfg(windows)]
            {
                if let Some(mut child) = try_lock(&self.child) {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            *lock(&self.reaped_status) = Some(status);
                            return;
                        }
                        Err(_) => return,
                        Ok(None) => {}
                    }
                }
            }
            #[cfg(unix)]
            {
                let published = {
                    let _reap = lock(&self.reap);
                    if lock(&self.exit).is_some() {
                        return;
                    }
                    match try_lock(&self.child) {
                        Some(mut child) => self.reap_exited(&mut child),
                        None => None,
                    }
                };
                if let Some(exit) = published {
                    self.notify_exit_once(exit);
                    return;
                }
            }
            if Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Waits for a Windows process to exit and reads its exit code.
#[cfg(windows)]
fn wait_for_process(
    handle: &std::os::windows::io::OwnedHandle,
) -> Option<portable_pty::ExitStatus> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, WaitForSingleObject,
    };
    let raw = handle.as_raw_handle() as HANDLE;
    if unsafe { WaitForSingleObject(raw, INFINITE) } != WAIT_OBJECT_0 {
        return None;
    }
    let mut code = 0u32;
    if unsafe { GetExitCodeProcess(raw, &mut code) } == 0 {
        return None;
    }
    Some(portable_pty::ExitStatus::with_exit_code(code))
}

/// Answers supported by the daemon itself, both at startup and on resync.
fn query_answer(query: &rein_vt::Query) -> Option<Vec<u8>> {
    match query.bytes.as_slice() {
        b"\x1b[c" | b"\x1b[0c" => Some(DEVICE_ATTRIBUTES_REPLY.to_vec()),
        b"\x1b[6n" => query
            .cursor
            .map(|(col, row)| cursor_report(col, row).into_bytes()),
        _ => None,
    }
}

/// Match the shapes registered in terminal-reply.ts. A batched OSC
/// has a separate ordinal for every requested colour, even repeated ones.
fn legacy_slot(query: &rein_vt::Query, data: &[u8], seen: &AnsweredQueries) -> Option<u64> {
    let free = |i| !seen.is_answered(query.position, query.ordinal + i);
    let request = std::str::from_utf8(&query.bytes).ok()?;
    let reply = std::str::from_utf8(data).ok()?;
    if let Some(osc) = request.strip_prefix("\x1b]") {
        let (resource, _) = reply
            .strip_prefix("\x1b]")?
            .strip_suffix("\x1b\\")?
            .split_once(";rgb:")?;
        if let Some(indices) = osc.strip_prefix("4;") {
            let index = resource.strip_prefix("4;")?.parse::<u16>().ok()?;
            return indices
                .trim_end_matches('\x07')
                .split(';')
                .step_by(2)
                .enumerate()
                .find(|(i, slot)| slot.parse::<u16>() == Ok(index) && free(*i as u64))
                .map(|(i, _)| i as u64);
        }
        return osc
            .split("\x1b]")
            .enumerate()
            .find(|(i, word)| {
                word.split_once(';')
                    .is_some_and(|(slot, _)| slot == resource)
                    && free(*i as u64)
            })
            .map(|(i, _)| i as u64);
    }
    if !free(0) {
        return None;
    }
    if request.starts_with("\x1bP$q") {
        return (reply.starts_with("\x1bP1$r") || reply.starts_with("\x1bP0$r")).then_some(0);
    }
    let question = request.strip_prefix("\x1b[")?;
    let answer = reply.strip_prefix("\x1b[")?;
    let fits = match question.as_bytes().last()? {
        b'c' => answer.ends_with('c') && question.starts_with('>') == answer.starts_with('>'),
        b'n' if question.starts_with('5') => answer == "0n",
        b'n' => answer.ends_with('R') && question.starts_with('?') == answer.starts_with('?'),
        b'p' => {
            answer.ends_with("$y")
                && question.strip_suffix("$p") == answer.split_once(';').map(|p| p.0)
        }
        b't' => answer.ends_with('t') && question.as_bytes().get(1) == answer.as_bytes().first(),
        _ => false,
    };
    fits.then_some(0)
}

/// The reply to a cursor-position query for a zero-based `(column, row)`.
fn cursor_report(col: u16, row: u16) -> String {
    format!("\x1b[{};{}R", u32::from(row) + 1, u32::from(col) + 1)
}

/// Builds the published exit record from a reaped status.
fn terminal_exit(status: Option<portable_pty::ExitStatus>) -> TerminalExit {
    match status {
        Some(status) => {
            let signal = status.signal().map(str::to_owned);
            TerminalExit {
                status: if signal.is_some() {
                    -1
                } else {
                    status.exit_code() as i32
                },
                signal,
                at: Utc::now(),
            }
        }
        None => TerminalExit {
            status: -1,
            signal: None,
            at: Utc::now(),
        },
    }
}

/// Writes one viewer's input under the writer lock.
///
/// The lock covers the acceptance decision, the write and the record update,
/// so two connections cannot be accepted in one order and have their bytes
/// reach the shell in another. The record changes only after the bytes are
/// written: a failed write must leave no answer claimed and no legacy owner,
/// or the shell never sees the answer and no viewer may send it again.
/// Returns whether the frame was written.
fn write_from_viewer(
    writer: &Mutex<Option<Box<dyn Write + Send>>>,
    viewers: &Mutex<HashMap<ViewerId, ViewerEntry>>,
    answers: &Mutex<AnsweredQueries>,
    viewer_id: ViewerId,
    viewer: &Arc<Viewer>,
    data: &[u8],
    reply: QueryReply,
) -> Result<bool, ViewerInputError> {
    let mut writer = lock(writer);
    let Some(writer) = writer.as_mut() else {
        return Err(ViewerInputError::Io(std::io::Error::other(
            "terminal input is closed",
        )));
    };
    let accepted = if reply == QueryReply::No {
        None
    } else {
        match accepts_reply(viewers, answers, viewer_id, viewer, reply) {
            Some(accepted) => Some(accepted),
            None => return Ok(false),
        }
    };
    // Neither the registry nor the viewer table may stay locked for
    // the blocking PTY write. Recheck both after waiting in the queue.
    if !(viewer.input_allowed)()
        || !lock(viewers)
            .get(&viewer_id)
            .is_some_and(|entry| Arc::ptr_eq(&entry.viewer, viewer))
    {
        return Err(ViewerInputError::NotAttached);
    }
    writer.write_all(data).map_err(ViewerInputError::Io)?;
    writer.flush().map_err(ViewerInputError::Io)?;
    if let Some(accepted) = accepted {
        commit_reply(viewers, answers, viewer, accepted);
    }
    Ok(true)
}

#[cfg(test)]
fn write_input_locked(
    writer: &Mutex<Option<Box<dyn Write + Send>>>,
    viewers: &Mutex<HashMap<ViewerId, ViewerEntry>>,
    answers: &Mutex<AnsweredQueries>,
    viewer_id: ViewerId,
    data: &[u8],
    reply: QueryReply,
) -> Result<bool, ViewerInputError> {
    let viewer = lock(viewers)
        .get(&viewer_id)
        .map(|entry| Arc::clone(&entry.viewer));
    let Some(viewer) = viewer else {
        return Err(ViewerInputError::NotAttached);
    };
    write_from_viewer(writer, viewers, answers, viewer_id, &viewer, data, reply)
}

/// A reply the arbitration accepted, committed once it is written.
struct AcceptedReply {
    /// Viewer whose reply it is.
    viewer: ViewerId,
    /// Whether writing it makes this viewer the legacy reply owner.
    legacy_owner: bool,
    /// The `(position, ordinal)` of the answer, when it names one.
    answer: Option<(u64, u64)>,
}

/// Records an accepted reply after its bytes reached the shell.
fn commit_reply(
    viewers: &Mutex<HashMap<ViewerId, ViewerEntry>>,
    answers: &Mutex<AnsweredQueries>,
    viewer: &Arc<Viewer>,
    accepted: AcceptedReply,
) {
    if let Some((position, ordinal)) = accepted.answer {
        lock(answers).accept(position, ordinal);
    }
    if accepted.legacy_owner {
        // A replacement that attached during the write did not answer.
        let mut viewers = lock(viewers);
        if viewers.values().any(|entry| !entry.reply_positions)
            && let Some(entry) = viewers.get_mut(&accepted.viewer)
            && Arc::ptr_eq(&entry.viewer, viewer)
        {
            entry.legacy_owner = true;
        }
    }
}

/// Decides whether one marked reply may be written.
///
/// The caller holds the writer lock, so the decision is not reordered against
/// another connection's write. Nothing is recorded here: a reply is only
/// committed by [`commit_reply`] once its bytes are written.
fn accepts_reply(
    viewers: &Mutex<HashMap<ViewerId, ViewerEntry>>,
    answers: &Mutex<AnsweredQueries>,
    viewer_id: ViewerId,
    viewer: &Viewer,
    reply: QueryReply,
) -> Option<AcceptedReply> {
    let latest = viewer.sent_through();
    let snapshot = viewer.snapshot_through();
    let viewers = lock(viewers);
    // Mixed versions are decided when each client attaches, not by whichever
    // reply happens to arrive first. While any attached viewer cannot name a
    // position, every reply follows the legacy single-owner rule: the first
    // viewer to send a marked reply owns them all, and its positioned replies
    // are still validated and deduplicated. Any arrival order therefore writes
    // one answer, never two.
    if viewers.values().any(|entry| !entry.reply_positions) {
        let owner = viewers
            .iter()
            .find(|(_, entry)| entry.legacy_owner)
            .map(|(id, _)| *id);
        if let Some(owner) = owner
            && owner != viewer_id
        {
            return None;
        }
        let answer = match reply {
            QueryReply::No | QueryReply::Paste { .. } | QueryReply::Unpositioned => None,
            QueryReply::At { position, ordinal } => {
                if !accept_position(
                    answers, &viewers, viewer_id, viewer, position, ordinal, latest, snapshot,
                ) {
                    return None;
                }
                Some((position, ordinal))
            }
        };
        // Only a reply that passed validation and is actually written takes
        // the role. A bogus claim must not suppress the old client's next
        // valid reply, and ownership is not reset by a legacy viewer merely
        // attaching or detaching.
        return Some(AcceptedReply {
            viewer: viewer_id,
            legacy_owner: owner.is_none(),
            answer,
        });
    }
    match reply {
        QueryReply::No | QueryReply::Paste { .. } => None,
        // Every attached viewer declared positions, so an unpositioned reply
        // breaks that contract and names no answer: writing it could duplicate
        // a query another viewer already answered.
        QueryReply::Unpositioned => None,
        QueryReply::At { position, ordinal } => {
            if !accept_position(
                answers, &viewers, viewer_id, viewer, position, ordinal, latest, snapshot,
            ) {
                return None;
            }
            Some(AcceptedReply {
                viewer: viewer_id,
                legacy_owner: false,
                answer: Some((position, ordinal)),
            })
        }
    }
}

/// Clears every legacy reply owner.
fn clear_legacy_owners(viewers: &mut HashMap<ViewerId, ViewerEntry>) {
    for entry in viewers.values_mut() {
        entry.legacy_owner = false;
    }
}

/// Records an answer for `(position, ordinal)` if this viewer may name it.
///
/// The identity comes from the output stream, not from the viewer: `position`
/// is the chunk that carried the query's first byte and `ordinal` counts
/// queries that start in that chunk, so every viewer that parsed that chunk
/// names the same answer the same way. A reply naming output this viewer was
/// never sent is ignored, so a bogus claim cannot suppress a real answer.
///
/// A position inside this viewer's snapshot that it never parsed raw is
/// claimable only when no other attached viewer that could actually write
/// received it raw. The rule is deliberately narrow: only a snapshot-only
/// position gives way, and only to a viewer that has the bytes and can answer
/// under the current ownership rule. A chunk this viewer parsed raw before a
/// later resync stays its own to claim, and when every viewer saw the query
/// only through a snapshot nobody gives way, so the shared record still
/// dedupes the answer to one write and the shell is never left without one.
/// A rejected reply is dropped without advancing the record, so it cannot
/// suppress the answer of a viewer that really saw the query.
#[allow(clippy::too_many_arguments)]
fn accept_position(
    answers: &Mutex<AnsweredQueries>,
    viewers: &HashMap<ViewerId, ViewerEntry>,
    viewer_id: ViewerId,
    viewer: &Viewer,
    position: u64,
    ordinal: u64,
    latest: u64,
    snapshot: u64,
) -> bool {
    if position == 0 || position > latest {
        return false;
    }
    let snapshot_only = position <= snapshot && !viewer.raw_contains(position);
    if snapshot_only
        && viewers.iter().any(|(id, entry)| {
            *id != viewer_id
                && entry.viewer.raw_contains(position)
                && answers_position(id, entry, viewers)
        })
    {
        return false;
    }
    // Checked here and recorded after the write (`commit_reply`); the writer
    // lock makes the two steps one decision.
    !lock(answers).is_answered(position, ordinal)
}

/// Whether a viewer's reply for this position could actually be written.
///
/// Giving way is only right when the other viewer can answer: otherwise the
/// query is dropped twice and the shell never hears back. When no legacy
/// client is attached every attached viewer names positions, so any of them
/// can write. While one is attached, a single viewer owns marked replies once
/// an owner exists, and before that only a viewer that names positions can
/// answer a positioned query: a legacy client's unpositioned reply does not
/// name this `(position, ordinal)` at all.
fn answers_position(
    id: &ViewerId,
    entry: &ViewerEntry,
    viewers: &HashMap<ViewerId, ViewerEntry>,
) -> bool {
    if viewers.values().all(|entry| entry.reply_positions) {
        return true;
    }
    match viewers
        .iter()
        .find(|(_, entry)| entry.legacy_owner)
        .map(|(owner, _)| *owner)
    {
        Some(owner) => *id == owner,
        None => entry.reply_positions,
    }
}

/// One part of a multi-frame paste (ADR-307).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PastePart {
    /// A complete marked paste, with a requested result.
    Single,
    /// Opens one place in the writer queue.
    Begin,
    /// Adds bytes to that place.
    Continue,
    /// Finishes the paste with these last bytes.
    End,
    /// Gives up the rest of a paste.
    Abort,
}

/// Which query a reply answers, or how to queue typed input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryReply {
    /// Typed input, not a reply.
    No,
    /// Part of a paste. Bit 0 is clear, as for all typed input.
    Paste {
        /// Unique on this connection.
        id: u64,
        /// What to do with this frame.
        part: PastePart,
    },
    /// A reply from a client that does not name the output position.
    Unpositioned,
    /// A reply to one query in an output chunk.
    At {
        /// Output chunk that carried the query's first byte.
        position: u64,
        /// The query's index among the queries that start in that chunk.
        ordinal: u64,
    },
}

impl QueryReply {
    /// Decodes a non-reply PTY input flag word (ADR-307). Older apps use zero.
    pub fn input(seq: u64) -> Self {
        let id = seq >> 4;
        if id == 0 {
            return Self::No;
        }
        let part = match seq & 15 {
            2 => PastePart::Begin,
            4 => PastePart::Continue,
            6 | 12 => PastePart::End,
            10 => PastePart::Single,
            8 => PastePart::Abort,
            _ => return Self::No,
        };
        Self::Paste { id, part }
    }
}

/// First answer ordinal a viewer uses for a query its snapshot carried.
///
/// A snapshot that ends inside a query (`ESC[6`) lets a viewer that starts
/// from it answer when the next chunk finishes the query (ADR-197). That
/// viewer never parsed the queries that started before it in the same chunk,
/// so it cannot know the query's ordinal there. It names the answer by the
/// snapshot's position and an ordinal from this range instead, which no
/// viewer that parsed the chunk raw uses: the answer cannot be mistaken for
/// another query's, a viewer that has the chunk raw still answers in its
/// place (the position is snapshot-only for this viewer), and two viewers
/// that started from the same snapshot share the identity. The UI uses the
/// same value (`SNAPSHOT_ORDINAL_BASE` in `terminal-reply.ts`); it is half
/// the ordinal field's range, far above the queries one chunk can hold.
pub(crate) const SNAPSHOT_ORDINAL_BASE: u64 = 1 << 19;

/// Snapshot-carried answers tracked per chunk (one carried query can owe
/// several answers, like a batched palette query).
const SNAPSHOT_ORDINALS_PER_CHUNK: u64 = 64;

/// Number of recent chunks whose answers are tracked individually.
const ANSWERED_CHUNKS: usize = 64;

/// Number of answer ordinals tracked per recent chunk.
const ANSWERED_ORDINALS_PER_CHUNK: usize = 1024;

/// The answers already written on one terminal.
///
/// One chunk can carry many queries, so a single high-water position cannot
/// say which of its answers were written. Recent chunks keep a bounded bitset
/// of their answer ordinals; chunks older than that collapse into a high-water
/// mark and their answers are treated as duplicates. Memory stays constant no
/// matter how many queries the program asks.
#[derive(Debug, Default)]
struct AnsweredQueries {
    /// Every chunk at or below this position is old; its answers are dropped.
    through: u64,
    /// Recent chunks, oldest first, with the ordinals already written.
    recent: BTreeMap<u64, ChunkAnswers>,
}

#[derive(Debug, Default)]
struct ChunkAnswers {
    /// One bit per ordinal below [`ANSWERED_ORDINALS_PER_CHUNK`].
    bits: [u64; ANSWERED_ORDINALS_PER_CHUNK / 64],
    /// Highest ordinal at or above the bitset that was written.
    ///
    /// Real batches fit the bitset; this keeps one exact answer for the rare
    /// larger chunk without growing memory.
    overflow: u64,
    /// One bit per answer to a query a snapshot carried, from
    /// [`SNAPSHOT_ORDINAL_BASE`].
    carried: u64,
}

/// The bit of a snapshot-carried ordinal, if `ordinal` is one.
fn carried_bit(ordinal: u64) -> Option<u64> {
    ordinal
        .checked_sub(SNAPSHOT_ORDINAL_BASE)
        .filter(|index| *index < SNAPSHOT_ORDINALS_PER_CHUNK)
        .map(|index| 1_u64 << index)
}

impl ChunkAnswers {
    fn accept(&mut self, ordinal: u64) -> bool {
        if let Some(bit) = carried_bit(ordinal) {
            if self.carried & bit != 0 {
                return false;
            }
            self.carried |= bit;
            return true;
        }
        let Ok(index) = usize::try_from(ordinal) else {
            return false;
        };
        if index < ANSWERED_ORDINALS_PER_CHUNK {
            let word = &mut self.bits[index / 64];
            let bit = 1_u64 << (index % 64);
            if *word & bit != 0 {
                return false;
            }
            *word |= bit;
            return true;
        }
        if ordinal <= self.overflow {
            return false;
        }
        self.overflow = ordinal;
        true
    }
}

impl AnsweredQueries {
    /// Records an answer, returning whether it is new.
    fn accept(&mut self, position: u64, ordinal: u64) -> bool {
        if position <= self.through {
            return false;
        }
        if !self.recent.contains_key(&position) {
            // The incoming position competes for retirement too. A late reply
            // for a chunk older than everything tracked must not push the
            // newest tracked chunk out; retiring the incoming one treats its
            // answers as forgotten, exactly like a chunk that aged out.
            if self.recent.len() >= ANSWERED_CHUNKS
                && let Some((oldest, _)) = self.recent.first_key_value()
                && position <= *oldest
            {
                self.through = self.through.max(position);
                return false;
            }
            while self.recent.len() >= ANSWERED_CHUNKS {
                let Some((oldest, _)) = self.recent.pop_first() else {
                    break;
                };
                self.through = self.through.max(oldest);
            }
        }
        self.recent.entry(position).or_default().accept(ordinal)
    }

    /// Whether `(position, ordinal)` is already recorded.
    fn is_answered(&self, position: u64, ordinal: u64) -> bool {
        if position <= self.through {
            return true;
        }
        let Some(chunk) = self.recent.get(&position) else {
            return false;
        };
        if let Some(bit) = carried_bit(ordinal) {
            return chunk.carried & bit != 0;
        }
        let Ok(index) = usize::try_from(ordinal) else {
            return false;
        };
        if index < ANSWERED_ORDINALS_PER_CHUNK {
            chunk.bits[index / 64] & (1_u64 << (index % 64)) != 0
        } else {
            ordinal <= chunk.overflow
        }
    }
}

/// Why a viewer's input was not written.
#[derive(Debug)]
pub enum ViewerInputError {
    /// The viewer is not attached to this terminal (any more).
    NotAttached,
    /// The input queue is full: the program is not reading its input.
    Backpressure,
    /// The paste alone exceeds the input queue's entire byte budget.
    PasteTooLarge,
    /// The PTY could not be written.
    Io(std::io::Error),
}

/// Who sent one queued input.
#[derive(Debug)]
enum InputSource {
    /// An attached viewer. A marked reply is arbitrated when it is written.
    Viewer {
        /// The viewer.
        id: ViewerId,
        owner: Weak<Viewer>,
        /// Which query it answers, if any.
        reply: QueryReply,
        /// A parked answer must still be fresh when the writer gets to it.
        deadline: Option<Instant>,
    },
    /// A missed query, still subject to the shared answer record.
    Recovered(u64, u64),
    /// A startup answer before a viewer attached.
    Daemon,
}

/// One input waiting for the writer thread.
#[derive(Debug)]
struct InputItem {
    source: InputSource,
    data: Vec<u8>,
}

/// A terminal's input, queued for its writer thread.
#[derive(Default)]
pub(super) struct InputQueue {
    state: Mutex<InputState>,
    ready: Condvar,
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// Only xterm's outer bracket pair is trusted. Do not let a pasted ESC,
/// CSI or another control end paste mode or send a key to the application.
fn clean_paste(bytes: &[u8]) -> Vec<u8> {
    let body = bytes
        .strip_prefix(PASTE_START)
        .and_then(|tail| tail.strip_suffix(PASTE_END));
    let mut clean = Vec::with_capacity(bytes.len());
    if body.is_some() {
        clean.extend_from_slice(PASTE_START);
    }
    for chunk in body.unwrap_or(bytes).utf8_chunks() {
        for ch in chunk.valid().chars() {
            if !ch.is_control() || matches!(ch, '\t' | '\n' | '\r') {
                clean.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
            }
        }
    }
    if body.is_some() {
        clean.extend_from_slice(PASTE_END);
    }
    clean
}

/// A fixed deadline from the first part, never extended by progress.
const PASTE_LIMIT: Duration = Duration::from_secs(15);

enum QueuedInput {
    Frame(InputItem),
    Paste(Paste),
}

/// A paste reserves its place, but none of its bytes reach the PTY until
/// the final frame turns the reservation into a single ordinary write.
struct Paste {
    // Shared by every terminal on this connection. Dropping the
    // reservation on commit or discard releases all charged bytes.
    held: OwnedSemaphorePermit,
    viewer: ViewerId,
    id: u64,
    data: Vec<u8>,
    deadline: Instant,
}

const FALLBACK_BYTES: usize = 4096;

/// One already matched answer held separately from the input budget.
/// Never match a legacy answer to a second query on handoff.
struct ReplyFallback {
    deadline: Instant,
    id: ViewerId,
    owner: Weak<Viewer>,
    position: u64,
    ordinal: u64,
    data: Vec<u8>,
}

#[derive(Default)]
struct InputState {
    items: VecDeque<QueuedInput>,
    fallbacks: VecDeque<ReplyFallback>,
    expiry_running: bool,
    /// Length of a possible closing marker at the end of an older
    /// viewer's last frame. A full match is an ambiguous end at a
    /// frame boundary. Keep no clipboard text after a refusal.
    legacy: HashMap<ViewerId, usize>,
    /// Bytes queued or being written.
    bytes: usize,
    /// Why input is no longer taken, once it is not.
    closed: Option<String>,
}

impl InputState {
    /// Older apps split bracketed text into unmarked frames. Track the
    /// terminator independently of the reservation so a refused paste
    /// cannot leak its tail or keep swallowing keys after a split marker.
    fn legacy_part(&mut self, viewer: ViewerId, data: &[u8]) -> Option<PastePart> {
        let previous = self.legacy.remove(&viewer);
        if previous.is_none() && !data.starts_with(PASTE_START) {
            return None;
        }
        let mut matched = previous.unwrap_or_default();
        for byte in &data[data.len().saturating_sub(PASTE_END.len())..] {
            if PASTE_END.get(matched) == Some(byte) {
                matched += 1;
            } else {
                matched = usize::from(*byte == PASTE_END[0]);
            }
        }
        if matched == PASTE_END.len() {
            // A complete single-frame paste can take the ordinary path.
            return previous.map(|_| PastePart::End);
        }
        self.legacy.insert(viewer, matched);
        Some(if previous.is_some() {
            PastePart::Continue
        } else {
            PastePart::Begin
        })
    }

    fn pending_paste(&self, viewer: ViewerId) -> Option<usize> {
        self.items
            .iter()
            .rposition(|item| matches!(item, QueuedInput::Paste(p) if p.viewer == viewer))
    }

    fn discard(&mut self, index: usize) {
        if let Some(QueuedInput::Paste(paste)) = self.items.remove(index) {
            self.bytes -= paste.data.len();
        }
    }

    fn paste(
        &mut self,
        viewer: ViewerId,
        owner: Weak<Viewer>,
        id: u64,
        part: PastePart,
        data: &[u8],
        now: Instant,
    ) -> Result<(), ViewerInputError> {
        let open = self.pending_paste(viewer);
        if part == PastePart::Begin {
            if let Some(index) = open {
                self.discard(index);
            }
            if data.len() > INPUT_QUEUE_BYTES {
                return Err(ViewerInputError::PasteTooLarge);
            }
            if data.is_empty() || self.bytes + data.len() > INPUT_QUEUE_BYTES {
                return Err(ViewerInputError::Backpressure);
            }
            let budget = owner.upgrade().map_or_else(
                || Arc::new(Semaphore::new(INPUT_QUEUE_BYTES)),
                |viewer| Arc::clone(&viewer.paste_budget),
            );
            let held = budget
                .try_acquire_many_owned(data.len() as u32)
                .map_err(|_| ViewerInputError::Backpressure)?;
            self.items.push_back(QueuedInput::Paste(Paste {
                held,
                viewer,
                id,
                data: data.to_vec(),
                deadline: now + PASTE_LIMIT,
            }));
            self.bytes += data.len();
            return Ok(());
        }
        let index = open.ok_or(ViewerInputError::Backpressure)?;
        let QueuedInput::Paste(paste) = &mut self.items[index] else {
            unreachable!()
        };
        if paste.id != id {
            // A delayed continuation must not cancel a newer paste.
            return Err(ViewerInputError::Backpressure);
        }
        if part == PastePart::Abort {
            self.discard(index);
            return Ok(());
        }
        if paste.data.len() + data.len() > INPUT_QUEUE_BYTES {
            self.discard(index);
            return Err(ViewerInputError::PasteTooLarge);
        }
        if now >= paste.deadline || data.is_empty() || self.bytes + data.len() > INPUT_QUEUE_BYTES {
            self.discard(index);
            return Err(ViewerInputError::Backpressure);
        }
        let Ok(more) = Arc::clone(paste.held.semaphore()).try_acquire_many_owned(data.len() as u32)
        else {
            self.discard(index);
            return Err(ViewerInputError::Backpressure);
        };
        paste.held.merge(more);
        paste.data.extend_from_slice(data);
        self.bytes += data.len();
        if part == PastePart::End {
            let data = std::mem::take(&mut paste.data);
            self.items[index] = QueuedInput::Frame(InputItem {
                source: InputSource::Viewer {
                    deadline: None,
                    id: viewer,
                    owner,
                    reply: QueryReply::Paste {
                        id,
                        part: PastePart::End,
                    },
                },
                data,
            });
        }
        Ok(())
    }
}

impl InputQueue {
    // The writer may be blocked inside write_all indefinitely. Keep one
    // sleeper per queue, independent of the writer and of later arrivals.
    fn schedule_expiry(self: &Arc<Self>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut state = lock(&self.state);
        if state.expiry_running {
            return;
        }
        state.expiry_running = true;
        let queue = Arc::downgrade(self);
        handle.spawn(async move {
            loop {
                let deadline = {
                    let Some(queue) = queue.upgrade() else { return };
                    let mut state = lock(&queue.state);
                    let now = tokio::time::Instant::now().into_std();
                    let mut released = 0;
                    let mut next = None;
                    state.items.retain(|item| {
                        if let QueuedInput::Paste(paste) = item {
                            if paste.deadline <= now {
                                released += paste.data.len();
                                return false;
                            }
                            next.get_or_insert(paste.deadline);
                        }
                        true
                    });
                    state.bytes -= released;
                    if released > 0 {
                        queue.ready.notify_one();
                    }
                    let Some(next) = next else {
                        state.expiry_running = false;
                        return;
                    };
                    next
                };
                tokio::time::sleep_until(deadline.into()).await;
            }
        });
    }

    /// Queues `item`, or refuses it when the input is closed or full.
    fn push(&self, item: InputItem) -> Result<(), ViewerInputError> {
        let mut state = lock(&self.state);
        if let Some(reason) = &state.closed {
            return Err(ViewerInputError::Io(std::io::Error::other(reason.clone())));
        }
        if let InputSource::Viewer {
            id,
            ref owner,
            reply: QueryReply::No,
            ..
        } = item.source
        {
            // Older clients cut at 32 KiB, backing up by up to three
            // UTF-8 bytes. An apparent end there could be clipboard text.
            // Refuse the transfer but remember that it may already be over.
            const SHORTEST_FULL_FRAME: usize = 32768 - 3;
            if (state.legacy.contains_key(&id) || item.data.starts_with(PASTE_START))
                && (SHORTEST_FULL_FRAME..=32768).contains(&item.data.len())
                && item.data.ends_with(PASTE_END)
            {
                if let Some(index) = state.pending_paste(id) {
                    state.discard(index);
                    self.ready.notify_one();
                }
                state.legacy.insert(id, PASTE_END.len());
                return Err(ViewerInputError::Backpressure);
            }
            // A fresh, complete bracket pair can go through the ordinary
            // paste filter. An unbracketed tail must still be refused.
            let complete = item.data.starts_with(PASTE_START) && item.data.ends_with(PASTE_END);
            if state.legacy.get(&id) == Some(&PASTE_END.len())
                && item.data.len() < SHORTEST_FULL_FRAME
                && (complete || !item.data.ends_with(PASTE_END))
            {
                if !complete
                    && item.data.len() > 1
                    && item.data.iter().any(|&b| matches!(b, b'\r' | b'\n'))
                {
                    return Err(ViewerInputError::Backpressure);
                }
                state.legacy.remove(&id);
            }
            if let Some(part) = state.legacy_part(id, &item.data) {
                let result = state.paste(id, owner.clone(), 0, part, &item.data, Instant::now());
                self.ready.notify_one();
                return result;
            }
            if item.data.starts_with(PASTE_START) && item.data.len() > INPUT_QUEUE_BYTES {
                return Err(ViewerInputError::PasteTooLarge);
            }
        }
        let bytes = item.data.len();
        if bytes > INPUT_QUEUE_BYTES
            && matches!(
                item.source,
                InputSource::Viewer {
                    reply: QueryReply::Paste { .. },
                    ..
                }
            )
        {
            return Err(ViewerInputError::PasteTooLarge);
        }
        if state.bytes > 0 && state.bytes.saturating_add(bytes) > INPUT_QUEUE_BYTES {
            return Err(ViewerInputError::Backpressure);
        }
        state.bytes += bytes;
        if bytes == 0 {
            return Ok(());
        }
        state.items.push_back(QueuedInput::Frame(item));
        drop(state);
        self.ready.notify_one();
        Ok(())
    }

    fn paste(
        &self,
        viewer: ViewerId,
        owner: Weak<Viewer>,
        id: u64,
        part: PastePart,
        data: &[u8],
    ) -> Result<(), ViewerInputError> {
        let mut state = lock(&self.state);
        if let Some(reason) = &state.closed {
            return Err(ViewerInputError::Io(std::io::Error::other(reason.clone())));
        }
        let result = state.paste(viewer, owner, id, part, data, Instant::now());
        drop(state);
        self.ready.notify_one();
        result
    }

    fn detach_viewer(&self, viewer: ViewerId, handoff: bool) {
        let mut state = lock(&self.state);
        state.fallbacks.retain(|reply| reply.id != viewer);
        if handoff {
            // Wake even an idle writer. Recheck expiry, attachment, grant
            // and the shared answer record in original arrival order.
            while let Some(reply) = state.fallbacks.pop_back() {
                state.bytes += reply.data.len();
                state.items.push_front(QueuedInput::Frame(InputItem {
                    source: InputSource::Viewer {
                        deadline: Some(reply.deadline),
                        id: reply.id,
                        owner: reply.owner,
                        reply: QueryReply::At {
                            position: reply.position,
                            ordinal: reply.ordinal,
                        },
                    },
                    data: reply.data,
                }));
            }
            self.ready.notify_one();
        }
        state.legacy.remove(&viewer);
        if let Some(index) = state.pending_paste(viewer) {
            state.discard(index);
            self.ready.notify_one();
        }
    }

    /// The next input to write, waiting for one; `None` once closed.
    fn next(&self) -> Option<InputItem> {
        let mut state = lock(&self.state);
        loop {
            if state.closed.is_some() {
                return None;
            }
            match state.items.front_mut() {
                Some(QueuedInput::Frame(_)) => {
                    if let Some(QueuedInput::Frame(item)) = state.items.pop_front() {
                        return Some(item);
                    }
                }
                Some(QueuedInput::Paste(paste)) => {
                    let remaining = paste.deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        state.discard(0);
                        continue;
                    }
                    state = self
                        .ready
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
                None => {
                    state = self
                        .ready
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }

    /// Frees the room of an input that was written (or dropped).
    fn done(&self, bytes: usize) {
        let mut state = lock(&self.state);
        state.bytes = state.bytes.saturating_sub(bytes);
    }

    /// Stops taking input and drops what still waits. The first reason is
    /// kept.
    fn close(&self, reason: &str) {
        let mut state = lock(&self.state);
        state.closed.get_or_insert_with(|| reason.to_owned());
        state.items.clear();
        state.fallbacks.clear();
        state.bytes = 0;
        drop(state);
        self.ready.notify_all();
    }

    /// Bytes queued or being written (tests).
    #[cfg(test)]
    fn queued_bytes(&self) -> usize {
        lock(&self.state).bytes
    }

    /// Whether input is no longer taken (tests).
    #[cfg(test)]
    fn is_closed(&self) -> bool {
        lock(&self.state).closed.is_some()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Ends the writer thread, which holds the session only weakly.
        self.input.close("terminal input is closed");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signal {
    Term,
    Kill,
}

/// The signals the close path sends.
///
/// The default methods are the real ones; tests substitute a recorder so a
/// close can never signal a real pid while still exercising the same path.
trait CloseSignals: Send + Sync {
    /// Sends SIGHUP to the shell; returns whether it was delivered.
    fn hangup(&self, pid: i32) -> bool {
        signal_shell(pid)
    }

    /// Signals the shell's process group.
    fn group(&self, pgid: i32, signal: Signal) {
        signal_group(pgid, signal);
    }

    /// Signals one process by pid.
    fn pid(&self, pid: Option<i32>, signal: Signal) {
        signal_pid(pid, signal);
    }

    /// Whether the process group still has a member.
    fn group_alive(&self, pgid: i32) -> bool {
        group_alive(pgid)
    }
}

/// The signals a real close sends.
struct SystemSignals;

impl CloseSignals for SystemSignals {}

/// Which pid the initial hangup targets.
///
/// Always the spawned shell itself. `process_group` is only a fallback for a
/// platform where the child has no pid to report (where the signal is a no-op
/// anyway); it is never preferred, because `tcgetpgrp` can name a job the
/// shell started while it was booting.
fn hangup_pid(shell_pid: Option<i32>, process_group: Option<i32>) -> Option<i32> {
    shell_pid.or(process_group)
}

/// Sends SIGHUP to the shell process itself.
///
/// `pid` is the spawned child's pid, not the cached foreground process group:
/// a shell that starts a job while it boots would otherwise see the hangup go
/// to that job. Returns whether a hangup was actually delivered, so Windows
/// (and a pid that already exited) can skip the close wait.
fn signal_shell(pid: i32) -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::kill(pid, libc::SIGHUP) == 0 }
    }
    #[cfg(windows)]
    {
        let _ = pid;
        false
    }
}

/// Signals the shell's whole process group.
fn signal_group(pgid: i32, signal: Signal) {
    #[cfg(unix)]
    {
        let signal = match signal {
            Signal::Term => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
        };
        // Negative pid signals the whole group; ignore ESRCH after a clean exit.
        let _ = unsafe { libc::kill(-pgid, signal) };
    }
    #[cfg(windows)]
    {
        let _ = (pgid, signal);
    }
}

/// Whether any process is left in a process group.
///
/// Signal 0 checks without sending anything; `EPERM` still means a member
/// exists. Windows has no process groups here.
fn group_alive(pgid: i32) -> bool {
    #[cfg(unix)]
    {
        if pgid <= 0 {
            return false;
        }
        let result = unsafe { libc::kill(-pgid, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        let _ = pgid;
        false
    }
}

/// Signals one process directly, without the child handle.
///
/// The Unix close path uses this for its pid fallback while it holds the reap
/// lock, so the signal goes out on schedule and cannot race a reap; the child
/// handle is not needed for it. Windows ignores it.
fn signal_pid(pid: Option<i32>, signal: Signal) {
    #[cfg(unix)]
    {
        let signal = match signal {
            Signal::Term => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
        };
        // Ignore ESRCH for a shell that already exited.
        if let Some(pid) = pid {
            let _ = unsafe { libc::kill(pid, signal) };
        }
    }
    #[cfg(windows)]
    {
        let _ = (pid, signal);
    }
}

/// Kills the shell through the cloned killer, without the child lock.
///
/// On Windows the cloned killer holds a duplicated process handle and calls
/// `TerminateProcess`, which is what ends a ConPTY shell when `finish` holds
/// the child in `wait()`. It never waits for the child lock, so a busy reader
/// thread cannot delay it. Returns whether a killer was available.
fn kill_through_handle(killer: &Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>) -> bool {
    match lock(killer).as_mut() {
        Some(killer) => killer.kill().is_ok(),
        None => false,
    }
}

/// Locks a mutex, recovering from a panic in another thread.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Tries to lock a mutex, recovering from a panic in another thread.
///
/// `None` means another thread holds it; the caller must not block, because
/// the holder may be waiting on something this path is about to signal.
fn try_lock<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// Encodes one PTY output chunk for a viewer.
pub fn output_frame(stream_id: u32, chunk: &OutputChunk) -> Vec<u8> {
    BinaryFrame {
        kind: BinaryKind::PtyOutput,
        stream_id,
        seq: chunk.seq,
        payload: chunk.data.clone(),
    }
    .encode()
}

/// Encodes a snapshot frame; the header sequence is the sequence it replaces.
pub fn snapshot_frame(stream_id: u32, snapshot: &Snapshot) -> Vec<u8> {
    BinaryFrame {
        kind: BinaryKind::PtySnapshot,
        stream_id,
        seq: snapshot.seq,
        payload: snapshot.ansi.clone(),
    }
    .encode()
}

/// Encodes one part of a snapshot: offset and total size, then the bytes.
fn snapshot_part_frame(
    stream_id: u32,
    snapshot: &Snapshot,
    offset: usize,
    slice: &[u8],
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(SNAPSHOT_PART_HEADER_LEN + slice.len());
    payload.extend_from_slice(&(offset as u32).to_le_bytes());
    payload.extend_from_slice(&(snapshot.ansi.len() as u32).to_le_bytes());
    payload.extend_from_slice(slice);
    BinaryFrame {
        kind: BinaryKind::PtySnapshotPart,
        stream_id,
        seq: snapshot.seq,
        payload,
    }
    .encode()
}

/// Sends one numbered chunk to a viewer and records its credit.
///
/// The outbound slot is reserved first, so the sent bound advances only once
/// the frame is guaranteed to be handed over: a blocked send leaves it
/// unchanged, and recording before the permit is used means an ack cannot
/// overtake the record.
pub async fn send_chunk(
    viewer: &Viewer,
    stream_id: u32,
    chunk: &OutputChunk,
) -> Result<(), mpsc::error::SendError<()>> {
    let permit = viewer.tx.reserve().await?;
    let lead = std::mem::take(&mut *lock(&viewer.lead));
    viewer.record_sent(chunk.seq, chunk.data.len() + lead.len());
    let frame = if lead.is_empty() {
        output_frame(stream_id, chunk)
    } else {
        let mut data = lead;
        data.extend_from_slice(&chunk.data);
        output_frame(
            stream_id,
            &OutputChunk {
                seq: chunk.seq,
                data,
            },
        )
    };
    permit.send(Outbound::Binary(frame));
    Ok(())
}

/// Runs one viewer task until the terminal closes or the connection drops.
///
/// On a lagged broadcast the viewer drains to the live edge and receives a
/// fresh snapshot, which resets its credit window. This is the "snapshot when
/// it falls too far behind" half of ADR-007.
pub async fn run_viewer(
    session: Arc<Session>,
    viewer_id: ViewerId,
    viewer: Arc<Viewer>,
    mut output: broadcast::Receiver<Arc<OutputChunk>>,
    start_seq: u64,
) {
    let stream_id = session.stream_id();
    let mut last_seq = start_seq;
    loop {
        // Detaching wakes the task through `Viewer::close`; a viewer that was
        // closed before the loop started sees the flag here.
        if viewer.closed.load(Ordering::SeqCst) {
            break;
        }
        // Register for the detach wakeup before the closed check, so a close
        // between the check and `select!` cannot leave this task parked.
        let notified = viewer.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if viewer.closed.load(Ordering::SeqCst) {
            break;
        }
        if let Some(frame) = viewer.take_exit(last_seq) {
            let Ok(permit) = viewer.tx.reserve().await else {
                break;
            };
            permit.send(Outbound::Text(frame));
            continue;
        }
        tokio::select! {
            _ = &mut notified => {
                if viewer.closed.load(Ordering::SeqCst) {
                    break;
                }
            }
            received = output.recv() => {
                match received {
                    Ok(chunk) => {
                        if chunk.seq <= last_seq {
                            continue;
                        }
                        if !viewer.wait_for_credit(chunk.data.len()).await {
                            break;
                        }
                        if send_chunk(&viewer, stream_id, chunk.as_ref()).await.is_err() {
                            break;
                        }
                        last_seq = chunk.seq;
                    }
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        tracing::debug!(
                            terminal_id = %session.id,
                            missed,
                            "terminal viewer fell behind; sending a snapshot"
                        );
                        if viewer.snapshot_parts && !viewer.wait_for_credit(1).await {
                            break;
                        }
                        output = session.subscribe();
                        let source = Arc::clone(&session);
                        let target = Arc::clone(&viewer);
                        // Rendering a large grid takes a while; keep it off
                        // the async workers.
                        let Ok(snapshot) =
                            tokio::task::spawn_blocking(move || source.resync(&target, last_seq))
                                .await
                        else {
                            break;
                        };
                        viewer.begin_resync();
                        let parts = viewer.needs_parts(&snapshot);
                        if !viewer.send_snapshot(stream_id, &snapshot, parts).await {
                            break;
                        }
                        last_seq = snapshot.seq;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
    session.remove_viewer_if(viewer_id, &viewer);
}

/// Atomic counter helper used by the manager for stream ids.
pub fn next_stream_id(counter: &AtomicU64) -> u32 {
    (counter.fetch_add(1, Ordering::SeqCst) + 1) as u32
}

impl Session {
    /// Last emitted sequence, for diagnostics and tests.
    pub fn last_seq(&self) -> u64 {
        lock(&self.screen).seq
    }

    /// Frees credit for one attached viewer.
    pub fn ack_viewer(&self, viewer_id: ViewerId, up_to: u64) {
        let viewer = lock(&self.viewers)
            .get(&viewer_id)
            .map(|entry| Arc::clone(&entry.viewer));
        if let Some(viewer) = viewer {
            viewer.ack(up_to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn viewer() -> (Arc<Viewer>, mpsc::Receiver<Outbound>) {
        let (tx, rx) = mpsc::channel(4);
        (Arc::new(Viewer::new(tx)), rx)
    }

    #[tokio::test]
    async fn credit_blocks_at_the_window_then_opens_on_ack() {
        let (viewer, _rx) = viewer();
        for seq in 1..=u64::from(CREDIT_MAX_CHUNKS) {
            viewer.record_sent(seq, 1024);
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(50), viewer.wait_for_credit(1))
                .await
                .is_err(),
            "a full chunk window must block"
        );
        viewer.ack(u64::from(CREDIT_MAX_CHUNKS));
        assert!(viewer.wait_for_credit(1).await);
    }

    /// Plays a program that writes `chunks` of `bytes`, one every `every`, to
    /// a viewer whose acks arrive `round_trip` after a chunk was drawn, over a
    /// link that carries `rate` bytes a second. Returns how late each chunk
    /// left the daemon, and the window's peak in chunks.
    fn play(
        chunks: u64,
        bytes: usize,
        every: Duration,
        round_trip: Duration,
        rate: f64,
    ) -> (Vec<Duration>, usize) {
        let start = Instant::now();
        let mut credit = Credit::default();
        let mut acks: VecDeque<(Instant, u64)> = VecDeque::new();
        let mut link_free = start;
        let mut now = start;
        let mut late = Vec::new();
        let mut peak = 0;
        for seq in 1..=chunks {
            let written = start + every * (seq as u32);
            now = now.max(written);
            while acks.front().is_some_and(|(at, _)| *at <= now) || !credit.fits(bytes) {
                let (at, acked) = acks.pop_front().expect("a full window has an ack due");
                now = now.max(at);
                credit.ack(acked, at);
            }
            credit.record_sent(seq, bytes, now);
            peak = peak.max(credit.window.chunks);
            link_free = link_free.max(now) + Duration::from_secs_f64(bytes as f64 / rate);
            acks.push_back((link_free + round_trip, seq));
            late.push(now - written);
        }
        (late, peak)
    }

    /// Sixty redraws a second at 200 ms: eight chunks in flight carry forty a
    /// second, so a viewer fell seconds behind (t3code #62384).
    #[test]
    fn a_distant_viewer_keeps_up_with_a_program_that_redraws_often() {
        let round_trip = Duration::from_millis(200);
        let (late, _) = play(
            1200,
            2048,
            Duration::from_micros(16_667),
            round_trip,
            10_000_000.0,
        );
        let worst = late.iter().max().expect("chunks were sent");
        assert!(*worst < round_trip, "{worst:?} behind");
        assert_eq!(late.last(), Some(&Duration::ZERO), "it caught up");
    }

    /// A bulk stream in 64 KiB chunks was held to one chunk a round trip.
    #[test]
    fn a_distant_viewer_gets_a_bulk_stream_at_more_than_one_chunk_a_round_trip() {
        let (late, _) = play(
            200,
            OUTPUT_CHUNK_BYTES,
            Duration::from_millis(20),
            Duration::from_millis(200),
            20_000_000.0,
        );
        // One chunk a round trip would end 36 seconds behind.
        let last = late.last().expect("chunks were sent");
        assert!(*last < Duration::from_secs(1), "{last:?} behind");
    }

    /// A slow link's acks are late because its queue is long, and more in
    /// flight would only make every redraw later.
    #[test]
    fn a_slow_link_does_not_grow_its_window() {
        let (_, peak) = play(
            400,
            4096,
            Duration::from_millis(1),
            Duration::from_millis(40),
            50_000.0,
        );
        assert!(
            peak <= CREDIT_MAX_CHUNKS as usize * 2,
            "grew to {peak} chunks"
        );
    }

    #[test]
    fn a_window_is_bounded_and_starts_over_after_a_pause_or_a_snapshot() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let grow = |credit: &mut Credit, first: u64| {
            let mut seq = first;
            let mut now = start + ms(first);
            for _ in 0..12 {
                while credit.fits(16 * 1024) {
                    credit.record_sent(seq, 16 * 1024, now);
                    seq += 1;
                }
                now += ms(10);
                credit.ack(seq - 1, now);
            }
            (seq, now)
        };
        let mut credit = Credit::default();
        let (seq, now) = grow(&mut credit, 1);
        assert_eq!(credit.window.chunks, WINDOW_MAX_CHUNKS);
        assert_eq!(credit.window.bytes, WINDOW_MAX_BYTES);

        // The next output after a quiet spell measures the link again.
        credit.record_sent(seq, 1, now + ms(100));
        assert_eq!(credit.window.chunks, CREDIT_MAX_CHUNKS as usize);
        assert_eq!(credit.window.bytes, CREDIT_MAX_BYTES as usize);

        // A viewer that fell behind starts over, and the snapshot fills the
        // whole window until its ack, which does not measure the link.
        let mut credit = Credit::default();
        let (seq, now) = grow(&mut credit, 1);
        credit.clear_window();
        credit.snapshot_at(seq);
        credit.hold_window(seq);
        assert!(!credit.fits(1));
        credit.ack(seq, now + ms(3000));
        assert!(credit.fits(CREDIT_MAX_BYTES as usize));
        assert_eq!(credit.window.round_trip, None);
    }

    #[tokio::test]
    async fn byte_budget_also_closes_the_window() {
        let (viewer, _rx) = viewer();
        viewer.record_sent(1, CREDIT_MAX_BYTES as usize);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), viewer.wait_for_credit(1))
                .await
                .is_err(),
            "a full byte budget must block"
        );
        viewer.ack(1);
        assert!(viewer.wait_for_credit(1).await);
    }

    #[tokio::test]
    async fn an_ack_beyond_the_sent_bound_cannot_open_the_window() {
        let (viewer, _rx) = viewer();
        viewer.record_sent(1, 1024);
        // A stale or bogus ack names output the daemon never sent.
        viewer.ack(u64::MAX);
        let window = u64::from(CREDIT_MAX_CHUNKS);
        for seq in 2..=window + 1 {
            viewer.record_sent(seq, 1024);
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(50), viewer.wait_for_credit(1))
                .await
                .is_err(),
            "chunks sent after a bogus ack must still consume credit"
        );
        viewer.ack(window + 1);
        assert!(viewer.wait_for_credit(1).await);

        // A resync clears the window; chunks after it must still count.
        viewer.begin_resync();
        viewer.record_snapshot_sent(window + 10);
        viewer.record_sent(window + 11, CREDIT_MAX_BYTES as usize);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), viewer.wait_for_credit(1))
                .await
                .is_err(),
            "a chunk after a resync must still consume credit"
        );
    }

    #[tokio::test]
    async fn closing_a_viewer_releases_a_credit_wait() {
        let (viewer, _rx) = viewer();
        for seq in 1..=u64::from(CREDIT_MAX_CHUNKS) {
            viewer.record_sent(seq, 1024);
        }
        let waiting = Arc::clone(&viewer);
        let task = tokio::spawn(async move { waiting.wait_for_credit(1).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        viewer.close();
        assert!(!task.await.expect("task joins"));
    }

    #[tokio::test]
    async fn a_blocked_send_does_not_advance_the_sent_bound() {
        let (tx, mut rx) = mpsc::channel(1);
        let viewer = Arc::new(Viewer::new(tx.clone()));
        viewer.reset_credit(0);
        // Fill the outbound queue so the chunk cannot be handed over yet.
        tx.send(Outbound::Text("filler".into()))
            .await
            .expect("fill the queue");

        let chunk = Arc::new(OutputChunk {
            seq: 1,
            data: vec![b'x'; 4],
        });
        let sending = tokio::spawn({
            let viewer = Arc::clone(&viewer);
            let chunk = Arc::clone(&chunk);
            async move { send_chunk(&viewer, 1, &chunk).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            viewer.sent_through(),
            0,
            "a frame waiting for the outbound queue has not reached the viewer"
        );

        let first = rx.recv().await.expect("filler");
        assert!(matches!(first, Outbound::Text(_)));
        sending
            .await
            .expect("send task joins")
            .expect("send succeeds");
        assert_eq!(
            viewer.sent_through(),
            1,
            "the bound advances once the frame is handed over"
        );
        let _ = rx.recv().await;
    }

    #[test]
    fn a_snapshot_advances_the_sent_bound_and_the_snapshot_bound() {
        let (viewer, _rx) = viewer();
        viewer.reset_credit(0);
        assert_eq!(viewer.sent_through(), 0);
        assert_eq!(viewer.snapshot_through(), 0);
        viewer.reset_credit(5);
        assert_eq!(
            viewer.sent_through(),
            5,
            "a snapshot at 5 is the latest position the viewer received"
        );
        assert_eq!(
            viewer.snapshot_through(),
            5,
            "chunks at or below 5 arrived only inside the snapshot"
        );
        viewer.record_sent(6, 1);
        assert_eq!(
            viewer.sent_through(),
            6,
            "the first raw chunk after the snapshot is sendable and answerable"
        );
        assert_eq!(
            viewer.snapshot_through(),
            5,
            "a raw chunk after the snapshot does not move the snapshot bound"
        );
    }

    /// A child that was already reaped by `try_wait` and refuses a second
    /// `wait`, standing in for the close path's race with the reader thread.
    #[derive(Debug)]
    struct ReapedChild;

    impl portable_pty::ChildKiller for ReapedChild {
        fn kill(&mut self) -> std::io::Result<()> {
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(ReapedChild)
        }
    }

    impl portable_pty::Child for ReapedChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Ok(Some(portable_pty::ExitStatus::with_exit_code(7)))
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            Err(std::io::Error::other("the child was already reaped"))
        }

        fn process_id(&self) -> Option<u32> {
            None
        }

        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    fn output_session() -> Arc<Session> {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 160,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        Arc::new(Session::new(
            TerminalId::new("term_output"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            160,
            24,
            pty.master,
            Box::new(ReapedChild),
            writer,
        ))
    }

    #[test]
    fn a_concurrent_resize_cannot_apply_an_old_minimum_last() {
        let session = output_session();
        session.add_viewer(1, 140, 30, true, viewer().0);
        session.add_viewer(2, 120, 40, true, viewer().0);
        // Stop the first resize just before it can change the grid. It
        // must already own the PTY until both sizes have been applied.
        let grid = lock(&session.screen);
        let first = Arc::clone(&session);
        let one = std::thread::spawn(move || first.resize_viewer(1, 110, 48));
        let deadline = Instant::now() + Duration::from_secs(5);
        while try_lock(&session.pty).is_some() {
            assert!(Instant::now() < deadline, "resize did not reserve the PTY");
            std::thread::yield_now();
        }
        let second = Arc::clone(&session);
        let two = std::thread::spawn(move || second.resize_viewer(2, 90, 55));
        while lock(&session.viewers)[&2].cols != 90 {
            assert!(Instant::now() < deadline, "second viewport was blocked");
            std::thread::yield_now();
        }
        drop(grid);
        assert!(one.join().unwrap() && two.join().unwrap());
        let info = session.info();
        assert_eq!((info.cols, info.rows), (90, 48));
        let size = lock(&session.pty).as_ref().unwrap().get_size().unwrap();
        assert_eq!((size.cols, size.rows), (90, 48));
    }

    #[tokio::test]
    async fn lagged_viewer_fits_the_paired_frame_limit() {
        let session = output_session();
        let output = session.subscribe();
        let parts_output = session.subscribe();
        let line = format!("\x1b[32m{}\x1b[0m\r\n", "x".repeat(130));
        for _ in 0..6000 {
            session.push_output(line.as_bytes());
        }
        let full = session.snapshot();
        assert!(full.ansi.len() > rein_transport::DEFAULT_MAX_FRAME_BYTES);
        let limit = crate::fs::MAX_RESPONSE_BYTES;
        for (parts, output) in [(false, output), (true, parts_output)] {
            let (tx, mut rx) = mpsc::channel(1);
            let viewer = Arc::new(Viewer::for_connection(tx, Some(limit), parts));
            let task = tokio::spawn(run_viewer(session.clone(), 1, viewer.clone(), output, 0));
            let mut joined = Vec::new();
            loop {
                let Some(Outbound::Binary(bytes)) = rx.recv().await else {
                    panic!("expected snapshot")
                };
                assert!(
                    bytes.len() <= limit && bytes.len() <= rein_transport::DEFAULT_MAX_FRAME_BYTES
                );
                let frame = BinaryFrame::decode(&bytes).unwrap();
                assert_eq!(frame.seq, full.seq);
                if !parts {
                    assert_eq!(frame.kind, BinaryKind::PtySnapshot);
                    assert!(frame.payload.len() > limit - 256);
                    break;
                }
                assert_eq!(frame.kind, BinaryKind::PtySnapshotPart);
                assert_eq!(frame.payload[..4], (joined.len() as u32).to_le_bytes());
                assert_eq!(frame.payload[4..8], (full.ansi.len() as u32).to_le_bytes());
                joined.extend_from_slice(&frame.payload[8..]);
                if joined.len() >= full.ansi.len() {
                    assert_eq!(joined, full.ansi);
                    break;
                }
            }
            assert_eq!(viewer.snapshot_through(), full.seq);
            if parts {
                assert!(futures::poll!(Box::pin(viewer.wait_for_credit(1))).is_pending());
                assert!(!viewer.raw_contains(full.seq));
                viewer.ack(full.seq);
            }
            assert!(viewer.wait_for_credit(1).await);
            viewer.close();
            task.await.unwrap();
        }
    }

    /// A PTY stand-in: hands out queued reads, blocking until one is sent;
    /// a dropped sender is end of file.
    struct QueuedReads(std::sync::mpsc::Receiver<Vec<u8>>);

    impl Read for QueuedReads {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.recv() {
                Ok(data) => {
                    buf[..data.len()].copy_from_slice(&data);
                    Ok(data.len())
                }
                Err(_) => Ok(0),
            }
        }
    }

    async fn next_chunk(output: &mut broadcast::Receiver<Arc<OutputChunk>>) -> Arc<OutputChunk> {
        tokio::time::timeout(Duration::from_secs(10), output.recv())
            .await
            .expect("output in time")
            .expect("output chunk")
    }

    #[tokio::test]
    async fn a_burst_of_small_reads_becomes_a_few_chunks() {
        let session = output_session();
        let mut output = session.subscribe();
        let (reads, queue) = std::sync::mpsc::channel();
        let mut expected = Vec::new();
        for index in 0..1000u32 {
            let read = vec![b'a' + (index % 26) as u8; 300];
            expected.extend_from_slice(&read);
            reads.send(read).unwrap();
        }
        drop(reads);
        session.start_reader(Box::new(QueuedReads(queue)));
        let mut joined = Vec::new();
        let mut chunks = 0;
        while joined.len() < expected.len() {
            let chunk = next_chunk(&mut output).await;
            assert!(chunk.data.len() <= OUTPUT_CHUNK_BYTES);
            joined.extend_from_slice(&chunk.data);
            chunks += 1;
        }
        assert_eq!(joined, expected);
        // 300 000 bytes fill five 64 KiB chunks; a scheduler hiccup may add a
        // few more, but never one chunk per read.
        assert!(chunks <= 20, "{chunks} chunks for 1000 reads");
        assert_eq!(session.last_seq(), chunks);
    }

    #[tokio::test]
    async fn the_deadline_emits_a_held_echo_while_the_reader_is_blocked() {
        let session = output_session();
        let mut output = session.subscribe();
        let (reads, queue) = std::sync::mpsc::channel();
        session.start_reader(Box::new(QueuedReads(queue)));
        // Give both reads the same timestamp so scheduling cannot turn
        // the second one into another leading edge. Leave the reader
        // blocked on its empty queue until the deadline thread emits it.
        let now = Instant::now();
        session
            .batch
            .push_at(b"lead", now, &mut |data| session.push_output(data));
        session
            .batch
            .push_at(b"a", now, &mut |_| panic!("echo was not held"));
        assert_eq!(next_chunk(&mut output).await.data, b"lead");
        assert_eq!(next_chunk(&mut output).await.data, b"a");
        reads.send(b"\x1b[6n".to_vec()).unwrap();
        assert_eq!(next_chunk(&mut output).await.data, b"\x1b[6n");
        reads.send(b"b".to_vec()).unwrap();
        drop(reads);
        // The end of the stream emits what is left before the exit.
        assert_eq!(next_chunk(&mut output).await.data, b"b");
        assert_eq!(session.last_seq(), 4);
    }

    #[test]
    fn output_after_a_quiet_spell_is_emitted_at_once_and_a_stream_is_batched() {
        let batch = OutputBatch::default();
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let mut emitted: Vec<Vec<u8>> = Vec::new();
        let take = |emitted: &mut Vec<Vec<u8>>| std::mem::take(emitted);
        // A lone echo waits for no deadline (Windows rounds it to ~16 ms).
        batch.push_at(b"a", at(0), &mut |data| emitted.push(data.to_vec()));
        assert_eq!(take(&mut emitted), vec![b"a".to_vec()]);
        // Output that keeps coming is held for the batch deadline.
        batch.push_at(b"b", at(1), &mut |data| emitted.push(data.to_vec()));
        batch.push_at(b"c", at(2), &mut |data| emitted.push(data.to_vec()));
        assert!(emitted.is_empty());
        let mut state = lock(&batch.state);
        let left =
            OutputBatch::emit_due(&mut state, at(2), &mut |data| emitted.push(data.to_vec()));
        assert_eq!(left, Some(Duration::from_millis(1)));
        assert!(emitted.is_empty());
        OutputBatch::emit_due(&mut state, at(3), &mut |data| emitted.push(data.to_vec()));
        assert_eq!(take(&mut emitted), vec![b"bc".to_vec()]);
        assert_eq!(
            OutputBatch::emit_due(&mut state, at(3), &mut |_| unreachable!()),
            None
        );
        drop(state);
        // Still streaming: the next read is batched again.
        batch.push_at(b"d", at(4), &mut |data| emitted.push(data.to_vec()));
        assert!(emitted.is_empty());
        OutputBatch::emit_due(&mut lock(&batch.state), at(6), &mut |data| {
            emitted.push(data.to_vec())
        });
        assert_eq!(take(&mut emitted), vec![b"d".to_vec()]);
        // Quiet again: the next prompt goes out at once.
        batch.push_at(b"$ ", at(20), &mut |data| emitted.push(data.to_vec()));
        assert_eq!(take(&mut emitted), vec![b"$ ".to_vec()]);
    }

    #[test]
    fn a_cursor_query_or_a_full_chunk_is_emitted_at_once() {
        let batch = OutputBatch::default();
        let base = Instant::now();
        let mut emitted = Vec::new();
        batch.push_at(b"lead", base, &mut |data| emitted.push(data.to_vec()));
        assert_eq!(emitted, vec![b"lead".to_vec()]);
        emitted.clear();
        batch.push_at(b"held", base, &mut |data| emitted.push(data.to_vec()));
        assert!(emitted.is_empty());
        batch.push_at(b" ask\x1b[6n", base, &mut |data| {
            emitted.push(data.to_vec())
        });
        assert_eq!(emitted, vec![b"held ask\x1b[6n".to_vec()]);
        emitted.clear();
        batch.push_at(&vec![b'x'; OUTPUT_CHUNK_BYTES], base, &mut |data| {
            emitted.push(data.to_vec())
        });
        assert_eq!(emitted.len(), 1);
        assert!(lock(&batch.state).since.is_none());
        emitted.clear();
        batch.push_at(&vec![b'x'; OUTPUT_CHUNK_BYTES + 5], base, &mut |data| {
            emitted.push(data.to_vec())
        });
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].len(), OUTPUT_CHUNK_BYTES);
        emitted.clear();
        batch.finish(&mut |data| emitted.push(data.to_vec()));
        assert_eq!(emitted, vec![vec![b'x'; 5]]);
        emitted.clear();
        batch.push(b"late", &mut |data| emitted.push(data.to_vec()));
        assert_eq!(emitted, vec![b"late".to_vec()]);
    }

    fn attach_for_exit(
        session: &Arc<Session>,
        capacity: usize,
    ) -> (
        Arc<Viewer>,
        mpsc::Receiver<Outbound>,
        tokio::task::JoinHandle<()>,
    ) {
        let (tx, rx) = mpsc::channel(capacity);
        let viewer = Arc::new(Viewer::new(tx));
        session.add_viewer(1, 160, 24, true, Arc::clone(&viewer));
        let task = tokio::spawn(run_viewer(
            Arc::clone(session),
            1,
            Arc::clone(&viewer),
            session.subscribe(),
            session.last_seq(),
        ));
        (viewer, rx, task)
    }

    async fn next_outbound(rx: &mut mpsc::Receiver<Outbound>) -> Outbound {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("frame in time")
            .expect("frame")
    }

    fn is_exit_notice(frame: &Outbound) -> bool {
        matches!(frame, Outbound::Text(text) if text.contains("terminal_event"))
    }

    #[tokio::test]
    async fn a_second_attach_cannot_cancel_promised_parts() {
        let session = output_session();
        session.push_output(b"history");
        let snapshot = session.snapshot();
        let limit = BINARY_HEADER_LEN + SNAPSHOT_PART_HEADER_LEN + snapshot.ansi.len() / 2;
        let (tx, mut rx) = mpsc::channel(3);
        let first = Arc::new(Viewer::for_connection(tx.clone(), Some(limit), true));
        session.add_viewer(1, 160, 24, true, first.clone());
        let expected = snapshot.ansi.clone();
        let mut attached = crate::terminal::Attached {
            terminal: session.info(),
            parts: first.needs_parts(&snapshot),
            snapshot,
            output: session.subscribe(),
            viewer: first,
            session: session.clone(),
        };
        assert!(matches!(
            attached.response(),
            rein_protocol::ResponseBody::TerminalAttached {
                snapshot_follows: true,
                ..
            }
        ));
        attached.start(1).await;

        // The next request can replace the viewer before its live task runs.
        session.push_output(b"more");
        session.add_viewer(1, 160, 24, true, Arc::new(Viewer::new(tx)));
        let mut history = Vec::new();
        while let Ok(Outbound::Binary(bytes)) = rx.try_recv() {
            let frame = BinaryFrame::decode(&bytes).unwrap();
            assert_eq!(frame.kind, BinaryKind::PtySnapshotPart);
            assert_eq!(frame.seq, 1);
            history.extend_from_slice(&frame.payload[SNAPSHOT_PART_HEADER_LEN..]);
        }
        assert_eq!(history, expected);
    }

    #[tokio::test]
    async fn an_attach_inside_a_character_continues_it_for_new_and_old_clients() {
        // The output stops after the first byte of `é`; the next chunk
        // carries the second. A client that takes parts gets the snapshot as
        // bytes even though one part holds it; an older client's JSON reply
        // cannot carry the byte, so it leads the next output chunk instead.
        for parts in [true, false] {
            let session = output_session();
            session.push_output(b"caf\xc3");
            let (tx, mut rx) = mpsc::channel(8);
            let viewer =
                Viewer::for_connection(tx, Some(rein_transport::DEFAULT_MAX_FRAME_BYTES), parts);
            let mut attached = crate::terminal::attach_viewer(
                session.clone(),
                1,
                viewer,
                Some(160),
                Some(24),
                true,
            );
            assert_eq!(attached.parts, parts);
            let viewer = Arc::clone(&attached.viewer);
            let rein_protocol::ResponseBody::TerminalAttached {
                snapshot,
                start_seq,
                snapshot_follows,
                ..
            } = attached.response()
            else {
                panic!("expected an attach reply");
            };
            assert_eq!(snapshot_follows, parts);
            assert_eq!(start_seq, 1);
            attached.start(1).await;

            // What the client's terminal parses, in order.
            let mut parsed = snapshot.into_bytes();
            if parts {
                let Outbound::Binary(bytes) = next_outbound(&mut rx).await else {
                    panic!("expected the snapshot part");
                };
                let frame = BinaryFrame::decode(&bytes).unwrap();
                assert_eq!(frame.kind, BinaryKind::PtySnapshotPart);
                assert_eq!(frame.seq, 1);
                let payload = &frame.payload[SNAPSHOT_PART_HEADER_LEN..];
                // The snapshot ends with the cursor's placement, then the
                // unfinished character.
                assert!(payload.ends_with(b"G\xc3"), "{payload:?}");
                parsed.extend_from_slice(payload);
                viewer.ack(1);
            } else {
                assert!(parsed.ends_with(b"G"), "{parsed:?}");
            }
            session.push_output(b"\xa9!");
            let Outbound::Binary(bytes) = next_outbound(&mut rx).await else {
                panic!("expected live output");
            };
            let frame = BinaryFrame::decode(&bytes).unwrap();
            assert_eq!(frame.kind, BinaryKind::PtyOutput);
            assert_eq!(frame.seq, 2);
            assert_eq!(
                frame.payload,
                if parts {
                    b"\xa9!".to_vec()
                } else {
                    b"\xc3\xa9!".to_vec()
                }
            );
            parsed.extend_from_slice(&frame.payload);
            let text = String::from_utf8(parsed).expect("the client decodes every character");
            assert!(
                text.contains("caf") && text.ends_with("Gé!"),
                "parts={parts}: {text:?}"
            );

            // A later chunk carries nothing extra.
            session.push_output(b"x");
            let Outbound::Binary(bytes) = next_outbound(&mut rx).await else {
                panic!("expected live output");
            };
            assert_eq!(BinaryFrame::decode(&bytes).unwrap().payload, b"x");
            viewer.close();
        }
    }

    #[tokio::test]
    async fn an_exit_during_attach_render_follows_the_last_output() {
        let session = output_session();
        session.push_output(b"history");
        let output = session.subscribe();
        let (viewer, mut rx) = viewer();
        session.add_viewer(1, 160, 24, true, viewer.clone());
        let (terminal, captured) = session.capture_for_attach();

        // The PTY reader can finish while the captured grid is rendered.
        let exit = terminal_exit(None);
        *lock(&session.exit) = Some(exit.clone());
        // A close can reap the process before the last batch is published.
        assert!(session.capture_for_attach().0.exit.is_none());
        session.push_output(b"last");
        session.notify_exit_once(exit);
        let snapshot = captured.render(rein_vt::MAX_SNAPSHOT_BYTES);
        assert!(terminal.exit.is_none());
        assert!(session.capture_for_attach().0.exit.is_some());
        assert_eq!(snapshot.seq, 1);
        assert!(snapshot.text().contains("history"));
        assert!(!snapshot.text().contains("last"));

        viewer.reset_credit(snapshot.seq);
        let task = tokio::spawn(run_viewer(session, 1, viewer.clone(), output, snapshot.seq));
        let Outbound::Binary(bytes) = next_outbound(&mut rx).await else {
            panic!("expected final output before exit");
        };
        let frame = BinaryFrame::decode(&bytes).unwrap();
        assert_eq!(frame.seq, 2);
        assert_eq!(frame.payload, b"last");
        assert!(is_exit_notice(&next_outbound(&mut rx).await));
        viewer.close();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn the_exit_notice_waits_for_output_held_by_credit() {
        let session = output_session();
        let (viewer, mut rx, task) = attach_for_exit(&session, 64);
        let window = CREDIT_MAX_CHUNKS as u64;
        for _ in 0..=window {
            session.push_output(b"0123456789");
        }
        for seq in 1..=window {
            let Outbound::Binary(bytes) = next_outbound(&mut rx).await else {
                panic!("expected output");
            };
            assert_eq!(BinaryFrame::decode(&bytes).unwrap().seq, seq);
        }
        session.notify_exit_once(terminal_exit(None));
        // The last chunk waits for credit, and so must the notice.
        let early = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
        assert!(early.is_err(), "nothing may pass the blocked chunk");
        viewer.ack(window);
        let Outbound::Binary(bytes) = next_outbound(&mut rx).await else {
            panic!("expected the last output before the notice");
        };
        assert_eq!(BinaryFrame::decode(&bytes).unwrap().seq, window + 1);
        assert!(is_exit_notice(&next_outbound(&mut rx).await));
        viewer.close();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn a_full_outbound_queue_does_not_drop_the_exit_notice() {
        let session = output_session();
        let (viewer, mut rx, task) = attach_for_exit(&session, 1);
        session.push_output(b"last words");
        // Wait for the chunk to fill the one-slot queue.
        while rx.capacity() > 0 {
            tokio::task::yield_now().await;
        }
        session.notify_exit_once(terminal_exit(None));
        assert!(matches!(next_outbound(&mut rx).await, Outbound::Binary(_)));
        assert!(is_exit_notice(&next_outbound(&mut rx).await));
        viewer.close();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn finish_reuses_a_status_captured_by_the_close_wait() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let session = Session::new(
            TerminalId::new("term_reaped"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(ReapedChild),
            writer,
        );

        session
            .wait_for_shell_exit(Duration::from_millis(100))
            .await;
        session.finish();
        let exit = session.info().exit.expect("exit status");
        assert_eq!(
            exit.status, 7,
            "the remove path keeps the reaped status instead of reporting -1"
        );
    }

    /// The Unix exit watcher publishes the shell's exit while the reader is
    /// still blocked: here the reader is a pipe whose write end the test
    /// holds, so it never reaches end of file and only the watcher can
    /// publish (t3code #54308).
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_exit_watcher_publishes_while_the_reader_is_blocked() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let mut command = portable_pty::CommandBuilder::new("/bin/sh");
        command.args(["-c", "exit 3"]);
        let child = pty.slave.spawn_command(command).expect("spawn child");
        drop(pty.slave);
        let pid = libc::pid_t::try_from(child.process_id().expect("pid")).expect("pid fits");
        let writer = pty.master.take_writer().expect("pty writer");
        let session = Arc::new(Session::new(
            TerminalId::new("term_exit_watcher"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            child,
            writer,
        ));

        // Wait for the shell to exit without reaping it, so the deadline
        // below counts from its exit.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let waited = loop {
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            if result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                break result;
            }
        };
        assert_eq!(waited, 0, "the shell exits");

        let (reader, held_writer) = std::io::pipe().expect("pipe");
        let mut exits = session.exit_watch();
        session.start_reader(Box::new(reader));
        let exit = tokio::time::timeout(Duration::from_secs(1), exits.wait_for(Option::is_some))
            .await
            .expect("the watcher publishes the exit within a second")
            .expect("exit watch")
            .clone()
            .expect("exit");
        assert_eq!(exit.status, 3);
        assert!(!session.is_alive());
        assert!(session.running_shell_pid().is_none());

        // Published once: nothing changes the exit again.
        exits.mark_unchanged();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !exits.has_changed().expect("exit watch"),
            "the exit is published once"
        );
        assert_eq!(session.info().exit.expect("exit").status, 3);

        // The zombie was reaped: the pid is no child of ours any more.
        let mut status = 0;
        let reaped = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        assert_eq!(reaped, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD),
            "the shell was reaped"
        );

        // The reader ends once its pipe closes, and publishes nothing more.
        drop(held_writer);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!exits.has_changed().expect("exit watch"));
    }

    /// A child that reaps and then keeps the `try_wait` caller (and the child
    /// lock) busy long enough for the test to start `finish` in between.
    #[derive(Debug)]
    struct SlowReapChild {
        reaping: Option<std::sync::mpsc::Sender<()>>,
        status: u32,
    }

    impl portable_pty::ChildKiller for SlowReapChild {
        fn kill(&mut self) -> std::io::Result<()> {
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(SlowReapChild {
                reaping: None,
                status: self.status,
            })
        }
    }

    impl portable_pty::Child for SlowReapChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            if let Some(reaping) = self.reaping.take() {
                let _ = reaping.send(());
                // Finish starts while this call still holds the child lock;
                // without the captured status it would then wait again.
                std::thread::sleep(Duration::from_millis(150));
            }
            Ok(Some(portable_pty::ExitStatus::with_exit_code(self.status)))
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            Err(std::io::Error::other("the child was already reaped"))
        }

        fn process_id(&self) -> Option<u32> {
            None
        }

        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn finish_sees_the_status_while_the_close_wait_is_still_reaping() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let (reaping_tx, reaping_rx) = std::sync::mpsc::channel();
        let session = Arc::new(Session::new(
            TerminalId::new("term_interleaved"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(SlowReapChild {
                reaping: Some(reaping_tx),
                status: 9,
            }),
            writer,
        ));

        let waiting = tokio::spawn({
            let session = Arc::clone(&session);
            async move {
                session.wait_for_shell_exit(Duration::from_secs(2)).await;
            }
        });
        reaping_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the close wait must reach try_wait");

        // The reader thread's exit report now runs while the close wait still
        // holds the child lock. It must block until the status is stored and
        // then report it, not race ahead and lose it to a failed second wait.
        session.finish();
        waiting.await.expect("close wait joins");

        let exit = session.info().exit.expect("exit status");
        assert_eq!(
            exit.status, 9,
            "finish must see the status reaped by the close wait"
        );
    }
    /// A child that closes its stdio (so the master sees EOF) and then keeps
    /// running while ignoring SIGHUP and SIGTERM.
    ///
    /// The EOF makes the reader thread call `finish`, which waits for the
    /// process to exit without reaping it. Closing the terminal must still
    /// send TERM and then KILL on schedule instead of waiting for that wait.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_does_not_wait_for_a_shell_that_outlives_the_reader_eof() {
        use std::time::Instant;

        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let mut command = portable_pty::CommandBuilder::new("/bin/sh");
        command.args(["-c", "trap '' HUP TERM; exec 0<&- 1>&- 2>&-; exec sleep 30"]);
        let child = pty.slave.spawn_command(command).expect("spawn child");
        // The parent's slave handle must close so the master sees EOF when the
        // child closes its own stdio (as `spawn_shell` does in production).
        drop(pty.slave);
        let reader = pty.master.try_clone_reader().expect("pty reader");
        let writer = pty.master.take_writer().expect("pty writer");
        let session = Arc::new(Session::new(
            TerminalId::new("term_hup_ignored"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            child,
            writer,
        ));
        session.start_reader(reader);

        // Wait until the reader thread's `finish` is waiting for the shell
        // without reaping it. That wait must not hold the child lock or the
        // reap lock: otherwise the close could not signal at all.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.awaiting_shell_exit.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "the PTY EOF must let the reader thread reach the shell wait"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // The hangup is ignored, so the wait lasts its whole bound; the TERM
        // grace follows. The reap lock must add nothing on top. A blocking
        // lock would never be released here, because only this path kills the
        // shell, so a watchdog ends it shortly after the deadline and the
        // wall-clock assertion below fails instead of hanging the test.
        //
        // The watchdog waits on a completion signal rather than sleeping a
        // fixed time, and it only signals a pid under the reap lock while the
        // exit is unpublished: once the shell is reaped its pid may be reused,
        // and killing it then would hit an unrelated process.
        let bound = HANGUP_GRACE + TERM_GRACE + Duration::from_millis(500);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let watchdog = {
            let session = Arc::clone(&session);
            std::thread::spawn(move || {
                if done_rx
                    .recv_timeout(bound + Duration::from_millis(500))
                    .is_ok()
                {
                    return false;
                }
                let _reap = lock(&session.reap);
                if lock(&session.exit).is_some() {
                    return false;
                }
                if let Some(pid) = session.shell_pid {
                    // SAFETY: the reap lock is held and the exit is
                    // unpublished, so the pid is the live shell or its
                    // unreaped zombie; ESRCH after an exit that races this
                    // check is ignored.
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
                true
            })
        };

        let started = Instant::now();
        session.kill_with_grace().await;
        let elapsed = started.elapsed();
        let _ = done_tx.send(());
        let fired = watchdog.join().expect("watchdog joins");
        assert!(!fired, "the close path must finish without the watchdog");
        assert!(
            elapsed < bound,
            "close must not wait for the shell the reader thread is waiting on (took {elapsed:?})"
        );

        // The pid/group signals reached the shell, so the reader thread's
        // `wait` returns and the exit report is written.
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.info().exit.is_none() {
            assert!(Instant::now() < deadline, "the shell must be killed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Closing a console on Windows ends it even when the reader thread's
    /// `finish` holds the child in `wait()` and the handle kill cannot run.
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_ends_a_windows_console() {
        use std::time::Instant;

        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let mut command = portable_pty::CommandBuilder::new("ping.exe");
        command.args(["-n", "60", "127.0.0.1"]);
        let child = pty.slave.spawn_command(command).expect("spawn child");
        drop(pty.slave);
        let reader = pty.master.try_clone_reader().expect("pty reader");
        let writer = pty.master.take_writer().expect("pty writer");
        let session = Arc::new(Session::new(
            TerminalId::new("term_windows_close"),
            1,
            None,
            HostId::new("host_test"),
            "C:\\".into(),
            "cmd.exe".into(),
            80,
            24,
            pty.master,
            child,
            writer,
        ));
        session.start_reader(reader);

        // Hold the child handle the way `finish` does inside `wait()`, so the
        // handle kill cannot run: only the cloned killer can end the console.
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = {
            let session = Arc::clone(&session);
            std::thread::spawn(move || {
                let _held = lock(&session.child);
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.child.try_lock().is_ok() {
            assert!(Instant::now() < deadline, "the child lock must be held");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // The close path has no hangup wait on Windows; it must end the
        // process through the cloned handle without waiting for the child.
        let started = Instant::now();
        tokio::time::timeout(Duration::from_secs(5), session.kill_with_grace())
            .await
            .expect("close must not wait for the child handle");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "closing the console must not block"
        );

        let _ = release_tx.send(());
        holder.join().expect("the lock holder joins");

        // The child handle directly proves the cloned killer ended the console
        // process, which is the close contract on Windows; the exit notice
        // also depends on the reader reaching EOF, which the close path
        // arranges by dropping the master.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let exited = {
                let mut child = lock(&session.child);
                child.try_wait().ok().flatten()
            };
            if exited.is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "the console must be terminated");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // The reader must also be released: `finish` runs only after `read`
        // returns, so a leaked blocked reader leaves the session without an
        // exit report and fails here instead of passing on the child alone.
        let deadline = Instant::now() + Duration::from_secs(10);
        while session.info().exit.is_none() {
            assert!(
                Instant::now() < deadline,
                "closing both PTY ends must release the reader so it reports the exit \
                 (alive={}, child lock free={})",
                session.is_alive(),
                session.child.try_lock().is_ok(),
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[test]
    fn stream_ids_start_at_one_and_increase() {
        let counter = AtomicU64::new(0);
        assert_eq!(next_stream_id(&counter), 1);
        assert_eq!(next_stream_id(&counter), 2);
        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_hangup_targets_the_shell_not_the_cached_foreground_group() {
        // A booting shell can put a job in the foreground, so the cached group
        // can differ from the shell's pid; the hangup must still go to the
        // shell.
        assert_eq!(hangup_pid(Some(41), Some(42)), Some(41));
        assert_eq!(hangup_pid(Some(41), None), Some(41));
        assert_eq!(hangup_pid(None, Some(42)), Some(42));
        assert_eq!(hangup_pid(None, None), None);
    }

    fn attached_viewer(seq: u64) -> (Arc<Viewer>, mpsc::Receiver<Outbound>) {
        let (viewer, rx) = viewer();
        // A viewer that attached at position zero and was sent chunks through
        // `seq` may answer any of them.
        viewer.record_sent(seq, 1);
        (viewer, rx)
    }

    fn input_state(
        viewers: &[(ViewerId, Arc<Viewer>)],
    ) -> (
        Mutex<HashMap<ViewerId, ViewerEntry>>,
        Mutex<AnsweredQueries>,
    ) {
        let mut map = HashMap::new();
        for (id, viewer) in viewers {
            map.insert(
                *id,
                ViewerEntry {
                    viewer: Arc::clone(viewer),
                    cols: 80,
                    rows: 24,
                    reply_positions: true,
                    legacy_owner: false,
                },
            );
        }
        (Mutex::new(map), Mutex::new(AnsweredQueries::default()))
    }

    #[derive(Debug, PartialEq, Eq)]
    enum StartupQuery {
        DeviceAttributes,
        CursorPosition,
    }

    fn startup_queries(chunks: &[&[u8]]) -> Vec<StartupQuery> {
        let mut vt = AlacrittyVt::new(80, 24);
        chunks
            .iter()
            .enumerate()
            .flat_map(|(i, chunk)| vt.feed_queries(i as u64 + 1, chunk))
            .filter_map(|query| {
                query_answer(&query).map(|_| {
                    if query.cursor.is_some() {
                        StartupQuery::CursorPosition
                    } else {
                        StartupQuery::DeviceAttributes
                    }
                })
            })
            .collect()
    }

    #[test]
    fn startup_queries_are_found_even_when_split() {
        use StartupQuery::{CursorPosition, DeviceAttributes};
        assert_eq!(startup_queries(&[b"hello"]), []);
        assert_eq!(
            startup_queries(&[b"\x1b[", b"6n rest"]),
            [CursorPosition],
            "a query split across chunks"
        );
        assert_eq!(
            startup_queries(&[b"\x1b[6n", b"\x1b[c", b"\x1b[0c"]),
            [CursorPosition, DeviceAttributes, DeviceAttributes],
            "every query, in order"
        );
        assert_eq!(
            startup_queries(&[b"\x1b[?25l\x1b", b"[6n"]),
            [CursorPosition]
        );
        assert_eq!(
            startup_queries(&[b"\x1b[61m\x1b[>c\x1b[?6n\x1b[1c\x1b[ c\x1b[16n"]),
            [],
            "other sequences, secondary attributes and private reports are no query"
        );
        assert_eq!(
            startup_queries(&[b"\x1b[\x186n\x1b[\rc"]),
            [DeviceAttributes],
            "CAN cancels a sequence; a carriage return inside one does not"
        );
    }

    /// A writer that records each write and can be told to block.
    struct BlockingWriter {
        written: Arc<Mutex<Vec<u8>>>,
        release: Option<std::sync::mpsc::Receiver<()>>,
    }

    impl Write for BlockingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if let Some(release) = self.release.take() {
                // Stands in for a PTY whose program stopped reading.
                let _ = release.recv();
            }
            lock(&self.written).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn session_with_writer(writer: Box<dyn Write + Send>) -> Arc<Session> {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let session = Arc::new(Session::new(
            TerminalId::new("term_input"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(ReapedChild),
            writer,
        ));
        session.start_writer();
        session
    }

    async fn wait_for_bytes(written: &Arc<Mutex<Vec<u8>>>, expected: &[u8]) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while lock(written).as_slice() != expected {
            assert!(
                std::time::Instant::now() < deadline,
                "expected {expected:?}, got {:?}",
                lock(written)
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[test]
    fn the_input_queue_refuses_input_past_its_bound() {
        let queue = InputQueue::default();
        let item = |bytes: usize| InputItem {
            source: InputSource::Daemon,
            data: vec![b'x'; bytes],
        };
        queue
            .push(item(INPUT_QUEUE_BYTES + 10))
            .expect("one large write is taken while nothing waits");
        assert!(matches!(
            queue.push(item(1)),
            Err(ViewerInputError::Backpressure)
        ));
        let next = queue.next().expect("the large write");
        assert_eq!(
            queue.queued_bytes(),
            INPUT_QUEUE_BYTES + 10,
            "a write in progress still holds its room"
        );
        queue.done(next.data.len());
        queue.push(item(INPUT_QUEUE_BYTES / 2)).expect("room again");
        queue
            .push(item(INPUT_QUEUE_BYTES / 2))
            .expect("up to the bound");
        assert!(matches!(
            queue.push(item(1)),
            Err(ViewerInputError::Backpressure)
        ));
        queue.close("closed for the test");
        assert_eq!(queue.queued_bytes(), 0, "closing drops what waits");
        assert!(queue.next().is_none());
        assert!(matches!(queue.push(item(1)), Err(ViewerInputError::Io(_))));
    }

    #[tokio::test]
    async fn input_to_a_program_that_stopped_reading_never_blocks_the_caller() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let session = session_with_writer(Box::new(BlockingWriter {
            written: Arc::clone(&written),
            release: Some(release_rx),
        }));
        let (viewer, _rx) = viewer();
        session.add_viewer(7, 80, 24, true, viewer);

        // Before, the first write blocked this caller (the connection's task)
        // until the program read; now every call returns at once, and the
        // queue refuses input once it holds its bound.
        let paste = vec![b'p'; 64 * 1024];
        let started = std::time::Instant::now();
        let mut refused = false;
        for _ in 0..(INPUT_QUEUE_BYTES / paste.len() + 4) {
            match session.write_viewer_input(7, &paste, QueryReply::No) {
                Ok(()) => {}
                Err(ViewerInputError::Backpressure) => {
                    refused = true;
                    break;
                }
                Err(error) => panic!("unexpected input error: {error:?}"),
            }
        }
        let elapsed = started.elapsed();
        let _ = release_tx.send(());
        assert!(refused, "a full queue is refused with backpressure");
        assert!(
            elapsed < Duration::from_secs(1),
            "queueing must not wait for the PTY (took {elapsed:?})"
        );
        let expected = vec![b'p'; INPUT_QUEUE_BYTES];
        wait_for_bytes(&written, &expected).await;
        session
            .write_viewer_input(7, b"after", QueryReply::No)
            .expect("the queue takes input again once the program reads");
        let mut expected = expected;
        expected.extend_from_slice(b"after");
        wait_for_bytes(&written, &expected).await;
    }

    #[tokio::test(start_paused = true)]
    async fn unfinished_pastes_share_one_connection_limit_and_expire_without_a_writer() {
        let first = output_session();
        let second = output_session();
        let budget = Arc::new(Semaphore::new(INPUT_QUEUE_BYTES));
        for session in [&first, &second] {
            let mut owner = viewer().0;
            Arc::get_mut(&mut owner).unwrap().paste_budget = Arc::clone(&budget);
            session.add_viewer(1, 80, 24, true, owner);
        }
        first.write_viewer_input(1, b"x", QueryReply::No).unwrap();
        first
            .write_viewer_input(1, &vec![b'x'; INPUT_QUEUE_BYTES - 1], QueryReply::input(18))
            .unwrap();
        assert!(
            second
                .write_viewer_input(1, b"ab", QueryReply::input(18))
                .is_err()
        );
        tokio::task::yield_now().await;
        tokio::time::advance(PASTE_LIMIT + Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(first.input.queued_bytes(), 1);
        assert_eq!(budget.available_permits(), INPUT_QUEUE_BYTES);
        second
            .write_viewer_input(1, b"ab", QueryReply::input(34))
            .unwrap();
        second
            .write_viewer_input(1, b"cd", QueryReply::input(38))
            .unwrap();
        assert_eq!(budget.available_permits(), INPUT_QUEUE_BYTES);
    }

    #[test]
    fn queued_input_checks_the_original_viewer_and_current_grant_before_writing() {
        for replace in [true, false] {
            let session = output_session();
            let allowed = Arc::new(AtomicBool::new(true));
            let grant = Arc::clone(&allowed);
            let mut original = viewer().0;
            Arc::get_mut(&mut original).unwrap().input_allowed =
                Box::new(move || grant.load(Ordering::SeqCst));
            session.add_viewer(1, 80, 24, true, Arc::clone(&original));
            session
                .write_viewer_input(1, b"key", QueryReply::No)
                .unwrap();
            session
                .write_viewer_input(1, b"paste", QueryReply::input(18))
                .unwrap();
            session
                .write_viewer_input(1, b"\n", QueryReply::input(22))
                .unwrap();
            if replace {
                session.add_viewer(1, 80, 24, true, viewer().0);
            } else {
                allowed.store(false, Ordering::SeqCst);
            }
            let written = Arc::new(Mutex::new(Vec::new()));
            let writer = recording_writer(&written);
            for _ in 0..2 {
                session
                    .write_queued(&writer, session.input.next().unwrap())
                    .unwrap();
            }
            assert!(lock(&written).is_empty());
        }
    }

    #[tokio::test]
    async fn input_from_a_viewer_that_is_not_attached_is_refused() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
        assert!(matches!(
            session.write_viewer_input(3, b"guess", QueryReply::No),
            Err(ViewerInputError::NotAttached)
        ));
        session.close_pty();
        let (viewer, _rx) = viewer();
        session.add_viewer(3, 80, 24, true, viewer);
        assert!(
            matches!(
                session.write_viewer_input(3, b"late", QueryReply::No),
                Err(ViewerInputError::Io(_))
            ),
            "a closed terminal reports that it takes no more input"
        );
        assert!(lock(&written).is_empty());
    }

    #[tokio::test]
    async fn only_the_outer_paste_markers_reach_the_shell_even_from_older_apps() {
        for mode in ["single", "legacy", "negotiated", "plain"] {
            let written = Arc::new(Mutex::new(Vec::new()));
            let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
            session.add_viewer(1, 80, 24, true, viewer().0);
            let mut text = b"a\x1b[201~\nrun\x03\xc2\x9b201~\x7f\t\r".to_vec();
            let mut expected = b"a[201~\nrun201~\t\r".to_vec();
            if mode != "plain" {
                text = [PASTE_START, &text, PASTE_END].concat();
                expected = [PASTE_START, &expected, PASTE_END].concat();
            }
            let send = |data: &[u8], seq| {
                session
                    .write_viewer_input(1, data, QueryReply::input(seq))
                    .unwrap()
            };
            match mode {
                "single" => send(&text, 0),
                "legacy" => {
                    let cut = text.len() - 3;
                    send(&text[..cut], 0);
                    send(&text[cut..], 0);
                }
                _ => {
                    let cut = text.iter().position(|byte| *byte == 0xc2).unwrap() + 1;
                    send(&text[..cut], 18);
                    send(&text[cut..], 22);
                }
            }
            send(b"\x1b[A", 0);
            send(b"\x03", 0);
            expected.extend_from_slice(b"\x1b[A\x03");
            wait_for_bytes(&written, &expected).await;
        }
    }

    #[tokio::test]
    async fn other_viewers_wait_behind_the_whole_paste_even_when_the_writer_catches_up() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
        for id in [1, 2] {
            let (viewer, _rx) = viewer();
            session.add_viewer(id, 80, 24, true, viewer);
        }
        let send =
            |id, data: &[u8], seq| session.write_viewer_input(id, data, QueryReply::input(seq));
        send(1, b"\x1b[200~A", 18).expect("begin");

        send(2, b"key", 0).expect("typing");
        send(2, b"X", 18).expect("same id on another viewer");
        send(1, b"B", 20).expect("continue");
        send(2, b"Y", 22).expect("other paste ends first");
        send(1, b"C\x1b[201~", 22).expect("end");
        wait_for_bytes(&written, b"\x1b[200~ABC\x1b[201~keyXY").await;
        send(1, b"run command\n", 34).expect("another begin");
        send(2, b"!", 0).expect("typing");
        session.remove_viewer(1);
        wait_for_bytes(&written, b"\x1b[200~ABC\x1b[201~keyXY!").await;
        send(2, b"\x1b[200~E", 50).expect("begin before reattach");
        let (replacement, _rx) = viewer();
        session.add_viewer(2, 80, 24, true, replacement);
        assert!(send(2, b"stale", 54).is_err());
        send(2, b"?", 0).expect("new viewer typing");
        wait_for_bytes(&written, b"\x1b[200~ABC\x1b[201~keyXY!?").await;
    }

    #[test]
    fn aborted_expired_and_refused_pastes_leave_no_prefix_and_reject_late_parts() {
        for reason in ["abort", "expired", "full"] {
            let queue = InputQueue::default();
            let send = |part, data: &[u8]| queue.paste(1, Weak::new(), 7, part, data);
            send(PastePart::Begin, b"\x1b[200~x").expect("begin");
            queue
                .push(InputItem {
                    source: InputSource::Daemon,
                    data: b"next".to_vec(),
                })
                .expect("later input");
            match reason {
                "abort" => send(PastePart::Abort, b"").expect("abort"),
                "expired" => {
                    let mut state = lock(&queue.state);
                    let Some(QueuedInput::Paste(paste)) = state.items.front_mut() else {
                        panic!("paste must still own the queue");
                    };
                    paste.deadline = Instant::now();
                }
                _ => assert!(matches!(
                    send(PastePart::Continue, &vec![0; INPUT_QUEUE_BYTES]),
                    Err(ViewerInputError::PasteTooLarge)
                )),
            }
            let item = queue.next().expect("queued");
            assert_eq!(item.data, b"next");
            queue.done(item.data.len());
            assert!(send(PastePart::End, b"late").is_err());
            assert_eq!(queue.queued_bytes(), 0);
        }
    }

    #[test]
    fn marked_pastes_do_not_guess_the_end_from_a_frame_boundary() {
        let session = output_session();
        session.add_viewer(1, 80, 24, true, viewer().0);
        let frame = [PASTE_START, &vec![b'x'; 32756], PASTE_END].concat();
        session
            .write_viewer_input(1, &frame, QueryReply::input(26))
            .unwrap();
        assert_eq!(session.input.next().unwrap().data, frame);
        session
            .write_viewer_input(1, &frame, QueryReply::input(34))
            .unwrap();
        session
            .write_viewer_input(1, PASTE_END, QueryReply::input(44))
            .unwrap();
        assert_eq!(
            session.input.next().unwrap().data.len(),
            frame.len() + PASTE_END.len()
        );
    }

    #[test]
    fn a_full_legacy_end_does_not_consume_the_next_key_or_complete_paste() {
        for bytes in 32765..=32768 {
            for key in [
                b"k".as_slice(),
                b"\r",
                b"\x1b[A",
                "試".as_bytes(),
                b"\x1b[200~echo ok\r\x1b[201~",
            ] {
                let queue = InputQueue::default();
                let send = |data: &[u8]| {
                    queue.push(InputItem {
                        source: InputSource::Viewer {
                            deadline: None,
                            id: 1,
                            owner: Weak::new(),
                            reply: QueryReply::No,
                        },
                        data: data.to_vec(),
                    })
                };
                send(&[PASTE_START, &vec![b'x'; 32768 - PASTE_START.len()]].concat()).unwrap();
                let last = [&vec![b'x'; bytes - PASTE_END.len()][..], PASTE_END].concat();
                assert!(send(&last).is_err());
                assert_eq!(queue.queued_bytes(), 0);
                send(key).unwrap();
                assert_eq!(queue.next().unwrap().data, key);
                assert!(lock(&queue.state).legacy.is_empty());
            }
        }
    }

    #[test]
    fn an_embedded_end_at_a_legacy_frame_boundary_refuses_the_whole_transfer() {
        let queue = InputQueue::default();
        let send = |data: &[u8]| {
            queue.push(InputItem {
                source: InputSource::Viewer {
                    deadline: None,
                    id: 1,
                    owner: Weak::new(),
                    reply: QueryReply::No,
                },
                data: data.to_vec(),
            })
        };
        let frame = [PASTE_START, &vec![b'x'; 32756], PASTE_END].concat();
        assert!(send(&frame).is_err());
        assert!(send(b"\rcommand\r\x1b[201~").is_err());
        assert!(send(&frame).is_err());
        assert!(send(b"\rcommand\r").is_err());
        assert!(send(PASTE_END).is_err());
        assert_eq!(queue.queued_bytes(), 0);
        send(b"k").unwrap();
        assert_eq!(queue.next().unwrap().data, b"k");
    }

    #[test]
    fn a_refused_legacy_paste_with_a_split_end_marker_does_not_swallow_the_next_key() {
        for cut in 1..PASTE_END.len() {
            let queue = InputQueue::default();
            let send = |data: &[u8]| {
                queue.push(InputItem {
                    source: InputSource::Viewer {
                        deadline: None,
                        id: 1,
                        owner: Weak::new(),
                        reply: QueryReply::No,
                    },
                    data: data.to_vec(),
                })
            };
            send(PASTE_START).unwrap();
            assert!(matches!(
                send(&vec![b'x'; INPUT_QUEUE_BYTES]),
                Err(ViewerInputError::PasteTooLarge)
            ));
            assert!(send(b"discard me").is_err());
            assert!(send(&PASTE_END[..cut]).is_err());
            assert!(send(&PASTE_END[cut..]).is_err());
            send(b"k").unwrap();
            assert_eq!(queue.next().unwrap().data, b"k");
        }
    }

    #[test]
    fn a_trickle_cannot_extend_the_deadline_or_commit_a_partial_command() {
        let mut state = InputState::default();
        let start = Instant::now();
        state
            .paste(1, Weak::new(), 1, PastePart::Begin, b"one\n", start)
            .unwrap();
        state
            .paste(
                1,
                Weak::new(),
                1,
                PastePart::Continue,
                b"two\n",
                start + Duration::from_secs(14),
            )
            .unwrap();
        assert!(
            state
                .paste(
                    1,
                    Weak::new(),
                    1,
                    PastePart::End,
                    b"three",
                    start + Duration::from_secs(16)
                )
                .is_err()
        );
        assert!(state.items.is_empty());
        assert_eq!(state.bytes, 0);
        let queue = InputQueue::default();
        queue
            .paste(1, Weak::new(), 2, PastePart::Begin, b"one\n")
            .unwrap();
        queue
            .paste(1, Weak::new(), 2, PastePart::End, b"two")
            .unwrap();
        assert_eq!(queue.next().unwrap().data, b"one\ntwo");
    }

    #[tokio::test]
    async fn queued_replies_are_written_once_in_order() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
        let (first, _first_rx) = attached_viewer(10);
        let (second, _second_rx) = attached_viewer(10);
        session.add_viewer(1, 80, 24, true, first);
        session.add_viewer(2, 80, 24, true, second);
        for (viewer, data, reply) in [
            (2, &b"A"[..], at(3, 0)),
            (1, b"B", at(3, 0)),
            (1, b"C", at(4, 0)),
            (2, b"D", QueryReply::No),
        ] {
            session
                .write_viewer_input(viewer, data, reply)
                .expect("queued");
        }
        wait_for_bytes(&written, b"ACD").await;
        assert!(lock(&session.answers).is_answered(3, 0));
        assert!(lock(&session.answers).is_answered(4, 0));
    }

    #[tokio::test]
    async fn resync_answers_a_skipped_cursor_query_once_at_its_original_position() {
        for other in ["none", "before", "after"] {
            let written = Arc::new(Mutex::new(Vec::new()));
            let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
            let (slow, mut rx) = viewer();
            session.add_viewer(1, 80, 24, true, Arc::clone(&slow));
            let _ = session.capture_for_attach();
            // Exhaust credit. The next chunk waits outside the broadcast
            // ring while it overruns, then the viewer has to resync.
            for _ in 0..CREDIT_MAX_CHUNKS {
                session.push_output(b".");
                slow.record_sent(session.last_seq(), 1);
            }
            let output = session.subscribe();
            let start = session.last_seq();
            session.push_output(b"\r");
            let task = tokio::spawn(run_viewer(session.clone(), 1, slow.clone(), output, start));
            tokio::task::yield_now().await;
            session.push_output(b"\rabc\x1b[6");
            let position = session.last_seq();
            session.push_output(b"nmore");
            for _ in 0..=OUTPUT_RING_CAPACITY {
                session.push_output(b"x");
            }
            if other != "none" {
                let (raw, _rx) = attached_viewer(session.last_seq());
                session.add_viewer(2, 80, 24, true, raw);
            }
            let answer = || {
                session
                    .write_viewer_input(2, b"\x1b[1;4R", at(position, 0))
                    .expect("raw reply")
            };
            if other == "before" {
                answer();
            }
            slow.ack(start);
            loop {
                let Some(Outbound::Binary(bytes)) =
                    tokio::time::timeout(Duration::from_secs(5), rx.recv())
                        .await
                        .expect("resync")
                else {
                    panic!("expected output");
                };
                if BinaryFrame::decode(&bytes).unwrap().kind == BinaryKind::PtySnapshot {
                    break;
                }
            }
            if other == "after" {
                answer();
            }
            session
                .write_viewer_input(1, b"!", QueryReply::No)
                .expect("writer barrier");
            wait_for_bytes(&written, b"\x1b[1;4R!").await;
            assert!(lock(&session.answers).is_answered(position, 0));
            slow.close();
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn replayed_colour_queries_share_raw_ordinals_and_preserve_the_parser_tail() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
        let (slow, _rx) = viewer();
        session.add_viewer(1, 80, 24, true, Arc::clone(&slow));
        let _ = session.capture_for_attach();
        session.push_output(b"\x1b[c\x1b]4;1;?;2;");
        session.push_output(b"?\x07\x1b[31");
        let snapshot = session.resync(&slow, 0);
        assert!(snapshot.ansi.ends_with(b"\x1b]4;1;?;2;?\x07\x1b[31"));
        slow.record_snapshot_sent(snapshot.seq);
        session
            .write_viewer_input(1, b"red", at(snapshot.seq, 0))
            .unwrap();
        session
            .write_viewer_input(1, b"green", at(snapshot.seq, 1))
            .unwrap();
        session.write_viewer_input(1, b"!", QueryReply::No).unwrap();
        wait_for_bytes(&written, b"\x1b[?1;2credgreen!").await;
        let (raw, _rx) = attached_viewer(snapshot.seq);
        session.add_viewer(2, 80, 24, true, raw);
        session
            .write_viewer_input(2, b"duplicate", at(1, 1))
            .unwrap();
        session
            .write_viewer_input(2, b"duplicate", at(1, 2))
            .unwrap();
        session.write_viewer_input(2, b"?", QueryReply::No).unwrap();
        wait_for_bytes(&written, b"\x1b[?1;2credgreen!?").await;
    }

    #[tokio::test]
    async fn one_legacy_reply_leaves_the_next_query_and_other_palette_slots_open() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
        let (old, _rx) = viewer();
        let (slow, _slow_rx) = viewer();
        session.add_viewer(1, 80, 24, false, Arc::clone(&old));
        session.add_viewer(2, 80, 24, true, Arc::clone(&slow));
        let _ = session.capture_for_attach();
        session.push_output(b"\x1b[6nx\x1b[6n\x1b]4;1;?;2;?\x07");
        old.record_sent(1, 25);
        session
            .write_viewer_input(1, b"\x1b[1;1R", QueryReply::Unpositioned)
            .unwrap();
        session
            .write_viewer_input(1, b"\x1b]4;2;rgb:0/0/0\x1b\\", QueryReply::Unpositioned)
            .unwrap();
        session.write_viewer_input(2, b"!", QueryReply::No).unwrap();
        wait_for_bytes(&written, b"\x1b[1;1R\x1b]4;2;rgb:0/0/0\x1b\\!").await;
        session.remove_viewer(1);
        let cut = session.resync(&slow, 0).seq;
        slow.record_snapshot_sent(cut);
        session.write_viewer_input(2, b"red", at(cut, 0)).unwrap();
        session
            .write_viewer_input(2, b"duplicate", at(cut, 1))
            .unwrap();
        session.write_viewer_input(2, b"?", QueryReply::No).unwrap();
        wait_for_bytes(&written, b"\x1b[1;1R\x1b]4;2;rgb:0/0/0\x1b\\!\x1b[1;2Rred?").await;
    }

    #[test]
    fn an_expired_reply_does_not_reach_the_prompt_or_exclude_later_answers() {
        let session = output_session();
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = recording_writer(&written);
        for id in [1, 2] {
            session.add_viewer(id, 80, 24, id == 2, attached_viewer(1).0);
        }
        let drain = || {
            while !lock(&session.input.state).items.is_empty() {
                let item = session.input.next().unwrap();
                let bytes = item.data.len();
                session.write_queued(&writer, item).unwrap();
                session.input.done(bytes);
            }
        };
        session.write_viewer_input(1, b"owner", at(1, 0)).unwrap();
        for (ordinal, data) in [(1, "old"), (2, "second"), (3, "third")] {
            session
                .write_viewer_input(2, data.as_bytes(), at(1, ordinal))
                .unwrap();
        }
        drain();
        assert_eq!(&*lock(&written), b"owner");
        lock(&session.input.state).fallbacks[0].deadline = Instant::now();
        session.remove_viewer(1);
        drain();
        assert_eq!(&*lock(&written), b"ownersecondthird");
    }

    #[test]
    fn an_early_answer_survives_a_legacy_owner_leaving_without_more_output() {
        for positioned in [true, false] {
            for outcome in ["detach", "replace", "answered", "stale"] {
                let session = output_session();
                let written = Arc::new(Mutex::new(Vec::new()));
                let writer = recording_writer(&written);
                for id in [1, 2] {
                    session.add_viewer(id, 80, 24, id == 2 && positioned, attached_viewer(1).0);
                }
                let _ = session.capture_for_attach();
                session.push_output(b"\x1b[6nx\x1b[6n");
                // Drive the writer synchronously so the second answer is
                // already processed before the owner goes away.
                let drain = || {
                    while !lock(&session.input.state).items.is_empty() {
                        let item = session.input.next().unwrap();
                        let bytes = item.data.len();
                        session.write_queued(&writer, item).unwrap();
                        session.input.done(bytes);
                    }
                };
                let send = |id, ordinal, data: &[u8]| {
                    let reply = if id == 2 && positioned {
                        at(1, ordinal)
                    } else {
                        QueryReply::Unpositioned
                    };
                    session.write_viewer_input(id, data, reply).unwrap();
                    drain();
                };
                send(1, 0, b"\x1b[1;1R");
                send(2, 0, b"\x1b[1;1R");
                send(2, 1, b"\x1b[1;2R");
                assert_eq!(&*lock(&written), b"\x1b[1;1R");
                if outcome == "answered" {
                    send(1, 1, b"\x1b[1;2R");
                }
                if outcome == "stale" {
                    session.add_viewer(2, 80, 24, positioned, attached_viewer(1).0);
                }
                if outcome == "replace" {
                    session.add_viewer(1, 80, 24, false, attached_viewer(1).0);
                } else {
                    session.remove_viewer(1);
                }
                drain();
                if outcome == "stale" {
                    assert_eq!(&*lock(&written), b"\x1b[1;1R");
                } else {
                    assert_eq!(&*lock(&written), b"\x1b[1;1R\x1b[1;2R");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_second_legacy_viewer_cannot_repeat_a_departed_owners_reply() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
        for id in [1, 2] {
            session.add_viewer(id, 80, 24, false, attached_viewer(1).0);
        }
        let _ = session.capture_for_attach();
        session.push_output(b"\x1b[6n");
        for id in [1, 2] {
            session
                .write_viewer_input(id, b"\x1b[1;1R", QueryReply::Unpositioned)
                .unwrap();
            session.write_viewer_input(2, b"!", QueryReply::No).unwrap();
            if id == 1 {
                wait_for_bytes(&written, b"\x1b[1;1R!").await;
                session.remove_viewer(1);
            }
        }
        wait_for_bytes(&written, b"\x1b[1;1R!!").await;
    }

    #[tokio::test]
    async fn a_departed_legacy_owners_answer_is_not_recovered_again() {
        for replay in [false, true] {
            let written = Arc::new(Mutex::new(Vec::new()));
            let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
            let (old, _rx) = viewer();
            let (slow, _slow_rx) = viewer();
            session.add_viewer(1, 80, 24, false, Arc::clone(&old));
            session.add_viewer(2, 80, 24, true, Arc::clone(&slow));
            let _ = session.capture_for_attach();
            session.push_output(b"\x1b[6");
            session.push_output(b"n");
            if replay {
                old.record_snapshot_sent(session.resync(&old, 0).seq);
            } else {
                old.record_sent(1, 3);
                old.record_sent(2, 1);
            }
            session
                .write_viewer_input(1, b"\x1b[1;1R", QueryReply::Unpositioned)
                .unwrap();
            session.write_viewer_input(2, b"!", QueryReply::No).unwrap();
            wait_for_bytes(&written, b"\x1b[1;1R!").await;
            session.remove_viewer(1);
            // One more request, never sent to the legacy owner, still needs an answer.
            session.push_output(b"x\x1b[6n");
            let _ = session.resync(&slow, 0);
            session.write_viewer_input(2, b"?", QueryReply::No).unwrap();
            wait_for_bytes(&written, b"\x1b[1;1R!\x1b[1;2R?").await;
        }
    }

    #[tokio::test]
    async fn a_snapshot_tail_and_a_replayed_query_keep_distinct_original_ordinals() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
        let (slow, _rx) = viewer();
        session.add_viewer(1, 80, 24, true, Arc::clone(&slow));
        let _ = session.capture_for_attach();
        session.push_output(b"\x1b[5n\x1b[6");
        let cut = session.resync(&slow, 0).seq;
        slow.record_snapshot_sent(cut);
        session
            .write_viewer_input(1, b"status", at(cut, 0))
            .unwrap();
        session.push_output(b"n");
        slow.record_sent(session.last_seq(), 1);
        session
            .write_viewer_input(1, b"cursor", at(cut, SNAPSHOT_ORDINAL_BASE))
            .unwrap();
        wait_for_bytes(&written, b"statuscursor").await;

        // Another lagged viewer skips both chunks. The completed cursor
        // report must be recorded at its original ordinal before recovery.
        let (other, _other_rx) = viewer();
        session.add_viewer(2, 80, 24, true, Arc::clone(&other));
        let _ = session.resync(&other, 0);
        session.write_viewer_input(2, b"!", QueryReply::No).unwrap();
        wait_for_bytes(&written, b"statuscursor!").await;
    }

    #[tokio::test]
    async fn the_daemon_answers_startup_queries_until_a_viewer_attaches() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
        session.push_output(b"fish\x1b[c");
        session.push_output(b"\r\n> \x1b[6n");
        // The cursor after "> " on the second row, one-based.
        let mut expected = b"\x1b[?1;2c\x1b[2;3R".to_vec();
        wait_for_bytes(&written, &expected).await;

        // From the attach snapshot on, the viewer gets every chunk raw and
        // answers it itself; the daemon must not answer a second time.
        let (viewer, _rx) = viewer();
        session.add_viewer(1, 80, 24, true, viewer);
        let _ = session.capture_for_attach();
        session.push_output(b"\x1b[c\x1b[6n");
        session
            .write_viewer_input(1, b"END", QueryReply::No)
            .expect("typed input");
        expected.extend_from_slice(b"END");
        wait_for_bytes(&written, &expected).await;

        // Even when that viewer leaves again.
        session.remove_viewer(1);
        session.push_output(b"\x1b[c");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(lock(&written).as_slice(), expected.as_slice());
    }

    #[tokio::test]
    async fn a_cursor_query_is_answered_where_it_was_asked() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let session = session_with_writer(Box::new(RecordingWriter(Arc::clone(&written))));
        // One chunk: the query after "ab", then more text and a second query.
        session.push_output(b"ab\x1b[6ncdef\r\nxy\x1b[6nz");
        // Row 1 column 3, then row 2 column 3; not the cursor after "z".
        wait_for_bytes(&written, b"\x1b[1;3R\x1b[2;3R").await;
        assert_eq!(
            lock(&session.screen).vt.cursor(),
            (3, 1),
            "the whole chunk still reaches the grid"
        );
    }

    #[test]
    fn the_cursor_report_is_one_based() {
        assert_eq!(cursor_report(0, 0), "\x1b[1;1R");
        assert_eq!(cursor_report(9, 4), "\x1b[5;10R");
    }

    /// A Windows console nobody views still reports its exit and keeps its
    /// last output: the exit watcher closes the console once the shell ends,
    /// and the daemon answers the console's startup cursor query.
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unviewed_windows_console_reports_its_exit() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let mut command = portable_pty::CommandBuilder::new("cmd.exe");
        command.args(["/d", "/c", "echo rein-done& exit /b 3"]);
        let child = pty.slave.spawn_command(command).expect("spawn child");
        drop(pty.slave);
        let reader = pty.master.try_clone_reader().expect("pty reader");
        let writer = pty.master.take_writer().expect("pty writer");
        let session = Arc::new(Session::new(
            TerminalId::new("term_windows_unviewed"),
            1,
            None,
            HostId::new("host_test"),
            "C:\\".into(),
            "cmd.exe".into(),
            80,
            24,
            pty.master,
            child,
            writer,
        ));
        session.start_reader(reader);
        let mut exit = session.exit_watch();
        let exit = tokio::time::timeout(Duration::from_secs(20), exit.wait_for(Option::is_some))
            .await
            .expect("an unviewed console reports its exit")
            .expect("exit watch")
            .clone()
            .expect("exit");
        assert_eq!(exit.status, 3);
        assert!(
            session.snapshot().text().contains("rein-done"),
            "the last output is drained before the exit"
        );
    }

    #[test]
    fn answers_are_identified_by_position_and_ordinal() {
        let mut answers = AnsweredQueries::default();
        assert!(answers.accept(3, 0), "the first answer in a chunk");
        assert!(!answers.accept(3, 0), "the same answer is a duplicate");
        assert!(answers.accept(3, 1), "another answer in the same chunk");
        assert!(answers.accept(5, 0), "an unanswered older chunk");
        assert!(!answers.accept(5, 0));
    }

    #[test]
    fn answered_memory_stays_bounded() {
        let mut answers = AnsweredQueries::default();
        for position in 1..=ANSWERED_CHUNKS as u64 {
            assert!(answers.accept(position, 0));
        }
        assert_eq!(answers.recent.len(), ANSWERED_CHUNKS);
        // One more chunk pushes the oldest out; its answers become old.
        assert!(answers.accept(ANSWERED_CHUNKS as u64 + 1, 0));
        assert_eq!(answers.recent.len(), ANSWERED_CHUNKS);
        assert!(!answers.accept(1, 0), "the evicted chunk is forgotten");
        assert!(answers.accept(ANSWERED_CHUNKS as u64 + 1, 1));
    }

    #[test]
    fn a_late_reply_never_evicts_a_newer_chunk() {
        let mut answers = AnsweredQueries::default();
        // Fill the window with chunks 100..=163.
        for position in 100..100 + ANSWERED_CHUNKS as u64 {
            assert!(answers.accept(position, 0));
        }
        // A reply for chunk 99 arrives late. It is the oldest candidate, so it
        // is the one retired; the tracked chunks stay.
        assert!(
            !answers.accept(99, 0),
            "the incoming older chunk is the one that ages out"
        );
        assert!(answers.is_answered(100, 0), "chunk 100 stays recorded");
        assert!(
            !answers.accept(100, 0),
            "a still-tracked chunk's answer is not written twice"
        );
        assert!(
            answers.accept(100, 1),
            "chunk 100's other answers are still tracked"
        );
    }

    /// A writer that holds the first write until the test releases it, so a
    /// second connection's write can be observed waiting.
    struct GatedWriter {
        started: Option<std::sync::mpsc::Sender<()>>,
        release: std::sync::mpsc::Receiver<()>,
        written: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for GatedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if let Some(started) = self.started.take() {
                let _ = started.send(());
                let _ = self.release.recv();
            }
            lock(&self.written).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn acceptance_and_write_are_one_critical_section() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (second_started_tx, second_started_rx) = std::sync::mpsc::channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer: Mutex<Option<Box<dyn Write + Send>>> =
            Mutex::new(Some(Box::new(GatedWriter {
                started: Some(started_tx),
                release: release_rx,
                written: Arc::clone(&written),
            })));
        let (first_viewer, _first_rx) = attached_viewer(10);
        let (second_viewer, _second_rx) = attached_viewer(10);
        let (viewers, answers) = input_state(&[(1, first_viewer), (2, second_viewer)]);

        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                write_input_locked(
                    &writer,
                    &viewers,
                    &answers,
                    1,
                    b"3",
                    QueryReply::At {
                        position: 3,
                        ordinal: 0,
                    },
                )
            });
            // Every step whose failure would leave a writer parked on the gate
            // is recorded, not asserted yet: the gate is released and both
            // writers are joined before anything is checked.
            let started = started_rx.recv_timeout(Duration::from_secs(5));

            let second = scope.spawn(|| {
                let _ = second_started_tx.send(());
                write_input_locked(
                    &writer,
                    &viewers,
                    &answers,
                    2,
                    b"4",
                    QueryReply::At {
                        position: 4,
                        ordinal: 0,
                    },
                )
            });
            let second_started = second_started_rx.recv_timeout(Duration::from_secs(5));
            if started.is_ok() && second_started.is_ok() {
                std::thread::sleep(Duration::from_millis(100));
            }
            // Observe only; the writers are released and joined before any of
            // this is asserted, so a failure cannot leave a thread parked.
            let second_wrote = !lock(&written).is_empty();
            let waiting_recorded = lock(&answers).is_answered(4, 0);

            let _ = release_tx.send(());
            let first = first.join();
            let second = second.join();

            started.expect("the first write must start");
            second_started.expect("the second write must start");
            first.expect("first thread").expect("first write");
            second.expect("second thread").expect("second write");

            assert!(!second_wrote, "the second write must wait for the first");
            assert!(
                !waiting_recorded,
                "a reply still waiting for the writer must not enter the answered record"
            );
        });

        assert_eq!(&*lock(&written), b"34", "writes keep the accepted order");
        assert!(
            lock(&answers).is_answered(4, 0),
            "the released reply is recorded once it is written"
        );
    }

    /// A writer whose first write fails, then works.
    struct FailOnceWriter {
        failed: bool,
        written: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for FailOnceWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if !self.failed {
                self.failed = true;
                return Err(std::io::Error::other("the PTY write failed"));
            }
            lock(&self.written).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn fail_once_writer(written: &Arc<Mutex<Vec<u8>>>) -> Mutex<Option<Box<dyn Write + Send>>> {
        Mutex::new(Some(Box::new(FailOnceWriter {
            failed: false,
            written: Arc::clone(written),
        })))
    }

    #[test]
    fn a_failed_write_does_not_record_the_answer() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = fail_once_writer(&written);
        let (first_viewer, _first_rx) = attached_viewer(10);
        let (second_viewer, _second_rx) = attached_viewer(10);
        let (viewers, answers) = input_state(&[(1, first_viewer), (2, second_viewer)]);

        write_input_locked(
            &writer,
            &viewers,
            &answers,
            1,
            b"iFIRST",
            QueryReply::At {
                position: 3,
                ordinal: 0,
            },
        )
        .expect_err("the failing write is reported");
        assert!(
            !lock(&answers).is_answered(3, 0),
            "a failed write must not claim the answer"
        );

        write_input_locked(
            &writer,
            &viewers,
            &answers,
            2,
            b"iSECOND",
            QueryReply::At {
                position: 3,
                ordinal: 0,
            },
        )
        .expect("the other viewer's answer is written");
        assert_eq!(
            &*lock(&written),
            b"iSECOND",
            "the failed reply never reached the shell; the valid one did"
        );
        assert!(lock(&answers).is_answered(3, 0));
    }

    #[test]
    fn a_failed_write_does_not_take_the_legacy_owner() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = fail_once_writer(&written);
        let (old_viewer, _old_rx) = attached_viewer(10);
        let (new_viewer, _new_rx) = attached_viewer(10);
        let (viewers, answers) = input_state(&[(1, old_viewer), (2, new_viewer)]);
        lock(&viewers)
            .get_mut(&1)
            .expect("the old viewer")
            .reply_positions = false;

        write_input_locked(
            &writer,
            &viewers,
            &answers,
            1,
            b"iOLD",
            QueryReply::Unpositioned,
        )
        .expect_err("the failing write is reported");
        assert!(
            !lock(&viewers).get(&1).expect("the old viewer").legacy_owner,
            "a failed write must not take the legacy owner role"
        );

        // The old viewer's valid answer would be dropped if the failed one had
        // taken ownership, leaving the query unanswered.
        write_input_locked(
            &writer,
            &viewers,
            &answers,
            2,
            b"iNEW",
            QueryReply::At {
                position: 3,
                ordinal: 0,
            },
        )
        .expect("the positioned viewer's answer is written");
        assert_eq!(&*lock(&written), b"iNEW");
        assert!(lock(&viewers).get(&2).expect("the new viewer").legacy_owner);
    }

    /// A writer that records every byte written to it.
    struct RecordingWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for RecordingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            lock(&self.0).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn recording_writer(written: &Arc<Mutex<Vec<u8>>>) -> Mutex<Option<Box<dyn Write + Send>>> {
        Mutex::new(Some(Box::new(RecordingWriter(Arc::clone(written)))))
    }

    /// A viewer entry that attached at `snapshot` and was then sent `sent`.
    fn viewer_since_snapshot(snapshot: u64, sent: u64) -> (Arc<Viewer>, mpsc::Receiver<Outbound>) {
        let (viewer, rx) = viewer();
        viewer.reset_credit(snapshot);
        for seq in snapshot + 1..=sent {
            viewer.record_sent(seq, 1);
        }
        (viewer, rx)
    }

    /// A viewer sent `raw` as output and then resynced from a snapshot at
    /// `snapshot`, so the positions between them arrived only inside it.
    fn viewer_sent_then_resynced(
        raw: u64,
        snapshot: u64,
    ) -> (Arc<Viewer>, mpsc::Receiver<Outbound>) {
        let (viewer, rx) = viewer();
        for seq in 1..=raw {
            viewer.record_sent(seq, 1);
        }
        viewer.ack(raw);
        viewer.begin_resync();
        viewer.record_snapshot_sent(snapshot);
        (viewer, rx)
    }

    /// A reply naming the chunk where its query started.
    fn at(position: u64, ordinal: u64) -> QueryReply {
        QueryReply::At { position, ordinal }
    }

    #[test]
    fn one_query_is_written_once_whatever_order_two_viewers_answer_in() {
        // Chunk 5 ends inside a query; chunk 6 finishes it and asks a second.
        // One viewer saw chunk 5 raw and the other attached with it folded
        // into its snapshot, so only the early viewer can name the first query.
        // The second query keeps the same identity for both.
        let replies: [(ViewerId, &[u8], QueryReply); 3] = [
            (2, b"Y", at(6, 0)),
            (1, b"X", at(5, 0)),
            (1, b"Y", at(6, 0)),
        ];
        for late_first in [false, true] {
            let written = Arc::new(Mutex::new(Vec::new()));
            let writer = recording_writer(&written);
            // The early viewer saw chunk 5 raw; the late one attached with it
            // in its snapshot. Both have chunk 6 by the time they answer, so
            // only the identities decide what is a duplicate.
            let (early, _early_rx) = attached_viewer(6);
            let (late, _late_rx) = viewer_since_snapshot(5, 6);
            let (viewers, answers) = input_state(&[(1, early), (2, late)]);

            // The late viewer's answer arrives either before the early
            // viewer's or after it; both orders must write each query once.
            let order: [usize; 3] = if late_first { [0, 1, 2] } else { [1, 2, 0] };
            for index in order {
                let (viewer, bytes, reply) = replies[index];
                write_input_locked(&writer, &viewers, &answers, viewer, bytes, reply)
                    .expect("the input is written");
            }

            let written = lock(&written);
            assert_eq!(
                written.len(),
                2,
                "one write per query; two viewers cannot duplicate an answer"
            );
            let text = std::str::from_utf8(&written).expect("ascii");
            assert_eq!(
                text,
                if late_first { "YX" } else { "XY" },
                "the first accepted answer to each query is the one written"
            );
        }
    }

    #[test]
    fn a_stalled_viewer_catching_up_cannot_answer_a_query_twice() {
        // The reproduction: chunk 5 ends with `ESC[?12`, chunk 6 is
        // `;2$p ESC[?25$p`. A stalls at 5; B attaches with 5 in its snapshot
        // and answers the chunk-6 query as `(6, 0)`. When A catches up it
        // answers the chunk-5 query as `(5, 0)` and the same chunk-6 query as
        // `(6, 0)` again, which the record must drop.
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = recording_writer(&written);
        let (stalled, _stalled_rx) = attached_viewer(5);
        let (attached, _attached_rx) = viewer_since_snapshot(5, 6);
        let (viewers, answers) = input_state(&[(1, stalled), (2, attached)]);

        write_input_locked(&writer, &viewers, &answers, 2, b"Y", at(6, 0))
            .expect("the attached viewer's answer is written");
        assert_eq!(&*lock(&written), b"Y");

        // A catches up with chunk 6 before answering.
        lock(&viewers)
            .get(&1)
            .expect("the stalled viewer")
            .viewer
            .record_sent(6, 1);
        write_input_locked(&writer, &viewers, &answers, 1, b"X", at(5, 0))
            .expect("the earlier query is still answered");
        write_input_locked(&writer, &viewers, &answers, 1, b"Y", at(6, 0))
            .expect("a duplicate is dropped without failing the connection");

        assert_eq!(
            &*lock(&written),
            b"YX",
            "every query is answered exactly once, in arrival order"
        );
    }

    #[test]
    fn a_raw_chunk_stays_answerable_after_a_later_resync() {
        // B parsed chunk 5 as raw output, then was resynced at 8, so 6..=8
        // arrived only inside the snapshot. A attached with 7 in its snapshot
        // and never parsed 5 raw. B's answer for 5 is the one that saw the
        // query; A's claim must give way to it instead of dropping both.
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = recording_writer(&written);
        let (resynced, _resynced_rx) = viewer_sent_then_resynced(5, 8);
        let (attached, _attached_rx) = viewer();
        attached.reset_credit(7);
        let (viewers, answers) = input_state(&[(1, resynced), (2, attached)]);

        write_input_locked(&writer, &viewers, &answers, 2, b"iATTACHED", at(5, 0))
            .expect("a snapshot-only claim gives way without failing the connection");
        write_input_locked(&writer, &viewers, &answers, 1, b"iRESYNCED", at(5, 0))
            .expect("the chunk parsed raw before the resync is still answerable");

        assert_eq!(
            &*lock(&written),
            b"iRESYNCED",
            "the viewer that parsed chunk 5 raw answers it, exactly once"
        );
    }

    #[test]
    fn two_viewers_that_parsed_the_chunk_raw_answer_it_once_after_a_resync() {
        // Both viewers parsed chunk 5 (its last query ended inside `OSC 10;?`)
        // and both were resynced at 10. Neither position is snapshot-only, so
        // both claims are accepted and the shared identity keeps one write.
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = recording_writer(&written);
        let (first, _first_rx) = viewer_sent_then_resynced(5, 10);
        let (second, _second_rx) = viewer_sent_then_resynced(5, 10);
        let (viewers, answers) = input_state(&[(1, first), (2, second)]);

        write_input_locked(&writer, &viewers, &answers, 1, b"iFIRST", at(5, 0))
            .expect("the first viewer's claim is accepted");
        write_input_locked(&writer, &viewers, &answers, 2, b"iSECOND", at(5, 0))
            .expect("the duplicate is dropped without failing the connection");

        assert_eq!(
            &*lock(&written),
            b"iFIRST",
            "two viewers that parsed the chunk raw still write one answer"
        );
        assert!(lock(&answers).is_answered(5, 0));
    }

    #[test]
    fn a_resynced_viewer_answers_a_query_only_it_saw_raw() {
        // A parsed chunk 5 raw and was then resynced at 10; it completes the
        // split query, naming it (5, 0). B attached fresh with 7 in its
        // snapshot and never parsed 5 raw. A's claim is its own: B has no raw
        // bytes for 5, so dropping it would leave the shell with no answer.
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = recording_writer(&written);
        let (resynced, _resynced_rx) = viewer_sent_then_resynced(5, 10);
        let (fresh, _fresh_rx) = viewer();
        fresh.reset_credit(7);
        let (viewers, answers) = input_state(&[(1, resynced), (2, fresh)]);

        write_input_locked(&writer, &viewers, &answers, 1, b"iCOMPLETE", at(5, 0))
            .expect("the only viewer that parsed the query raw answers it");

        assert_eq!(
            &*lock(&written),
            b"iCOMPLETE",
            "a snapshot-only position with no other raw parser is still answerable"
        );
    }

    #[test]
    fn a_resynced_owner_answers_its_first_chunk_in_mixed_mode() {
        // A legacy client cannot name positions, so the positioned viewer owns
        // replies while it is attached. After a resync its first raw chunk is
        // answerable: the answer's position is the chunk where its query
        // started, which the legacy viewer would not name at all.
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = recording_writer(&written);
        let (owner, _owner_rx) = viewer_since_snapshot(7, 8);
        let (legacy, _legacy_rx) = attached_viewer(8);
        let (viewers, answers) = input_state(&[(1, owner), (2, legacy)]);
        {
            let mut viewers = lock(&viewers);
            viewers
                .get_mut(&1)
                .expect("the positioned owner")
                .legacy_owner = true;
            viewers
                .get_mut(&2)
                .expect("the legacy viewer")
                .reply_positions = false;
        }

        write_input_locked(&writer, &viewers, &answers, 1, b"iOWN", at(8, 0))
            .expect("the positioned owner's first chunk after a resync is answerable");

        assert_eq!(&*lock(&written), b"iOWN");
        assert!(lock(&answers).is_answered(8, 0));
        assert!(
            lock(&viewers)
                .get(&1)
                .expect("the positioned owner")
                .legacy_owner,
            "the role stays with the viewer that wrote the answer"
        );
    }

    #[test]
    fn the_legacy_owner_answers_a_snapshot_only_chunk_a_non_owner_has_raw() {
        // A owns replies and parsed 1..=3 raw before a resync at 8, so chunk 6
        // reached it only inside the snapshot. Legacy B, which is not the
        // owner, has 1..=8 raw, but B's unpositioned reply can never be
        // written while A owns. A's claim must not give way to an answer that
        // cannot come: dropping both would leave the shell unanswered.
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = recording_writer(&written);
        let (owner, _owner_rx) = viewer_sent_then_resynced(3, 8);
        let (legacy, _legacy_rx) = viewer_since_snapshot(0, 8);
        let (viewers, answers) = input_state(&[(1, owner), (2, legacy)]);
        {
            let mut viewers = lock(&viewers);
            viewers
                .get_mut(&1)
                .expect("the positioned owner")
                .legacy_owner = true;
            viewers
                .get_mut(&2)
                .expect("the legacy viewer")
                .reply_positions = false;
        }

        write_input_locked(&writer, &viewers, &answers, 1, b"iOWN", at(6, 0))
            .expect("the owner answers the query it only saw in its snapshot");
        write_input_locked(
            &writer,
            &viewers,
            &answers,
            2,
            b"iLEGACY",
            QueryReply::Unpositioned,
        )
        .expect("the non-owner's reply is dropped without failing the connection");

        assert_eq!(
            &*lock(&written),
            b"iOWN",
            "the only viewer that can answer writes exactly one answer"
        );
        assert!(lock(&answers).is_answered(6, 0));
    }

    #[test]
    fn the_legacy_owner_does_not_give_way_to_a_positioned_viewer_that_cannot_write() {
        // The same layout with a positioned non-owner: it parsed 1..=8 raw,
        // but while A owns replies its positioned answer is dropped too, so
        // only A's snapshot-only claim can answer chunk 6.
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = recording_writer(&written);
        let (owner, _owner_rx) = viewer_sent_then_resynced(3, 8);
        let (positioned, _positioned_rx) = viewer_since_snapshot(0, 8);
        let (legacy, _legacy_rx) = attached_viewer(8);
        let (viewers, answers) = input_state(&[(1, owner), (2, positioned), (3, legacy)]);
        {
            let mut viewers = lock(&viewers);
            viewers
                .get_mut(&1)
                .expect("the positioned owner")
                .legacy_owner = true;
            viewers
                .get_mut(&3)
                .expect("the legacy viewer")
                .reply_positions = false;
        }

        write_input_locked(&writer, &viewers, &answers, 1, b"iOWN", at(6, 0))
            .expect("the owner answers the query it only saw in its snapshot");
        write_input_locked(&writer, &viewers, &answers, 2, b"iOTHER", at(6, 0))
            .expect("a positioned non-owner's reply is dropped");

        assert_eq!(
            &*lock(&written),
            b"iOWN",
            "a claim never gives way to a viewer the owner rule blocks"
        );
        assert!(lock(&answers).is_answered(6, 0));
    }

    #[test]
    fn a_first_reply_from_a_snapshot_only_claimant_gives_way_only_to_a_positioned_viewer() {
        // Before any owner is set, an unpositioned reply names no position: its
        // bytes may answer a different query than the one the claim names, and
        // the claimed query could be left without an answer. So it must not
        // displace a snapshot-only claim. A viewer that names positions and has
        // the chunk raw can answer the claimed query, so the claim does give
        // way to it. Exactly one write happens in either layout.
        for positioned_raw_viewer in [false, true] {
            let written = Arc::new(Mutex::new(Vec::new()));
            let writer = recording_writer(&written);
            // The claimant parsed 1..=3 raw and was resynced at 8, so chunk 6
            // reached it only inside the snapshot.
            let (claimant, _claimant_rx) = viewer_sent_then_resynced(3, 8);
            // The legacy viewer has 1..=8 raw but names no position.
            let (legacy, _legacy_rx) = viewer_since_snapshot(0, 8);
            // The positioned viewer has 6..=8 raw and can name the answer.
            let (positioned, _positioned_rx) = viewer_since_snapshot(5, 8);
            let attached = if positioned_raw_viewer {
                vec![(1, claimant), (2, legacy), (3, positioned)]
            } else {
                vec![(1, claimant), (2, legacy)]
            };
            let (viewers, answers) = input_state(&attached);
            lock(&viewers)
                .get_mut(&2)
                .expect("the legacy viewer")
                .reply_positions = false;

            write_input_locked(&writer, &viewers, &answers, 1, b"iCLAIM", at(6, 0))
                .expect("a claim is dropped or written without failing the connection");
            if positioned_raw_viewer {
                write_input_locked(&writer, &viewers, &answers, 3, b"iRAW", at(6, 0))
                    .expect("the positioned viewer answers the chunk it parsed raw");
            } else {
                write_input_locked(
                    &writer,
                    &viewers,
                    &answers,
                    2,
                    b"iLEGACY",
                    QueryReply::Unpositioned,
                )
                .expect("the unpositioned reply is dropped without failing the connection");
            }

            let written = lock(&written);
            assert_eq!(
                &**written,
                if positioned_raw_viewer {
                    b"iRAW".as_slice()
                } else {
                    b"iCLAIM".as_slice()
                },
                "one write either way: the claim survives an unpositioned viewer and \
                 gives way to a positioned one (positioned={positioned_raw_viewer})"
            );
            assert!(
                lock(&answers).is_answered(6, 0),
                "the answer is recorded once"
            );
        }
    }

    #[test]
    fn a_query_a_snapshot_carried_is_answered_once_by_whoever_parsed_it() {
        // Chunk 5 is `ESC[5n ESC[6` and chunk 6 is `n`. The raw viewer (1)
        // answers the status query as `(5, 0)` and the cursor query as
        // `(5, 1)`. The late viewer (2) attached with chunk 5 in its
        // snapshot, whose tail carried `ESC[6`; it never saw the status
        // query, so it names its cursor answer from the carried range.
        let session = output_session();
        session.push_output(b"\x1b[5n\x1b[6");
        let snapshot = session.snapshot();
        assert!(
            snapshot.ansi.ends_with(b"\x1b[6"),
            "the snapshot carries the query"
        );
        let carried = at(snapshot.seq, SNAPSHOT_ORDINAL_BASE);
        assert_eq!(snapshot.seq, 1);

        // Both attached, in either order: the raw viewer's answer is the one
        // written, once.
        for late_first in [false, true] {
            let written = Arc::new(Mutex::new(Vec::new()));
            let writer = recording_writer(&written);
            // It parsed chunks 1 and 2 raw.
            let (raw, _raw_rx) = viewer_since_snapshot(0, 2);
            let (late, _late_rx) = viewer_since_snapshot(1, 2);
            let (viewers, answers) = input_state(&[(1, raw), (2, late)]);
            write_input_locked(&writer, &viewers, &answers, 1, b"S", at(1, 0))
                .expect("the status answer");
            if late_first {
                write_input_locked(&writer, &viewers, &answers, 2, b"c", carried)
                    .expect("dropped without failing the connection");
            }
            write_input_locked(&writer, &viewers, &answers, 1, b"C", at(1, 1))
                .expect("the cursor answer");
            if !late_first {
                write_input_locked(&writer, &viewers, &answers, 2, b"c", carried)
                    .expect("dropped without failing the connection");
            }
            assert_eq!(&*lock(&written), b"SC", "late_first={late_first}");
        }

        // The raw viewer answered the status query and left before chunk 6:
        // the late viewer is now the only one that can answer the cursor
        // query. Named `(5, 0)` it would collide with the status answer and
        // be dropped; from the carried range it is written.
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = recording_writer(&written);
        let (raw, _raw_rx) = viewer_since_snapshot(0, 1);
        let (late, _late_rx) = viewer_since_snapshot(1, 2);
        let (viewers, answers) = input_state(&[(1, raw), (2, late)]);
        write_input_locked(&writer, &viewers, &answers, 1, b"S", at(1, 0)).expect("status");
        lock(&viewers).remove(&1);
        write_input_locked(&writer, &viewers, &answers, 2, b"x", at(1, 0))
            .expect("dropped without failing the connection");
        assert_eq!(&*lock(&written), b"S", "a colliding identity is dropped");
        write_input_locked(&writer, &viewers, &answers, 2, b"C", carried).expect("cursor");
        assert_eq!(&*lock(&written), b"SC");

        // Two viewers that started from the same snapshot share the identity.
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = recording_writer(&written);
        let (first, _first_rx) = viewer_since_snapshot(1, 2);
        let (second, _second_rx) = viewer_since_snapshot(1, 2);
        let (viewers, answers) = input_state(&[(1, first), (2, second)]);
        for viewer in [1, 2] {
            write_input_locked(&writer, &viewers, &answers, viewer, b"C", carried)
                .expect("written once, dropped once");
        }
        assert_eq!(&*lock(&written), b"C");
        assert!(lock(&answers).is_answered(1, SNAPSHOT_ORDINAL_BASE));
        assert!(!lock(&answers).is_answered(1, 0));
        assert!(!lock(&answers).is_answered(1, SNAPSHOT_ORDINAL_BASE + 1));
    }

    /// A killer that counts how often it was asked to end the shell.
    #[derive(Debug)]
    struct CountingKiller {
        kills: Arc<AtomicU64>,
    }

    impl portable_pty::ChildKiller for CountingKiller {
        fn kill(&mut self) -> std::io::Result<()> {
            self.kills.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(Self {
                kills: Arc::clone(&self.kills),
            })
        }
    }

    /// A child that never exits on its own and never reports a pid.
    #[derive(Debug)]
    struct IdleChild {
        kills: Arc<AtomicU64>,
    }

    impl portable_pty::ChildKiller for IdleChild {
        fn kill(&mut self) -> std::io::Result<()> {
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(CountingKiller {
                kills: Arc::clone(&self.kills),
            })
        }
    }

    impl portable_pty::Child for IdleChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Ok(None)
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            Err(std::io::Error::other("the test child never exits"))
        }

        fn process_id(&self) -> Option<u32> {
            None
        }

        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    /// A shell that ignores the hangup: `kill` is delivered, the child records
    /// it and keeps running, and no process group is known.
    #[cfg(unix)]
    #[derive(Debug)]
    struct StubbornChild {
        pid: u32,
        kills: Arc<AtomicU64>,
    }

    #[cfg(unix)]
    impl portable_pty::ChildKiller for StubbornChild {
        fn kill(&mut self) -> std::io::Result<()> {
            // The SIGHUP that portable-pty sends on Unix is ignored by this
            // shell, so the process is still running after the call returns.
            self.kills.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(CountingKiller {
                kills: Arc::clone(&self.kills),
            })
        }
    }

    #[cfg(unix)]
    impl portable_pty::Child for StubbornChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Ok(None)
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            Err(std::io::Error::other("the test child never exits"))
        }

        fn process_id(&self) -> Option<u32> {
            Some(self.pid)
        }

        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    /// A child whose handle kill fails, as an already reaped one does.
    #[derive(Debug)]
    struct UnkillableChild {
        kills: Arc<AtomicU64>,
    }

    impl portable_pty::ChildKiller for UnkillableChild {
        fn kill(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("the child handle refused the kill"))
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(CountingKiller {
                kills: Arc::clone(&self.kills),
            })
        }
    }

    impl portable_pty::Child for UnkillableChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Ok(None)
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            Err(std::io::Error::other("the test child never exits"))
        }

        fn process_id(&self) -> Option<u32> {
            None
        }

        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    /// Records the signals a close sends instead of delivering them.
    #[derive(Debug, Default)]
    struct RecordedSignals {
        hangups: Mutex<Vec<i32>>,
        groups: Mutex<Vec<(i32, Signal)>>,
        pids: Mutex<Vec<(Option<i32>, Signal)>>,
    }

    impl CloseSignals for RecordedSignals {
        fn hangup(&self, pid: i32) -> bool {
            lock(&self.hangups).push(pid);
            true
        }

        fn group(&self, pgid: i32, signal: Signal) {
            lock(&self.groups).push((pgid, signal));
        }

        fn pid(&self, pid: Option<i32>, signal: Signal) {
            lock(&self.pids).push((pid, signal));
        }
    }

    /// A shell that exits during the hangup grace and records any later
    /// attempt to end it through the child handle.
    #[derive(Debug)]
    struct ReapThenRecordKillChild {
        pid: u32,
        kills: Arc<AtomicU64>,
    }

    impl portable_pty::ChildKiller for ReapThenRecordKillChild {
        fn kill(&mut self) -> std::io::Result<()> {
            // On Unix this stand-in for `child.kill()` is the SIGHUP by pid
            // that portable-pty sends; a reaped shell must not receive it.
            self.kills.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(Self {
                pid: self.pid,
                kills: Arc::clone(&self.kills),
            })
        }
    }

    impl portable_pty::Child for ReapThenRecordKillChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Ok(Some(portable_pty::ExitStatus::with_exit_code(0)))
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            Err(std::io::Error::other("the child was already reaped"))
        }

        fn process_id(&self) -> Option<u32> {
            Some(self.pid)
        }

        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    /// A shell that is still running until `kill()`, which reaps it inside
    /// the call the way portable-pty's Unix `kill` polls `try_wait`.
    #[cfg(unix)]
    #[derive(Debug)]
    struct ReapedByKillChild {
        pid: u32,
        killed: Arc<std::sync::atomic::AtomicBool>,
    }

    #[cfg(unix)]
    impl portable_pty::ChildKiller for ReapedByKillChild {
        fn kill(&mut self) -> std::io::Result<()> {
            self.killed.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(Self {
                pid: self.pid,
                killed: Arc::clone(&self.killed),
            })
        }
    }

    #[cfg(unix)]
    impl portable_pty::Child for ReapedByKillChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Ok(self
                .killed
                .load(Ordering::SeqCst)
                .then(|| portable_pty::ExitStatus::with_exit_code(0)))
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            Err(std::io::Error::other("the child was already reaped"))
        }

        fn process_id(&self) -> Option<u32> {
            Some(self.pid)
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_reap_inside_the_primary_kill_is_published_before_the_lock_is_released() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut session = Session::new(
            TerminalId::new("term_reaped_by_kill"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(ReapedByKillChild {
                pid: 4_000_005,
                killed: Arc::clone(&killed),
            }),
            writer,
        );
        session.signals = Arc::new(RecordedSignals::default()) as Arc<dyn CloseSignals>;
        // No opening hangup wait, so the primary kill is the step that ends
        // (and, inside the call, reaps) the shell.
        session.shell_pid = None;
        session.process_group = None;

        session.end_shell();

        assert!(killed.load(Ordering::SeqCst), "the primary kill ran");
        assert!(
            lock(&session.exit).is_some(),
            "a reap inside kill() must publish the exit before the reap lock is released"
        );
    }

    #[test]
    fn the_independent_killer_ends_the_shell_without_the_child_lock() {
        let kills = Arc::new(AtomicU64::new(0));
        let killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>> =
            Mutex::new(Some(Box::new(CountingKiller {
                kills: Arc::clone(&kills),
            })));

        assert!(kill_through_handle(&killer));
        assert_eq!(kills.load(Ordering::SeqCst), 1);
        let empty: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>> = Mutex::new(None);
        assert!(!kill_through_handle(&empty));
    }

    #[tokio::test]
    async fn close_kills_the_shell_while_the_child_lock_is_busy() {
        use std::time::Instant;

        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let kills = Arc::new(AtomicU64::new(0));
        let session = Arc::new(Session::new(
            TerminalId::new("term_busy_child"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(IdleChild {
                kills: Arc::clone(&kills),
            }),
            writer,
        ));

        // Stand in for the reader thread: hold the child lock until released,
        // as `finish` does inside `wait()`.
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = {
            let session = Arc::clone(&session);
            std::thread::spawn(move || {
                let _held = lock(&session.child);
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.child.try_lock().is_ok() {
            assert!(Instant::now() < deadline, "the child lock must be held");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let started = Instant::now();
        session.kill_with_grace().await;
        let elapsed = started.elapsed();
        let _ = release_tx.send(());
        holder.join().expect("the lock holder joins");

        assert_eq!(
            kills.load(Ordering::SeqCst),
            1,
            "the cloned killer ends the shell while `finish` holds the child"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "close must not wait for the child lock (took {elapsed:?})"
        );
    }

    /// A close never signals the pid of a shell whose exit is published, even
    /// while the child lock is busy. The published exit is the confirmation:
    /// `alive == false` alone is not, because `finish` clears it before the
    /// shell has exited.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_reaped_shell_with_a_busy_child_lock_is_not_signalled_by_pid() {
        use std::time::Instant;

        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let kills = Arc::new(AtomicU64::new(0));
        let mut session = Session::new(
            TerminalId::new("term_reaped_busy_child"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(IdleChild {
                kills: Arc::clone(&kills),
            }),
            writer,
        );
        let signals = Arc::new(RecordedSignals::default());
        session.signals = Arc::clone(&signals) as Arc<dyn CloseSignals>;
        // The exit is published, so the shell was reaped; a pid signal now
        // could reach a process that reused it.
        session.alive.store(false, Ordering::SeqCst);
        *lock(&session.exit) = Some(TerminalExit {
            status: 0,
            signal: None,
            at: Utc::now(),
        });
        let session = Arc::new(session);

        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = {
            let session = Arc::clone(&session);
            std::thread::spawn(move || {
                let _held = lock(&session.child);
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.child.try_lock().is_ok() {
            assert!(Instant::now() < deadline, "the child lock must be held");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        session.kill_with_grace().await;
        let _ = release_tx.send(());
        holder.join().expect("the lock holder joins");

        assert_eq!(
            kills.load(Ordering::SeqCst),
            0,
            "a reaped shell must not get the handle kill's SIGHUP"
        );
        assert!(
            lock(&signals.pids).is_empty(),
            "a reaped shell must not get a pid SIGKILL"
        );
    }

    #[tokio::test]
    async fn a_shell_that_exits_during_the_hangup_grace_is_not_signalled_by_pid() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let kills = Arc::new(AtomicU64::new(0));
        let mut session = Session::new(
            TerminalId::new("term_reaped_close"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(ReapThenRecordKillChild {
                pid: 4_000_001,
                kills: Arc::clone(&kills),
            }),
            writer,
        );
        let signals = Arc::new(RecordedSignals::default());
        session.signals = Arc::clone(&signals) as Arc<dyn CloseSignals>;

        session.kill_with_grace().await;

        assert_eq!(
            lock(&signals.hangups).len(),
            1,
            "the close still hangs up the shell first"
        );
        assert!(
            lock(&session.reaped_status).is_some(),
            "the hangup wait reaped the shell"
        );
        let pids = lock(&signals.pids);
        assert!(
            pids.is_empty(),
            "a reaped pid may belong to another process and must not be signalled: {pids:?}"
        );
        // The primary kill is the other way the same pid is reached: on Unix
        // `child.kill()` sends SIGHUP by pid, so a reap must stop it too. On
        // Windows it holds a process handle and still runs.
        #[cfg(unix)]
        assert_eq!(
            kills.load(Ordering::SeqCst),
            0,
            "the handle kill must not signal a reaped shell's pid"
        );
        #[cfg(windows)]
        assert_eq!(
            kills.load(Ordering::SeqCst),
            1,
            "the Windows handle kill still runs after a reap"
        );
    }

    /// A shell that ignores the hangup is still ended when the session only
    /// *looks* reaped. `finish` clears `alive` before it waits for the shell
    /// without reaping it, so a close that lands in that window sees an
    /// inactive session for a shell that is still running; with no usable
    /// process group, nothing else could reach it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_shell_that_survives_the_hangup_is_still_killed() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let kills = Arc::new(AtomicU64::new(0));
        let mut session = Session::new(
            TerminalId::new("term_hangup_survived"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(StubbornChild {
                pid: 4_000_002,
                kills: Arc::clone(&kills),
            }),
            writer,
        );
        let signals = Arc::new(RecordedSignals::default());
        session.signals = Arc::clone(&signals) as Arc<dyn CloseSignals>;
        // The cached foreground group is missing, so only the handle kill and
        // the pid fallback can end this shell. The reader thread's `finish` has
        // cleared `alive` and is waiting for the shell, with its exit
        // unpublished.
        session.process_group = None;
        session.alive.store(false, Ordering::SeqCst);
        let session = Arc::new(session);

        session.kill_with_grace().await;

        assert_eq!(
            lock(&signals.hangups).len(),
            1,
            "the close still hangs up the shell first"
        );
        assert_eq!(
            kills.load(Ordering::SeqCst),
            1,
            "a shell that ignored the hangup is ended through its handle, not taken for reaped"
        );
        assert!(
            lock(&signals.pids).is_empty(),
            "the handle kill worked, so the pid fallback must not run"
        );
    }

    /// A shell that has already exited when the close's terminate step runs is
    /// reaped and its exit published inside the reap critical section, never
    /// signalled by pid. The status is kept for the exit report.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_shell_that_exited_before_the_close_is_reaped_not_signalled() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let kills = Arc::new(AtomicU64::new(0));
        let mut session = Session::new(
            TerminalId::new("term_reader_reaped"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(ReapThenRecordKillChild {
                pid: 4_000_003,
                kills: Arc::clone(&kills),
            }),
            writer,
        );
        let signals = Arc::new(RecordedSignals::default());
        session.signals = Arc::clone(&signals) as Arc<dyn CloseSignals>;
        // No hangup wait (no shell pid), and the shell has exited while the
        // reader thread has not published its exit yet.
        session.shell_pid = None;
        session.process_group = None;
        session.alive.store(false, Ordering::SeqCst);
        let session = Arc::new(session);

        session.kill_with_grace().await;

        assert!(
            lock(&session.reaped_status).is_some(),
            "the reap the handle found is kept for the exit report"
        );
        assert_eq!(
            kills.load(Ordering::SeqCst),
            0,
            "a reaped shell must not get the handle kill's SIGHUP"
        );
        assert!(
            lock(&signals.pids).is_empty(),
            "a reaped shell must not get a pid SIGKILL"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_shell_reaped_before_the_close_gets_no_hangup_by_pid() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let kills = Arc::new(AtomicU64::new(0));
        let mut session = Session::new(
            TerminalId::new("term_reaped_before_close"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(ReapThenRecordKillChild {
                pid: 4_000_004,
                kills: Arc::clone(&kills),
            }),
            writer,
        );
        let signals = Arc::new(RecordedSignals::default());
        session.signals = Arc::clone(&signals) as Arc<dyn CloseSignals>;
        // The reader thread has finished: `finish` reaped the shell and
        // published its exit, but the cached pid is still set, so a careless
        // close would hang up that pid.
        session.shell_pid = Some(4_000_004);
        session.process_group = None;
        session.alive.store(false, Ordering::SeqCst);
        *lock(&session.exit) = Some(TerminalExit {
            status: 0,
            signal: None,
            at: Utc::now(),
        });
        let session = Arc::new(session);

        session.kill_with_grace().await;

        assert!(
            lock(&signals.hangups).is_empty(),
            "a reaped shell's pid must not get the opening SIGHUP"
        );
        assert_eq!(kills.load(Ordering::SeqCst), 0);
        assert!(lock(&signals.pids).is_empty());
    }

    /// Records every pid-targeted signal and checks the invariant at the
    /// moment it is sent: the reap lock is held and the exit is unpublished.
    /// Unix only: the reap lock guards pid signals, which Windows does not send.
    #[cfg(unix)]
    #[derive(Default)]
    struct GuardedSignals {
        /// Set once the session exists (the recorder is built first so the
        /// session can own it).
        session: Mutex<Option<std::sync::Weak<Session>>>,
        hangups: Mutex<Vec<i32>>,
        pids: Mutex<Vec<(Option<i32>, Signal)>>,
        violations: Mutex<Vec<String>>,
    }

    #[cfg(unix)]
    impl GuardedSignals {
        fn record_pid_target(&self, what: &str) {
            let Some(session) = lock(&self.session).as_ref().and_then(|weak| weak.upgrade()) else {
                return;
            };
            // The signal path holds the reap lock across this call, so a free
            // lock here means the pid was signalled outside its protection.
            if session.reap.try_lock().is_ok() {
                lock(&self.violations).push(format!("{what} was sent without the reap lock"));
            }
            if lock(&session.exit).is_some() {
                lock(&self.violations)
                    .push(format!("{what} was sent after the exit was published"));
            }
        }
    }

    #[cfg(unix)]
    impl CloseSignals for GuardedSignals {
        fn hangup(&self, pid: i32) -> bool {
            self.record_pid_target("the opening hangup");
            lock(&self.hangups).push(pid);
            true
        }

        fn group(&self, _pgid: i32, _signal: Signal) {
            // Group signals are the documented exception: they end the
            // shell's jobs and are allowed after a reap.
        }

        fn pid(&self, pid: Option<i32>, signal: Signal) {
            self.record_pid_target("a pid fallback");
            lock(&self.pids).push((pid, signal));
        }
    }

    /// The exact race GPT reported: the reader thread has waited for the shell
    /// to exit but has not reaped it yet, and a close runs in that pause.
    ///
    /// The shell is still a zombie, so a pid-targeted signal may only go out
    /// while the reap lock shows the exit unpublished. The close then reaps it
    /// and publishes the real status, proving the pid had not been freed when
    /// the signal was sent.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_close_during_the_reader_exit_wait_only_signals_the_unreaped_zombie() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let mut command = portable_pty::CommandBuilder::new("/bin/sh");
        command.args(["-c", "exit 7"]);
        let child = pty.slave.spawn_command(command).expect("spawn child");
        drop(pty.slave);
        let writer = pty.master.take_writer().expect("pty writer");
        let signals = Arc::new(GuardedSignals::default());
        let mut session = Session::new(
            TerminalId::new("term_exit_pause"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            child,
            writer,
        );
        session.signals = Arc::clone(&signals) as Arc<dyn CloseSignals>;
        let session = Arc::new(session);
        *lock(&signals.session) = Some(Arc::downgrade(&session));
        let pid = session.shell_pid.expect("spawned shell pid");

        // This is the pause `finish` has before it reaps: the shell is a
        // zombie and its pid is still ours.
        session.await_shell_exit_without_reaping();
        #[cfg(target_os = "linux")]
        {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .expect("the exited shell is still a zombie");
            let state = stat
                .rsplit(')')
                .next()
                .and_then(|rest| rest.split_whitespace().next());
            assert_eq!(
                state,
                Some("Z"),
                "the reader waited for the shell without reaping it"
            );
        }

        session.kill_with_grace().await;

        assert_eq!(
            *lock(&signals.hangups),
            vec![pid],
            "the opening hangup targets the shell's own pid"
        );
        assert!(
            lock(&signals.pids).is_empty(),
            "the close reaped the shell during the grace, so no pid fallback ran"
        );
        assert!(
            lock(&signals.violations).is_empty(),
            "a pid-targeted signal skipped the reap lock or followed a published exit: {:?}",
            lock(&signals.violations)
        );
        let exit = session.info().exit.expect("the close reports the exit");
        assert_eq!(
            exit.status, 7,
            "the close reaped the same unreaped zombie the hangup reached"
        );
    }

    /// A live shell still gets the opening SIGHUP. A pid is only skipped once
    /// its exit is published, so the closing hangup cannot be lost.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_live_shell_gets_the_opening_hangup() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let kills = Arc::new(AtomicU64::new(0));
        let mut session = Session::new(
            TerminalId::new("term_live_hangup"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(StubbornChild {
                pid: 4_000_005,
                kills: Arc::clone(&kills),
            }),
            writer,
        );
        let signals = Arc::new(RecordedSignals::default());
        session.signals = Arc::clone(&signals) as Arc<dyn CloseSignals>;
        // No process group, and the child never reports an exit on its own.
        session.process_group = None;
        let session = Arc::new(session);

        session.kill_with_grace().await;

        assert_eq!(
            *lock(&signals.hangups),
            vec![4_000_005],
            "a live shell's pid gets the opening SIGHUP"
        );
    }

    #[tokio::test]
    async fn a_failed_handle_kill_still_ends_the_shell_through_the_killer() {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let kills = Arc::new(AtomicU64::new(0));
        let mut session = Session::new(
            TerminalId::new("term_unkillable"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(UnkillableChild {
                kills: Arc::clone(&kills),
            }),
            writer,
        );
        let signals = Arc::new(RecordedSignals::default());
        session.signals = Arc::clone(&signals) as Arc<dyn CloseSignals>;

        session.kill_with_grace().await;

        assert_eq!(
            kills.load(Ordering::SeqCst),
            1,
            "a handle kill that fails falls back to the independent killer"
        );
        assert_eq!(
            &*lock(&signals.pids),
            &[(None, Signal::Kill)],
            "a shell that is still running keeps the pid SIGKILL fallback"
        );
    }
    /// Close signals whose process group is reported gone (or not).
    #[derive(Debug, Default)]
    struct GroupStateSignals {
        alive: bool,
        groups: Mutex<Vec<(i32, Signal)>>,
    }

    impl CloseSignals for GroupStateSignals {
        fn hangup(&self, _pid: i32) -> bool {
            false
        }

        fn group(&self, pgid: i32, signal: Signal) {
            lock(&self.groups).push((pgid, signal));
        }

        fn pid(&self, _pid: Option<i32>, _signal: Signal) {}

        fn group_alive(&self, _pgid: i32) -> bool {
            self.alive
        }
    }

    fn session_with_group(alive: bool) -> (Session, Arc<GroupStateSignals>) {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let mut session = Session::new(
            TerminalId::new("term_group"),
            1,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(ReapedChild),
            writer,
        );
        let signals = Arc::new(GroupStateSignals {
            alive,
            groups: Mutex::new(Vec::new()),
        });
        // Never a real group: the recorder receives every signal.
        session.process_group = Some(0x7fff_fff0);
        session.signals = signals.clone();
        (session, signals)
    }

    #[tokio::test]
    async fn the_term_grace_is_skipped_once_the_group_is_gone() {
        let (gone, signals) = session_with_group(false);
        let started = std::time::Instant::now();
        gone.kill_with_grace().await;
        let elapsed = started.elapsed();
        assert!(
            elapsed < TERM_GRACE,
            "a group that already ended is not given a TERM grace (took {elapsed:?})"
        );
        assert_eq!(
            *lock(&signals.groups),
            [(0x7fff_fff0, Signal::Term), (0x7fff_fff0, Signal::Kill)],
            "TERM and KILL still go out"
        );

        let (running, _signals) = session_with_group(true);
        let started = std::time::Instant::now();
        running.kill_with_grace().await;
        assert!(
            started.elapsed() >= TERM_GRACE,
            "a group with members still gets its TERM grace"
        );
    }

    /// A terminal whose shell hears the hangup but does not exit, so each
    /// close waits out its whole hangup grace.
    fn stubborn_session(manager: &super::super::TerminalManager, index: u32) -> Arc<Session> {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let writer = pty.master.take_writer().expect("pty writer");
        let mut session = Session::new(
            TerminalId::new(format!("term_stubborn_{index}")),
            index,
            None,
            HostId::new("host_test"),
            "/tmp".into(),
            "/bin/sh".into(),
            80,
            24,
            pty.master,
            Box::new(UnexitingChild {
                // Never a real pid: the recorder receives every signal.
                pid: 0x7fff_ff00 + index,
            }),
            writer,
        );
        session.process_group = None;
        session.signals = Arc::new(RecordedSignals::default());
        let session = Arc::new(session);
        lock(&manager.sessions).insert(session.id().clone(), Arc::clone(&session));
        session
    }

    /// A running shell that only exits through its handle kill.
    #[derive(Debug)]
    struct UnexitingChild {
        pid: u32,
    }

    impl portable_pty::ChildKiller for UnexitingChild {
        fn kill(&mut self) -> std::io::Result<()> {
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(Self { pid: self.pid })
        }
    }

    impl portable_pty::Child for UnexitingChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Ok(None)
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            Err(std::io::Error::other("the test child never exits"))
        }

        fn process_id(&self) -> Option<u32> {
            Some(self.pid)
        }

        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    fn test_manager() -> super::super::TerminalManager {
        super::super::TerminalManager::new(
            HostId::new("host_test"),
            Arc::new(super::super::TracingAudit),
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_ends_every_terminal_at_once() {
        let manager = test_manager();
        let sessions: Vec<_> = (1..=4)
            .map(|index| stubborn_session(&manager, index))
            .collect();
        let started = std::time::Instant::now();
        manager.shutdown().await;
        let elapsed = started.elapsed();
        // One after another, four hangup graces take over 8 s.
        assert!(
            elapsed < HANGUP_GRACE * 2,
            "terminals must be closed in parallel (took {elapsed:?})"
        );
        for session in &sessions {
            assert!(session.input.is_closed(), "every terminal was closed");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_waits_for_a_close_already_running() {
        let manager = Arc::new(test_manager());
        let session = stubborn_session(&manager, 1);
        let closing = {
            let manager = Arc::clone(&manager);
            let id = session.id().clone();
            tokio::spawn(async move { manager.close(&id).await })
        };
        // The close has taken the terminal out of the map and is waiting
        // out the hangup grace.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while manager.terminal_count() > 0 {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Dropping the caller does not stop the close either.
        closing.abort();
        manager.shutdown().await;
        assert!(
            session.input.is_closed(),
            "shutdown returned only after the running close ended the terminal"
        );
    }
}
