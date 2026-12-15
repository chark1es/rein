//! Window capture's saved choices and its global shortcut (ADR-154).
//!
//! Pure: std and serde only, so the tests run without Tauri. The shortcut is
//! stored in rein's own chord form (`mod+shift+alt+key`, the keybinding
//! registry's order), and converted here to what each platform's registrar
//! reads: a Tauri accelerator on macOS and Windows, an XDG shortcut trigger
//! for the Wayland GlobalShortcuts portal.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// File name under the app's configuration directory.
pub const FILE_NAME: &str = "window-capture.json";

/// Cmd+Shift+Option+C on a Mac, Ctrl+Shift+Alt+C elsewhere: three
/// modifiers, so it never takes a chord an app already uses.
pub const DEFAULT_SHORTCUT: &str = "mod+shift+alt+c";

/// What the person chose. Everything is off until they turn it on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureSettings {
    /// The shortcut is registered and captures are accepted.
    pub enabled: bool,
    /// Also read the window's accessibility text, within a time limit.
    pub include_app_text: bool,
    /// rein chord form, e.g. `mod+shift+alt+c`.
    pub shortcut: String,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            include_app_text: false,
            shortcut: DEFAULT_SHORTCUT.to_owned(),
        }
    }
}

/// Which operating system the rules are checked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Mac,
    Windows,
    Linux,
}

impl Os {
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// A parsed chord: Cmd/Ctrl always, Shift and Alt optional, one key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    pub shift: bool,
    pub alt: bool,
    /// `a`–`z`, `0`–`9` or `f1`–`f12`.
    pub key: String,
}

/// Why a chord cannot be the capture shortcut. The view words each one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutProblem {
    /// Not `mod+…+key`, or an unknown modifier.
    Malformed,
    /// Only letters, digits and F1–F12 can be registered on every platform.
    UnsupportedKey,
    /// Cmd/Ctrl plus one key belongs to apps (copy, save, find, …).
    NeedsSecondModifier,
    /// macOS's own screenshot chords.
    SystemScreenshot,
}

fn is_supported_key(key: &str) -> bool {
    if key.len() == 1 {
        let byte = key.as_bytes()[0];
        return byte.is_ascii_lowercase() || byte.is_ascii_digit();
    }
    key.strip_prefix('f')
        .and_then(|number| number.parse::<u8>().ok())
        .is_some_and(|number| (1..=12).contains(&number) && !key.starts_with("f0"))
}

/// Parses and checks a chord for `os`.
pub fn parse_shortcut(value: &str, os: Os) -> Result<Chord, ShortcutProblem> {
    let lower = value.trim().to_ascii_lowercase();
    let mut parts: Vec<&str> = lower.split('+').collect();
    let key = parts.pop().filter(|key| !key.is_empty());
    let Some(key) = key else {
        return Err(ShortcutProblem::Malformed);
    };
    let (mut has_mod, mut shift, mut alt) = (false, false, false);
    for part in parts {
        let seen = match part {
            "mod" => std::mem::replace(&mut has_mod, true),
            "shift" => std::mem::replace(&mut shift, true),
            "alt" => std::mem::replace(&mut alt, true),
            _ => return Err(ShortcutProblem::Malformed),
        };
        if seen {
            return Err(ShortcutProblem::Malformed);
        }
    }
    if !has_mod {
        return Err(ShortcutProblem::Malformed);
    }
    if !is_supported_key(key) {
        return Err(ShortcutProblem::UnsupportedKey);
    }
    if !shift && !alt {
        return Err(ShortcutProblem::NeedsSecondModifier);
    }
    if os == Os::Mac && shift && !alt && matches!(key, "3" | "4" | "5" | "6") {
        return Err(ShortcutProblem::SystemScreenshot);
    }
    Ok(Chord {
        shift,
        alt,
        key: key.to_owned(),
    })
}

/// The chord as rein stores it, modifiers in the registry's order.
pub fn format_chord(chord: &Chord) -> String {
    let mut out = String::from("mod+");
    if chord.shift {
        out.push_str("shift+");
    }
    if chord.alt {
        out.push_str("alt+");
    }
    out.push_str(&chord.key);
    out
}

/// What the global-shortcut plugin parses (`CommandOrControl+Shift+KeyC`).
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn accelerator(chord: &Chord) -> String {
    let mut out = String::from("CommandOrControl");
    if chord.shift {
        out.push_str("+Shift");
    }
    if chord.alt {
        out.push_str("+Alt");
    }
    out.push('+');
    let key = &chord.key;
    if key.starts_with('f') && key.len() > 1 {
        out.push_str(&key.to_ascii_uppercase());
    } else if key.as_bytes()[0].is_ascii_digit() {
        out.push_str("Digit");
        out.push_str(key);
    } else {
        out.push_str("Key");
        out.push_str(&key.to_ascii_uppercase());
    }
    out
}

/// The XDG shortcuts-spec trigger the portal is offered (`CTRL+SHIFT+ALT+c`).
/// The desktop may let the person change it; it is only a preference.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn portal_trigger(chord: &Chord) -> String {
    let mut out = String::from("CTRL");
    if chord.shift {
        out.push_str("+SHIFT");
    }
    if chord.alt {
        out.push_str("+ALT");
    }
    out.push('+');
    if chord.key.starts_with('f') && chord.key.len() > 1 {
        out.push_str(&chord.key.to_ascii_uppercase());
    } else {
        out.push_str(&chord.key);
    }
    out
}

