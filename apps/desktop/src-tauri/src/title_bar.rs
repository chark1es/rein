//! The macOS title bar's geometry and press rules (ADR-133), and which of
//! the Windows system menu's commands are on (ADR-137): pure logic, std
//! only, so its tests run on any host. `window_chrome` applies it.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

/// The view's header row, in points (`--header-height` in tokens.css; a
/// test holds the two equal). The traffic lights centre on it.
pub const HEADER_HEIGHT: f64 = 60.0;

/// How far in from the window's left edge the close button starts, in points.
/// The view leaves 90 px for the lights (`--chrome-inset-w`), as T3 Code does.
pub const TRAFFIC_LIGHTS_X: f64 = 16.0;

/// The close button as AppKit lays it out before tao moves it: its height and
/// how far its bottom edge sits above the bottom of the view that holds it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ButtonMetrics {
    pub height: f64,
    pub bottom: f64,
}

/// The vertical inset to hand tao so the traffic lights' centre lands
/// `centre` points below the window's top, or `None` for metrics that make
/// no sense (the static position in `tauri.macos.conf.json` then stays).
///
/// tao (`inset_traffic_lights`) makes the title-bar container `height + y`
/// tall and leaves each button's own offset from the container's bottom, so
/// a button's top lands `y - bottom` below the window's top and its centre
/// `y - bottom + height / 2`. Both metrics differ between macOS versions, so
/// they are measured, never assumed.
pub fn traffic_light_y(centre: f64, button: ButtonMetrics) -> Option<f64> {
    let y = centre - button.height / 2.0 + button.bottom;
    let sane = button.height > 0.0
        && button.bottom >= 0.0
        && y.is_finite()
        && (0.0..=2.0 * centre).contains(&y);
    sane.then_some(y)
}

/// How far the bottom of a rect (`y`, `height`, in a view's own coordinates)
/// sits above the bottom of that view's bounds (`origin`, `extent` on the
/// y axis), whichever way the view's y axis runs (`flipped`: down from the
/// top; otherwise up from the bottom, AppKit's default).
pub fn bottom_offset(flipped: bool, origin: f64, extent: f64, y: f64, height: f64) -> f64 {
    if flipped {
        origin + extent - (y + height)
    } else {
        y - origin
    }
}

/// Where the lights' centre lands for a tao inset `y`: the inverse of
/// `traffic_light_y`, for the diagnostics log.
pub fn traffic_light_centre(y: f64, button: ButtonMetrics) -> f64 {
    y - button.bottom + button.height / 2.0
}

/// Whether the primary button is among `NSEvent.pressedMouseButtons`.
pub fn primary_held(pressed_buttons: usize) -> bool {
    pressed_buttons & 1 != 0
}

/// Whether a macOS press on the view may drag the window, from AppKit's
/// `clickCount` for it and whether the window is fullscreen: any press but
/// a double-click's second (a triple-click's third drags like a first, as
/// on a native title bar, and the page asks for it), and none in
/// fullscreen, where the window does not move.
pub fn click_count_may_drag(click_count: isize, fullscreen: bool) -> bool {
    click_count != 2 && !fullscreen
}

/// How wide the room the view keeps for the traffic lights is, in points
/// (`--chrome-inset-w` in quiet.css; a test holds the two equal). With the
/// header row's height it is the lights' room: the page covers it with an
/// empty drag region (`.q-lights-room`), so no control is ever there.
pub const LIGHTS_ROOM_WIDTH: f64 = 90.0;

/// Whether a point in the view (points from its top-left corner) is in the
/// traffic lights' room.
pub fn in_lights_room(x: f64, y: f64) -> bool {
    (0.0..LIGHTS_ROOM_WIDTH).contains(&x) && (0.0..HEADER_HEIGHT).contains(&y)
}

/// Whether the shell drags a press itself, without the page: an inactive
/// window's single press in the lights' room. WKWebView never hands an
/// inactive window's first press to the page, so the page cannot ask; the
/// room holds no control, so a press there means the window.
pub fn drags_natively(key: bool, x: f64, y: f64) -> bool {
    !key && in_lights_room(x, y)
}

/// The longest a press may be older than "now" for its time to be trusted,
/// in seconds. A press the page names is younger than a second when it
/// does, so a press older than this can no longer be named.
pub const PRESS_AGE_LIMIT: f64 = 5.0;

/// Both clocks, read together: the wall clock (`wall_ms`, milliseconds since
/// the Unix epoch, what the page's `Date.now()` reads) and the system's
/// uptime (`uptime`, seconds: the monotonic clock `NSEvent.timestamp` runs
/// on, and so WebKit's `event.timeStamp`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clocks {
    pub wall_ms: f64,
    pub uptime: f64,
}

impl Clocks {
    /// The wall clock less the monotonic one, in milliseconds. It stays put
    /// (within a slow slew) until the wall clock is stepped.
    pub fn offset_ms(self) -> f64 {
        self.wall_ms - self.uptime * 1000.0
    }

    fn uptime_ms(self) -> f64 {
        self.uptime * 1000.0
    }
}

/// When a press went down, on the monotonic clock (`uptime_ms`, ms), and the
/// wall clock's offset from it (`offset_ms`) when the shell recorded it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PressTime {
    pub uptime_ms: f64,
    pub offset_ms: f64,
}

/// When a press whose `NSEvent.timestamp` is `event` (seconds of uptime)
/// went down, with the clocks as they read `now`. `None` for an event from
/// the future, a stale one or nonsense.
pub fn press_time(now: Clocks, event: f64) -> Option<PressTime> {
    let age = now.uptime - event;
    let sane =
        now.offset_ms().is_finite() && age.is_finite() && (0.0..=PRESS_AGE_LIMIT).contains(&age);
    sane.then_some(PressTime {
        uptime_ms: event * 1000.0,
        offset_ms: now.offset_ms(),
    })
}

/// How far apart, in milliseconds, the page's and the shell's time for one
/// press may be. Each side rounds to a millisecond; two separate presses
/// (a mouse-down, its mouse-up, another mouse-down) are far further apart.
pub const SAME_PRESS_MS: f64 = 16.0;

/// How far the wall clock's offset from the monotonic one may move, in
/// milliseconds, before the shell takes it as stepped: reading the two
/// clocks one after the other, and a slew over the few seconds a press is
/// trusted (at most 0.5 ms a second), stay well inside it, and a shift this
/// small cannot carry one press's time onto another's (`SAME_PRESS_MS`).
pub const CLOCK_STEP_MS: f64 = 4.0;

/// One native left mouse-down on the main window, as the shell numbers it.
/// Ids only ever grow, so two presses never share one.
pub type PressId = u64;

struct Press<E> {
    id: PressId,
    event: E,
    /// When it went down (`press_time`), if it could be dated.
    at: Option<PressTime>,
    /// Whether it may move the window at all: a press on the view outside
    /// fullscreen that is not a double-click's second press (a
    /// triple-click's third press drags, as a first one does).
    drags: bool,
    /// A drag from it has been started (`claim` or `start`).
    started: bool,
    /// The shell has already tried once more on a drag event (`dragged`).
    retried: bool,
}

/// When the press before the current one went down.
#[derive(Clone, Copy)]
enum Before {
    Nothing,
    At(PressTime),
    Undated,
}

