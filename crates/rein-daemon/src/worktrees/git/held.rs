//! Git in a checkout that holds a stranger's code (ADR-266).
//!
//! The person's git config can lead git into the checkout it works on: a
//! relative `core.hooksPath` (Husky sets one), a filter that is a script of the
//! project, an ssh wrapper at `./tools/ssh`. In the project those files are the
//! person's; in a fork's checkout they are the fork's. So a held checkout is
//! marked, in git's own record of it, and every git the daemon builds asks for
//! the mark ([`super::command`], [`super::read_command`]) and gets
//! [`environment`]. A new caller cannot forget it.
//!
//! The mark goes with the registration, like the owner token beside it, so it
//! outlives the thread, a restart and a lost record.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The file in a registration's admin dir that says its checkout is held.
const MARK: &str = "rein-held";

thread_local! {
    /// Whether this thread runs a setup the person asked for ([`released`]).
    static RELEASED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks the checkout registered at `admin` as a stranger's code.
pub(crate) fn hold(admin: &Path) -> Result<(), String> {
    std::fs::write(admin.join(MARK), b"")
        .map_err(|error| format!("could not mark the checkout as a fork's: {error}"))
}

/// Takes the mark off again.
pub(crate) fn release(admin: &Path) -> Result<(), String> {
    match std::fs::remove_file(admin.join(MARK)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("could not release the checkout: {error}"))
        }
        _ => Ok(()),
    }
}