/// Settings as they may be saved: a shortcut that fails the rules falls
/// back to the default, so a hand-edited file can never register a bare key.
pub fn sanitized(mut settings: CaptureSettings, os: Os) -> CaptureSettings {
    settings.shortcut = match parse_shortcut(&settings.shortcut, os) {
        Ok(chord) => format_chord(&chord),
        Err(_) => DEFAULT_SHORTCUT.to_owned(),
    };
    settings
}

/// Reads the saved settings; a missing or unreadable file is the default.
pub fn read_from(path: &Path, os: Os) -> CaptureSettings {
    let parsed = fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<CaptureSettings>(&raw).ok())
        .unwrap_or_default();
    sanitized(parsed, os)
}

/// Writes the settings, creating the folder when needed.
pub fn write_to(path: &Path, settings: &CaptureSettings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(settings)
        .map_err(|error| format!("could not encode the capture settings: {error}"))?;
    fs::write(path, format!("{body}\n"))
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_off_with_a_three_modifier_chord() {
        let settings = CaptureSettings::default();
        assert!(!settings.enabled);
        assert!(!settings.include_app_text);
        let chord = parse_shortcut(&settings.shortcut, Os::Mac).unwrap();
        assert!(chord.shift && chord.alt);
    }

    #[test]
    fn rejects_bare_keys_and_single_modifier_chords() {
        assert_eq!(
            parse_shortcut("c", Os::Windows),
            Err(ShortcutProblem::Malformed)
        );
        assert_eq!(
            parse_shortcut("shift+alt+c", Os::Windows),
            Err(ShortcutProblem::Malformed)
        );
        assert_eq!(
            parse_shortcut("mod+c", Os::Windows),
            Err(ShortcutProblem::NeedsSecondModifier)
        );
        assert_eq!(
            parse_shortcut("mod+shift+shift+c", Os::Linux),
            Err(ShortcutProblem::Malformed)
        );
        assert_eq!(
            parse_shortcut("mod+ctrl+c", Os::Linux),
            Err(ShortcutProblem::Malformed)
        );
        assert_eq!(
            parse_shortcut("mod+shift+", Os::Linux),
            Err(ShortcutProblem::Malformed)
        );
    }

    #[test]
    fn rejects_keys_the_registrars_cannot_name() {
        for key in [
            "mod+shift+enter",
            "mod+shift+/",
            "mod+shift+f13",
            "mod+shift+f0",
        ] {
            assert_eq!(
                parse_shortcut(key, Os::Windows),
                Err(ShortcutProblem::UnsupportedKey),
                "{key}"
            );
        }
        assert!(parse_shortcut("mod+shift+f12", Os::Windows).is_ok());
        assert!(parse_shortcut("mod+alt+7", Os::Windows).is_ok());
    }

    #[test]
    fn keeps_macos_screenshot_chords_for_macos() {
        assert_eq!(
            parse_shortcut("mod+shift+4", Os::Mac),
            Err(ShortcutProblem::SystemScreenshot)
        );
        assert!(parse_shortcut("mod+shift+4", Os::Windows).is_ok());
        assert!(parse_shortcut("mod+shift+alt+4", Os::Mac).is_ok());
    }

    #[test]
    fn converts_to_each_registrar() {
        let chord = parse_shortcut("MOD+Alt+Shift+C", Os::Linux).unwrap();
        assert_eq!(format_chord(&chord), "mod+shift+alt+c");
        assert_eq!(accelerator(&chord), "CommandOrControl+Shift+Alt+KeyC");
        assert_eq!(portal_trigger(&chord), "CTRL+SHIFT+ALT+c");
        let digit = parse_shortcut("mod+alt+2", Os::Linux).unwrap();
        assert_eq!(accelerator(&digit), "CommandOrControl+Alt+Digit2");
        let function = parse_shortcut("mod+shift+f5", Os::Linux).unwrap();
        assert_eq!(accelerator(&function), "CommandOrControl+Shift+F5");
        assert_eq!(portal_trigger(&function), "CTRL+SHIFT+F5");
    }

    #[test]
    fn a_hand_edited_bad_shortcut_falls_back_to_the_default() {
        let dir = std::env::temp_dir().join(format!("rein-capture-{}", std::process::id()));
        let path = dir.join(FILE_NAME);
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, r#"{"enabled":true,"shortcut":"a"}"#).unwrap();
        let read = read_from(&path, Os::Windows);
        assert!(read.enabled);
        assert!(!read.include_app_text);
        assert_eq!(read.shortcut, DEFAULT_SHORTCUT);
        fs::write(&path, "not json").unwrap();
        assert_eq!(read_from(&path, Os::Windows), CaptureSettings::default());
        let saved = CaptureSettings {
            enabled: true,
            include_app_text: true,
            shortcut: "mod+alt+f2".to_owned(),
        };
        write_to(&path, &saved).unwrap();
        assert_eq!(read_from(&path, Os::Windows), saved);
        fs::remove_dir_all(&dir).unwrap();
    }
}
