//! The `skills` CLI from skills.sh (`npx skills add`), ADR-130.
//!
//! People install skills with `npx skills add owner/repo`. That tool puts the
//! real folder in `~/.agents/skills/<name>`, links it into the folders of
//! harnesses that do not read that shared folder (Claude Code), and records
//! where each skill came from in a lock file. rein reads the lock file to show
//! the source, and runs the same tool to add a package, so a skill added from
//! rein is laid out (and later updated by `npx skills update`) exactly like
//! one added in a terminal.
//!
//! The tool is run with an argument list, never through a shell, and every
//! value is validated first. Without Node.js, rein clones the repository
//! itself and installs the skill as its own copy.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use rein_protocol::{HarnessKind, SkillPackageEntry};
use serde::Deserialize;

use crate::error::SkillError;

/// How long one run of the `skills` CLI may take (it downloads the CLI on
/// first use, then the repository).
pub const CLI_TIMEOUT: Duration = Duration::from_secs(180);

/// The CLI package npx runs; pinned to the major version whose flags and
/// `--json` output rein was tested against (1.10.1).
pub const CLI_PACKAGE: &str = "skills@1";

/// One skill in the lock file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockEntry {
    /// Package it came from, e.g. `vercel-labs/agent-skills`.
    pub source: String,
    /// `SKILL.md` path inside the package.
    pub skill_path: Option<String>,
}

#[derive(Deserialize)]
struct LockFile {
    #[serde(default)]
    skills: BTreeMap<String, LockFileEntry>,
}

#[derive(Deserialize)]
struct LockFileEntry {
    #[serde(default)]
    source: Option<String>,
    #[serde(default, rename = "skillPath")]
    skill_path: Option<String>,
}

/// Reads the `skills` CLI's global lock file. A missing or unreadable file is
/// an empty map: the lock only adds a label.
pub fn read_lock(path: &Path) -> BTreeMap<String, LockEntry> {
    let Ok(bytes) = std::fs::read(path) else {
        return BTreeMap::new();
    };
    let Ok(lock) = serde_json::from_slice::<LockFile>(&bytes) else {
        return BTreeMap::new();
    };
    lock.skills
        .into_iter()
        .filter_map(|(name, entry)| {
            Some((
                name,
                LockEntry {
                    source: entry.source.filter(|source| !source.is_empty())?,
                    skill_path: entry.skill_path,
                },
            ))
        })
        .collect()
}

/// Checks a package (`owner/repo` or an `https://` URL) before it becomes a
/// command-line argument.
pub fn validate_package(package: &str) -> Result<String, SkillError> {
    let package = package.trim();
    let invalid = || {
        SkillError::InvalidSource(format!(
            "{package:?} is not a skills.sh package; use owner/repo or a GitHub URL"
        ))
    };
    if package.is_empty() || package.starts_with('-') || package.len() > 300 {
        return Err(invalid());
    }
    if let Some(rest) = package.strip_prefix("https://") {
        let allowed = |c: char| c.is_ascii_alphanumeric() || "._~/:@-".contains(c);
        if rest.is_empty() || !rest.chars().all(allowed) || rest.contains("..") {
            return Err(invalid());
        }
        return Ok(package.to_owned());
    }
    let mut parts = package.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(invalid());
    };
    let part_ok = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '-'])
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    if !part_ok(owner) || !part_ok(repo) {
        return Err(invalid());
    }
    Ok(package.to_owned())
}

/// Checks a skill name before it becomes a command-line argument.
pub fn validate_skill(name: &str) -> Result<String, SkillError> {
    let name = name.trim();
    let ok = !name.is_empty()
        && name.len() <= 120
        && !name.starts_with(['.', '-'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if ok {
        Ok(name.to_owned())
    } else {
        Err(SkillError::InvalidSource(format!(
            "{name:?} is not a skill name"
        )))
    }
}

/// The git URL of a package, for rein's own download.
pub fn git_url(package: &str) -> String {
    if let Some(rest) = package.strip_prefix("https://github.com/") {
        let mut parts = rest.split('/').filter(|part| !part.is_empty());
        if let (Some(owner), Some(repo)) = (parts.next(), parts.next()) {
            let repo = repo.trim_end_matches(".git");
            return format!("https://github.com/{owner}/{repo}.git");
        }
    }
    if package.starts_with("https://") {
        return package.to_owned();
    }
    format!("https://github.com/{package}.git")
}

/// The `skills` CLI's name for a harness (`-a`).
pub fn agent_name(harness: HarnessKind) -> Option<&'static str> {
    match harness {
        HarnessKind::ClaudeCode => Some("claude-code"),
        HarnessKind::Codex => Some("codex"),
        HarnessKind::Opencode => Some("opencode"),
        HarnessKind::Antigravity => Some("antigravity"),
        _ => None,
    }
}

/// Finds `npx` on `PATH` (`npx.cmd` on Windows).
pub fn find_npx() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let names: &[&str] = if cfg!(windows) {
        &["npx.cmd", "npx.exe", "npx"]
    } else {
        &["npx"]
    };
    std::env::split_paths(&path).find_map(|directory| {
        names
            .iter()
            .map(|name| directory.join(name))
            .find(|candidate| candidate.is_file())
    })
}

