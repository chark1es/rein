//! Input to an iOS Simulator over the socket `serve-sim` and Simlock share.
//!
//! Simlock documents the messages, "expo serve-sim's format"
//! (<https://incubator.callstack.com/simlock/docs/using-devices/screen-and-input-api>):
//! each is one tag byte and JSON. Positions are 0 to 1 like rein's own. The
//! server says with `0x83` that it takes input. Each input has a socket of its
//! own, closed once the server has read everything on it.
//!
//! | rein | message |
//! | --- | --- |
//! | tap, swipe | `0x03` `{"type":"begin"\|"move"\|"end","x":…,"y":…}` |
//! | text, Enter, Backspace | `0x06` `{"type":"down"\|"up","usage":…}`, USB HID |
//! | Home | `0x04` `{"button":"home"}` |
//! | rotate | `0x07` `{"orientation":…}` |

use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rein_protocol::{DEVICE_TEXT_MAX, DeviceInput, DeviceKey};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;

use crate::devices::command::InputError;

const TOUCH: u8 = 0x03;
const BUTTON: u8 = 0x04;
const KEY: u8 = 0x06;
const ORIENTATION: u8 = 0x07;
const CONFIG: u8 = 0x82;
const ADMITTED: u8 = 0x83;

/// USB HID usages.
const USAGE_ENTER: u8 = 40;
const USAGE_BACKSPACE: u8 = 42;
const USAGE_LEFT_SHIFT: u8 = 225;

/// How long connecting and being let in may take.
const ADMIT_TIMEOUT: Duration = Duration::from_secs(10);
/// An older server sends the screen's size and never [`ADMITTED`].
const ADMIT_GRACE: Duration = Duration::from_secs(1);
/// How long the server may take to close after the last message.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a tap is held.
const TAP: Duration = Duration::from_millis(40);
/// Milliseconds between two points of a drag.
const DRAG_STEP_MS: u32 = 25;
/// Between two characters, so a slow Simulator drops none.
const TYPE_GAP: Duration = Duration::from_millis(8);

/// One message and how long to wait before it.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    wait: Duration,
    tag: u8,
    body: Value,
}

fn step(wait: Duration, tag: u8, body: Value) -> Step {
    Step { wait, tag, body }
}

fn fraction(value: f64) -> Result<f64, InputError> {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err(InputError::OutOfRange)
    }
}

/// The key of a US keyboard that types `c`, and whether Shift is held.
fn usage(c: char) -> Option<(u8, bool)> {
    Some(match c {
        'a'..='z' => (4 + (c as u8 - b'a'), false),
        'A'..='Z' => (4 + (c as u8 - b'A'), true),
        '1'..='9' => (30 + (c as u8 - b'1'), false),
        '0' => (39, false),
        '\n' => (USAGE_ENTER, false),
        ' ' => (44, false),
        '!' => (30, true),
        '@' => (31, true),
        '#' => (32, true),
        '$' => (33, true),
        '%' => (34, true),
        '^' => (35, true),
        '&' => (36, true),
        '*' => (37, true),
        '(' => (38, true),
        ')' => (39, true),
        '-' => (45, false),
        '_' => (45, true),
        '=' => (46, false),
        '+' => (46, true),
        '[' => (47, false),
        '{' => (47, true),
        ']' => (48, false),
        '}' => (48, true),
        '\\' => (49, false),
        '|' => (49, true),
        ';' => (51, false),
        ':' => (51, true),
        '\'' => (52, false),
        '"' => (52, true),
        '`' => (53, false),
        '~' => (53, true),
        ',' => (54, false),
        '<' => (54, true),
        '.' => (55, false),
        '>' => (55, true),
        '/' => (56, false),
        '?' => (56, true),
        _ => return None,
    })
}

fn press(steps: &mut Vec<Step>, usage: u8, shift: bool) {
    let mut key = |wait, kind: &str, usage: u8| {
        steps.push(step(wait, KEY, json!({"type": kind, "usage": usage})));
    };
    if shift {
        key(TYPE_GAP, "down", USAGE_LEFT_SHIFT);
        key(Duration::ZERO, "down", usage);
        key(Duration::ZERO, "up", usage);
        key(Duration::ZERO, "up", USAGE_LEFT_SHIFT);
    } else {
        key(TYPE_GAP, "down", usage);
        key(Duration::ZERO, "up", usage);
    }
}

