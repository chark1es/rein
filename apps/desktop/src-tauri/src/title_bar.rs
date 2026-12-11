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

/// A point in the view, in points from its top-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// The view's size, in points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

/// One native left mouse-down on the main window, as the shell numbered it.
/// Ids only ever grow, so two presses never share one, even at the same spot.
pub type PressId = u64;

/// Whether the shell asks the view about a left mouse-down: a single click
/// (a double-click's second press is the view's, for `titleDoubleClick`) on
/// the view itself, not a traffic light, and not in fullscreen, where there
/// is no window to move.
pub fn asks_the_view(click_count: isize, on_view: bool, fullscreen: bool) -> bool {
    click_count == 1 && on_view && !fullscreen
}

struct Press<E> {
    id: PressId,
    event: E,
}

/// The main window's current left press, from its mouse-down to its
/// mouse-up, as the shell's event monitor saw it. `E` is the native event.
///
/// At each mouse-down the shell numbers the press and asks the view, right
/// then, whether that spot is an empty part of a drag region (so the answer
/// is the layout under the press, active window or not). The view's yes
/// comes back over IPC naming the press by its id, some time later; by then
/// the press may be released, or another press may have replaced it (a
/// quick click on a header, then a held press on a banner's button one
/// pixel away, or on the same pixel). Only the press with that id, still
/// current, is dragged from (`held`); any other answer drags nothing.
pub struct Presses<E> {
    current: Option<Press<E>>,
    last: PressId,
}

impl<E> Presses<E> {
    pub const fn new() -> Self {
        Self {
            current: None,
            last: 0,
        }
    }

    /// A left mouse-down on the main window: it becomes the current press,
    /// under a new id.
    pub fn down(&mut self, event: E) -> PressId {
        self.last += 1;
        self.current = Some(Press {
            id: self.last,
            event,
        });
        self.last
    }

    /// The left mouse-up (or a press elsewhere): no press is current any more.
    pub fn up(&mut self) {
        self.current = None;
    }

    /// The current press, if it is the one with `id`.
    pub fn held(&self, id: PressId) -> Option<&E> {
        self.current
            .as_ref()
            .filter(|press| press.id == id)
            .map(|press| &press.event)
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

    #[test]
    fn every_press_gets_a_new_id() {
        let mut presses = Presses::new();
        let first = presses.down("first");
        presses.up();
        let second = presses.down("second");
        let third = presses.down("third, with no mouse-up seen in between");
        assert!(first < second && second < third);
        assert_eq!(
            presses.held(third),
            Some(&"third, with no mouse-up seen in between")
        );
        assert_eq!(presses.held(second), None);
        presses.up();
        assert_eq!(presses.held(third), None);
    }

    /// The view's layout in these tests: which spots are an empty part of a
    /// drag region. The view answers a press there with its id.
    fn answer(press: PressId, drags: bool) -> Option<PressId> {
        drags.then_some(press)
    }

    /// GPT round 2: a quick click on the header at x = 300, then a held press
    /// on a banner's button at x = 301 before the click's answer reached the
    /// main thread. The click's late answer (and its retry) must not drag
    /// from the button, however close the two presses are.
    #[test]
    fn a_late_answer_never_drags_from_a_newer_press_one_pixel_away() {
        let header = |x: f64| x < 301.0;
        let mut presses = Presses::new();
        let click = presses.down("click on the header at 300");
        let late = answer(click, header(300.0));
        presses.up();
        let held = presses.down("held on a button at 301");
        assert_eq!(answer(held, header(301.0)), None);
        let late = late.expect("the header drags");
        assert_eq!(presses.held(late), None);
        assert_eq!(presses.held(late), None, "nor its retry");
        // Only an answer naming the held press could drag it, and the view
        // gave none for a button.
        assert_eq!(presses.held(held), Some(&"held on a button at 301"));
    }

    /// The same, with both presses on the same pixel: a banner appeared
    /// between them, so the spot that was the header is now its button.
    #[test]
    fn a_late_answer_never_drags_from_a_newer_press_on_the_same_spot() {
        let mut presses = Presses::new();
        let click = presses.down("click on the header");
        let late = answer(click, true).expect("the header drags");
        presses.up();
        let held = presses.down("held on the banner's button, same spot");
        assert_eq!(answer(held, false), None);
        assert_eq!(presses.held(late), None);
        // Without the mouse-up (the monitor missed it), still no match.
        let mut presses = Presses::new();
        let click = presses.down("click");
        let held = presses.down("held");
        assert_ne!(click, held);
        assert_eq!(presses.held(click), None);
    }

    #[test]
    fn a_released_press_is_never_dragged() {
        let mut presses = Presses::new();
        let click = presses.down("click");
        presses.up();
        assert_eq!(presses.held(click), None);
    }

    #[test]
    fn the_view_is_asked_about_single_presses_on_it_outside_fullscreen() {
        assert!(asks_the_view(1, true, false));
        // A double-click's second press is the view's (titleDoubleClick).
        assert!(!asks_the_view(2, true, false));
        assert!(!asks_the_view(3, true, false));
        // A traffic light, or fullscreen.
        assert!(!asks_the_view(1, false, false));
        assert!(!asks_the_view(1, true, true));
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
