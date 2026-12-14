//! A computer's name (ADR-141).
//!
//! The daemon owns the name and every device shows it: the sidebar, the hosts
//! menu, Settings → Hosts. rein-connect keeps a copy on the machine's row so a
//! device can show, and change, the name of a computer that is out of reach.
//! The same rule decides what a name may be everywhere it is set (`reind
//! name`, the app, rein-connect), so a name one of them accepts is never
//! refused by another.

/// The longest name a computer may have, in characters (Unicode scalar
/// values). It fits a sidebar chip and a phone alert's title, which caps a
/// device name at the same length.
pub const COMPUTER_NAME_MAX_CHARS: usize = 64;

/// The most UTF-8 bytes a computer's name may take. rein-connect keeps a
/// device's name in at most 120 bytes and a computer's daemon is a device
/// named like the computer, so a name over it would be refused at the next
/// sign-in. 40 characters of Chinese or Japanese fit.
pub const COMPUTER_NAME_MAX_BYTES: usize = 120;

/// Why a name was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComputerNameError {
    /// Longer than [`COMPUTER_NAME_MAX_CHARS`] characters or
    /// [`COMPUTER_NAME_MAX_BYTES`] bytes.
    TooLong,
    /// Holds a control character (a line break, a tab, an escape).
    ControlCharacter,
}

impl std::fmt::Display for ComputerNameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLong => write!(
                f,
                "a computer's name can be at most {COMPUTER_NAME_MAX_CHARS} characters \
                 ({COMPUTER_NAME_MAX_BYTES} bytes)"
            ),
            Self::ControlCharacter => {
                write!(f, "a computer's name can't contain line breaks or tabs")
            }
        }
    }
}

impl std::error::Error for ComputerNameError {}

/// Checks a name a person typed.
///
/// Leading and trailing white space is dropped. An empty name is no name:
/// `Ok(None)` means "use the host name again". Anything else must be at most
/// [`COMPUTER_NAME_MAX_CHARS`] characters and [`COMPUTER_NAME_MAX_BYTES`]
/// bytes, with no control characters. The daemon, `reind name`, the app and
/// every rein-connect route that names a computer (its rename routes and a
/// daemon's sign-in) check a name with this one function.
pub fn normalize_computer_name(raw: &str) -> Result<Option<String>, ComputerNameError> {
    let name = raw.trim();
    if name.is_empty() {
        return Ok(None);
    }
    if name.chars().any(char::is_control) {
        return Err(ComputerNameError::ControlCharacter);
    }
    if name.chars().count() > COMPUTER_NAME_MAX_CHARS || name.len() > COMPUTER_NAME_MAX_BYTES {
        return Err(ComputerNameError::TooLong);
    }
    Ok(Some(name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_trimmed_and_an_empty_one_means_the_host_name() {
        assert_eq!(
            normalize_computer_name("  Big box "),
            Ok(Some("Big box".into()))
        );
        assert_eq!(normalize_computer_name(""), Ok(None));
        assert_eq!(normalize_computer_name("   "), Ok(None));
    }

    #[test]
    fn the_limit_counts_characters_and_bytes() {
        let ascii = "a".repeat(COMPUTER_NAME_MAX_CHARS);
        assert_eq!(normalize_computer_name(&ascii), Ok(Some(ascii.clone())));
        let over = "a".repeat(COMPUTER_NAME_MAX_CHARS + 1);
        assert_eq!(
            normalize_computer_name(&over),
            Err(ComputerNameError::TooLong)
        );
        // 40 three-byte characters fill the 120 bytes; 41 are under the
        // character limit but over the bytes rein-connect keeps.
        let wide = "界".repeat(40);
        assert_eq!(normalize_computer_name(&wide), Ok(Some(wide.clone())));
        assert_eq!(
            normalize_computer_name(&"界".repeat(41)),
            Err(ComputerNameError::TooLong)
        );
    }

    #[test]
    fn control_characters_are_refused() {
        for bad in ["two\nlines", "tab\there", "esc\u{1b}[31m"] {
            assert_eq!(
                normalize_computer_name(bad),
                Err(ComputerNameError::ControlCharacter),
                "{bad:?}"
            );
        }
    }
}