/// The messages for one input. `landscape` is how a rotate leaves the
/// Simulator.
pub fn steps(input: &DeviceInput, landscape: bool) -> Result<Vec<Step>, InputError> {
    let touch =
        |wait, kind: &str, x: f64, y: f64| step(wait, TOUCH, json!({"type": kind, "x": x, "y": y}));
    let mut out = Vec::new();
    match input {
        DeviceInput::Tap { x, y } => {
            let (x, y) = (fraction(*x)?, fraction(*y)?);
            out.push(touch(Duration::ZERO, "begin", x, y));
            out.push(touch(TAP, "end", x, y));
        }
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
            let count = (duration_ms / DRAG_STEP_MS).max(2);
            let wait = Duration::from_millis(u64::from(*duration_ms)) / count;
            out.push(touch(Duration::ZERO, "begin", from_x, from_y));
            for at in 1..=count {
                let share = f64::from(at) / f64::from(count);
                let kind = if at == count { "end" } else { "move" };
                // Rounding must not leave the screen.
                let x = (from_x + (to_x - from_x) * share).clamp(0.0, 1.0);
                let y = (from_y + (to_y - from_y) * share).clamp(0.0, 1.0);
                out.push(touch(wait, kind, x, y));
            }
        }
        DeviceInput::Text { text } => {
            if text.chars().count() > DEVICE_TEXT_MAX {
                return Err(InputError::TooLong);
            }
            for c in text.chars() {
                let (key, shift) = usage(c).ok_or(InputError::Text)?;
                press(&mut out, key, shift);
            }
        }
        DeviceInput::Key { key } => match key {
            DeviceKey::Home => out.push(step(Duration::ZERO, BUTTON, json!({"button": "home"}))),
            DeviceKey::Enter => press(&mut out, USAGE_ENTER, false),
            DeviceKey::Delete => press(&mut out, USAGE_BACKSPACE, false),
            DeviceKey::Back | DeviceKey::Recents => return Err(InputError::Key),
        },
        DeviceInput::Rotate => {
            let to = if landscape {
                "landscape_left"
            } else {
                "portrait"
            };
            out.push(step(
                Duration::ZERO,
                ORIENTATION,
                json!({"orientation": to}),
            ));
        }
    }
    Ok(out)
}

fn frame(step: &Step) -> Message {
    let mut bytes = vec![step.tag];
    bytes.extend_from_slice(step.body.to_string().as_bytes());
    Message::Binary(bytes.into())
}

/// What a message from the server says about taking input.
enum Admission {
    In,
    /// It sent the screen's size: an older server says nothing more.
    Sized,
    Refused,
    Other,
}

fn admission(message: &Message) -> Admission {
    let Message::Binary(bytes) = message else {
        return Admission::Other;
    };
    match bytes.split_first() {
        // With a body this tag is a foldable's screen, not an admission.
        Some((&ADMITTED, [])) => Admission::In,
        Some((&CONFIG, body)) => {
            let unavailable = serde_json::from_slice::<Value>(body)
                .ok()
                .is_some_and(|config| config["inputUnavailable"] == true);
            if unavailable {
                Admission::Refused
            } else {
                Admission::Sized
            }
        }
        _ => Admission::Other,
    }
}

