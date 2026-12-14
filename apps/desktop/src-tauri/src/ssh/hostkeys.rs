//! Reading the person's SSH config for a host, and showing a host key the
//! person has not trusted yet (ADR-142).
//!
//! rein never accepts a new host key by itself. When `ssh` says it does not
//! know the host's key, rein reads the key without signing in
//! (`args::scan_args`), shows its SHA-256 fingerprint, and only when the
//! person confirms it appends exactly those lines to its own known-hosts
//! file, which every later call checks beside the person's own files. A key
//! that changed is never offered: the person fixes their known hosts.

use serde::Serialize;

/// What `ssh -G` resolved for a destination.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resolved {
    /// The real host name (an alias's `HostName`).
    pub hostname: String,
    /// The SSH port.
    pub port: u16,
    /// The user name.
    pub user: String,
    /// The person's own known-hosts files for this host.
    pub user_known_hosts: Vec<String>,
}

/// Reads `ssh -G` output: one lower-case keyword and its value per line.
pub fn parse_resolved(output: &str) -> Option<Resolved> {
    let mut resolved = Resolved {
        port: 22,
        ..Resolved::default()
    };
    for line in output.lines() {
        let Some((key, value)) = line.trim().split_once(' ') else {
            continue;
        };
        let value = value.trim();
        match key {
            "hostname" => resolved.hostname = value.to_owned(),
            "port" => resolved.port = value.parse().unwrap_or(22),
            "user" => resolved.user = value.to_owned(),
            "userknownhostsfile" => {
                resolved.user_known_hosts = value
                    .split_whitespace()
                    .filter(|path| *path != "none")
                    .map(str::to_owned)
                    .collect();
            }
            _ => {}
        }
    }
    (!resolved.hostname.is_empty()).then_some(resolved)
}

/// One host key as the person sees it before trusting it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Fingerprint {
    /// The key type: `ED25519`, `ECDSA`, `RSA`.
    pub key_type: String,
    /// `SHA256:…`, as `ssh-keygen -l` and `ssh` itself print it.
    pub sha256: String,
}

/// Reads `ssh-keygen -l -f <file>` output (`256 SHA256:… host (ED25519)`).
pub fn parse_fingerprints(output: &str) -> Vec<Fingerprint> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let _bits = fields.next()?;
            let sha256 = fields.next()?;
            if !sha256.starts_with("SHA256:") {
                return None;
            }
            let key_type = line
                .trim_end()
                .rsplit_once('(')
                .and_then(|(_, rest)| rest.strip_suffix(')'))
                .unwrap_or("")
                .to_owned();
            Some(Fingerprint {
                key_type,
                sha256: sha256.to_owned(),
            })
        })
        .collect()
}

/// The key lines a scan wrote, ready to append to rein's file. Comments and
/// blank lines are dropped; a line must look like a known-hosts entry
/// (`host type base64`), so nothing else can be smuggled in.
pub fn trusted_lines(scanned: &str) -> Vec<String> {
    scanned
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            fields.len() == 3
                && (fields[1].starts_with("ssh-")
                    || fields[1].starts_with("ecdsa-")
                    || fields[1].starts_with("sk-"))
                && fields[2]
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '='))
        })
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_g_output_is_read_for_the_host_the_alias_names() {
        let output = "user me\nhostname box.example.com\nport 2222\n\
                      userknownhostsfile /home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2\n\
                      batchmode no\n";
        let resolved = parse_resolved(output).unwrap();
        assert_eq!(resolved.hostname, "box.example.com");
        assert_eq!(resolved.port, 2222);
        assert_eq!(resolved.user, "me");
        assert_eq!(
            resolved.user_known_hosts,
            vec!["/home/me/.ssh/known_hosts", "/home/me/.ssh/known_hosts2"]
        );
        assert!(parse_resolved("batchmode no\n").is_none());
        assert!(
            parse_resolved("hostname h\nuserknownhostsfile none\n")
                .unwrap()
                .user_known_hosts
                .is_empty()
        );
    }

    #[test]
    fn fingerprints_are_read_as_ssh_keygen_prints_them() {
        let output = "256 SHA256:Xx0y1Zz2abcDEF box.example.com (ED25519)\n\
                      3072 SHA256:Rr9qQ8pP7 [box]:2222 (RSA)\n\
                      not a fingerprint\n";
        assert_eq!(
            parse_fingerprints(output),
            vec![
                Fingerprint {
                    key_type: "ED25519".into(),
                    sha256: "SHA256:Xx0y1Zz2abcDEF".into()
                },
                Fingerprint {
                    key_type: "RSA".into(),
                    sha256: "SHA256:Rr9qQ8pP7".into()
                },
            ]
        );
    }

    #[test]
    fn only_known_hosts_entries_are_trusted() {
        let scanned = "# comment\n\
                       box ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample=\n\
                       [box]:2222 ecdsa-sha2-nistp256 AAAAE2VjZHNh+/=\n\
                       @cert-authority * ssh-rsa AAAA\n\
                       box ssh-ed25519 AAAA command=\"rm\"\n\
                       \n";
        assert_eq!(
            trusted_lines(scanned),
            vec![
                "box ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample=",
                "[box]:2222 ecdsa-sha2-nistp256 AAAAE2VjZHNh+/=",
            ]
        );
    }
}