/// One skill the CLI reports as installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    /// Skill name.
    pub name: String,
    /// The canonical folder it wrote.
    pub path: PathBuf,
}

#[derive(Deserialize)]
struct JsonResult {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// Reads the `--json` result array the CLI prints after its progress output.
pub fn parse_add_json(stdout: &str) -> Result<Vec<Installed>, SkillError> {
    let start = stdout
        .match_indices("\n[")
        .map(|(index, _)| index + 1)
        .chain(stdout.starts_with('[').then_some(0))
        // The result is the last array printed.
        .max()
        .ok_or_else(|| SkillError::InvalidSource("the skills CLI printed no result".to_owned()))?;
    let results: Vec<JsonResult> =
        serde_json::from_str(stdout[start..].trim()).map_err(|error| {
            SkillError::InvalidSource(format!("could not read the skills CLI result: {error}"))
        })?;
    let mut installed = Vec::new();
    let mut failures = Vec::new();
    for result in results {
        match (result.status.as_deref(), result.name, result.path) {
            (Some("installed" | "updated" | "unchanged" | "skipped"), Some(name), Some(path)) => {
                installed.push(Installed {
                    name,
                    path: PathBuf::from(path),
                });
            }
            (_, name, _) => failures.push(
                result
                    .error
                    .or(name)
                    .unwrap_or_else(|| "unknown failure".to_owned()),
            ),
        }
    }
    if installed.is_empty() {
        return Err(SkillError::InvalidSource(if failures.is_empty() {
            "the skills CLI installed nothing".to_owned()
        } else {
            format!("the skills CLI failed: {}", failures.join("; "))
        }));
    }
    Ok(installed)
}

/// Removes terminal escape sequences from CLI output.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Reads the "Available Skills" list `skills add <package> --list` prints:
/// each name on a line indented four spaces after the `│` gutter, its
/// description below it indented six.
pub fn parse_list(stdout: &str) -> Vec<SkillPackageEntry> {
    let text = strip_ansi(stdout);
    let mut entries: Vec<SkillPackageEntry> = Vec::new();
    let mut in_list = false;
    for line in text.lines() {
        if line.contains("Available Skills") {
            in_list = true;
            continue;
        }
        if !in_list {
            continue;
        }
        let Some(body) = line.strip_prefix('│').or_else(|| line.strip_prefix('|')) else {
            if line.trim().is_empty() {
                continue;
            }
            // Anything outside the gutter ends the list.
            if !entries.is_empty() {
                break;
            }
            continue;
        };
        let indent = body.len() - body.trim_start().len();
        let content = body.trim();
        if content.is_empty() {
            continue;
        }
        if indent == 4 && validate_skill(content).is_ok() {
            entries.push(SkillPackageEntry {
                name: content.to_owned(),
                description: String::new(),
            });
        } else if indent >= 6
            && let Some(last) = entries.last_mut()
        {
            if !last.description.is_empty() {
                last.description.push(' ');
            }
            last.description.push_str(content);
        }
    }
    entries
}

/// A configured `skills` CLI.
#[derive(Clone, Debug)]
pub struct SkillsCli {
    /// `npx` (or a stand-in in tests).
    pub program: PathBuf,
    /// Home directory the CLI installs into; set as `HOME` and `USERPROFILE`
    /// so it always writes where rein reads.
    pub home: Option<PathBuf>,
    /// Scratch directory the CLI runs in (never a project).
    pub workdir: PathBuf,
    /// Deadline for one run.
    pub timeout: Duration,
}

impl SkillsCli {
    /// Installs `skills` (all of the package's skills when empty, which the
    /// CLI allows only for a one-skill package) globally for `agents`.
    pub async fn add(
        &self,
        package: &str,
        skills: &[String],
        agents: &[&str],
    ) -> Result<Vec<Installed>, SkillError> {
        let package = validate_package(package)?;
        let mut args: Vec<String> = vec![
            "--yes".into(),
            CLI_PACKAGE.into(),
            "add".into(),
            package,
            "--global".into(),
            "--yes".into(),
            "--json".into(),
        ];
        if !skills.is_empty() {
            args.push("--skill".into());
            for skill in skills {
                args.push(validate_skill(skill)?);
            }
        }
        if !agents.is_empty() {
            args.push("--agent".into());
            args.extend(agents.iter().map(|agent| (*agent).to_owned()));
        }
        let stdout = self.run(&args).await?;
        parse_add_json(&stdout)
    }

