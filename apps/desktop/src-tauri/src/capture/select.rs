//! Which window a capture takes, as pure rules (ADR-154).
//!
//! Std only, so the tests run without Tauri or a window server. The
//! platform modules read the OS and hand the rows here; every rule fails
//! closed: when the window is not certain, the answer is "no window" and
//! nothing is captured.

// Each platform uses only its own rules.
#![allow(dead_code)]

use super::CaptureError;

/// A window's frame in screen points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Bounds {
    fn usable(&self) -> bool {
        [self.x, self.y, self.width, self.height]
            .iter()
            .all(|value| value.is_finite())
            && self.width > 0.0
            && self.height > 0.0
    }

    /// The same frame, give or take a point of rounding between two APIs.
    pub fn same_as(&self, other: &Bounds) -> bool {
        const SLACK: f64 = 1.0;
        (self.x - other.x).abs() <= SLACK
            && (self.y - other.y).abs() <= SLACK
            && (self.width - other.width).abs() <= SLACK
            && (self.height - other.height).abs() <= SLACK
    }
}

/// One row of Quartz's on-screen window list, front to back.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowRow {
    pub id: u32,
    pub pid: i32,
    pub layer: i64,
    pub alpha: f64,
    pub bounds: Bounds,
    pub owner: Option<String>,
    pub title: Option<String>,
}

/// A strip helper (a tab or toolbar strip that some apps draw as its own
/// window) is at most this share of the window it sits on.
const HELPER_STRIP_RATIO: f64 = 0.25;
/// macOS's screen-sharing indicator: a tiny window titled "Window".
const SHARING_INDICATOR_TITLE: &str = "Window";
const SHARING_INDICATOR_MAX: (f64, f64) = (100.0, 28.0);

fn is_sharing_indicator(row: &WindowRow) -> bool {
    row.title.as_deref() == Some(SHARING_INDICATOR_TITLE)
        && row.bounds.width < SHARING_INDICATOR_MAX.0
        && row.bounds.height < SHARING_INDICATOR_MAX.1
}

/// An untitled thin window lying along the top or left edge of a later
/// (lower) window of the same app: part of that window, not the window.
fn is_helper_strip(row: &WindowRow, below: &[&WindowRow]) -> bool {
    if row
        .title
        .as_deref()
        .is_some_and(|title| !title.trim().is_empty())
    {
        return false;
    }
    let strip = row.bounds;
    below.iter().any(|reference| {
        let base = reference.bounds;
        let horizontal = strip.x == base.x
            && strip.width == base.width
            && strip.y <= base.y
            && base.y - strip.y <= base.height * HELPER_STRIP_RATIO
            && strip.height <= strip.width * HELPER_STRIP_RATIO
            && strip.height <= base.height * HELPER_STRIP_RATIO;
        let vertical = strip.y == base.y
            && strip.height == base.height
            && strip.x <= base.x
            && base.x - strip.x <= base.width * HELPER_STRIP_RATIO
            && strip.width <= strip.height * HELPER_STRIP_RATIO
            && strip.width <= base.width * HELPER_STRIP_RATIO;
        horizontal || vertical
    })
}

/// The window a macOS capture takes: the frontmost visible content window of
/// the frontmost app (`front_pid`, from `NSWorkspace`). Rows of any other
/// app never qualify, so an app with no window of its own gives `NoWindow`
/// rather than whatever app is behind it. rein itself in front is
/// `OwnWindow`.
pub fn front_window(
    rows: &[WindowRow],
    front_pid: Option<i32>,
    own_pid: i32,
) -> Result<WindowRow, CaptureError> {
    let Some(front_pid) = front_pid.filter(|pid| *pid > 0) else {
        return Err(CaptureError::NoWindow);
    };
    if front_pid == own_pid {
        return Err(CaptureError::OwnWindow);
    }
    let visible: Vec<&WindowRow> = rows
        .iter()
        .filter(|row| {
            row.pid == front_pid && row.layer == 0 && row.alpha > 0.0 && row.bounds.usable()
        })
        .collect();
    visible
        .iter()
        .enumerate()
        .find(|(index, row)| {
            !is_sharing_indicator(row) && !is_helper_strip(row, &visible[index + 1..])
        })
        .map(|(_, row)| (*row).clone())
        .ok_or(CaptureError::NoWindow)
}

