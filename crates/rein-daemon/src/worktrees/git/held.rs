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

use super::held_commands::Place;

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
    let root = super::norm(dir);
    let home = |name| std::env::var(name).ok().filter(|home| !home.is_empty());
    let place = Place {
        root: &root,
        home: home("HOME").or_else(|| home("USERPROFILE").filter(|_| cfg!(windows))),
        var: &|name| std::env::var(name).ok(),
        windows: cfg!(windows),
    };
    config.extend(overrides(&entries(&listed), &place));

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

/// The settings that take back what `entries` would run from the checkout.
fn overrides(entries: &[Entry], place: &Place) -> Vec<(String, String)> {
    let mut taken = Vec::new();
    let mut set = |key: String, value: &str| taken.push((key, value.to_owned()));
    for entry in entries {
        match (entry.section.as_str(), entry.variable.as_str()) {
            // Which files a filter gets is the fork's choice (`.gitattributes`),
            // so only one that is known runs.
            ("filter", "clean" | "smudge" | "process") if !is_lfs(&entry.value, place) => {
                for command in ["clean", "smudge", "process"] {
                    set(entry.key(command), "");
                }
                set(entry.key("required"), "false");
            }
            // Hooks from the config (git 2.54), which `core.hooksPath` leaves on.
            ("hook", "command") => set(entry.key("enabled"), "false"),
            ("credential", _) => {}
            (section, variable) => {
                let Some(neutral) = neutral(section, variable) else {
                    continue;
                };
                let leads_in = match (section, variable) {
                    // Git runs these itself, as one program.
                    ("gpg", "program") | ("core", "askpass") => {
                        place.program_leads_in(&entry.value)
                    }
                    ("core", "gitproxy") => {
                        let (program, _) = entry
                            .value
                            .split_once(" for ")
                            .unwrap_or((&entry.value, ""));
                        place.program_leads_in(program)
                    }
                    _ => place.shell_leads_in(&entry.value),
                };
                if leads_in {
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
    let leads_in = |helper: &Entry| {
        let command = helper.value.strip_prefix('!').unwrap_or(&helper.value);
        place.shell_leads_in(command)
    };
    if helpers().any(leads_in) {
        set("credential.helper".to_owned(), "");
        for helper in helpers().filter(|helper| !leads_in(helper)) {
            set(helper.key("helper"), &helper.value);
        }
    }
    taken
}

/// Shows a file's changes as git does without `diff.external`, from what git
/// tells such a command: the path, then file, hash and mode of both sides (the
/// path alone for one with a conflict). An empty value is not "none": git tries to run it.
const PLAIN_DIFF: &str = r#"f() { [ $# -lt 7 ] || git --no-pager diff --no-index --no-ext-diff -- "$2" "$5" || [ $? = 1 ]; }; f"#;

/// What to put in the place of a setting that names a command git runs, and
/// that leads into the checkout: git's own default, or a command that fails.
fn neutral(section: &str, variable: &str) -> Option<&'static str> {
    Some(match (section, variable) {
        ("core", "sshcommand") => "ssh",
        ("core", "pager") | ("diff", "textconv") => "cat",
        ("core", "askpass" | "gitproxy") => "",
        ("diff", "command" | "external") => PLAIN_DIFF,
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

/// Whether a filter command is one `git lfs install` writes, wherever the
/// person's Git LFS is.
fn is_lfs(command: &str, place: &Place) -> bool {
    let Some(words) = place.plain_words(command) else {
        return false;
    };
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let arguments = match words.as_slice() {
        ["git-lfs" | "git-lfs.exe", rest @ ..] | ["git", "lfs", rest @ ..] => rest,
        [program, rest @ ..]
            if place.is_elsewhere(program)
                && matches!(
                    program.rsplit(['/', '\\']).next(),
                    Some("git-lfs" | "git-lfs.exe")
                ) =>
        {
            rest
        }
        _ => return false,
    };
    matches!(
        arguments,
        ["clean" | "smudge", "--", "%f"]
            | ["smudge", "--skip", "--", "%f"]
            | ["filter-process"]
            | ["filter-process", "--skip"]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overridden(config: &[(&str, &str)]) -> Vec<(String, String)> {
        let listed = config
            .iter()
            .map(|(key, value)| format!("{key}\n{value}\0"))
            .collect::<String>();
        overrides(&entries(listed.as_bytes()), &place(false))
    }

    /// Where the tables below run: a fork's checkout of somebody at `/home/me`.
    fn place(windows: bool) -> Place<'static> {
        let home = if windows { r"C:\Users\me" } else { "/home/me" };
        Place {
            root: Path::new(if windows {
                r"C:\work\fork"
            } else {
                "/work/fork"
            }),
            home: Some(home.to_owned()),
            var: &|name| match name {
                "TOOLS" => Some("/opt/my tools".to_owned()),
                "HERE" => Some("/work/fork/tools".to_owned()),
                "NEAR" => Some("tools".to_owned()),
                _ => None,
            },
            windows,
        }
    }

    /// Commands that git gives to a shell.
    #[test]
    fn a_shell_command_is_read_as_the_shell_reads_it() {
        let both = [
            // The person's own.
            (false, "ssh"),
            (false, "ssh -i ~/.ssh/work -o IdentitiesOnly=yes"),
            (false, r#"ssh -i "$HOME/.ssh/work""#),
            (false, r#"ssh -i "${HOME}/my keys/work""#),
            (false, "ssh -i ~/.ssh/node -F /etc/ssh/work"),
            (false, "ssh -o 'ProxyCommand=ssh -W %h:%p jump'"),
            (false, "sh -c 'exec ssh'"),
            (false, "'/opt/my tools/helper' get"),
            (false, r"/opt/my\ tools/bin/helper --quiet"),
            (false, r#""$TOOLS/helper" get"#),
            (
                false,
                r#"f() { echo username=me; echo "password=$TOKEN"; }; f"#,
            ),
            (
                false,
                r#"f() { test "$1" = get && echo "password=$(cat ~/.token)"; }; f"#,
            ),
            (false, "python3 ~/bin/helper.py"),
            (false, "node /opt/helper.js --url=https://git.example/api"),
            (false, "pass show git/token"),
            (false, "delta --dark | less -R"),
            (false, "code --wait"),
            // The checkout's, or nobody knows.
            (true, "./ssh"),
            (true, "tools/ssh -v"),
            (true, "../ssh"),
            (true, "/work/fork/ssh"),
            (true, "'/work/fork/my tools/ssh'"),
            (true, "\"$HERE/ssh\""),
            (true, "$NEAR/ssh"),
            (true, "$NOBODY/ssh"),
            (true, "$NOBODY"),
            (true, "$PWD/ssh"),
            (true, "$(git rev-parse --show-toplevel)/ssh"),
            (true, "`pwd`/ssh"),
            (true, "${SSH:-./ssh}"),
            (true, "ssh -F config"),
            (true, "ssh -o ProxyCommand=./proxy"),
            (true, "ssh -o 'ProxyCommand=python proxy.py'"),
            (true, "sh -c 'exec ./ssh'"),
            (true, "sh -c \"cd x; . env\""),
            (true, "bash helper"),
            (true, "nice -n 5 node helper.js"),
            (true, "python3 -m helper"),
            (true, "/usr/bin/env node helper.js"),
            (true, "npx helper"),
            (true, "make -s token"),
            (true, "echo x && tools/helper"),
            (true, "GIT_SSH=./ssh ssh"),
            (true, "echo \"$(tools/token)\""),
            (true, "sed -f script"),
        ];
        let on_windows = [
            (false, r#""C:\Program Files\Git\bin\ssh.exe" -v"#),
            (false, "'C:/Program Files/OpenSSH/ssh.exe' -i ~/.ssh/work"),
            (false, r"/c/Program\ Files/Git/usr/bin/ssh.exe"),
            (true, r#""C:\work\fork\ssh.exe""#),
            (true, "/c/work/Fork/ssh.exe"),
            (true, r"'tools\ssh.exe'"),
            (true, r"'C:\work\other\..\fork\ssh'"),
        ];
        let elsewhere = [
            // Credential Manager in WSL, as its guide writes it.
            (
                false,
                r"/mnt/c/Program\ Files/Git/mingw64/bin/git-credential-manager.exe",
            ),
            (
                false,
                r#""/mnt/c/Program Files (x86)/helper.exe" --config 'C:/Users/me/a b'"#,
            ),
            // No drive here: a folder of that name.
            (true, "C:/tools/ssh"),
        ];
        for (windows, table) in [
            (false, &both[..]),
            (false, &elsewhere[..]),
            (true, &on_windows[..]),
        ] {
            for (leads_in, command) in table {
                assert_eq!(
                    place(windows).shell_leads_in(command),
                    *leads_in,
                    "{command}"
                );
            }
        }
    }

    /// Settings that are the name of one program.
    #[test]
    fn a_program_is_one_path_with_its_spaces() {
        for (windows, leads_in, program) in [
            (false, false, "gpg2"),
            (false, false, "/opt/my tools/gpg"),
            (false, false, "~/bin/my gpg"),
            (false, false, "/mnt/c/Program Files (x86)/GnuPG/bin/gpg.exe"),
            (false, true, "bin/gpg"),
            (false, true, "/work/fork/my tools/gpg"),
            (false, true, "$HOME/bin/gpg"),
            (true, false, r"C:\Program Files (x86)\GnuPG\bin\gpg.exe"),
            (true, false, "C:/Program Files (x86)/GnuPG/bin/gpg.exe"),
            (true, false, r"\\wsl.localhost\Debian\usr\bin\gpg"),
            (true, true, r"c:\Work\fork\gpg.exe"),
            (true, true, r"tools\gpg.exe"),
        ] {
            assert_eq!(
                place(windows).program_leads_in(program),
                leads_in,
                "{program}"
            );
        }
    }

    /// Real git goes on with each value that takes another one's place.
    #[cfg(unix)]
    #[test]
    fn git_runs_with_the_neutral_values() {
        let repo = tempfile::tempdir().expect("repo");
        let at = repo.path();
        let run = |args: &[&str]| super::super::run(at, args).expect("git");
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "held@example.invalid"]);
        run(&["config", "user.name", "held test"]);
        std::fs::write(
            at.join(".gitattributes"),
            "*.own diff=own\n*.text diff=text\n",
        )
        .expect("file");
        for name in ["a.txt", "b.own", "c.text"] {
            std::fs::write(at.join(name), "before\n").expect("file");
        }
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        for name in ["a.txt", "b.own", "c.text"] {
            std::fs::write(at.join(name), "after\n").expect("file");
        }
        std::fs::write(at.join("d e.txt"), "after\n").expect("file");
        run(&["add", "-N", "d e.txt"]);
        for (key, value) in [
            ("diff.external", "./diff"),
            ("diff.own.command", "./diff"),
            ("diff.text.textconv", "./text"),
            ("core.pager", "./pager"),
            ("core.askPass", "./ask"),
        ] {
            run(&["config", key, value]);
        }
        let mut git = super::super::plain_command(at);
        git.envs(environment(at).expect("environment"));
        git.args(["--paginate", "diff"]);
        let shown = super::super::run_command(&mut git, std::time::Duration::from_secs(30));
        let shown = String::from_utf8(shown.expect("diff")).expect("text");
        for (what, times) in [("-before", 3), ("+after", 4)] {
            let lines = shown.lines().filter(|line| *line == what).count();
            assert_eq!(lines, times, "{shown}");
        }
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
            ("gpg.x509.program", "/opt/my tools/gpgsm"),
            ("core.gitproxy", "/opt/proxy for example.org"),
            ("filter.own-lfs.clean", "/opt/lfs/git-lfs clean -- %f"),
            ("filter.old-lfs.smudge", "git lfs smudge -- %f"),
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
            ("core.sshcommand", "sh -c 'exec ./ssh'", "ssh"),
            ("core.askpass", "scripts/ask", ""),
            ("diff.image.textconv", "node scripts/exif.js", "cat"),
            ("diff.external", "../diff.sh", PLAIN_DIFF),
            ("diff.image.command", "tools/diff", PLAIN_DIFF),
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
            "/work/fork/git-lfs clean -- %f",
            "git-lfs clean -- $(./x)",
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