/// Whether the registration `admin` has the mark.
pub(crate) fn is_marked(admin: &Path) -> bool {
    // A mark that cannot be looked at counts.
    !matches!(
        admin.join(MARK).symlink_metadata(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// The registration of the linked checkout whose top folder is `path`.
pub(crate) fn registration_of(path: &Path) -> Option<PathBuf> {
    let gitfile = path.join(".git");
    let is_file = gitfile.symlink_metadata().is_ok_and(|meta| meta.is_file());
    is_file.then(|| super::gitfile_target(&gitfile)).flatten()
}

/// Whether `dir` is in a held checkout, also in a repository somebody made or
/// checked out inside one. A few small reads and no git.
pub(crate) fn is_held(dir: &Path) -> bool {
    super::norm(dir)
        .ancestors()
        .filter_map(registration_of)
        .any(|admin| is_marked(&admin))
}

/// Runs `setup` with the git built on this thread as in any other checkout:
/// the person asked for it. The mark stays until it worked.
pub(crate) fn released<T>(setup: impl FnOnce() -> T) -> T {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            RELEASED.set(self.0);
        }
    }
    let _back = Back(RELEASED.replace(true));
    setup()
}

/// Puts [`environment`] on a git that works in `dir`, when that is held.
pub(super) fn guard(command: &mut Command, dir: &Path) {
    if !RELEASED.get() && is_held(dir) {
        guard_always(command, dir, None);
    }
}

/// [`guard`] for a checkout that has no mark yet, or whose folder may have lost
/// the way to its registration `admin`.
pub(super) fn guard_always(command: &mut Command, dir: &Path, admin: Option<&Path>) {
    match environment_through(dir, admin) {
        Ok(variables) => {
            command.envs(variables);
        }
        Err(error) => {
            tracing::warn!(%error, dir = %dir.display(), "git is not run in a fork's checkout");
            // Git refuses to start on what it cannot parse.
            command.env(PARAMETERS, "the config could not be read");
        }
    }
}

/// What keeps every git started with it in `dir`, and every git those start,
/// from running a file of the checkout: no hooks, no filter but Git LFS, and
/// none of the person's own commands that lead into the checkout.
///
/// Git LFS keeps cleaning, so its files do not read as changed, but fetches
/// nothing: a fork's `.lfsconfig` may name any address. Blocking.
pub(crate) fn environment(dir: &Path) -> Result<Vec<(String, String)>, String> {
    environment_through(dir, None)
}

fn environment_through(dir: &Path, admin: Option<&Path>) -> Result<Vec<(String, String)>, String> {
    let mut list = super::plain_command(dir);
    if let Some(admin) = admin {
        list.arg("--git-dir").arg(admin);
    }
    list.args(["-c", BARE, "config", "--null", "--list"]);
    let listed = super::run_command(&mut list, super::observation_timeout())?;
    let mut config: Vec<(String, String)> = vec![
        pair(super::NO_HOOKS),
        pair("core.fsmonitor=false"),
        pair("core.untrackedCache=false"),
        pair(BARE),
    ];
    config.extend(overrides(&entries(&listed), &super::norm(dir)));

    let parameters: Vec<String> = config
        .iter()
        .map(|(key, value)| format!("{}={}", quoted(key), quoted(value)))
        .collect();
    let mut variables = vec![
        ("GIT_LFS_SKIP_SMUDGE".to_owned(), "1".to_owned()),
        (PARAMETERS.to_owned(), parameters.join(" ")),
    ];
    // `./node_modules/.bin` in `PATH` would find the fork's own `git-lfs`.
    if let Some(path) = std::env::var_os("PATH")
        && let Some(path) = absolute_only(&path)
    {
        variables.push(("PATH".to_owned(), path));
    }
    Ok(variables)
}

/// The variable in which git hands its `-c` settings to the git it starts. One
/// variable goes through whole or not at all, where an agent's shell may leave
/// out the `GIT_CONFIG_KEY_n` that `GIT_CONFIG_COUNT` counts on: Codex can be
/// told to drop every name with `KEY` in it.
const PARAMETERS: &str = "GIT_CONFIG_PARAMETERS";

/// `text` as git quotes it there.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// A bare repository committed as plain files is not taken for the repository
/// of the folder it is in: its config would be the fork's.
const BARE: &str = "safe.bareRepository=explicit";

fn pair(setting: &str) -> (String, String) {
    let (key, value) = setting.split_once('=').unwrap_or((setting, ""));
    (key.to_owned(), value.to_owned())
}

/// `path` without its relative entries, or `None` when it has none.
fn absolute_only(path: &std::ffi::OsStr) -> Option<String> {
    let all: Vec<PathBuf> = std::env::split_paths(path).collect();
    let kept: Vec<&PathBuf> = all.iter().filter(|entry| entry.is_absolute()).collect();
    (kept.len() < all.len())
        .then(|| std::env::join_paths(kept).ok()?.into_string().ok())
        .flatten()
}

/// One setting of `git config --null --list`: section and variable in lower
/// case, and what is between them as it is written.
struct Entry {
    section: String,
    name: Option<String>,
    variable: String,
    value: String,
}

impl Entry {
    fn key(&self, variable: &str) -> String {
        match &self.name {
            Some(name) => format!("{}.{name}.{variable}", self.section),
            None => format!("{}.{variable}", self.section),
        }
    }
}

fn entries(listed: &[u8]) -> Vec<Entry> {
    listed
        .split(|byte| *byte == 0)
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let (key, value) = record.split_once('\n').unwrap_or((&record, ""));
            let (section, rest) = key.split_once('.')?;
            let (name, variable) = match rest.rsplit_once('.') {
                Some((name, variable)) => (Some(name.to_owned()), variable),
                None => (None, rest),
            };
            Some(Entry {
                section: section.to_ascii_lowercase(),
                name,
                variable: variable.to_ascii_lowercase(),
                value: value.to_owned(),
            })
        })
        .collect()
}

/// The settings that take back what `entries` would run from `root`.
fn overrides(entries: &[Entry], root: &Path) -> Vec<(String, String)> {
    let mut taken = Vec::new();
    let mut set = |key: String, value: &str| taken.push((key, value.to_owned()));
    for entry in entries {
        match (entry.section.as_str(), entry.variable.as_str()) {
            // Which files a filter gets is the fork's choice (`.gitattributes`),
            // so only one that is known runs.
            ("filter", "clean" | "smudge" | "process") if !is_lfs(&entry.value) => {
                for command in ["clean", "smudge", "process"] {
                    set(entry.key(command), "");
                }
                set(entry.key("required"), "false");
            }
            // Hooks from the config (git 2.54), which `core.hooksPath` leaves on.
            ("hook", "command") => set(entry.key("enabled"), "false"),
            ("credential", _) => {}
            (section, variable) => {
                if let Some(neutral) = neutral(section, variable)
                    && leads_into(&entry.value, root)
                {
                    set(entry.key(variable), neutral);
                }
            }
        }
    }
    // Helpers add up, and an empty one forgets those before it.
    let helpers = || {
        entries
            .iter()
            .filter(|entry| entry.section == "credential" && entry.variable == "helper")
    };
    if helpers().any(|helper| leads_into(&helper.value, root)) {
        set("credential.helper".to_owned(), "");
        for helper in helpers().filter(|helper| !leads_into(&helper.value, root)) {
            set(helper.key("helper"), &helper.value);
        }
    }
    taken
}

