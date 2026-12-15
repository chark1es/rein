//! What the person types to name a computer over SSH (ADR-142): `user@host`,
//! a host, or an alias from their SSH config.
//!
//! The value ends up as an `ssh` argument, so anything that could be read as
//! an option, or that a shell or `ssh_config` token would treat specially, is
//! refused here, before any process runs. The command line also puts `--`
//! before it, so even a value that slipped past this check is never an
//! option.

use std::fmt;

/// The longest destination accepted. Host names are at most 253 bytes; a
/// user name and `@` fit in the rest.
pub const MAX_TARGET_LEN: usize = 320;

/// A destination `ssh` may be given.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SshTarget(String);

/// Why a destination was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetError {
    /// Nothing was typed.
    Empty,
    /// Longer than [`MAX_TARGET_LEN`].
    TooLong,
    /// Starts with `-`, which `ssh` would read as an option.
    LooksLikeOption,
    /// Has a character no host, user or alias needs (a space, a quote, `%`
    /// tokens, a slash, a control character).
    Invalid(char),
    /// `user@` with no host, `@host` with no user, or several `@`.
    Malformed,
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "type user@host or an SSH alias"),
            Self::TooLong => write!(f, "the address is too long"),
            Self::LooksLikeOption => write!(f, "an address cannot start with -"),
            Self::Invalid(ch) => write!(f, "an address cannot contain {ch:?}"),
            Self::Malformed => write!(f, "use user@host, host or an SSH alias"),
        }
    }
}

impl SshTarget {
    /// Checks a typed destination. Surrounding spaces are dropped.
    pub fn parse(raw: &str) -> Result<Self, TargetError> {
        let value = raw.trim();
        if value.is_empty() {
            return Err(TargetError::Empty);
        }
        if value.len() > MAX_TARGET_LEN {
            return Err(TargetError::TooLong);
        }
        if value.starts_with('-') {
            return Err(TargetError::LooksLikeOption);
        }
        if let Some(bad) = value.chars().find(|ch| !allowed(*ch)) {
            return Err(TargetError::Invalid(bad));
        }
        let mut parts = value.split('@');
        let first = parts.next().unwrap_or_default();
        match (parts.next(), parts.next()) {
            (None, _) => {}
            (Some(host), None) => {
                if first.is_empty() || host.is_empty() || host.starts_with('-') {
                    return Err(TargetError::Malformed);
                }
            }
            (Some(_), Some(_)) => return Err(TargetError::Malformed),
        }
        Ok(Self(value.to_owned()))
    }

    /// The destination as `ssh` receives it.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The host part, for a name before the computer says its own.
    pub fn host(&self) -> &str {
        self.0.rsplit('@').next().unwrap_or(&self.0)
    }
}

impl fmt::Display for SshTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Letters, digits and the punctuation host names, IPv6 addresses, user names
/// and aliases use. No `%` (an `ssh_config` token), no `/`, no spaces, no
/// quotes, no shell metacharacters.
fn allowed(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | '@' | ':' | '+')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_users_and_aliases_are_accepted() {
        for value in [
            "box",
            "user@box.example.com",
            "first.last@10.0.0.4",
            "dev-box_2",
            "me@fe80::1",
            "  alias  ",
        ] {
            let target = SshTarget::parse(value).expect(value);
            assert_eq!(target.as_str(), value.trim());
        }
        assert_eq!(SshTarget::parse("me@box").unwrap().host(), "box");
        assert_eq!(SshTarget::parse("box").unwrap().host(), "box");
    }

    #[test]
    fn anything_ssh_could_read_as_an_option_is_refused() {
        assert_eq!(
            SshTarget::parse("-oProxyCommand=touch /tmp/x"),
            Err(TargetError::LooksLikeOption)
        );
        assert_eq!(SshTarget::parse("-p"), Err(TargetError::LooksLikeOption));
        assert_eq!(
            SshTarget::parse("me@-oProxyJump"),
            Err(TargetError::Malformed)
        );
    }

    #[test]
    fn shell_and_config_tokens_are_refused() {
        for (value, bad) in [
            ("box; rm -rf ~", ';'),
            ("box host", ' '),
            ("box$(id)", '$'),
            ("box`id`", '`'),
            ("%h", '%'),
            ("ssh://box", '/'),
            ("'box'", '\''),
        ] {
            assert_eq!(
                SshTarget::parse(value),
                Err(TargetError::Invalid(bad)),
                "{value:?}"
            );
        }
        assert_eq!(SshTarget::parse("a\nb"), Err(TargetError::Invalid('\n')));
    }

    #[test]
    fn empty_long_and_malformed_values_are_refused() {
        assert_eq!(SshTarget::parse("   "), Err(TargetError::Empty));
        assert_eq!(
            SshTarget::parse(&"a".repeat(MAX_TARGET_LEN + 1)),
            Err(TargetError::TooLong)
        );
        assert_eq!(SshTarget::parse("user@"), Err(TargetError::Malformed));
        assert_eq!(SshTarget::parse("@box"), Err(TargetError::Malformed));
        assert_eq!(SshTarget::parse("a@b@c"), Err(TargetError::Malformed));
    }
}
