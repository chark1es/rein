//! Keys as the browser's input commands want them (ADR-283).

use rein_protocol::{BrowserButton, BrowserModifier};
use serde_json::{Value, json};

/// The modifier bits of `Input.dispatchKeyEvent` and `dispatchMouseEvent`.
pub fn modifier_bits(modifiers: &[BrowserModifier]) -> u8 {
    modifiers.iter().fold(0, |bits, modifier| {
        bits | match modifier {
            BrowserModifier::Alt => 1,
            BrowserModifier::Control => 2,
            BrowserModifier::Meta => 4,
            BrowserModifier::Shift => 8,
        }
    })
}

/// A button's name and its bit in `buttons`.
pub fn button(button: BrowserButton) -> (&'static str, u8) {
    match button {
        BrowserButton::Left => ("left", 1),
        BrowserButton::Right => ("right", 2),
        BrowserButton::Middle => ("middle", 4),
    }
}

/// Named keys: `KeyboardEvent.key`, its code, its Windows key code and the
/// text it types.
const NAMED: &[(&str, &str, u16, &str)] = &[
    ("Enter", "Enter", 13, "\r"),
    ("Tab", "Tab", 9, ""),
    ("Escape", "Escape", 27, ""),
    ("Backspace", "Backspace", 8, ""),
    ("Delete", "Delete", 46, ""),
    ("Insert", "Insert", 45, ""),
    ("ArrowUp", "ArrowUp", 38, ""),
    ("ArrowDown", "ArrowDown", 40, ""),
    ("ArrowLeft", "ArrowLeft", 37, ""),
    ("ArrowRight", "ArrowRight", 39, ""),
    ("Home", "Home", 36, ""),
    ("End", "End", 35, ""),
    ("PageUp", "PageUp", 33, ""),
    ("PageDown", "PageDown", 34, ""),
    ("F1", "F1", 112, ""),
    ("F2", "F2", 113, ""),
    ("F3", "F3", 114, ""),
    ("F4", "F4", 115, ""),
    ("F5", "F5", 116, ""),
    ("F6", "F6", 117, ""),
    ("F7", "F7", 118, ""),
    ("F8", "F8", 119, ""),
    ("F9", "F9", 120, ""),
    ("F10", "F10", 121, ""),
    ("F11", "F11", 122, ""),
    ("F12", "F12", 123, ""),
];

/// The two `Input.dispatchKeyEvent` commands of one press, or nothing for a
/// key the browser has no name for.
pub fn press(key: &str, modifiers: &[BrowserModifier]) -> Option<[Value; 2]> {
    let bits = modifier_bits(modifiers);
    let (key, code, number, text) =
        if let Some((key, code, number, text)) = NAMED.iter().find(|named| named.0 == key) {
            (
                (*key).to_owned(),
                (*code).to_owned(),
                *number,
                (*text).to_owned(),
            )
        } else {
            let mut chars = key.chars();
            let only = match (chars.next(), chars.next()) {
                (Some(only), None) if !only.is_control() => only,
                _ => return None,
            };
            let only = if modifiers.contains(&BrowserModifier::Shift) && only.is_ascii_lowercase() {
                only.to_ascii_uppercase()
            } else {
                only
            };
            let (code, number) = match only {
                'a'..='z' | 'A'..='Z' => {
                    let upper = only.to_ascii_uppercase();
                    (format!("Key{upper}"), upper as u16)
                }
                '0'..='9' => (format!("Digit{only}"), only as u16),
                ' ' => ("Space".to_owned(), 32),
                _ => (String::new(), 0),
            };
            (only.to_string(), code, number, only.to_string())
        };
    // With Alt, Control or Meta a key is a shortcut and types nothing.
    let text = if bits & 0b111 != 0 {
        String::new()
    } else {
        text
    };
    let mut down = json!({
        "type": if text.is_empty() { "rawKeyDown" } else { "keyDown" },
        "key": key, "code": code, "windowsVirtualKeyCode": number, "modifiers": bits,
    });
    if !text.is_empty() {
        down["text"] = json!(text);
    }
    let up = json!({
        "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": number,
        "modifiers": bits,
    });
    Some([down, up])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_character_types_itself_and_a_shortcut_types_nothing() {
        let [down, up] = press("a", &[]).unwrap();
        assert_eq!(
            (&down["type"], &down["text"]),
            (&json!("keyDown"), &json!("a"))
        );
        assert_eq!(
            (&up["type"], &up["code"]),
            (&json!("keyUp"), &json!("KeyA"))
        );
        let [down, _] = press("a", &[BrowserModifier::Control]).unwrap();
        assert_eq!(down["type"], "rawKeyDown");
        assert!(down.get("text").is_none());
        assert_eq!(
            (&down["modifiers"], &down["windowsVirtualKeyCode"]),
            (&json!(2), &json!(65))
        );
        let [down, _] = press("b", &[BrowserModifier::Shift]).unwrap();
        assert_eq!((&down["key"], &down["text"]), (&json!("B"), &json!("B")));
    }

    #[test]
    fn named_keys_go_by_name_and_unknown_ones_are_refused() {
        assert_eq!(press("Enter", &[]).unwrap()[0]["text"], "\r");
        assert_eq!(press("é", &[]).unwrap()[0]["text"], "é");
        for bad in ["", "Launch", "\n", "ab"] {
            assert!(press(bad, &[]).is_none(), "{bad:?}");
        }
    }
}
