//! Reading the person's SSH config for a host, and showing a host key the
//! person has not trusted yet (ADR-142).
//!
//! rein never accepts a new host key by itself. When `ssh` says it does not
//! know the host's key, rein reads the key without signing in
//! (`args::scan_args`), shows its SHA-256 fingerprint, and only when the
//! person confirms it appends exactly those lines to its own known-hosts
//! file, which every later call checks beside the global files. The person's
//! own files are never re-read or rewritten by rein: `ssh` reads them from
//! their config, so a key that changed there is refused as changed. A key
//! that changed is never offered: the person fixes their known hosts.

use serde::Serialize;

/// What `ssh -G` resolved for a destination.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resolved {
    /// The real host name (an alias's `HostName`).
    pub hostname: String,
    /// OpenSSH uses this name in the password prompt when configured.
    pub host_key_alias: Option<String>,
    /// The SSH port.
    pub port: u16,
    /// The user name.
    pub user: String,
    /// The global known-hosts files for this host, which rein's own file
    /// joins (`args::common_options`).
    pub global_known_hosts: Vec<String>,
    /// The person's `ControlPath` for this host, expanded; `None` when they
    /// use none.
    pub control_path: Option<String>,
}

/// Splits `ssh -G`'s list of paths, which it prints unquoted and joined by
/// spaces. A word that cannot start a path (`Ann/…` after `C:/Users/Jo`) is
/// the rest of the one before, so a folder with a space survives.
pub fn split_paths(value: &str) -> Vec<String> {
    let starts_path = |word: &str| {
        let bytes = word.as_bytes();
        // `__PROGRAMDATA__\ssh/…` is how Windows' OpenSSH names its globals.
        word.starts_with(['/', '~', '%', '\\'])
            || word.starts_with("__")
            || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    };
    let mut paths: Vec<String> = Vec::new();
    for word in value.split(' ').filter(|word| !word.is_empty()) {
        match paths.last_mut() {
            Some(last) if !starts_path(word) => {
                last.push(' ');
                last.push_str(word);
            }
            _ => paths.push(word.to_owned()),
        }
    }
    paths.retain(|path| path != "none");
    paths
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
            "hostkeyalias" => resolved.host_key_alias = Some(value.to_owned()),
            "port" => resolved.port = value.parse().unwrap_or(22),
            "user" => resolved.user = value.to_owned(),
            "globalknownhostsfile" => resolved.global_known_hosts = split_paths(value),
            "controlpath" => {
                resolved.control_path =
                    (value != "none" && !value.is_empty()).then(|| value.to_owned())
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
                      userknownhostsfile /home/Jo Ann/.ssh/known_hosts /home/Jo Ann/.ssh/known_hosts2\n\
                      globalknownhostsfile /etc/ssh/ssh_known_hosts /etc/ssh/ssh_known_hosts2\n\
                      controlpath /home/Jo Ann/.ssh/cm-me@box.example.com:2222\n\
                      batchmode no\n";
        let resolved = parse_resolved(output).unwrap();
        assert_eq!(resolved.hostname, "box.example.com");
        assert_eq!(resolved.port, 2222);
        assert_eq!(resolved.user, "me");
        assert_eq!(
            resolved.global_known_hosts,
            vec!["/etc/ssh/ssh_known_hosts", "/etc/ssh/ssh_known_hosts2"]
        );
        assert_eq!(
            resolved.control_path.as_deref(),
            Some("/home/Jo Ann/.ssh/cm-me@box.example.com:2222")
        );
        assert!(parse_resolved("batchmode no\n").is_none());
        let plain =
            parse_resolved("hostname h\nglobalknownhostsfile none\ncontrolpath none\n").unwrap();
        assert!(plain.global_known_hosts.is_empty());
        assert_eq!(plain.control_path, None);
    }

    #[test]
    fn spaced_paths_ssh_prints_unquoted_are_put_back_together() {
        // `ssh -G` prints `C:\Users\Jo Ann\…` as `C:/Users/Jo Ann/…`, unquoted.
        assert_eq!(
            split_paths("C:/Users/Jo Ann/.ssh/known_hosts C:/ProgramData/ssh/ssh_known_hosts"),
            vec![
                "C:/Users/Jo Ann/.ssh/known_hosts",
                "C:/ProgramData/ssh/ssh_known_hosts"
            ]
        );
        assert_eq!(
            split_paths("/x/Jo Ann/.ssh/known_hosts /y/k2 ~/.ssh/k3"),
            vec!["/x/Jo Ann/.ssh/known_hosts", "/y/k2", "~/.ssh/k3"]
        );
        assert!(split_paths("none").is_empty());
        assert_eq!(
            split_paths(
                "__PROGRAMDATA__\\ssh/ssh_known_hosts __PROGRAMDATA__\\ssh/ssh_known_hosts2"
            ),
            vec![
                "__PROGRAMDATA__\\ssh/ssh_known_hosts",
                "__PROGRAMDATA__\\ssh/ssh_known_hosts2"
            ]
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