    /// Lists the skills a package offers without installing anything.
    pub async fn list(&self, package: &str) -> Result<Vec<SkillPackageEntry>, SkillError> {
        let package = validate_package(package)?;
        let args: Vec<String> = vec![
            "--yes".into(),
            CLI_PACKAGE.into(),
            "add".into(),
            package,
            "--list".into(),
        ];
        let stdout = self.run(&args).await?;
        Ok(parse_list(&stdout))
    }

    async fn run(&self, args: &[String]) -> Result<String, SkillError> {
        std::fs::create_dir_all(&self.workdir)?;
        let mut command = std::process::Command::new(&self.program);
        command
            .args(args)
            .current_dir(&self.workdir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("NO_COLOR", "1")
            .env("DO_NOT_TRACK", "1")
            .env("DISABLE_TELEMETRY", "1")
            .env("npm_config_yes", "true")
            .env("npm_config_update_notifier", "false");
        if let Some(home) = &self.home {
            command.env("HOME", home).env("USERPROFILE", home);
        }
        crate::source::own_process_group(&mut command);
        let child = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                SkillError::InvalidSource(format!(
                    "could not run {}: {error}",
                    self.program.display()
                ))
            })?;
        let pid = child.id().unwrap_or(0);
        let mut waiting = Box::pin(child.wait_with_output());
        let output = tokio::select! {
            output = &mut waiting => output?,
            _ = tokio::time::sleep(self.timeout) => {
                crate::source::kill_process_tree(pid);
                let _ = tokio::time::timeout(Duration::from_secs(5), &mut waiting).await;
                return Err(SkillError::InvalidSource(format!(
                    "the skills CLI did not finish within {}s",
                    self.timeout.as_secs()
                )));
            }
        };
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        if !output.status.success() {
            let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
            // With --json a failure still prints its result array.
            if let Err(error) = parse_add_json(&stdout) {
                let detail = stderr
                    .lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                return Err(SkillError::InvalidSource(if detail.is_empty() {
                    error.to_string()
                } else {
                    format!("the skills CLI failed: {detail}")
                }));
            }
        }
        Ok(stdout)
    }
}

