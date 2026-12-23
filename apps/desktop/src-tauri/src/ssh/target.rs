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
pub struct SshTarget {
    raw: String,
    port: Option<u16>,
}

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
        let host = match value.split_once('@') {
            Some((user, host)) if !user.is_empty() && !user.contains(':') => host,
            Some(_) => return Err(TargetError::Malformed),
            None => value,
        };
        if host.is_empty() || host.starts_with('-') || host.contains('@') {
            return Err(TargetError::Malformed);
        }
        // Only a single colon separates a port. A bare IPv6 address
        // (including its last group of digits) goes to ssh unchanged.
        let port = match host.split_once(':') {
            None => None,
            Some(_) if host.parse::<std::net::Ipv6Addr>().is_ok() => None,
            Some((name, digits))
                if !name.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) =>
            {
                Some(
                    digits
                        .parse::<u16>()
                        .ok()
                        .filter(|n| *n != 0)
                        .ok_or(TargetError::Malformed)?,
                )
            }
            _ => return Err(TargetError::Malformed),
        };
        Ok(Self {
            raw: value.to_owned(),
            port,
        })
    }

    /// The original address for progress events and the store.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    fn destination(&self) -> &str {
        match self.port {
            Some(_) => self.raw.rsplit_once(':').unwrap().0,
            None => &self.raw,
        }
    }

    /// Every call, including -G and the host key scan, uses the same port.
    pub fn append_to(&self, args: &mut Vec<String>) {
        if let Some(port) = self.port {
            args.extend(["-p".to_owned(), port.to_string()]);
        }
        args.extend(["--".to_owned(), self.destination().to_owned()]);
    }

    /// The host part, for a name before the computer says its own.
    pub fn host(&self) -> &str {
        self.destination().rsplit('@').next().unwrap_or_default()
    }
}

impl fmt::Display for SshTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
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
