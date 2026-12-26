//! Input to iOS Simulators through `serve-sim` (ADR-153).
//!
//! `simctl` has no input commands. `serve-sim` (`npm install -g serve-sim`)
//! sends touches, keys and buttons to a booted Simulator from its command
//! line, with positions from 0 to 1 like rein's own. Its commands talk to a
//! small server it runs for each Simulator, on that Mac's loopback only;
//! [`super::DeviceService`] starts one the first time a Simulator is driven.
//!
//! | rein | `serve-sim` |
//! | --- | --- |
//! | tap | `tap <x> <y> -d <udid>` |
//! | swipe, long press | `gesture <json array> -d <udid>` |
//! | text, Enter | `type -d <udid> -- <text>` |
//! | Home | `button home -d <udid>` |
//! | rotate | `rotate <orientation> -d <udid>` |

use rein_protocol::{DEVICE_TEXT_MAX, DeviceInput, DeviceKey};
use serde_json::json;

use super::command::InputError;

/// What `serve-sim` says when no server runs for the Simulator.
pub const NO_SERVER: &str = "No serve-sim server running";

/// Milliseconds between two points of a drag.
const DRAG_STEP_MS: u32 = 25;
/// The most points between a drag's ends.
const DRAG_STEPS_MAX: u32 = 60;

/// `serve-sim --detach <udid>`: starts the Simulator's server, or finds the
/// one that runs.
pub fn start_server(udid: &str) -> Vec<String> {
    vec!["--detach".into(), udid.into()]
}

/// `serve-sim --kill <udid>`: stops the Simulator's server.
pub fn stop_server(udid: &str) -> Vec<String> {
    vec!["--kill".into(), udid.into()]
}

fn fraction(value: f64) -> Result<f64, InputError> {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        // Plenty for any screen, and never in exponent form.
        Ok((value * 1_000_000.0).round() / 1_000_000.0)
    } else {
        Err(InputError::OutOfRange)
    }
}

fn typed(udid: &str, text: &str) -> Vec<String> {
    vec![
        "type".into(),
        "-d".into(),
        udid.into(),
        "--".into(),
        text.into(),
    ]
}

/// The `serve-sim` arguments for one input. `landscape` is how a rotate
/// leaves the Simulator.
pub fn input(udid: &str, input: &DeviceInput, landscape: bool) -> Result<Vec<String>, InputError> {
    let on = |mut args: Vec<String>| {
        args.extend(["-d".to_owned(), udid.to_owned()]);
        args
    };
    match input {
        DeviceInput::Tap { x, y } => Ok(on(vec![
            "tap".into(),
            fraction(*x)?.to_string(),
            fraction(*y)?.to_string(),
        ])),
        DeviceInput::Swipe {
            from_x,
            from_y,
            to_x,
            to_y,
            duration_ms,
        } => {
            if !(50..=5000).contains(duration_ms) {
                return Err(InputError::Duration);
            }
            let (from_x, from_y) = (fraction(*from_x)?, fraction(*from_y)?);
            let (to_x, to_y) = (fraction(*to_x)?, fraction(*to_y)?);
            // One array is one gesture: a begin, its moves and an end, each
            // after its own delay.
            let steps = (duration_ms / DRAG_STEP_MS).clamp(2, DRAG_STEPS_MAX);
            let mut events = vec![json!({"type": "begin", "x": from_x, "y": from_y})];
            for step in 1..=steps {
                let at = f64::from(step) / f64::from(steps);
                let kind = if step == steps { "end" } else { "move" };
                // Shares the rounding out, so the whole takes `duration_ms`.
                let delay = duration_ms * step / steps - duration_ms * (step - 1) / steps;
                events.push(json!({
                    "type": kind,
                    "x": fraction(from_x + (to_x - from_x) * at)?,
                    "y": fraction(from_y + (to_y - from_y) * at)?,
                    "delayMs": delay,
                }));
            }
            Ok(on(vec![
                "gesture".into(),
                serde_json::Value::Array(events).to_string(),
            ]))
        }
        DeviceInput::Text { text } => {
            if text.chars().count() > DEVICE_TEXT_MAX {
                return Err(InputError::TooLong);
            }
            if !text.chars().all(|c| c == '\n' || (' '..='~').contains(&c)) {
                return Err(InputError::Text);
            }
            Ok(typed(udid, text))
        }
        DeviceInput::Key { key } => match key {
            DeviceKey::Home => Ok(on(vec!["button".into(), "home".into()])),
            DeviceKey::Enter => Ok(typed(udid, "\n")),
            DeviceKey::Back | DeviceKey::Recents | DeviceKey::Delete => Err(InputError::Key),
        },
        DeviceInput::Rotate => {
            let to = if landscape {
                "landscape_left"
            } else {
                "portrait"
            };
            Ok(on(vec!["rotate".into(), to.into()]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: DeviceInput) -> Result<Vec<String>, InputError> {
        input("UDID", &value, true)
    }

    #[test]
    fn taps_text_keys_and_rotate_become_serve_sim_commands() {
        assert_eq!(
            args(DeviceInput::Tap { x: 0.5, y: 1.0 }).unwrap(),
            ["tap", "0.5", "1", "-d", "UDID"]
        );
        // `--` keeps text that starts with a dash from being an option.
        assert_eq!(
            args(DeviceInput::Text {
                text: "--kill me".into()
            })
            .unwrap(),
            ["type", "-d", "UDID", "--", "--kill me"]
        );
        let key = |key| args(DeviceInput::Key { key });
        assert_eq!(
            key(DeviceKey::Home).unwrap(),
            ["button", "home", "-d", "UDID"]
        );
        assert_eq!(
            key(DeviceKey::Enter).unwrap(),
            ["type", "-d", "UDID", "--", "\n"]
        );
        assert_eq!(key(DeviceKey::Back), Err(InputError::Key));
        assert_eq!(key(DeviceKey::Delete), Err(InputError::Key));
        assert_eq!(
            args(DeviceInput::Rotate).unwrap(),
            ["rotate", "landscape_left", "-d", "UDID"]
        );
    }

    #[test]
    fn a_drag_is_one_gesture_that_takes_its_duration() {
        for duration_ms in [50, 333, 5000] {
            let sent = args(DeviceInput::Swipe {
                from_x: 0.5,
                from_y: 0.8,
                to_x: 0.5,
                to_y: 0.2,
                duration_ms,
            })
            .unwrap();
            assert_eq!(sent[0], "gesture");
            let events: Vec<serde_json::Value> = serde_json::from_str(&sent[1]).unwrap();
            assert_eq!(events[0]["type"], "begin");
            assert_eq!(events.last().unwrap()["type"], "end");
            assert_eq!(events.last().unwrap()["y"], 0.2);
            assert!(
                events[1..events.len() - 1]
                    .iter()
                    .all(|event| event["type"] == "move")
            );
            let total: u64 = events.iter().filter_map(|e| e["delayMs"].as_u64()).sum();
            assert_eq!(total, u64::from(duration_ms));
            // serve-sim's own limits.
            assert!(events.len() <= 256);
            assert!(
                events
                    .iter()
                    .all(|e| e["delayMs"].as_u64().unwrap_or(0) <= 1000)
            );
        }
    }

    #[test]
    fn what_serve_sim_cannot_send_is_refused_here() {
        assert_eq!(
            args(DeviceInput::Tap { x: 1.1, y: 0.0 }),
            Err(InputError::OutOfRange)
        );
        assert_eq!(
            args(DeviceInput::Text {
                text: "héllo".into()
            }),
            Err(InputError::Text)
        );
    }
}
