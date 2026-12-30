//! Which repository a project folder is a checkout of (ADR-134).
//!
//! Clients group the same repository on several computers into one sidebar
//! project, so each listed project names its repository as `host/path`,
//! read from the folder's git config. The host is always lower case; the
//! path keeps its case unless the forge is known to treat it as
//! case-insensitive (GitHub, GitLab.com, Bitbucket, Codeberg), because a
//! self-hosted server may hold `Team/API` and `team/api` as two repositories. Only files are read (no
//! `git` process), so listing stays cheap however many projects there are.

use std::path::{Path, PathBuf};

use rein_protocol::Project;

/// `project` with `repo` filled in from its folder's remotes.
pub fn described(mut project: Project) -> Project {
    project.repo = if project.git {
        repo_key(Path::new(&project.path))
    } else {
        None
    };
    project
}

/// The repository key of a checkout: its `origin` remote, else its only
/// remote, normalised to `host/owner/repo` (the path in lower case only on a
/// forge that ignores its case, [`CASE_INSENSITIVE_FORGES`]). A port the URL
/// names that is not its scheme's usual one stays (`host:8443/owner/repo`):
/// two servers on one name are two forges, and their repositories differ.
pub fn repo_key(folder: &Path) -> Option<String> {
    read_key(folder).ok().flatten()
}

/// Distinguish an unavailable checkout from a successful read with no remote.
pub(crate) fn read_key(folder: &Path) -> std::io::Result<Option<String>> {
    let config = common_git_dir(folder)
        .and_then(|dir| crate::worktrees::git::read_config(&dir.join("config")))
        .ok_or_else(|| std::io::Error::other("Git config unavailable"))?;
    let text = std::str::from_utf8(&config).map_err(std::io::Error::other)?;
    Ok(remote_url(text).as_deref().and_then(checkout_key))
}

/// A relative SSH path starts at the login's home. Keep that distinction
/// for clone reuse and sidebar grouping without publishing the login.
pub(super) fn checkout_key(url: &str) -> Option<String> {
    let key = remote_key(url)?;
    let (host, _) = key.split_once('/')?;
    if CASE_INSENSITIVE_FORGES.contains(&host) {
        return Some(key);
    }
    let parsed = url::Url::parse(url.trim());
    let login = if let Ok(uri) = &parsed {
        // ssh://host/path is absolute. Git expands /~/ relative to home.
        if uri.scheme() != "ssh" || !uri.path().starts_with("/~/") {
            return Some(key);
        }
        uri.username()
    } else {
        let (authority, path) = url.trim().split_once(':')?;
        if path.starts_with('/') {
            return Some(key);
        }
        authority.rsplit_once('@').map_or("", |(login, _)| login)
    };
    // Keep the conventional forge transport interchangeable with HTTPS.
    // An empty login leaves the choice to SSH and gets its own digest.
    if matches!(login, "git" | "gitea" | "forgejo" | "gogs") {
        return Some(key);
    }
    let tag = blake3::hash(login.as_bytes()).to_hex();
    Some(format!("{}@{key}", &tag[..32]))
}

/// The stable host/path used by Memory. Existing fork splits are stored
/// under this spelling (ADR-247) and must keep resolving to their notes.
pub fn remote_key(url: &str) -> Option<String> {
    let parsed = rein_forge::remote::parse_remote(url)?;
    let host = parsed.host.to_ascii_lowercase();
    let path = if CASE_INSENSITIVE_FORGES.contains(&host.as_str()) {
        parsed.path.to_lowercase()
    } else {
        parsed.path
    };
    let host = match explicit_port(url) {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };
    Some(format!("{host}/{path}"))
}

/// Hosted forges whose owner and repository names ignore case, so
/// `github.com/Acme/API` and `github.com/acme/api` are one repository. Any
/// other server (a self-hosted Gitea, cgit, a plain ssh host) keeps the
/// path's case: it may serve two repositories that differ only in case.
const CASE_INSENSITIVE_FORGES: &[&str] =
    &["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"];

