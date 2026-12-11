//! The macOS title bar's geometry and press rules (ADR-133): pure maths,
//! std only, so its tests run on any host. `window_chrome` applies it.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

/// The view's header row, in points (`--header-height` in quiet.css). The
/// traffic lights centre on it, and on macOS a first press in this strip of
/// an inactive window moves it.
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

/// The press the view asks the shell to drag from, as the page saw it: its
/// `clientX`/`clientY` and the page's `innerWidth`/`innerHeight`, in CSS px.
/// Sizes are passed so the shell can scale its points to CSS px whatever the
/// page's zoom.
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize)]
pub struct ViewPress {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// How far, in CSS px, the view's press may sit from the shell's and still
/// be the same one (the page rounds its coordinates).
pub const PRESS_SLOP: f64 = 2.0;

/// How far, in points, an inactive window's first press must move while
/// held before the shell asks the view whether it can drag the window
/// (AppKit's own drag threshold is about this).
pub const DRAG_THRESHOLD: f64 = 3.0;

impl ViewPress {
    /// Whether this is the press at `at` in a view `view` points large.
    pub fn is_at(&self, at: Point, view: Size) -> bool {
        let sane = [self.x, self.y, self.width, self.height]
            .iter()
            .all(|value| value.is_finite())
            && self.width > 0.0
            && self.height > 0.0
            && view.width > 0.0
            && view.height > 0.0;
        if !sane {
            return false;
        }
        let x = at.x * self.width / view.width;
        let y = at.y * self.height / view.height;
        (x - self.x).abs() <= PRESS_SLOP && (y - self.y).abs() <= PRESS_SLOP
    }
}

struct Press<E> {
    event: E,
    at: Point,
    view: Size,
    /// An inactive window's first press, not yet put to the view.
    probe: bool,
}

/// The main window's current left press, from its mouse-down to its
/// mouse-up, as the shell's event monitor saw it. `E` is the native event.
///
/// The view's drag request arrives over IPC some time after the press, and
/// by then another press may have replaced it (a quick click on a header,
/// then a held press on a banner's button). So a request names its press by
/// where the page saw it (`ViewPress`), and only a press still current at
/// that spot is dragged from (`matching`); a stale request drags nothing.
pub struct Presses<E> {
    current: Option<Press<E>>,
}

impl<E> Presses<E> {
    pub const fn new() -> Self {
        Self { current: None }
    }

    /// A left mouse-down on the main window, `at` in a view `view` large.
    /// `probe` marks an inactive window's first press on the view: AppKit
    /// does not hand it to the page (WKWebView declines the first mouse), so
    /// the shell asks the view about it once it moves (`moved`).
    pub fn down(&mut self, event: E, at: Point, view: Size, probe: bool) {
        self.current = Some(Press {
            event,
            at,
            view,
            probe,
        });
    }

    /// The left mouse-up: no press is current any more.
    pub fn up(&mut self) {
        self.current = None;
    }

    /// The held press was dragged to `to`. Once per press, when an inactive
    /// window's first press has moved past `DRAG_THRESHOLD`, returns where
    /// it started and the view's size, for the shell to ask the view whether
    /// that spot is an empty part of a drag region. A still click never gets
    /// here, so it only activates the window, as on any Mac window, and a
    /// press on a control never moves the window: the view says no.
    pub fn moved(&mut self, to: Point) -> Option<(Point, Size)> {
        let press = self.current.as_mut()?;
        if !press.probe {
            return None;
        }
        let distance = (to.x - press.at.x).hypot(to.y - press.at.y);
        if distance.is_nan() || distance < DRAG_THRESHOLD {
            return None;
        }
        press.probe = false;
        Some((press.at, press.view))
    }

    /// The current press, if it is the one the view's request names.
    pub fn matching(&self, request: &ViewPress) -> Option<&E> {
        let press = self.current.as_ref()?;
        request.is_at(press.at, press.view).then_some(&press.event)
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

    #[test]
    fn a_drag_needs_the_primary_button_still_held() {
        assert!(!primary_held(0));
        assert!(primary_held(1));
        assert!(primary_held(1 | 2));
        // Only the secondary (or middle) button: a context menu, not a drag.
        assert!(!primary_held(2));
        assert!(!primary_held(4));
    }

    const VIEW: Size = Size {
        width: 1000.0,
        height: 700.0,
    };

    fn at(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    fn seen(x: f64, y: f64) -> ViewPress {
        ViewPress {
            x,
            y,
            width: VIEW.width,
            height: VIEW.height,
        }
    }

    /// GPT round 1: a quick click on a header, then a held press on a
    /// banner's button before the click's request reached the main thread.
    /// The click's request (and its retry) must not drag from the button.
    #[test]
    fn a_drag_request_only_ever_drags_from_its_own_press() {
        let mut presses = Presses::new();
        presses.down("click on the header", at(300.0, 20.0), VIEW, false);
        let click = seen(300.0, 20.0);
        assert_eq!(presses.matching(&click), Some(&"click on the header"));
        presses.up();
        // Released: nothing to drag from.
        assert_eq!(presses.matching(&click), None);
        presses.down("held on a button", at(900.0, 30.0), VIEW, false);
        // The click's late request, and its retry, find another press.
        assert_eq!(presses.matching(&click), None);
        assert_eq!(presses.matching(&click), None);
        // The button's press sends no request of its own, but a request for
        // that spot would be its own.
        assert_eq!(
            presses.matching(&seen(901.0, 29.0)),
            Some(&"held on a button")
        );
    }

    #[test]
    fn a_press_is_matched_in_css_px_whatever_the_page_zoom() {
        let mut presses = Presses::new();
        presses.down("press", at(300.0, 20.0), VIEW, false);
        // The page zoomed to 125%: 1000 pt show 800 CSS px.
        let zoomed = ViewPress {
            x: 240.0,
            y: 16.0,
            width: 800.0,
            height: 560.0,
        };
        assert_eq!(presses.matching(&zoomed), Some(&"press"));
        // Just inside and just outside the slop.
        assert!(seen(302.0, 18.0).is_at(at(300.0, 20.0), VIEW));
        assert!(!seen(302.5, 20.0).is_at(at(300.0, 20.0), VIEW));
        // Nonsense from the page never matches.
        assert!(!seen(f64::NAN, 20.0).is_at(at(300.0, 20.0), VIEW));
        let empty = ViewPress {
            width: 0.0,
            ..seen(300.0, 20.0)
        };
        assert!(!empty.is_at(at(300.0, 20.0), VIEW));
    }

    #[test]
    fn an_inactive_first_press_asks_the_view_once_it_moves_past_the_threshold() {
        let mut presses = Presses::new();
        presses.down("first press", at(300.0, 20.0), VIEW, true);
        // A still press, or a jitter, asks nothing: it only activates.
        assert_eq!(presses.moved(at(300.0, 20.0)), None);
        assert_eq!(presses.moved(at(302.0, 21.0)), None);
        assert_eq!(presses.moved(at(303.0, 20.0)), Some((at(300.0, 20.0), VIEW)));
        // Once per press.
        assert_eq!(presses.moved(at(340.0, 60.0)), None);
        // The view's answer names the press, so it drags from it.
        assert_eq!(presses.matching(&seen(300.0, 20.0)), Some(&"first press"));
        presses.up();
        assert_eq!(presses.moved(at(340.0, 60.0)), None);
        // A press in an active window reaches the page, which asks itself.
        presses.down("active", at(300.0, 20.0), VIEW, false);
        assert_eq!(presses.moved(at(340.0, 60.0)), None);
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