/// The main window's current left press, from its mouse-down to its
/// mouse-up, as the shell's event monitor saw it. `E` is the native event.
///
/// A focused window's page asks to drag from its own `mousedown`, which it
/// decided as the press was dispatched, and names that press by when it
/// went down (`claim`). The request arrives over IPC some time later; by
/// then the press may be released, or a newer press may have replaced it (a
/// quick click on a header, then a held press on a banner's button). It
/// drags only the current press, still held, and only if that press went
/// down at the named time and the press before it did not, so a request can
/// never move the window from any other press.
///
/// The page names a press on the wall clock; the shell keeps each press on
/// the monotonic clock, with the wall clock's offset from it when recorded.
/// If that offset has moved since the current press, or a recent press
/// before it, was recorded (the wall clock was stepped), the page's time
/// may be on either side of the step, so nothing is dragged.
pub struct Presses<E> {
    current: Option<Press<E>>,
    /// When the press before the current one went down.
    before: Before,
    /// When the latest press went down (the next one's `before`).
    latest: Before,
    last: PressId,
}

impl<E> Presses<E> {
    pub const fn new() -> Self {
        Self {
            current: None,
            before: Before::Nothing,
            latest: Before::Nothing,
            last: 0,
        }
    }

    /// A left mouse-down on the main window, which went down at `at` (if it
    /// could be dated) and may move the window if `drags`: it becomes the
    /// current press, under a new id.
    pub fn down(&mut self, event: E, at: Option<PressTime>, drags: bool) -> PressId {
        self.last += 1;
        self.before = self.latest;
        self.latest = at.map_or(Before::Undated, Before::At);
        self.current = Some(Press {
            id: self.last,
            event,
            at,
            drags,
            started: false,
            retried: false,
        });
        self.last
    }

    /// The left mouse-up (or a press elsewhere): no press is current any more.
    pub fn up(&mut self) {
        self.current = None;
    }

    /// The page's request to drag from its press that went down at `at`
    /// (`Date.now()`'s clock), with the clocks as they read `now`: the
    /// current press's id, once, if it is that press, unmistakably.
    pub fn claim(&mut self, at: f64, now: Clocks) -> Option<PressId> {
        let offset = now.offset_ms();
        // The page's time on the monotonic clock, if the wall clock has kept
        // its offset since the presses it is compared with were recorded.
        let at = at - offset;
        if !at.is_finite() {
            return None;
        }
        let same = |time: PressTime| (time.uptime_ms - at).abs() <= SAME_PRESS_MS;
        let steady = |time: PressTime| (time.offset_ms - offset).abs() <= CLOCK_STEP_MS;
        let recent = |time: PressTime| now.uptime_ms() - time.uptime_ms <= PRESS_AGE_LIMIT * 1000.0;
        let doubtful = match self.before {
            Before::Nothing => false,
            // A step since the press before was recorded may have carried
            // its time onto this one's; one older than any press the page
            // can still name cannot be confused with it.
            Before::At(time) => same(time) || (recent(time) && !steady(time)),
            Before::Undated => true,
        };
        let press = self.current.as_mut().filter(|press| {
            press.drags
                && !press.started
                && !doubtful
                && press.at.is_some_and(|time| steady(time) && same(time))
        })?;
        press.started = true;
        Some(press.id)
    }

    /// The shell's own drag from press `id` (`drags_natively`): true, once,
    /// if it is the current press and may move the window.
    pub fn start(&mut self, id: PressId) -> bool {
        let Some(press) = self.current.as_mut() else {
            return false;
        };
        let ok = press.id == id && press.drags && !press.started;
        press.started |= ok;
        ok
    }

    /// The native event to drag with for press `id`, if it is still the
    /// current press and a drag from it was started.
    pub fn held(&self, id: PressId) -> Option<&E> {
        self.current
            .as_ref()
            .filter(|press| press.id == id && press.started)
            .map(|press| &press.event)
    }

    /// A drag event (the button held and moving) on the main window: the
    /// current press's id, once, if a drag from it was started. A drag that
    /// took moves the window without the app seeing these events, so one
    /// arriving means it did not take; the shell tries that press once more.
    pub fn dragged(&mut self) -> Option<PressId> {
        let press = self
            .current
            .as_mut()
            .filter(|press| press.started && !press.retried)?;
        press.retried = true;
        Some(press.id)
    }
}

/// One command of the window's system menu, the one a right-click on a
/// native title bar (or Alt+Space) opens.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemCommand {
    Restore,
    Move,
    Size,
    Minimize,
    Maximize,
    Close,
}

/// The window, as far as its system menu cares.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuWindow {
    pub maximized: bool,
    pub resizable: bool,
    pub minimizable: bool,
    pub maximizable: bool,
}

/// Which of the system menu's commands are on, as Windows sets them for a
/// native title bar: a maximized window can be restored but not moved,
/// sized or maximized again; a normal one the other way round. The menu
/// itself comes from the window (`GetSystemMenu`), but nothing updates its
/// items for a window without a native caption, so the shell does.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn system_menu_items(window: MenuWindow) -> [(SystemCommand, bool); 6] {
    let normal = !window.maximized;
    [
        (SystemCommand::Restore, window.maximized),
        (SystemCommand::Move, normal),
        (SystemCommand::Size, normal && window.resizable),
        (SystemCommand::Minimize, window.minimizable),
        (SystemCommand::Maximize, normal && window.maximizable),
        (SystemCommand::Close, true),
    ]
}

/// The virtual-key code `GetAsyncKeyState` reads for the physical left
/// mouse button (`VK_LBUTTON`).
#[cfg_attr(not(windows), allow(dead_code))]
pub const VK_LBUTTON: i32 = 0x01;
/// The physical right mouse button's virtual-key code (`VK_RBUTTON`).
#[cfg_attr(not(windows), allow(dead_code))]
pub const VK_RBUTTON: i32 = 0x02;

/// The key `GetAsyncKeyState` must read for the primary button.
/// `GetAsyncKeyState` reads the physical buttons, so with the buttons
/// swapped (`GetSystemMetrics(SM_SWAPBUTTON)`, a left-handed mouse) the
/// primary one is the physical right button.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn primary_button_key(swapped: bool) -> i32 {
    if swapped { VK_RBUTTON } else { VK_LBUTTON }
}

/// Whether the primary button is down right now, from `GetSystemMetrics
/// (SM_SWAPBUTTON)` (`swapped`) and `GetAsyncKeyState` (`key_state`): a key
/// is down when the state's most significant bit is set. The low bit
/// ("pressed since the last call") is shared with every other caller and
/// says nothing about now, so it is ignored.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_primary_held(swapped: bool, key_state: impl FnOnce(i32) -> i16) -> bool {
    key_state(primary_button_key(swapped)) < 0
}

/// A point in screen coordinates packed into an `LPARAM` as Win32's
/// `MAKELPARAM` does for mouse messages (`WM_NCLBUTTONDOWN`): x in the low
/// word, y in the high word, each a signed 16-bit value, so a point on a
/// monitor left of or above the primary one (negative x or y) survives
/// `GET_X_LPARAM` / `GET_Y_LPARAM`. A coordinate past what 16 bits hold is
/// clamped, never wrapped onto the other side of the desktop.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn point_lparam(x: i32, y: i32) -> isize {
    let word = |value: i32| u32::from(value.clamp(i16::MIN.into(), i16::MAX.into()) as i16 as u16);
    // `(LPARAM)(DWORD)MAKELONG(x, y)`: the DWORD is zero-extended.
    ((word(y) << 16) | word(x)) as isize
}

