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

/// A press on an inactive window never reaches the view (WKWebView does not
/// accept the first mouse), so the shell moves the window itself when the
/// press lands in the header strip, on the view rather than on a traffic
/// light, outside fullscreen. A press that does not move simply activates
/// the window, as it did before; a header button there is not clicked by it
/// either way.
pub fn first_press_drags(fullscreen: bool, from_top: f64, on_view: bool) -> bool {
    !fullscreen && on_view && (0.0..HEADER_HEIGHT).contains(&from_top)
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

    #[test]
    fn an_inactive_window_drags_from_its_header_strip_only() {
        assert!(first_press_drags(false, 0.0, true));
        assert!(first_press_drags(false, 59.5, true));
        // Below the header row the press only activates the window.
        assert!(!first_press_drags(false, HEADER_HEIGHT, true));
        assert!(!first_press_drags(false, 400.0, true));
        // A traffic light takes its own press.
        assert!(!first_press_drags(false, 20.0, false));
        // Fullscreen has no window to move.
        assert!(!first_press_drags(true, 20.0, true));
    }
}