/// Finds skill folders in a cloned package: `skills/<name>`, `<name>`, the
/// root, or any folder up to four levels down whose `SKILL.md` declares the
/// name. Returns `(name, folder)` for each wanted name (every skill when
/// `wanted` is empty).
pub fn find_in_repo(root: &Path, wanted: &[String]) -> Vec<(String, PathBuf)> {
    let mut found: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((directory, depth)) = stack.pop() {
        if directory.join(crate::model::SKILL_FILE).is_file()
            && let Ok(text) = std::fs::read_to_string(directory.join(crate::model::SKILL_FILE))
        {
            let name = crate::frontmatter::parse(&text)
                .ok()
                .and_then(|parsed| parsed.frontmatter.name)
                .filter(|name| !name.trim().is_empty())
                .or_else(|| {
                    directory
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                });
            if let Some(name) = name {
                // The shallowest folder wins a name.
                found.entry(name).or_insert_with(|| directory.clone());
            }
        }
        if depth >= 4 {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                !name.starts_with('.') && name != "node_modules"
            })
            .map(|entry| entry.path())
            .collect();
        children.sort();
        children.reverse();
        stack.extend(children.into_iter().map(|child| (child, depth + 1)));
    }
    if wanted.is_empty() {
        return found.into_iter().collect();
    }
    wanted
        .iter()
        .filter_map(|name| found.get(name).map(|path| (name.clone(), path.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_are_validated_before_they_become_arguments() {
        assert!(validate_package("vercel-labs/agent-skills").is_ok());
        assert!(validate_package("https://github.com/vercel-labs/agent-skills").is_ok());
        assert!(validate_package("--yes").is_err());
        assert!(validate_package("owner/repo; rm -rf ~").is_err());
        assert!(validate_package("owner/../repo").is_err());
        assert!(validate_package("owner/repo/extra").is_err());
        assert!(validate_package("https://evil.test/$(id)").is_err());
        assert!(validate_skill("web-design-guidelines").is_ok());
        assert!(validate_skill("-a").is_err());
        assert!(validate_skill("a b").is_err());
    }

    #[test]
    fn git_urls_come_from_owner_repo_or_a_github_link() {
        assert_eq!(git_url("a/b"), "https://github.com/a/b.git");
        assert_eq!(
            git_url("https://github.com/a/b/tree/main/skills/x"),
            "https://github.com/a/b.git"
        );
        assert_eq!(
            git_url("https://github.com/a/b.git"),
            "https://github.com/a/b.git"
        );
    }

    #[test]
    fn reads_the_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".skill-lock.json");
        std::fs::write(
            &path,
            r#"{"version":3,"skills":{"unslop":{"source":"owner/repo","sourceType":"github","skillPath":"skills/unslop/SKILL.md"}}}"#,
        )
        .unwrap();
        let lock = read_lock(&path);
        assert_eq!(lock["unslop"].source, "owner/repo");
        assert_eq!(
            lock["unslop"].skill_path.as_deref(),
            Some("skills/unslop/SKILL.md")
        );
        assert!(read_lock(&dir.path().join("missing.json")).is_empty());
    }

    // Captured from `npx skills@1.10.1 add vercel-labs/agent-skills -g -y
    // --skill web-design-guidelines -a claude-code codex --json`.
    #[test]
    fn reads_the_json_result_after_progress_output() {
        let stdout = "\n│\n●  Selected 1 skill: web-design-guidelines\n\n│\n◇  Installation Summary\n\n[\n  {\n    \"name\": \"web-design-guidelines\",\n    \"status\": \"installed\",\n    \"source\": \"vercel-labs/agent-skills\",\n    \"path\": \"/h/.agents/skills/web-design-guidelines\",\n    \"scope\": \"global\",\n    \"mode\": \"symlink\"\n  }\n]\n";
        let installed = parse_add_json(stdout).unwrap();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].name, "web-design-guidelines");
        assert_eq!(
            installed[0].path,
            PathBuf::from("/h/.agents/skills/web-design-guidelines")
        );

        let failed = "[\n {\"status\": \"failed\", \"error\": \"no such skill\"}\n]";
        assert!(
            parse_add_json(failed)
                .unwrap_err()
                .to_string()
                .contains("no such skill")
        );
    }

    #[test]
    fn reads_the_available_skills_list() {
        let stdout = "◇  Found 2 skills\n\u{1b}[?25h\n│\n◇  Available Skills\n│\n│    deploy-to-vercel\n│\n│      Deploy applications.\n│      Second line.\n│\n│    web-design-guidelines\n│\n│      Review UI code.\n│\n└  Done\n";
        let entries = parse_list(stdout);
        assert_eq!(
            entries,
            vec![
                SkillPackageEntry {
                    name: "deploy-to-vercel".into(),
                    description: "Deploy applications. Second line.".into(),
                },
                SkillPackageEntry {
                    name: "web-design-guidelines".into(),
                    description: "Review UI code.".into(),
                },
            ]
        );
    }

    #[test]
    fn finds_skills_in_a_package_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let write = |relative: &str, name: &str| {
            let folder = dir.path().join(relative);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: d\n---\n"),
            )
            .unwrap();
        };
        write("skills/one", "one");
        write("nested/deeper/two", "two");
        write(".git/hidden", "hidden");
        let found = find_in_repo(dir.path(), &[]);
        let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, vec!["one", "two"]);
        let one = find_in_repo(dir.path(), &["one".to_owned()]);
        assert_eq!(one[0].1, dir.path().join("skills/one"));
    }
}