/// The point `point_lparam` packed, read back as `GET_X_LPARAM` and
/// `GET_Y_LPARAM` read it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn lparam_point(lparam: isize) -> (i32, i32) {
    let bits = lparam as usize;
    let signed = |word: usize| i32::from((word & 0xFFFF) as u16 as i16);
    (signed(bits), signed(bits >> 16))
}

/// Where in the window a right-click landed, from the page: physical
/// pixels from the webview's top-left corner (the page's CSS position times
/// its `devicePixelRatio`, which counts the zoom too), rounded. `None` for
/// a position no press inside the window can have: negative, past what a
/// packed point holds, or not a number.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn client_point(x: f64, y: f64) -> Option<(i32, i32)> {
    let inside = |value: f64| (0.0..=f64::from(i16::MAX)).contains(&value);
    (inside(x) && inside(y)).then(|| (x.round() as i32, y.round() as i32))
}

/// One primary press as the page numbers it on Windows (ADR-137): `page`
/// is a random id the page drew when it loaded, `seq` counts that page's
/// primary pointer-downs from 1.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagePress {
    pub page: u32,
    pub seq: u64,
}

/// The oldest a press may be, in ms, when the Windows window starts to drag
/// from it: the page sends its request within a frame of the press, and the
/// window's loop handles it a moment later, so only a stalled UI thread gets
/// near this. The page keeps reporting presses for twice as long after a
/// request (`PRESS_REPORT_MS` in `windowChrome.ts`), so the shell hears of
/// every press that comes after one it may still drag.
#[cfg_attr(not(windows), allow(dead_code))]
pub const PAGE_PRESS_MAX_AGE_MS: f64 = 500.0;

/// How far ahead of the shell's wall clock the page's may read, in ms: one
/// clock, read by two processes, each rounding a little.
#[cfg_attr(not(windows), allow(dead_code))]
pub const PAGE_CLOCK_SLACK_MS: f64 = 50.0;

/// The longest the window's loop may take to get to a request, in ms on the
/// monotonic clock, before it no longer drags from it. The page's reports
/// of a release or a newer press that arrive while the loop is stalled queue
/// behind the posted drag, so the shell cannot hear of them in time; it
/// drags only if no long stall happened. The loop normally gets there
/// within a millisecond.
///
/// This narrows the race and does not close it (ADR-137): a person who lets
/// go of the header and presses a control right beside it within this
/// bound, while the loop is that late and those reports still wait behind
/// the drag message, gets the window moved from the control's press.
#[cfg_attr(not(windows), allow(dead_code))]
pub const PAGE_DISPATCH_MAX_MS: f64 = 100.0;

/// The shell's clocks, read together: the wall clock (`wall_ms`, what the
/// page's `Date.now()` reads) and a monotonic one (`mono_ms`, from any
/// fixed start), both in ms.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShellNow {
    pub wall_ms: f64,
    pub mono_ms: f64,
}

/// How far from where it went down a finger's offset may put the window,
/// in physical pixels either way: past any desktop.
#[cfg_attr(not(windows), allow(dead_code))]
pub const TOUCH_OFFSET_MAX: f64 = 65_535.0;

/// A finger's offset from where it went down, from the page (physical
/// pixels), rounded to whole pixels; `None` if it is not a number or past
/// `TOUCH_OFFSET_MAX`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn touch_offset(x: f64, y: f64) -> Option<(i32, i32)> {
    let sane = |value: f64| value.is_finite() && value.abs() <= TOUCH_OFFSET_MAX;
    (sane(x) && sane(y)).then(|| (x.round() as i32, y.round() as i32))
}

/// A finger moving the window (Windows, ADR-137): the touch, and where the
/// window's top-left corner was when it went down.
#[derive(Debug, Clone, Copy)]
struct TouchDrag {
    press: PagePress,
    origin: (i32, i32),
}

/// A request to drag that waits for the window's loop.
#[derive(Debug, Clone, Copy)]
struct PageRequest {
    press: PagePress,
    /// When the press went down, on `Date.now()`'s clock.
    pressed_at: f64,
    /// When the shell took the request, on its monotonic clock.
    taken_mono_ms: f64,
}

