//! Running the device tools, and the argument lists for input (ADR-153).
//!
//! Every tool runs from an argument vector, never a shell string. `adb shell`
//! is the one place a shell is involved: `adb` joins the words after `shell`
//! with spaces and the device's own `sh` parses the result, so each word is
//! quoted for that shell here ([`android_shell_word`]).

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use rein_protocol::{DEVICE_TEXT_MAX, DeviceInput, DeviceKey};

/// What a finished tool printed.
#[derive(Debug)]
pub struct ToolOutput {
    /// Standard output.
    pub stdout: Vec<u8>,
}

impl ToolOutput {
    /// Standard output as text.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Runs `program` with `args`, waiting at most `timeout`.
///
/// A non-zero exit is an error carrying the tool's last line of standard
/// error (or output), so the view can show the tool's own words.
pub async fn run(program: &Path, args: &[String], timeout: Duration) -> Result<ToolOutput, String> {
    let mut command = tokio::process::Command::new(program);
    command.args(args);
    output(command, timeout).await
}

/// Runs a prepared `command` as [`run`] does.
pub async fn output(
    mut command: tokio::process::Command,
    timeout: Duration,
) -> Result<ToolOutput, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let name = Path::new(command.as_std().get_program())
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let output = match tokio::time::timeout(timeout, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => return Err(format!("{name} could not start: {error}")),
        Err(_) => {
            return Err(format!(
                "{name} did not answer within {}s",
                timeout.as_secs()
            ));
        }
    };
    if output.status.success() {
        return Ok(ToolOutput {
            stdout: output.stdout,
        });
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last = stderr
        .lines()
        .chain(stdout.lines())
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or("")
        .chars()
        .take(300)
        .collect::<String>();
    Err(if last.is_empty() {
        format!("{name} failed ({})", output.status)
    } else {
        format!("{name}: {last}")
    })
}

/// Quotes one word for the device's `sh`, the way `adb shell` needs: plain
/// words pass as they are, anything else goes in single quotes.
pub fn android_shell_word(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if plain {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

/// `adb -s <serial> shell <words…>`, each word quoted for the device.
pub fn adb_shell(serial: &str, words: &[&str]) -> Vec<String> {
    let mut args = vec!["-s".to_owned(), serial.to_owned(), "shell".to_owned()];
    args.extend(words.iter().map(|word| android_shell_word(word)));
    args
}

/// Why an input cannot be sent.
#[derive(Debug, PartialEq, Eq)]
pub enum InputError {
    /// A position outside 0..1, or not a number.
    OutOfRange,
    /// A swipe shorter than 50 ms or longer than 5 s.
    Duration,
    /// Text Android's `input text` cannot type.
    Text,
    /// Text longer than [`DEVICE_TEXT_MAX`].
    TooLong,
    /// Rotate is not built here; it reads the device's state first.
    Rotate,
    /// A key a Simulator has no way to be sent.
    Key,
}

fn coordinate(fraction: f64, size: u32) -> Result<String, InputError> {
    if !fraction.is_finite() || !(0.0..=1.0).contains(&fraction) {
        return Err(InputError::OutOfRange);
    }
    let max = size.saturating_sub(1) as f64;
    Ok(((fraction * max).round() as u32).to_string())
}

fn keycode(key: DeviceKey) -> &'static str {
    match key {
        DeviceKey::Home => "KEYCODE_HOME",
        DeviceKey::Back => "KEYCODE_BACK",
        DeviceKey::Recents => "KEYCODE_APP_SWITCH",
        DeviceKey::Enter => "KEYCODE_ENTER",
        DeviceKey::Delete => "KEYCODE_DEL",
    }
}

/// `input text` reads `%s` as a space and types nothing else outside
/// printable ASCII, so spaces become `%s`. A literal `%s` cannot be typed.
fn input_text_word(text: &str) -> String {
    text.replace(' ', "%s")
}

/// The `adb shell` word lists for one input on a `width`×`height` screen,
/// in device pixels. Each inner list is one `adb shell` call.
pub fn android_input(
    input: &DeviceInput,
    width: u32,
    height: u32,
) -> Result<Vec<Vec<String>>, InputError> {
    let words = |list: &[&str]| list.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    match input {
        DeviceInput::Tap { x, y } => {
            let (x, y) = (coordinate(*x, width)?, coordinate(*y, height)?);
            Ok(vec![words(&["input", "tap", &x, &y])])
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
            let points = [
                coordinate(*from_x, width)?,
                coordinate(*from_y, height)?,
                coordinate(*to_x, width)?,
                coordinate(*to_y, height)?,
            ];
            let duration = duration_ms.to_string();
            Ok(vec![words(&[
                "input", "swipe", &points[0], &points[1], &points[2], &points[3], &duration,
            ])])
        }
        DeviceInput::Text { text } => {
            if text.chars().count() > DEVICE_TEXT_MAX {
                return Err(InputError::TooLong);
            }
            if !text.chars().all(|c| c == '\n' || (' '..='~').contains(&c)) {
                return Err(InputError::Text);
            }
            let mut calls = Vec::new();
            for (index, line) in text.split('\n').enumerate() {
                if index > 0 {
                    calls.push(words(&["input", "keyevent", keycode(DeviceKey::Enter)]));
                }
                if !line.is_empty() {
                    calls.push(vec![
                        "input".to_owned(),
                        "text".to_owned(),
                        input_text_word(line),
                    ]);
                }
            }
            Ok(calls)
        }
        DeviceInput::Key { key } => Ok(vec![words(&["input", "keyevent", keycode(*key)])]),
        DeviceInput::Rotate => Err(InputError::Rotate),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_words_pass_and_the_rest_is_single_quoted() {
        assert_eq!(android_shell_word("KEYCODE_HOME"), "KEYCODE_HOME");
        assert_eq!(android_shell_word("540"), "540");
        assert_eq!(android_shell_word("a%sb"), "a%sb");
        assert_eq!(android_shell_word("; rm -rf /"), "'; rm -rf /'");
        assert_eq!(android_shell_word("it's"), r"'it'\''s'");
        assert_eq!(android_shell_word("$(reboot)"), "'$(reboot)'");
        assert_eq!(android_shell_word(""), "''");
    }

    #[test]
    fn adb_shell_keeps_the_serial_as_its_own_argument() {
        let args = adb_shell("emulator-5554", &["input", "text", "a&b"]);
        assert_eq!(
            args,
            vec!["-s", "emulator-5554", "shell", "input", "text", "'a&b'"]
        );
    }

    #[test]
    fn a_tap_maps_fractions_to_device_pixels() {
        let calls = android_input(&DeviceInput::Tap { x: 0.5, y: 1.0 }, 1081, 2401).unwrap();
        assert_eq!(calls, vec![vec!["input", "tap", "540", "2400"]]);
        assert_eq!(
            android_input(&DeviceInput::Tap { x: 1.5, y: 0.0 }, 100, 100),
            Err(InputError::OutOfRange)
        );
        assert_eq!(
            android_input(
                &DeviceInput::Tap {
                    x: f64::NAN,
                    y: 0.0
                },
                100,
                100
            ),
            Err(InputError::OutOfRange)
        );
    }

    #[test]
    fn a_swipe_carries_its_duration_and_refuses_extremes() {
        let swipe = |duration_ms| DeviceInput::Swipe {
            from_x: 0.5,
            from_y: 0.8,
            to_x: 0.5,
            to_y: 0.2,
            duration_ms,
        };
        assert_eq!(
            android_input(&swipe(300), 101, 101).unwrap(),
            vec![vec!["input", "swipe", "50", "80", "50", "20", "300"]]
        );
        assert_eq!(
            android_input(&swipe(10), 101, 101),
            Err(InputError::Duration)
        );
    }

    #[test]
    fn text_becomes_input_text_with_spaces_as_percent_s_and_enter_between_lines() {
        let calls = android_input(
            &DeviceInput::Text {
                text: "hi there\n; ls".into(),
            },
            1,
            1,
        )
        .unwrap();
        assert_eq!(
            calls,
            vec![
                vec!["input", "text", "hi%sthere"],
                vec!["input", "keyevent", "KEYCODE_ENTER"],
                vec!["input", "text", ";%sls"],
            ]
        );
        // Quoting happens when the words go to adb, so a shell character
        // reaches the device's sh inside quotes.
        let args = adb_shell(
            "serial",
            &calls[2].iter().map(String::as_str).collect::<Vec<_>>(),
        );
        assert_eq!(args.last().unwrap(), "';%sls'");
    }

    #[test]
    fn text_android_cannot_type_is_refused() {
        let text = |text: &str| DeviceInput::Text { text: text.into() };
        assert_eq!(android_input(&text("héllo"), 1, 1), Err(InputError::Text));
        assert_eq!(android_input(&text("a\tb"), 1, 1), Err(InputError::Text));
        assert_eq!(
            android_input(&text(&"a".repeat(DEVICE_TEXT_MAX + 1)), 1, 1),
            Err(InputError::TooLong)
        );
    }

    #[test]
    fn keys_map_to_android_keycodes() {
        assert_eq!(
            android_input(
                &DeviceInput::Key {
                    key: DeviceKey::Recents
                },
                1,
                1
            )
            .unwrap(),
            vec![vec!["input", "keyevent", "KEYCODE_APP_SWITCH"]]
        );
    }
}