/// What the Accessibility API says the app's focused window is.
#[derive(Clone, Debug, PartialEq)]
pub struct AxWindow {
    pub pid: i32,
    pub title: Option<String>,
    pub bounds: Option<Bounds>,
}

fn same_title(a: Option<&str>, b: Option<&str>) -> bool {
    let a = a.map(str::trim).filter(|value| !value.is_empty());
    let b = b.map(str::trim).filter(|value| !value.is_empty());
    a == b
}

/// Whether the app's AX focused window is, beyond doubt, the window whose
/// picture was taken: the same app, title and frame. Otherwise the app text
/// is left out, so it can never come from another window or tab.
pub fn ax_window_matches(captured: &WindowRow, ax: &AxWindow) -> bool {
    let Some(bounds) = ax.bounds else {
        return false;
    };
    ax.pid == captured.pid
        && same_title(captured.title.as_deref(), ax.title.as_deref())
        && bounds.same_as(&captured.bounds)
}

/// The foreground window as Windows reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Foreground {
    /// `GetForegroundWindow` returned a window.
    pub present: bool,
    pub minimized: bool,
    /// DWM hides it (a suspended UWP app, another virtual desktop).
    pub cloaked: bool,
    /// Zero when the owner could not be read.
    pub pid: u32,
    pub own_pid: u32,
}

/// Whether a Windows capture may take the foreground window.
pub fn foreground_window(window: Foreground) -> Result<(), CaptureError> {
    if !window.present || window.minimized || window.cloaked || window.pid == 0 {
        return Err(CaptureError::NoWindow);
    }
    if window.pid == window.own_pid {
        return Err(CaptureError::OwnWindow);
    }
    Ok(())
}