/// What to put in the place of a setting that names a command git runs, and
/// that leads into the checkout: git's own default, or a command that fails.
fn neutral(section: &str, variable: &str) -> Option<&'static str> {
    Some(match (section, variable) {
        ("core", "sshcommand") => "ssh",
        ("core", "pager") | ("diff", "textconv") => "cat",
        ("core", "askpass" | "gitproxy") | ("diff", "command" | "external") => "",
        ("core", "editor" | "alternaterefscommand")
        | ("sequence", "editor")
        | ("gpg", "program" | "defaultkeycommand")
        | ("merge", "driver")
        | ("trailer", "cmd" | "command") => "false",
        ("remote", "uploadpack") => "git-upload-pack",
        ("remote", "receivepack") => "git-receive-pack",
        _ => return None,
    })
}

/// Whether a filter command is one `git lfs install` writes.
fn is_lfs(command: &str) -> bool {
    matches!(
        command,
        "git-lfs clean -- %f"
            | "git-lfs smudge -- %f"
            | "git-lfs smudge --skip -- %f"
            | "git-lfs filter-process"
            | "git-lfs filter-process --skip"
    )
}

/// Whether `command`, run in `root`, may run a file of it: it names a path
/// that is relative or in there, or a program that runs whatever file it is
/// told to or finds. A plain name is found through `PATH`.
fn leads_into(command: &str, root: &Path) -> bool {
    let separates = |c: char| c.is_whitespace() || "'\"`;|&()<>{}$=!,".contains(c);
    command
        .split(separates)
        .filter(|word| !word.is_empty())
        .any(|word| {
            let path = Path::new(word);
            let relative = !path.is_absolute()
                && !word.starts_with('~')
                && (word.contains('/') || word.contains('\\') || word == "..");
            relative
                || (path.is_absolute() && super::norm(path).starts_with(root))
                || path.file_name().is_some_and(runs_files)
        })
}

