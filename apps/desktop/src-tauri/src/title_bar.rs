//! The macOS title bar's geometry and press rules (ADR-133): pure logic,
//! std only, so its tests run on any host. `window_chrome` applies it.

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

/// The longest a press may be older than "now" for its wall-clock time to be
/// trusted, in seconds.
pub const PRESS_AGE_LIMIT: f64 = 5.0;

/// When a press went down, in milliseconds since the Unix epoch (the clock
/// the page's `Date.now()` reads), from the wall clock now (`now_ms`), the
/// time since the system started now (`uptime`, seconds) and the event's own
/// timestamp (`event`, seconds since the system started). `None` when the two
/// uptimes disagree.
///
/// The page names its press the same way: `Date.now()` less the event's age
/// on its own monotonic clock (`performance.now() - event.timeStamp`, which
/// WebKit stamps from this same `NSEvent.timestamp`). Each side reads the wall
/// clock when it sees the press, a few milliseconds apart, so the two agree
/// to within rounding.
pub fn press_wall_ms(now_ms: f64, uptime: f64, event: f64) -> Option<f64> {
    let age = uptime - event;
    let sane = now_ms.is_finite() && age.is_finite() && (0.0..=PRESS_AGE_LIMIT).contains(&age);
    sane.then_some(now_ms - age * 1000.0)
}

/// How far apart, in milliseconds, the page's and the shell's time for one
/// press may be. Each side rounds to a millisecond; two separate presses
/// (a mouse-down, its mouse-up, another mouse-down) are far further apart.
pub const SAME_PRESS_MS: f64 = 16.0;

/// One native left mouse-down on the main window, as the shell numbered it.
/// Ids only ever grow, so two presses never share one.
pub type PressId = u64;

struct Press<E> {
    id: PressId,
    event: E,
    /// When it went down (`press_wall_ms`), if it could be dated.
    at: Option<f64>,
    /// Whether it may move the window at all: a single click on the view
    /// outside fullscreen.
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
    At(f64),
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
    pub fn down(&mut self, event: E, at: Option<f64>, drags: bool) -> PressId {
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

    /// The page's request to drag from its press that went down at `at`: the
    /// current press's id, once, if it is that press, unmistakably.
    pub fn claim(&mut self, at: f64) -> Option<PressId> {
        let same = |time: f64| (time - at).abs() <= SAME_PRESS_MS;
        let ambiguous = match self.before {
            Before::Nothing => false,
            Before::At(time) => same(time),
            Before::Undated => true,
        };
        let press = self.current.as_mut().filter(|press| {
            press.drags && !press.started && !ambiguous && press.at.is_some_and(same)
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

#[cfg(test)]
mod tests {
    use super::*;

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

    /// A press that may drag, at `at` ms.
    fn down(presses: &mut Presses<&'static str>, event: &'static str, at: f64) -> PressId {
        presses.down(event, Some(at), true)
    }

    #[test]
    fn a_page_request_drags_its_own_press_once() {
        let mut presses = Presses::new();
        let press = down(&mut presses, "press", 1_000.0);
        // Each side rounds its clock: a few ms either way is the same press.
        assert_eq!(presses.claim(1_003.0), Some(press));
        assert_eq!(presses.held(press), Some(&"press"));
        assert_eq!(presses.claim(1_000.0), None, "once");
        let next = down(&mut presses, "next", 2_000.0);
        assert_eq!(presses.claim(1_997.0), Some(next));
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
        assert_eq!(presses.claim(1_000.0), None);
        assert_eq!(presses.held(held), None);
        // Without the mouse-up (the monitor missed it), still no match.
        let mut presses = Presses::new();
        down(&mut presses, "click", 1_000.0);
        down(&mut presses, "held", 1_090.0);
        assert_eq!(presses.claim(1_000.0), None);
    }

    /// Two presses too close together to tell apart: neither drags.
    #[test]
    fn presses_too_close_to_tell_apart_never_drag() {
        let mut presses = Presses::new();
        down(&mut presses, "first", 1_000.0);
        down(&mut presses, "second", 1_010.0);
        assert_eq!(presses.claim(1_010.0), None);
        assert_eq!(presses.claim(1_000.0), None);
        // Once the next press is clear of the one before, it drags again.
        let third = down(&mut presses, "third", 1_200.0);
        assert_eq!(presses.claim(1_200.0), Some(third));
    }

    #[test]
    fn an_undated_press_never_drags_nor_the_one_after_it() {
        let mut presses = Presses::new();
        presses.down("undated", None, true);
        assert_eq!(presses.claim(1_000.0), None);
        // The next press cannot be told apart from the undated one.
        down(&mut presses, "next", 1_000.0);
        assert_eq!(presses.claim(1_000.0), None);
        let after = down(&mut presses, "after", 2_000.0);
        assert_eq!(presses.claim(2_000.0), Some(after));
    }

    #[test]
    fn a_released_press_is_never_dragged() {
        let mut presses = Presses::new();
        let click = down(&mut presses, "click", 1_000.0);
        presses.up();
        assert_eq!(presses.claim(1_000.0), None);
        assert!(!presses.start(click));
        assert_eq!(presses.held(click), None);
    }

    /// A double-click's second press is the view's (`titleDoubleClick`), and
    /// fullscreen has no window to move.
    #[test]
    fn a_press_that_may_not_drag_never_does() {
        let mut presses = Presses::new();
        let press = presses.down("second click", Some(1_000.0), false);
        assert_eq!(presses.claim(1_000.0), None);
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
        assert_eq!(presses.claim(1_000.0), None);
        assert_eq!(presses.held(press), Some(&"press"));
        let next = down(&mut presses, "next", 2_000.0);
        assert!(!presses.start(press), "an older press's drag");
        assert!(presses.start(next));
    }

    #[test]
    fn a_press_is_dated_on_the_pages_clock() {
        // Pressed 40 ms ago.
        assert_eq!(press_wall_ms(1_000_000.0, 500.04, 500.0), Some(999_960.0));
        assert_eq!(press_wall_ms(1_000_000.0, 500.0, 500.0), Some(1_000_000.0));
        // An event from the future, a stale one, or nonsense: no date.
        assert_eq!(press_wall_ms(1_000_000.0, 500.0, 500.5), None);
        assert_eq!(press_wall_ms(1_000_000.0, 600.0, 500.0), None);
        assert_eq!(press_wall_ms(f64::NAN, 500.0, 500.0), None);
        assert_eq!(press_wall_ms(1_000_000.0, f64::INFINITY, 500.0), None);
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
        assert_eq!(presses.claim(1_000.0), Some(press));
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