/// The port a remote URL with a scheme names, unless it is that scheme's
/// usual one (https 443, http 80, ssh 22, git 9418). The scp-like form
/// (`host:path`) cannot name a port.
fn explicit_port(remote: &str) -> Option<u16> {
    let url = url::Url::parse(remote.trim()).ok()?;
    // `Url::port` already leaves out the usual port of the special schemes.
    let port = url.port()?;
    let usual = match url.scheme() {
        "ssh" => 22,
        "git" => 9418,
        _ => return Some(port),
    };
    (port != usual).then_some(port)
}

/// The folder holding the repository's shared config: `.git` itself, or for
/// a linked worktree (`.git` is a `gitdir:` file) its main repository's.
fn common_git_dir(folder: &Path) -> Option<PathBuf> {
    let dot = folder.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let gitdir = text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))?
        .trim();
    let gitdir = folder.join(gitdir);
    match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(common) => Some(gitdir.join(common.trim())),
        Err(_) => Some(gitdir),
    }
}

/// `remote "origin"`'s url, else the url of the only remote there is.
fn remote_url(config: &str) -> Option<String> {
    let mut section: Option<String> = None;
    let mut urls: Vec<(String, String)> = Vec::new();
    for raw in config.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            section = line
                .strip_prefix("[remote")
                .and_then(|rest| rest.trim().strip_suffix(']'))
                .map(|name| name.trim().trim_matches('"').to_owned());
            continue;
        }
        let Some(remote) = &section else { continue };
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("url") && !urls.iter().any(|(name, _)| name == remote) {
            urls.push((remote.clone(), value.trim().trim_matches('"').to_owned()));
        }
    }
    if let Some((_, url)) = urls.iter().find(|(name, _)| name == "origin") {
        return Some(url.clone());
    }
    match urls.as_slice() {
        [(_, url)] => Some(url.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkout(config: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir(dir.path().join(".git")).expect(".git");
        std::fs::write(dir.path().join(".git/config"), config).expect("config");
        dir
    }

    #[test]
    fn origin_names_the_repository_whatever_its_url_form() {
        for url in [
            "git@github.com:Acme/API.git",
            "https://github.com/acme/api",
            "ssh://git@github.com/acme/api.git",
        ] {
            let dir = checkout(&format!(
                "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = {url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
            ));
            assert_eq!(
                repo_key(dir.path()).as_deref(),
                Some("github.com/acme/api"),
                "{url}"
            );
        }
    }

    #[test]
    fn relative_ssh_checkouts_are_grouped_by_account_without_exposing_the_login() {
        let key = |url: &str| {
            let dir = checkout(&format!("[remote \"origin\"]\n\turl = {url}\n"));
            repo_key(dir.path()).unwrap()
        };
        let alice = key("alice@host:repos/api.git");
        assert!(!alice.contains("alice"));
        assert_eq!(alice, key("alice@HOST:repos/api"));
        assert_ne!(alice, key("bob@host:repos/api"));
        assert_ne!(alice, key("Alice@host:repos/api"));
        assert_ne!(alice, key("git@host:repos/api"));
        assert_ne!(alice, key("alice@host:/repos/api"));
        assert_eq!(key("alice@host:/repos/api"), key("bob@host:/repos/api"));
        assert_eq!(
            key("alice@host:~/repos/api"),
            key("ssh://alice@host/~/repos/api")
        );
        assert_ne!(
            key("ssh://alice@host/~/repos/api"),
            key("ssh://bob@host/~/repos/api")
        );
        let git = key("ssh://git@host/~/repos/api");
        assert_ne!(key("ssh://host/~/repos/api"), git);
        assert_eq!(git, key("https://host/~/repos/api"));
        assert_ne!(key("192.0.2.1:repos/api"), key("git@192.0.2.1:repos/api"));
        assert_eq!(
            key("ssh://github.com/~/repos/api"),
            key("ssh://git@github.com/~/repos/api")
        );
        assert_eq!(
            key("alice@github.com:org/api"),
            key("git@github.com:org/api")
        );
        assert_eq!(
            remote_key("alice@host:repos/api").as_deref(),
            Some("host/repos/api")
        );
    }

    #[test]
    fn a_path_keeps_its_case_unless_the_forge_ignores_it() {
        let key = |url: &str| {
            let dir = checkout(&format!("[remote \"origin\"]\n\turl = {url}\n"));
            repo_key(dir.path())
        };
        // A self-hosted server may hold both: two repositories.
        assert_eq!(
            key("https://git.example.com/Team/API.git").as_deref(),
            Some("git.example.com/Team/API")
        );
        assert_eq!(
            key("git@git.example.com:team/api.git").as_deref(),
            Some("git.example.com/team/api")
        );
        // The host is a name in DNS, whatever its case.
        assert_eq!(
            key("https://Git.Example.com/Team/API").as_deref(),
            Some("git.example.com/Team/API")
        );
        // The hosted forges ignore case: one repository however it is typed.
        for (url, expected) in [
            ("https://GitHub.com/Acme/API", "github.com/acme/api"),
            ("git@gitlab.com:Group/Tool.git", "gitlab.com/group/tool"),
            (
                "https://bitbucket.org/Team/Repo.git",
                "bitbucket.org/team/repo",
            ),
            ("https://codeberg.org/Me/Thing", "codeberg.org/me/thing"),
        ] {
            assert_eq!(key(url).as_deref(), Some(expected), "{url}");
        }
    }

    #[test]
    fn a_port_other_than_the_usual_one_keeps_two_servers_apart() {
        let key = |url: &str| {
            let dir = checkout(&format!("[remote \"origin\"]\n\turl = {url}\n"));
            repo_key(dir.path())
        };
        assert_eq!(
            key("https://git.example.com:8443/acme/api.git").as_deref(),
            Some("git.example.com:8443/acme/api")
        );
        assert_eq!(
            key("https://git.example.com:9443/acme/api").as_deref(),
            Some("git.example.com:9443/acme/api")
        );
        assert_eq!(
            key("ssh://git@git.example.com:2222/acme/api").as_deref(),
            Some("git.example.com:2222/acme/api")
        );
        // The usual port of each scheme reads as no port at all.
        for url in [
            "https://git.example.com:443/acme/api",
            "ssh://git@git.example.com:22/acme/api",
            "git@git.example.com:acme/api.git",
        ] {
            assert_eq!(
                key(url).as_deref(),
                Some("git.example.com/acme/api"),
                "{url}"
            );
        }
    }

    #[test]
    fn origin_wins_over_other_remotes_and_a_lone_remote_still_counts() {
        let dir = checkout(
            "[remote \"upstream\"]\n\turl = https://github.com/up/api\n[remote \"origin\"]\n\turl = https://github.com/me/api\n",
        );
        assert_eq!(repo_key(dir.path()).as_deref(), Some("github.com/me/api"));
        let dir = checkout("[remote \"fork\"]\n\turl = https://gitlab.com/me/tool.git\n");
        assert_eq!(repo_key(dir.path()).as_deref(), Some("gitlab.com/me/tool"));
        // Two remotes and no origin: no single answer, so none.
        let dir = checkout(
            "[remote \"a\"]\n\turl = https://github.com/a/x\n[remote \"b\"]\n\turl = https://github.com/b/x\n",
        );
        assert_eq!(repo_key(dir.path()), None);
    }

    #[test]
    fn no_remote_or_no_git_has_no_repository() {
        let dir = checkout("[core]\n\tbare = false\n");
        assert_eq!(repo_key(dir.path()), None);
        let plain = tempfile::tempdir().expect("temp dir");
        assert_eq!(repo_key(plain.path()), None);
    }

    #[test]
    fn a_linked_worktree_reads_its_main_repository() {
        let main = checkout("[remote \"origin\"]\n\turl = git@github.com:acme/api.git\n");
        let admin = main.path().join(".git/worktrees/feature");
        std::fs::create_dir_all(&admin).expect("admin dir");
        std::fs::write(admin.join("commondir"), "../..\n").expect("commondir");
        let linked = tempfile::tempdir().expect("linked");
        std::fs::write(
            linked.path().join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .expect(".git file");
        assert_eq!(
            repo_key(linked.path()).as_deref(),
            Some("github.com/acme/api")
        );
    }
}
