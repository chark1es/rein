//! Which repository a project folder is a checkout of (ADR-134).
//!
//! Clients group the same repository on several computers into one sidebar
//! project, so each listed project names its repository as `host/path` in
//! lower case, read from the folder's git config. Only files are read (no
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
/// remote, normalised to `host/owner/repo` in lower case.
pub fn repo_key(folder: &Path) -> Option<String> {
    let config = std::fs::read_to_string(common_git_dir(folder)?.join("config")).ok()?;
    let url = remote_url(&config)?;
    let parsed = rein_forge::remote::parse_remote(&url)?;
    Some(format!("{}/{}", parsed.host, parsed.path).to_lowercase())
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