/// What the Windows shell knows of the page's primary presses, so a request
/// to drag acts only on the press the page named (ADR-137).
///
/// The page asks to drag from its own mousedown; the window starts the drag
/// only from its message loop, a moment later, after the request has
/// returned. By then the press may be released and a newer one held (a quick
/// click on a header, then a press on a button), and the button's state alone
/// cannot tell the two apart. So the page numbers its presses: the request
/// names its press, and for a while after it the page reports every primary
/// press and release (`report`). The window drags only if the named press is
/// still the newest the page has told of, not released, never dragged
/// before, young, and the loop got to it promptly (`take`).
///
/// Reports may arrive out of order (each is its own IPC request), so the
/// newest wins whatever order they come in: a higher `seq`, and for one
/// press its release over its press. A report from another page (the view
/// reloaded) starts over.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Default)]
pub struct PagePresses {
    /// The newest press the page has told of, and whether it was released.
    latest: Option<(PagePress, bool)>,
    /// The press the window last started to drag from.
    started: Option<PagePress>,
    /// The request waiting for the window's loop.
    pending: Option<PageRequest>,
    /// The finger moving the window, if one is.
    touch: Option<TouchDrag>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl PagePresses {
    pub const fn new() -> Self {
        Self {
            latest: None,
            started: None,
            pending: None,
            touch: None,
        }
    }

    /// The page's report that `press` went down (`down`) or was released.
    pub fn report(&mut self, press: PagePress, down: bool) {
        let released = !down;
        self.latest = Some(match self.latest {
            Some((latest, was)) if latest.page == press.page => {
                if (press.seq, released) > (latest.seq, was) {
                    (press, released)
                } else {
                    (latest, was)
                }
            }
            _ => (press, released),
        });
    }

    fn may_drag(&self, request: PageRequest, now: ShellNow) -> bool {
        let age = now.wall_ms - request.pressed_at;
        let waited = now.mono_ms - request.taken_mono_ms;
        self.latest == Some((request.press, false))
            && self.started != Some(request.press)
            && (-PAGE_CLOCK_SLACK_MS..=PAGE_PRESS_MAX_AGE_MS).contains(&age)
            && (0.0..=PAGE_DISPATCH_MAX_MS).contains(&waited)
    }

    /// The page's request to drag from `press`, which went down at
    /// `pressed_at` (`Date.now()`'s clock), taken `now`. It tells of the
    /// press too (it may arrive before the press's own report). True if it
    /// may drag, and then it waits for `take`.
    pub fn request(&mut self, press: PagePress, pressed_at: f64, now: ShellNow) -> bool {
        self.report(press, true);
        let request = PageRequest {
            press,
            pressed_at,
            taken_mono_ms: now.mono_ms,
        };
        let ok = self.may_drag(request, now);
        self.pending = ok.then_some(request);
        ok
    }

    /// The page's request to move the window with the touch `press`, which
    /// went down at `pressed_at`, taken `now` while the window's top-left
    /// corner was at `origin`. Like `request` it counts as the press's own
    /// report and needs the press to be the newest, not released, never
    /// dragged and young; the button is not checked (a finger is no mouse
    /// button). True if the window now follows that finger (`touch_move`).
    pub fn touch_start(
        &mut self,
        press: PagePress,
        pressed_at: f64,
        now: ShellNow,
        origin: (i32, i32),
    ) -> bool {
        self.report(press, true);
        let age = now.wall_ms - pressed_at;
        let ok = self.latest == Some((press, false))
            && self.started != Some(press)
            && (-PAGE_CLOCK_SLACK_MS..=PAGE_PRESS_MAX_AGE_MS).contains(&age);
        if ok {
            self.started = Some(press);
            self.touch = Some(TouchDrag { press, origin });
        }
        ok
    }

    /// The touch `press` is `x`, `y` physical pixels from where it went
    /// down: where to put the window's top-left corner now, in the same
    /// command (moving a window runs no modal loop, so nothing waits for the
    /// window's loop). `None` unless that touch is the one moving the window,
    /// still the newest press and not ended, and the offset makes sense. So
    /// the drag is over the moment the shell hears of any newer press (its
    /// report, a mouse request, another finger's start): `latest` only ever
    /// moves on, and the page reports the press after a finger whatever its
    /// age.
    pub fn touch_move(&self, press: PagePress, x: f64, y: f64) -> Option<(i32, i32)> {
        let touch = self.touch.filter(|touch| touch.press == press)?;
        if self.latest != Some((press, false)) {
            return None;
        }
        let (dx, dy) = touch_offset(x, y)?;
        Some((
            touch.origin.0.saturating_add(dx),
            touch.origin.1.saturating_add(dy),
        ))
    }

    /// The touch `press` ended: lifted at `lift` (its last offset, as for
    /// `touch_move`), or cancelled (`None`). A lift's last offset moves the
    /// window in this same command; a cancel moves nothing. Either way the
    /// press is released and the finger's drag is over: no later move or
    /// start for it does anything. The spot to put the window's corner at,
    /// if the lift moves it.
    pub fn touch_end(&mut self, press: PagePress, lift: Option<(f64, f64)>) -> Option<(i32, i32)> {
        let spot = lift.and_then(|(x, y)| self.touch_move(press, x, y));
        self.report(press, false);
        if self.touch.is_some_and(|touch| touch.press == press) {
            self.touch = None;
        }
        spot
    }

    /// The window's loop, ready to drag `now`: true, once, if the waiting
    /// request's press is still the newest one, held as far as the page has
    /// said, never dragged, young enough, and the loop got to it within
    /// `PAGE_DISPATCH_MAX_MS`. Either way the request is done.
    pub fn take(&mut self, now: ShellNow) -> bool {
        let Some(request) = self.pending.take() else {
            return false;
        };
        let ok = self.may_drag(request, now);
        if ok {
            self.started = Some(request.press);
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GPT round 1: the system menu opens where the right-click landed, from
    /// the page's position, not wherever the pointer is once the menu runs.
    #[test]
    fn a_right_click_position_from_the_page_is_a_whole_pixel_in_the_window() {
        assert_eq!(client_point(0.0, 0.0), Some((0, 0)));
        // 150% scaling: CSS (40.5, 20) is physical (60.75, 30).
        assert_eq!(client_point(40.5 * 1.5, 20.0 * 1.5), Some((61, 30)));
        assert_eq!(client_point(2559.4, 59.6), Some((2559, 60)));
        for (x, y) in [
            (-1.0, 10.0),
            (10.0, -0.5),
            (f64::NAN, 10.0),
            (10.0, f64::INFINITY),
            (40_000.0, 10.0),
        ] {
            assert_eq!(client_point(x, y), None, "({x}, {y})");
        }
    }

    /// GPT round 1 (ADR-137): tao 0.37.2's `drag_window` posts
    /// `WM_NCLBUTTONDOWN` with the address of a local `POINTS` as its
    /// `LPARAM`. The shell packs the screen point itself, signed, so a press
    /// on a monitor left of or above the primary one keeps its place.
    #[test]
    fn a_screen_point_packs_into_an_lparam_as_makelparam_does() {
        assert_eq!(point_lparam(0, 0), 0);
        assert_eq!(point_lparam(0x12, 0x34), 0x0034_0012);
        assert_eq!(point_lparam(1919, 1079), (1079 << 16) | 1919);
        // A second monitor left of the primary one: x is negative.
        assert_eq!(point_lparam(-1, 5), 0x0005_FFFF);
        assert_eq!(point_lparam(-1280, 40), (40 << 16) | 0xFB00);
        // Above it: y is negative, and the DWORD is zero-extended.
        assert_eq!(point_lparam(5, -1), 0xFFFF_0005_u32 as isize);
        for point in [
            (0, 0),
            (-1, -1),
            (-1920, 300),
            (2560, -1440),
            (-3840, -2160),
            (32_767, -32_768),
        ] {
            assert_eq!(lparam_point(point_lparam(point.0, point.1)), point);
        }
        // Past 16 bits: clamped to the nearest edge, never wrapped.
        assert_eq!(
            lparam_point(point_lparam(40_000, -40_000)),
            (32_767, -32_768)
        );
        assert_eq!(
            lparam_point(point_lparam(i32::MIN, i32::MAX)),
            (-32_768, 32_767)
        );
    }

    /// The `GetAsyncKeyState` the shell reads before a drag: a request for a
    /// press already released (a quick click) does nothing.
    #[test]
    fn a_drag_needs_the_primary_button_down_now_with_swapped_buttons_honoured() {
        let down = i16::MIN; // 0x8000: down now
        let down_and_pressed = i16::MIN | 1;
        let pressed_since = 1; // released again: only the low bit
        let up = 0;
        // The key the shell reads.
        assert_eq!(primary_button_key(false), VK_LBUTTON);
        assert_eq!(primary_button_key(true), VK_RBUTTON);
        // Normal buttons: the left one decides.
        let left = |state: i16| {
            move |key: i32| {
                assert_eq!(key, VK_LBUTTON);
                state
            }
        };
        assert!(windows_primary_held(false, left(down)));
        assert!(windows_primary_held(false, left(down_and_pressed)));
        assert!(!windows_primary_held(false, left(pressed_since)));
        assert!(!windows_primary_held(false, left(up)));
        // Swapped buttons (a left-handed mouse): the physical right one is
        // primary, and a held physical left button is the secondary.
        let buttons = |left: i16, right: i16| {
            move |key: i32| match key {
                VK_LBUTTON => left,
                VK_RBUTTON => right,
                other => panic!("read key {other}"),
            }
        };
        assert!(windows_primary_held(true, buttons(up, down)));
        assert!(!windows_primary_held(true, buttons(down, up)));
        assert!(!windows_primary_held(true, buttons(up, pressed_since)));
    }

    #[test]
    fn system_menu_matches_a_native_title_bar() {
        use SystemCommand::*;
        let normal = MenuWindow {
            maximized: false,
            resizable: true,
            minimizable: true,
            maximizable: true,
        };
        assert_eq!(
            system_menu_items(normal),
            [
                (Restore, false),
                (Move, true),
                (Size, true),
                (Minimize, true),
                (Maximize, true),
                (Close, true),
            ]
        );
        let maximized = MenuWindow {
            maximized: true,
            ..normal
        };
        assert_eq!(
            system_menu_items(maximized),
            [
                (Restore, true),
                (Move, false),
                (Size, false),
                (Minimize, true),
                (Maximize, false),
                (Close, true),
            ]
        );
        let fixed = MenuWindow {
            resizable: false,
            maximizable: false,
            ..normal
        };
        assert_eq!(
            system_menu_items(fixed),
            [
                (Restore, false),
                (Move, true),
                (Size, false),
                (Minimize, true),
                (Maximize, false),
                (Close, true),
            ]
        );
    }

    #[test]
    fn the_traffic_lights_centre_on_the_header_row_for_any_button_metrics() {
        let centre = HEADER_HEIGHT / 2.0;
        // Shapes AppKit has used: 14 pt lights in a 28 pt title bar, and the
        // larger buttons of newer releases.
        for button in [
            ButtonMetrics {
                height: 14.0,
                bottom: 7.0,
            },
            ButtonMetrics {
                height: 16.0,
                bottom: 6.0,
            },
            ButtonMetrics {
                height: 16.0,
                bottom: 11.5,
            },
        ] {
            let y = traffic_light_y(centre, button).expect("sane metrics");
            assert_eq!(traffic_light_centre(y, button), centre);
        }
        // rein 2.5.0 on macOS 26: y = 23 centred the lights at 19.5 pt, so
        // their bottom offset less half their height is 3.5 pt, and the
        // header row's centre needs y = 33.5.
        let measured = ButtonMetrics {
            height: 14.0,
            bottom: 10.5,
        };
        assert_eq!(traffic_light_centre(23.0, measured), 19.5);
        assert_eq!(traffic_light_y(centre, measured), Some(33.5));
    }

    #[test]
    fn nonsense_button_metrics_keep_the_static_inset() {
        let centre = HEADER_HEIGHT / 2.0;
        let bad =
            |height: f64, bottom: f64| traffic_light_y(centre, ButtonMetrics { height, bottom });
        assert_eq!(bad(0.0, 7.0), None);
        assert_eq!(bad(14.0, -1.0), None);
        assert_eq!(bad(14.0, f64::NAN), None);
        assert_eq!(bad(14.0, 80.0), None);
    }

    /// DeepSeek round 2: the offset is measured in the view tao resizes
    /// (the close button's superview's superview), so a view between them
    /// that does not start at the container's bottom is counted, and the
    /// container's y axis may run either way.
    #[test]
    fn the_close_button_offset_is_from_the_containers_bottom_either_way_up() {
        // A 28 pt container; the button 14 pt tall, its bottom 7 pt up.
        assert_eq!(bottom_offset(false, 0.0, 28.0, 7.0, 14.0), 7.0);
        assert_eq!(bottom_offset(true, 0.0, 28.0, 7.0, 14.0), 7.0);
        // The same button 3 pt higher in a flipped container: its top is
        // 4 pt down, so its bottom is 10 pt up.
        assert_eq!(bottom_offset(true, 0.0, 28.0, 4.0, 14.0), 10.0);
        // An intermediate view 3 pt up, converted into the container: the
        // button sits at 10 there, and that is the offset tao keeps.
        assert_eq!(bottom_offset(false, 0.0, 28.0, 7.0 + 3.0, 14.0), 10.0);
        // Bounds that do not start at zero.
        assert_eq!(bottom_offset(false, 5.0, 28.0, 12.0, 14.0), 7.0);
        assert_eq!(bottom_offset(true, 5.0, 28.0, 12.0, 14.0), 7.0);
    }

    #[test]
    fn a_drag_needs_the_primary_button_still_held() {
        assert!(!primary_held(0));
        assert!(primary_held(1));
        assert!(primary_held(1 | 2));
        // Only the secondary (or middle) button: a context menu, not a drag.
        assert!(!primary_held(2));
        assert!(!primary_held(4));
    }

    /// A press `ms` milliseconds into the system's uptime, recorded while the
    /// wall clock read the same as the monotonic one.
    fn at(ms: f64) -> PressTime {
        PressTime {
            uptime_ms: ms,
            offset_ms: 0.0,
        }
    }

    /// The clocks a moment after the presses in these tests, unstepped.
    fn now() -> Clocks {
        Clocks {
            wall_ms: 3_000.0,
            uptime: 3.0,
        }
    }

    /// A press that may drag, at `ms` (`at`).
    fn down(presses: &mut Presses<&'static str>, event: &'static str, ms: f64) -> PressId {
        presses.down(event, Some(at(ms)), true)
    }

    #[test]
    fn a_page_request_drags_its_own_press_once() {
        let mut presses = Presses::new();
        let press = down(&mut presses, "press", 1_000.0);
        // Each side rounds its clock: a few ms either way is the same press.
        assert_eq!(presses.claim(1_003.0, now()), Some(press));
        assert_eq!(presses.held(press), Some(&"press"));
        assert_eq!(presses.claim(1_000.0, now()), None, "once");
        let next = down(&mut presses, "next", 2_000.0);
        assert_eq!(presses.claim(1_997.0, now()), Some(next));
        assert!(press < next);
        assert_eq!(presses.held(press), None);
    }

    /// GPT rounds 1-2: a quick click on the header, then a held press on a
    /// banner's button (one pixel away, or on the same pixel) before the
    /// click's request reached the main thread. The click's late request
    /// names the click, so it never drags the held press, wherever it is.
    #[test]
    fn a_late_request_never_drags_a_newer_press() {
        let mut presses = Presses::new();
        down(&mut presses, "click on the header", 1_000.0);
        presses.up();
        let held = down(&mut presses, "held on a button", 1_090.0);
        assert_eq!(presses.claim(1_000.0, now()), None);
        assert_eq!(presses.held(held), None);
        // Without the mouse-up (the monitor missed it), still no match.
        let mut presses = Presses::new();
        down(&mut presses, "click", 1_000.0);
        down(&mut presses, "held", 1_090.0);
        assert_eq!(presses.claim(1_000.0, now()), None);
    }

    /// Two presses too close together to tell apart: neither drags.
    #[test]
    fn presses_too_close_to_tell_apart_never_drag() {
        let mut presses = Presses::new();
        down(&mut presses, "first", 1_000.0);
        down(&mut presses, "second", 1_010.0);
        assert_eq!(presses.claim(1_010.0, now()), None);
        assert_eq!(presses.claim(1_000.0, now()), None);
        // Once the next press is clear of the one before, it drags again.
        let third = down(&mut presses, "third", 1_200.0);
        assert_eq!(presses.claim(1_200.0, now()), Some(third));
    }

    #[test]
    fn an_undated_press_never_drags_nor_the_one_after_it() {
        let mut presses = Presses::new();
        presses.down("undated", None, true);
        assert_eq!(presses.claim(1_000.0, now()), None);
        // The next press cannot be told apart from the undated one.
        down(&mut presses, "next", 1_000.0);
        assert_eq!(presses.claim(1_000.0, now()), None);
        let after = down(&mut presses, "after", 2_000.0);
        assert_eq!(presses.claim(2_000.0, now()), Some(after));
    }

    #[test]
    fn a_released_press_is_never_dragged() {
        let mut presses = Presses::new();
        let click = down(&mut presses, "click", 1_000.0);
        presses.up();
        assert_eq!(presses.claim(1_000.0, now()), None);
        assert!(!presses.start(click));
        assert_eq!(presses.held(click), None);
    }

    /// A double-click's second press is the view's (`titleDoubleClick`), and
    /// fullscreen has no window to move.
    #[test]
    fn a_press_that_may_not_drag_never_does() {
        let mut presses = Presses::new();
        let press = presses.down("second click", Some(at(1_000.0)), false);
        assert_eq!(presses.claim(1_000.0, now()), None);
        assert!(!presses.start(press));
        assert_eq!(presses.dragged(), None);
    }

    /// DeepSeek round 1, GPT round 4: an inactive window's first press never
    /// reaches the page, so only the lights' room, which holds no control,
    /// drags it, and in one press.
    #[test]
    fn only_the_lights_room_drags_an_inactive_window_by_itself() {
        assert!(drags_natively(false, 0.0, 0.0));
        assert!(drags_natively(false, 89.9, 59.9));
        // Past the room: the sidebar's "rein" row, a header, a banner.
        assert!(!drags_natively(false, 90.0, 30.0));
        assert!(!drags_natively(false, 40.0, 60.0));
        assert!(!drags_natively(false, 400.0, 30.0));
        // A focused window's page decides every press itself.
        assert!(!drags_natively(true, 40.0, 30.0));
        let mut presses = Presses::new();
        let press = down(&mut presses, "press", 1_000.0);
        assert!(presses.start(press));
        assert!(!presses.start(press), "once");
        // The page's own request for it (WebKit gave it the first mouse after
        // all) starts nothing more.
        assert_eq!(presses.claim(1_000.0, now()), None);
        assert_eq!(presses.held(press), Some(&"press"));
        let next = down(&mut presses, "next", 2_000.0);
        assert!(!presses.start(press), "an older press's drag");
        assert!(presses.start(next));
    }

    #[test]
    fn a_press_is_dated_on_the_monotonic_clock_with_the_wall_clocks_offset() {
        let now = Clocks {
            wall_ms: 1_000_000.0,
            uptime: 500.04,
        };
        // Pressed 40 ms ago: 500 s of uptime, with the offset as it reads now.
        let time = press_time(now, 500.0).unwrap();
        assert_eq!(time.uptime_ms, 500_000.0);
        assert!((time.offset_ms - 499_960.0).abs() < 1e-6);
        // An event from the future, a stale one, or nonsense: no date.
        assert_eq!(press_time(now, 500.5), None);
        assert_eq!(press_time(now, 490.0), None);
        let nonsense = Clocks {
            wall_ms: f64::NAN,
            uptime: 500.0,
        };
        assert_eq!(press_time(nonsense, 500.0), None);
        let nonsense = Clocks {
            wall_ms: 1_000_000.0,
            uptime: f64::INFINITY,
        };
        assert_eq!(press_time(nonsense, 500.0), None);
    }

    /// GPT and DeepSeek round 5: the wall clock is stepped (NTP, a manual
    /// change) between the page naming a press and the shell claiming it.
    /// The page's time for an older press could then land on a newer one's,
    /// so a claim across a step never drags.
    #[test]
    fn a_clock_step_never_carries_a_late_request_onto_a_newer_press() {
        let stepped = |offset_ms: f64, uptime: f64| Clocks {
            wall_ms: uptime * 1000.0 + offset_ms,
            uptime,
        };
        // A click at 1 000 ms, which the page names as 1 000 on the wall
        // clock. The clock then steps back 90 ms, and a held press at
        // 1 090 ms is recorded: on the wall clock that is 1 000 too.
        let mut presses = Presses::new();
        down(&mut presses, "click", 1_000.0);
        presses.up();
        let held = presses.down(
            "held",
            Some(PressTime {
                uptime_ms: 1_090.0,
                offset_ms: -90.0,
            }),
            true,
        );
        assert_eq!(presses.claim(1_000.0, stepped(-90.0, 1.2)), None);
        assert_eq!(presses.held(held), None);

        // The step comes after the current press was recorded: its time on
        // the page may be on either side of it.
        let mut presses = Presses::new();
        down(&mut presses, "press", 1_000.0);
        assert_eq!(presses.claim(1_050.0, stepped(50.0, 1.1)), None);
        assert_eq!(presses.claim(1_000.0, stepped(50.0, 1.1)), None);

        // A slew of a few ms is no step: the press still drags.
        let mut presses = Presses::new();
        let press = down(&mut presses, "press", 1_000.0);
        assert_eq!(presses.claim(1_002.0, stepped(2.0, 1.1)), Some(press));

        // A step long before the press before it (older than any press the
        // page can still name) is not this request's business.
        let mut presses = Presses::new();
        down(&mut presses, "an hour ago", 1_000.0);
        let press = presses.down(
            "press",
            Some(PressTime {
                uptime_ms: 3_601_000.0,
                offset_ms: 500.0,
            }),
            true,
        );
        assert_eq!(
            presses.claim(3_601_500.0, stepped(500.0, 3_601.1)),
            Some(press)
        );
    }

    /// DeepSeek round 3: the shell tries a started press once more on the
    /// first drag event, which covers a drag that did not take, whoever
    /// started it.
    #[test]
    fn a_started_press_is_retried_once_on_a_drag_event() {
        let mut presses = Presses::new();
        let press = down(&mut presses, "press", 1_000.0);
        // Not started yet: a drag event does nothing.
        assert_eq!(presses.dragged(), None);
        assert_eq!(presses.claim(1_000.0, now()), Some(press));
        assert_eq!(presses.dragged(), Some(press));
        assert_eq!(presses.dragged(), None, "once per press");
        // A newer press starts over.
        let next = down(&mut presses, "next", 2_000.0);
        assert_eq!(presses.dragged(), None);
        assert!(presses.start(next));
        assert_eq!(presses.dragged(), Some(next));
        presses.up();
        assert_eq!(presses.dragged(), None, "released");
    }

    const PAGE: u32 = 7;
    const PRESSED: f64 = 1_000_000.0;

    fn page_press(seq: u64) -> PagePress {
        PagePress { page: PAGE, seq }
    }

    /// The shell's clocks at `wall_ms`, the monotonic one counting from the
    /// first press.
    fn shell_at(wall_ms: f64) -> ShellNow {
        ShellNow {
            wall_ms,
            mono_ms: wall_ms - PRESSED,
        }
    }

    #[test]
    fn a_windows_request_drags_its_own_held_press_once() {
        let mut presses = PagePresses::new();
        assert!(presses.request(page_press(1), PRESSED, shell_at(PRESSED + 3.0)));
        assert!(presses.take(shell_at(PRESSED + 8.0)));
        // Once: the request is done, and the press has dragged.
        assert!(!presses.take(shell_at(PRESSED + 9.0)));
        assert!(!presses.request(page_press(1), PRESSED, shell_at(PRESSED + 10.0)));
        assert!(!presses.take(shell_at(PRESSED + 11.0)));
        // Nothing waiting: nothing to drag.
        assert!(!PagePresses::new().take(shell_at(PRESSED)));
    }

    /// GPT and DeepSeek round 2: a quick click on a header is released and a
    /// button pressed before the window's loop gets to the click's request.
    /// The button is held, but it is not the press the request named.
    #[test]
    fn a_windows_request_never_drags_from_a_newer_press() {
        let mut presses = PagePresses::new();
        assert!(presses.request(page_press(1), PRESSED, shell_at(PRESSED + 2.0)));
        presses.report(page_press(1), false);
        presses.report(page_press(2), true);
        assert!(!presses.take(shell_at(PRESSED + 20.0)));
        // The newer press drags only through its own request.
        assert!(presses.request(page_press(2), PRESSED + 110.0, shell_at(PRESSED + 121.0)));
        assert!(presses.take(shell_at(PRESSED + 122.0)));

        // Released, no newer press yet: nothing either.
        let mut presses = PagePresses::new();
        assert!(presses.request(page_press(1), PRESSED, shell_at(PRESSED + 2.0)));
        presses.report(page_press(1), false);
        assert!(!presses.take(shell_at(PRESSED + 5.0)));
    }

    /// Each report is its own IPC request, so they may arrive in any order:
    /// the newest press, and a press's release over the press, still wins.
    #[test]
    fn page_reports_in_any_order_keep_the_newest_press() {
        // The release arrives before the request it follows.
        let mut presses = PagePresses::new();
        presses.report(page_press(1), false);
        assert!(!presses.request(page_press(1), PRESSED, shell_at(PRESSED + 2.0)));
        assert!(!presses.take(shell_at(PRESSED + 3.0)));

        // The newer press arrives before the older press's request.
        let mut presses = PagePresses::new();
        presses.report(page_press(2), true);
        assert!(!presses.request(page_press(1), PRESSED, shell_at(PRESSED + 2.0)));
        // ...and its late release changes nothing.
        presses.report(page_press(1), false);
        assert!(presses.request(page_press(2), PRESSED + 1.0, shell_at(PRESSED + 3.0)));
        assert!(presses.take(shell_at(PRESSED + 4.0)));

        // The press's own report arrives after its request.
        let mut presses = PagePresses::new();
        assert!(presses.request(page_press(3), PRESSED, shell_at(PRESSED + 2.0)));
        presses.report(page_press(3), true);
        assert!(presses.take(shell_at(PRESSED + 3.0)));
    }

    /// A reloaded view counts from 1 again under a new page id.
    #[test]
    fn a_new_page_starts_its_presses_over() {
        let mut presses = PagePresses::new();
        presses.report(page_press(40), false);
        let reloaded = PagePress { page: 9, seq: 1 };
        assert!(presses.request(reloaded, PRESSED, shell_at(PRESSED + 2.0)));
        // A late report from the old page: fail safe, nothing drags.
        presses.report(page_press(41), true);
        assert!(!presses.take(shell_at(PRESSED + 3.0)));
    }

    /// The backstop behind the press numbers: a request whose press is too
    /// old by the time the window gets to it (a stalled UI thread), or from
    /// the future, never drags.
    #[test]
    fn a_windows_request_must_be_young_when_the_window_gets_to_it() {
        let late = PRESSED + PAGE_PRESS_MAX_AGE_MS - 10.0;
        let mut presses = PagePresses::new();
        assert!(presses.request(page_press(1), PRESSED, shell_at(late)));
        assert!(!presses.take(shell_at(PRESSED + PAGE_PRESS_MAX_AGE_MS + 1.0)));

        let mut presses = PagePresses::new();
        assert!(presses.request(page_press(1), PRESSED, shell_at(late)));
        assert!(presses.take(shell_at(PRESSED + PAGE_PRESS_MAX_AGE_MS)));

        let mut presses = PagePresses::new();
        assert!(!presses.request(page_press(1), PRESSED, shell_at(PRESSED + 600.0)));
        let mut presses = PagePresses::new();
        assert!(!presses.request(page_press(1), PRESSED, shell_at(PRESSED - 60.0)));
        let mut presses = PagePresses::new();
        assert!(presses.request(page_press(1), PRESSED, shell_at(PRESSED - 10.0)));
        let mut presses = PagePresses::new();
        assert!(!presses.request(page_press(1), f64::NAN, shell_at(PRESSED)));
    }

    /// The window's loop stalled between taking a request and getting to
    /// it: reports the page sent meanwhile queue behind the drag, so the
    /// shell cannot know the press is still the one held, and does not drag.
    #[test]
    fn a_windows_request_the_loop_got_to_late_never_drags() {
        let mut presses = PagePresses::new();
        assert!(presses.request(page_press(1), PRESSED, shell_at(PRESSED + 2.0)));
        assert!(!presses.take(shell_at(PRESSED + 3.0 + PAGE_DISPATCH_MAX_MS)));

        let mut presses = PagePresses::new();
        assert!(presses.request(page_press(1), PRESSED, shell_at(PRESSED + 2.0)));
        assert!(presses.take(shell_at(PRESSED + 2.0 + PAGE_DISPATCH_MAX_MS)));

        // The monotonic clock never runs back; if it reads so, no drag.
        let mut presses = PagePresses::new();
        assert!(presses.request(page_press(1), PRESSED, shell_at(PRESSED + 2.0)));
        let back = ShellNow {
            wall_ms: PRESSED + 3.0,
            mono_ms: -1.0,
        };
        assert!(!presses.take(back));
    }

    /// DeepSeek round 3: the macOS rule for which press may drag, as AppKit
    /// counts clicks. Only a double-click's second press is the title bar's
    /// double-click; fullscreen never drags.
    #[test]
    fn a_macos_press_drags_unless_it_is_a_double_clicks_second_or_fullscreen() {
        assert!(click_count_may_drag(1, false));
        assert!(!click_count_may_drag(2, false));
        assert!(click_count_may_drag(3, false));
        assert!(click_count_may_drag(4, false));
        for count in 1..=3 {
            assert!(
                !click_count_may_drag(count, true),
                "click {count} in fullscreen"
            );
        }
    }

    /// DeepSeek round 3: a finger moves the window from the page's offsets,
    /// from where the window was when it went down, while it is the newest
    /// press and not lifted. Fix round 5: each offset moves the window in its
    /// own command, so nothing waits to land after the finger's end.
    #[test]
    fn a_finger_moves_the_window_by_its_offset_until_it_lifts() {
        let mut presses = PagePresses::new();
        let origin = (-1200, 40);
        assert!(presses.touch_start(page_press(1), PRESSED, shell_at(PRESSED + 3.0), origin));
        assert_eq!(
            presses.touch_move(page_press(1), 15.4, -9.6),
            Some((-1185, 30))
        );
        assert_eq!(
            presses.touch_move(page_press(1), 30.0, -20.0),
            Some((-1170, 20))
        );
        // Long after the press went down it still follows: no age limit on moves.
        assert_eq!(
            presses.touch_move(page_press(1), 1.0, 2.0),
            Some((-1199, 42))
        );
        // Another press's offsets never move it.
        assert_eq!(presses.touch_move(page_press(2), 5.0, 5.0), None);
        // Released: no offset moves it any more.
        presses.report(page_press(1), false);
        assert_eq!(presses.touch_move(page_press(1), 10.0, 10.0), None);
        // A touch only starts once.
        assert!(!presses.touch_start(page_press(1), PRESSED, shell_at(PRESSED + 4.0), origin));
    }

    /// GPT and DeepSeek round 5: a lift and a cancel are two ends. A lift's
    /// last offset moves the window in its own command; a cancel moves
    /// nothing, even after a move has reached the shell. After either, no
    /// move or start for that finger does anything.
    #[test]
    fn a_finger_ends_once_by_its_lift_or_a_cancel() {
        let mut presses = PagePresses::new();
        assert!(presses.touch_start(page_press(1), PRESSED, shell_at(PRESSED + 3.0), (100, 0)));
        assert_eq!(presses.touch_move(page_press(1), 30.0, 0.0), Some((130, 0)));
        assert_eq!(
            presses.touch_end(page_press(1), Some((40.0, 5.0))),
            Some((140, 5))
        );
        assert_eq!(presses.touch_move(page_press(1), 50.0, 0.0), None);
        assert_eq!(presses.touch_end(page_press(1), Some((60.0, 0.0))), None);

        // A cancel after a move has reached the shell: nothing more moves.
        let mut presses = PagePresses::new();
        assert!(presses.touch_start(page_press(1), PRESSED, shell_at(PRESSED + 3.0), (100, 0)));
        assert_eq!(presses.touch_move(page_press(1), 30.0, 0.0), Some((130, 0)));
        assert_eq!(presses.touch_end(page_press(1), None), None);
        assert_eq!(presses.touch_move(page_press(1), 40.0, 0.0), None);
        assert_eq!(presses.touch_end(page_press(1), Some((40.0, 0.0))), None);

        // A cancel that beats the start to the shell: the start is refused.
        let mut presses = PagePresses::new();
        assert_eq!(presses.touch_end(page_press(1), None), None);
        assert!(!presses.touch_start(page_press(1), PRESSED, shell_at(PRESSED + 3.0), (0, 0)));
        assert_eq!(presses.touch_move(page_press(1), 10.0, 0.0), None);

        // Another finger's end leaves this one's drag alone.
        let mut presses = PagePresses::new();
        assert!(presses.touch_start(page_press(2), PRESSED, shell_at(PRESSED + 3.0), (0, 0)));
        assert_eq!(presses.touch_end(page_press(1), None), None);
        assert_eq!(presses.touch_move(page_press(2), 10.0, 0.0), Some((10, 0)));
    }

    /// GPT rounds 4 and 5: any newer press the shell hears of ends a
    /// finger's drag first, however it comes (its report, a mouse request,
    /// another finger's start), so nothing of the finger's that reaches the
    /// shell after it moves the window: not a move, not its lift.
    #[test]
    fn a_newer_press_ends_a_finger_drag() {
        let mut presses = PagePresses::new();
        assert!(presses.touch_start(page_press(1), PRESSED, shell_at(PRESSED + 3.0), (0, 0)));
        assert_eq!(presses.touch_move(page_press(1), 4.0, 0.0), Some((4, 0)));
        presses.report(page_press(2), true);
        assert_eq!(presses.touch_move(page_press(1), 8.0, 0.0), None);
        assert_eq!(presses.touch_end(page_press(1), Some((9.0, 0.0))), None);
        // A mouse request for the newer press waits as before.
        assert!(presses.request(page_press(2), PRESSED + 50.0, shell_at(PRESSED + 60.0)));
        assert!(presses.take(shell_at(PRESSED + 61.0)));

        // The newer press is a mouse request, or another finger's start.
        let mut presses = PagePresses::new();
        assert!(presses.touch_start(page_press(1), PRESSED, shell_at(PRESSED + 3.0), (0, 0)));
        presses.request(page_press(2), PRESSED + 50.0, shell_at(PRESSED + 60.0));
        assert_eq!(presses.touch_end(page_press(1), Some((9.0, 0.0))), None);
        let mut presses = PagePresses::new();
        assert!(presses.touch_start(page_press(1), PRESSED, shell_at(PRESSED + 3.0), (0, 0)));
        assert!(presses.touch_start(
            page_press(2),
            PRESSED + 50.0,
            shell_at(PRESSED + 60.0),
            (5, 5)
        ));
        assert_eq!(presses.touch_move(page_press(1), 9.0, 0.0), None);
        assert_eq!(presses.touch_move(page_press(2), 1.0, 0.0), Some((6, 5)));
    }

    #[test]
    fn a_finger_drag_needs_a_young_newest_held_press() {
        let mut presses = PagePresses::new();
        presses.report(page_press(1), false);
        assert!(!presses.touch_start(page_press(1), PRESSED, shell_at(PRESSED + 3.0), (0, 0)));
        assert_eq!(presses.touch_move(page_press(1), 4.0, 0.0), None);

        let mut presses = PagePresses::new();
        presses.report(page_press(2), true);
        assert!(!presses.touch_start(page_press(1), PRESSED, shell_at(PRESSED + 3.0), (0, 0)));

        let mut presses = PagePresses::new();
        let old = PRESSED + PAGE_PRESS_MAX_AGE_MS + 1.0;
        assert!(!presses.touch_start(page_press(1), PRESSED, shell_at(old), (0, 0)));

        // A touch's start drops a mouse request still waiting for the loop.
        let mut presses = PagePresses::new();
        assert!(presses.request(page_press(1), PRESSED, shell_at(PRESSED + 1.0)));
        presses.report(page_press(2), true);
        assert!(presses.touch_start(page_press(2), PRESSED, shell_at(PRESSED + 2.0), (0, 0)));
        assert!(!presses.take(shell_at(PRESSED + 3.0)));
    }

    #[test]
    fn a_finger_offset_is_whole_pixels_within_reach() {
        assert_eq!(touch_offset(15.4, -9.6), Some((15, -10)));
        assert_eq!(
            touch_offset(-TOUCH_OFFSET_MAX, TOUCH_OFFSET_MAX),
            Some((-65_535, 65_535))
        );
        assert_eq!(touch_offset(TOUCH_OFFSET_MAX + 1.0, 0.0), None);
        assert_eq!(touch_offset(f64::NAN, 0.0), None);
        assert_eq!(touch_offset(0.0, f64::NEG_INFINITY), None);
        // Saturates rather than wraps at the edge of i32.
        let mut presses = PagePresses::new();
        assert!(presses.touch_start(
            page_press(1),
            PRESSED,
            shell_at(PRESSED),
            (i32::MAX, i32::MIN)
        ));
        assert_eq!(
            presses.touch_move(page_press(1), 10.0, -10.0),
            Some((i32::MAX, i32::MIN))
        );
    }

    /// The lights' room is the view's: the page keeps the same width free
    /// for them and covers it with its empty drag region.
    #[test]
    fn the_lights_room_is_the_views() {
        let css = include_str!("../../../ui/src/styles/quiet.css");
        let widths: Vec<f64> = css
            .lines()
            .filter_map(|line| line.trim().strip_prefix("--chrome-inset-w:"))
            .map(|value| {
                value
                    .trim()
                    .trim_end_matches(';')
                    .trim_end_matches("px")
                    .parse()
                    .expect("--chrome-inset-w in px")
            })
            .collect();
        assert_eq!(widths, [LIGHTS_ROOM_WIDTH]);
    }

    /// The shell centres the lights on the view's header row, so the two
    /// heights are one number.
    #[test]
    fn the_header_height_is_the_views() {
        let tokens = include_str!("../../../ui/src/styles/tokens.css");
        let heights: Vec<f64> = tokens
            .lines()
            .filter_map(|line| line.trim().strip_prefix("--header-height:"))
            .map(|value| {
                value
                    .trim()
                    .trim_end_matches(';')
                    .trim_end_matches("px")
                    .parse()
                    .expect("--header-height in px")
            })
            .collect();
        assert_eq!(heights, [HEADER_HEIGHT]);
    }
}