/// How a Windows picture was drawn. Only `PrintWindow`, which draws that one
/// window, is accepted; a copy of the screen at its old place could show
/// whatever moved over it, so a failed draw is a failed capture.
pub fn picture_drawn(print_window_ok: bool) -> Result<(), CaptureError> {
    if print_window_ok {
        Ok(())
    } else {
        Err(CaptureError::Failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: i32 = 99;

    fn bounds(x: f64, y: f64, width: f64, height: f64) -> Bounds {
        Bounds {
            x,
            y,
            width,
            height,
        }
    }

    fn row(id: u32, pid: i32, title: Option<&str>, frame: Bounds) -> WindowRow {
        WindowRow {
            id,
            pid,
            layer: 0,
            alpha: 1.0,
            bounds: frame,
            owner: Some(format!("app {pid}")),
            title: title.map(str::to_owned),
        }
    }

    fn big() -> Bounds {
        bounds(0.0, 25.0, 1200.0, 800.0)
    }

    #[test]
    fn only_the_frontmost_apps_windows_qualify() {
        // A background app's window sits on top of the list; the front app
        // (pid 7) is below it.
        let rows = [
            row(1, 5, Some("Passwords"), big()),
            row(2, 7, Some("Notes"), big()),
        ];
        assert_eq!(front_window(&rows, Some(7), OWN).unwrap().id, 2);
    }

    #[test]
    fn an_app_with_no_window_of_its_own_captures_nothing() {
        // Finder or a menu-bar app in front, another app's window behind.
        let rows = [row(1, 5, Some("Chat"), big())];
        assert_eq!(
            front_window(&rows, Some(7), OWN),
            Err(CaptureError::NoWindow)
        );
        assert_eq!(front_window(&rows, None, OWN), Err(CaptureError::NoWindow));
        assert_eq!(
            front_window(&rows, Some(-1), OWN),
            Err(CaptureError::NoWindow)
        );
        assert_eq!(front_window(&[], Some(7), OWN), Err(CaptureError::NoWindow));
    }

    #[test]
    fn rein_in_front_is_its_own_window() {
        let rows = [row(1, OWN, Some("rein"), big())];
        assert_eq!(
            front_window(&rows, Some(OWN), OWN),
            Err(CaptureError::OwnWindow)
        );
    }

    #[test]
    fn floating_transparent_and_empty_windows_are_skipped() {
        let mut panel = row(1, 7, Some("Inspector"), big());
        panel.layer = 3;
        let mut clear = row(2, 7, Some("Overlay"), big());
        clear.alpha = 0.0;
        let empty = row(3, 7, Some("Zero"), bounds(10.0, 10.0, 0.0, 300.0));
        let broken = row(4, 7, Some("NaN"), bounds(f64::NAN, 0.0, 10.0, 10.0));
        let real = row(5, 7, Some("Document"), big());
        let rows = [panel, clear, empty, broken, real];
        assert_eq!(front_window(&rows, Some(7), OWN).unwrap().id, 5);
        // Only a floating panel: nothing, never another app.
        let rows = [rows[0].clone(), row(6, 5, Some("Other"), big())];
        assert_eq!(
            front_window(&rows, Some(7), OWN),
            Err(CaptureError::NoWindow)
        );
    }

    #[test]
    fn helper_strips_and_the_sharing_indicator_are_skipped() {
        let base = big();
        let strip = row(1, 7, None, bounds(base.x, base.y, base.width, 40.0));
        let side = row(2, 7, Some(" "), bounds(base.x, base.y, 30.0, base.height));
        let indicator = row(3, 7, Some("Window"), bounds(500.0, 0.0, 60.0, 20.0));
        let window = row(4, 7, None, base);
        let rows = [indicator, strip, side, window];
        assert_eq!(front_window(&rows, Some(7), OWN).unwrap().id, 4);
        // An untitled window with nothing under it is the window.
        let alone = [row(8, 7, None, base)];
        assert_eq!(front_window(&alone, Some(7), OWN).unwrap().id, 8);
    }

    #[test]
    fn ax_text_needs_the_same_app_title_and_frame() {
        let captured = row(1, 7, Some("Notes — Draft"), big());
        let same = AxWindow {
            pid: 7,
            title: Some("Notes — Draft".to_owned()),
            bounds: Some(bounds(0.4, 25.0, 1200.0, 800.6)),
        };
        assert!(ax_window_matches(&captured, &same));
        let other_tab = AxWindow {
            title: Some("Notes — Secrets".to_owned()),
            ..same.clone()
        };
        assert!(!ax_window_matches(&captured, &other_tab));
        let moved = AxWindow {
            bounds: Some(bounds(40.0, 25.0, 1200.0, 800.0)),
            ..same.clone()
        };
        assert!(!ax_window_matches(&captured, &moved));
        let unknown_frame = AxWindow {
            bounds: None,
            ..same.clone()
        };
        assert!(!ax_window_matches(&captured, &unknown_frame));
        let other_app = AxWindow { pid: 8, ..same };
        assert!(!ax_window_matches(&captured, &other_app));
        // Both untitled is the same title.
        let untitled = row(1, 7, None, big());
        let ax = AxWindow {
            pid: 7,
            title: Some(String::new()),
            bounds: Some(big()),
        };
        assert!(ax_window_matches(&untitled, &ax));
    }

    #[test]
    fn windows_takes_only_a_visible_foreign_foreground_window() {
        let ok = Foreground {
            present: true,
            minimized: false,
            cloaked: false,
            pid: 4,
            own_pid: 9,
        };
        assert_eq!(foreground_window(ok), Ok(()));
        for broken in [
            Foreground {
                present: false,
                ..ok
            },
            Foreground {
                minimized: true,
                ..ok
            },
            Foreground {
                cloaked: true,
                ..ok
            },
            Foreground { pid: 0, ..ok },
        ] {
            assert_eq!(foreground_window(broken), Err(CaptureError::NoWindow));
        }
        assert_eq!(
            foreground_window(Foreground { pid: 9, ..ok }),
            Err(CaptureError::OwnWindow)
        );
    }

    #[test]
    fn a_failed_print_window_is_a_failed_capture() {
        assert_eq!(picture_drawn(true), Ok(()));
        assert_eq!(picture_drawn(false), Err(CaptureError::Failed));
    }
}