/// Whether the program `name` runs files of the folder it is in.
fn runs_files(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let name = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    [
        "sh",
        "bash",
        "zsh",
        "dash",
        "ksh",
        "fish",
        "cmd",
        "pwsh",
        "powershell",
        "python",
        "py",
        "pythonw",
        "node",
        "nodejs",
        "npx",
        "npm",
        "pnpm",
        "yarn",
        "bun",
        "bunx",
        "deno",
        "ruby",
        "bundle",
        "perl",
        "php",
        "lua",
        "java",
        "make",
        "just",
        "task",
        "cargo",
        "go",
        "uv",
        "uvx",
        "poetry",
        "pipenv",
        "env",
        "xargs",
        "eval",
        "source",
        "exec",
    ]
    .contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overridden(config: &[(&str, &str)]) -> Vec<(String, String)> {
        let listed = config
            .iter()
            .map(|(key, value)| format!("{key}\n{value}\0"))
            .collect::<String>();
        overrides(&entries(listed.as_bytes()), Path::new("/work/fork"))
    }

    fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
        of.iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn the_persons_own_programs_stay() {
        let own = [
            ("filter.lfs.clean", "git-lfs clean -- %f"),
            ("filter.lfs.smudge", "git-lfs smudge -- %f"),
            ("filter.lfs.process", "git-lfs filter-process"),
            ("filter.lfs.required", "true"),
            (
                "core.sshcommand",
                "ssh -i ~/.ssh/work -o IdentitiesOnly=yes",
            ),
            ("core.pager", "delta"),
            ("diff.external", "difft"),
            ("gpg.program", "/usr/bin/gpg2"),
            ("credential.helper", "osxkeychain"),
            (
                "credential.https://github.com.helper",
                "!/usr/bin/gh auth git-credential",
            ),
            ("remote.origin.url", "../upstream"),
        ];
        assert_eq!(overridden(&own), []);
    }

    #[test]
    fn what_leads_into_the_checkout_is_taken_back() {
        for (key, value, neutral) in [
            ("core.sshcommand", "./tools/ssh", "ssh"),
            ("core.sshcommand", "tools/ssh -v", "ssh"),
            ("core.sshcommand", "/work/fork/ssh", "ssh"),
            ("core.sshcommand", "sh -c 'exec ssh'", "ssh"),
            ("core.askpass", "scripts/ask", ""),
            ("diff.image.textconv", "node scripts/exif.js", "cat"),
            ("diff.external", "../diff.sh", ""),
            ("merge.lock.driver", "npx merge-lock %A", "false"),
            ("gpg.ssh.program", "bin/sign", "false"),
        ] {
            assert_eq!(
                overridden(&[(key, value)]),
                pairs(&[(key, neutral)]),
                "{value}"
            );
        }
    }

    #[test]
    fn a_filter_that_is_not_git_lfs_is_off() {
        for command in [
            "./clean.sh",
            "sed s/a/b/",
            "/opt/clean",
            "git-lfs clean -- %f; ./x",
        ] {
            let config = [
                ("filter.a.B.clean", command),
                ("filter.a.B.required", "true"),
            ];
            let off = [
                ("filter.a.B.clean", ""),
                ("filter.a.B.smudge", ""),
                ("filter.a.B.process", ""),
                ("filter.a.B.required", "false"),
            ];
            assert_eq!(overridden(&config), pairs(&off), "{command}");
        }
        assert_eq!(
            overridden(&[
                ("hook.lint.command", "lint"),
                ("hook.lint.event", "pre-commit")
            ]),
            pairs(&[("hook.lint.enabled", "false")])
        );
    }

    #[test]
    fn only_the_credential_helper_that_leads_in_goes() {
        let config = [
            ("credential.helper", "store"),
            ("credential.helper", "!./token.sh"),
            ("credential.https://a.example.helper", "cache"),
        ];
        let kept = [
            ("credential.helper", ""),
            ("credential.helper", "store"),
            ("credential.https://a.example.helper", "cache"),
        ];
        assert_eq!(overridden(&config), pairs(&kept));
    }

    /// Real git reads the settings back, whatever is in them, and refuses to
    /// run without them.
    #[test]
    fn git_takes_the_settings_and_fails_without_them() {
        let repo = tempfile::tempdir().expect("repo");
        super::super::run(repo.path(), ["init", "-q"]).expect("init");
        let config = [
            ("filter.a=b.clean", "touch it's; cat"),
            ("core.sshCommand", "./ssh"),
            ("credential.helper", "!it's $1"),
            ("credential.helper", "!./token"),
        ];
        for (key, value) in config {
            super::super::run(repo.path(), ["config", "--add", key, value]).expect("config");
        }
        let get = |key: &str| {
            let mut git = super::super::plain_command(repo.path());
            git.envs(environment(repo.path()).expect("environment"));
            git.args(["config", "--get-all", key]);
            super::super::run_command(&mut git, std::time::Duration::from_secs(30))
        };
        let get = |key: &str| String::from_utf8(get(key).expect("git")).expect("text");
        assert_eq!(get("filter.a=b.clean"), "touch it's; cat\n\n");
        assert_eq!(get("core.sshCommand"), "./ssh\nssh\n");
        assert!(get("credential.helper").ends_with("\n\n!it's $1\n"));
        assert!(
            get("core.hooksPath").trim_end().ends_with(['l', 'L']),
            "a null device"
        );

        let mut git = super::super::plain_command(repo.path());
        git.env(PARAMETERS, "the config could not be read")
            .arg("status");
        super::super::run_command(&mut git, std::time::Duration::from_secs(30))
            .expect_err("git does not start");
    }

    #[cfg(unix)]
    #[test]
    fn a_relative_folder_in_path_goes() {
        let kept = absolute_only("./node_modules/.bin:/usr/bin::/bin".as_ref());
        assert_eq!(kept.as_deref(), Some("/usr/bin:/bin"));
        assert_eq!(absolute_only("/usr/bin:/bin".as_ref()), None);
    }
}