/// Sends `steps` to the input socket at `url`. `Err` is what to show.
pub async fn send(url: &str, token: &str, steps: &[Step]) -> Result<(), String> {
    const REFUSED: &str = "this device takes no input";
    let mut request = url
        .into_client_request()
        .map_err(|_| "the input address can't be read".to_owned())?;
    let mut bearer = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| "the access token has characters it can't have".to_owned())?;
    bearer.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, bearer);
    let connect = tokio_tungstenite::connect_async_with_config(request, None, true);
    let (mut socket, _) = match tokio::time::timeout(ADMIT_TIMEOUT, connect).await {
        Ok(Ok(connected)) => connected,
        // The error can hold the request, and so the token: only a status
        // is safe to show.
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(answer))) => {
            return Err(match answer.status().as_u16() {
                401 | 403 => "the access token may not send input to this device".into(),
                404 => "input is turned off there, or the device is gone".into(),
                code => format!("the input connection answered HTTP {code}"),
            });
        }
        Ok(Err(_)) => return Err("the input connection could not be opened".into()),
        Err(_) => return Err("the input connection did not open in time".into()),
    };
    let mut deadline = tokio::time::Instant::now() + ADMIT_TIMEOUT;
    let mut sized = false;
    loop {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) | Ok(None) => {
                return Err("the device closed the input connection".into());
            }
            Ok(Some(Ok(message))) => match admission(&message) {
                Admission::In => break,
                Admission::Refused => return Err(REFUSED.into()),
                Admission::Sized if !sized => {
                    sized = true;
                    deadline = tokio::time::Instant::now() + ADMIT_GRACE;
                }
                Admission::Sized | Admission::Other => {}
            },
            Err(_) if sized => break,
            Err(_) => return Err("the device did not get ready for input in time".into()),
        }
    }
    let lost = |_| "the input connection was lost part-way".to_owned();
    for step in steps {
        if !step.wait.is_zero() {
            tokio::time::sleep(step.wait).await;
        }
        socket.send(frame(step)).await.map_err(lost)?;
    }
    // Its own close comes after it has read every message before ours.
    socket.close(None).await.map_err(lost)?;
    let closed = async { while let Some(Ok(_)) = socket.next().await {} };
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, closed).await;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A server that lets one client in and answers every message it got.
    pub(crate) async fn server(
        greeting: Vec<Vec<u8>>,
    ) -> (String, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/input", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            for bytes in greeting {
                socket.send(Message::Binary(bytes.into())).await.unwrap();
            }
            let mut got = Vec::new();
            while let Some(Ok(message)) = socket.next().await {
                if let Message::Binary(bytes) = message {
                    got.push(bytes.to_vec());
                }
            }
            got
        });
        (url, task)
    }

    fn config(body: &str) -> Vec<u8> {
        let mut bytes = vec![CONFIG];
        bytes.extend_from_slice(body.as_bytes());
        bytes
    }

    #[tokio::test]
    async fn a_tap_waits_to_be_let_in_and_arrives_whole() {
        let (url, server) = server(vec![vec![ADMITTED]]).await;
        let tap = steps(&DeviceInput::Tap { x: 0.5, y: 0.25 }, true).unwrap();
        send(&url, "token", &tap).await.unwrap();
        let got = server.await.unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0][0], TOUCH);
        let begin: Value = serde_json::from_slice(&got[0][1..]).unwrap();
        assert_eq!(begin, json!({"type": "begin", "x": 0.5, "y": 0.25}));
        let end: Value = serde_json::from_slice(&got[1][1..]).unwrap();
        assert_eq!(end["type"], "end");
    }

    #[tokio::test]
    async fn an_older_server_that_only_sends_its_size_takes_input() {
        let (url, server) = server(vec![config(r#"{"width":100,"height":200}"#)]).await;
        let home = steps(
            &DeviceInput::Key {
                key: DeviceKey::Home,
            },
            true,
        )
        .unwrap();
        send(&url, "token", &home).await.unwrap();
        assert_eq!(
            server.await.unwrap(),
            vec![b"\x04{\"button\":\"home\"}".to_vec()]
        );
    }

    #[tokio::test]
    async fn a_device_without_input_says_so() {
        let (url, _server) = server(vec![config(r#"{"inputUnavailable":true}"#)]).await;
        let tap = steps(&DeviceInput::Tap { x: 0.5, y: 0.5 }, true).unwrap();
        let error = send(&url, "secret-token", &tap).await.unwrap_err();
        assert_eq!(error, "this device takes no input");
    }

    #[test]
    fn text_is_typed_on_a_us_keyboard_with_shift_held_only_where_needed() {
        let typed = steps(
            &DeviceInput::Text {
                text: "a?\n".into(),
            },
            true,
        )
        .unwrap();
        let keys: Vec<(String, u64)> = typed
            .iter()
            .map(|step| {
                (
                    step.body["type"].as_str().unwrap().to_owned(),
                    step.body["usage"].as_u64().unwrap(),
                )
            })
            .collect();
        let key = |kind: &str, usage| (kind.to_owned(), usage);
        assert_eq!(
            keys,
            vec![
                key("down", 4),
                key("up", 4),
                key("down", 225),
                key("down", 56),
                key("up", 56),
                key("up", 225),
                key("down", 40),
                key("up", 40),
            ]
        );
        // Everything rein types on Android has a key here too.
        assert!((' '..='~').all(|c| usage(c).is_some()));
        assert_eq!(
            steps(&DeviceInput::Text { text: "é".into() }, true),
            Err(InputError::Text)
        );
    }

    #[test]
    fn a_drag_takes_its_duration_and_ends_where_it_should() {
        let drag = steps(
            &DeviceInput::Swipe {
                from_x: 0.5,
                from_y: 0.8,
                to_x: 0.5,
                to_y: 0.2,
                duration_ms: 300,
            },
            true,
        )
        .unwrap();
        assert_eq!(drag[0].body["type"], "begin");
        let last = drag.last().unwrap();
        assert_eq!(last.body["type"], "end");
        assert!((last.body["y"].as_f64().unwrap() - 0.2).abs() < 1e-9);
        let total: Duration = drag.iter().map(|step| step.wait).sum();
        assert_eq!(total.as_millis(), 300);
        assert_eq!(
            steps(&DeviceInput::Tap { x: 1.1, y: 0.0 }, true),
            Err(InputError::OutOfRange)
        );
    }
}
