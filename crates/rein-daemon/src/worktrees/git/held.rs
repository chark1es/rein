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
//!
//! Nothing here reads a shell command to find out what it does. One that needs
//! nothing of the checkout (a credential helper, ssh) runs from the person's
//! home instead, where a relative path, a script argument or an entry of
//! `PATH` finds nothing of the fork's. One that works on the checkout's files
//! is off. A setting that is the name of a program is that name, or it is out.

use std::collections::HashSet;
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
    held_root(&super::norm(dir)).is_some()
}

/// The top folder of the held checkout that `dir` is in.
fn held_root(dir: &Path) -> Option<&Path> {
    dir.ancestors()
        .filter(|folder| registration_of(folder).is_some_and(|admin| is_marked(&admin)))
        .last()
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

/// Whether what is in `dir` must not run: it is held, and no person asked.
pub(super) fn holds_back(dir: &Path) -> bool {
    !RELEASED.get() && is_held(dir)
}

/// Puts [`environment`] on a git that works in `dir`, when that is held.
pub(super) fn guard(command: &mut Command, dir: &Path) {
    if holds_back(dir) {
        guard_always(command, dir, None);
    }
}

/// [`guard`] for a checkout that has no mark yet, or whose folder may have lost
/// the way to its registration `admin`.
pub(super) fn guard_always(command: &mut Command, dir: &Path, admin: Option<&Path>) {
    match environment_through(dir, admin) {
        Ok(held) => {
            command.envs(held.variables);
        }
        Err(error) => {
            tracing::warn!(%error, dir = %dir.display(), "git is not run in a fork's checkout");
            // Git refuses to start on what it cannot parse.
            command.env(PARAMETERS, "the config could not be read");
        }
    }
}

/// What a git in a held checkout is started with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HeldEnvironment {
    pub(crate) variables: Vec<(String, String)>,
    /// The settings of the person's own that are left out, though they would
    /// have worked with a full path: for a notice.
    pub(crate) left_out: Vec<String>,
}

/// What keeps every git started with it in `dir`, and every git those start,
/// from running a file of the checkout: no hooks, no filter but Git LFS, and
/// none of the person's own commands where it could lead into the checkout.
///
/// Git LFS keeps cleaning, so its files do not read as changed, but fetches
/// nothing: a fork's `.lfsconfig` may name any address. Blocking.
pub(crate) fn environment(dir: &Path) -> Result<HeldEnvironment, String> {
    environment_through(dir, None)
}

fn environment_through(dir: &Path, admin: Option<&Path>) -> Result<HeldEnvironment, String> {
    let mut list = super::plain_command(dir);
    if let Some(admin) = admin {
        list.arg("--git-dir").arg(admin);
    }
    list.args(["-c", BARE, "config", "--null", "--list"]);
    let listed = super::run_command(&mut list, super::observation_timeout())?;
    let dir = super::norm(dir);
    let var = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
    let place = Place {
        root: held_root(&dir).unwrap_or(&dir),
        // A service's account can name one that does not exist.
        home: var("HOME")
            .or_else(|| var("USERPROFILE").filter(|_| cfg!(windows)))
            .filter(|home| Path::new(home).is_dir()),
        windows: cfg!(windows),
    };
    let own = overrides(&entries(&listed), &place);
    let forced = [
        pair(super::NO_HOOKS),
        pair("core.fsmonitor=false"),
        pair("core.untrackedCache=false"),
        pair(BARE),
    ];
    let config = forced.iter().chain(&own.config);
    let parameters: Vec<String> = config.map(|(key, value)| parameter(key, value)).collect();
    let mut variables = vec![
        ("GIT_LFS_SKIP_SMUDGE".to_owned(), "1".to_owned()),
        (PARAMETERS.to_owned(), parameters.join(" ")),
    ];
    // Git takes the first proxy that is set, so no later one can take its place.
    if own.no_proxy && var("GIT_PROXY_COMMAND").is_none() {
        variables.push(("GIT_PROXY_COMMAND".to_owned(), String::new()));
    }
    // It wins over the setting.
    if let Some(ssh) = var("GIT_SSH_COMMAND") {
        variables.push(("GIT_SSH_COMMAND".to_owned(), place.at_home(&ssh)));
        if let Some(variant) = ssh_variant(&ssh)
            && var("GIT_SSH_VARIANT").is_none()
        {
            variables.push(("GIT_SSH_VARIANT".to_owned(), variant.to_owned()));
        }
    }
    // `./node_modules/.bin` in `PATH` would find the fork's own `git-lfs`.
    if let Some(path) = std::env::var_os("PATH")
        && let Some(path) = place.path_elsewhere(&path)
    {
        variables.push(("PATH".to_owned(), path));
    }
    Ok(HeldEnvironment {
        variables,
        left_out: own.left_out,
    })
}

/// The variable in which git hands its `-c` settings to the git it starts. One
/// variable goes through whole or not at all, where an agent's shell may leave
/// out the `GIT_CONFIG_KEY_n` that `GIT_CONFIG_COUNT` counts on: Codex can be
/// told to drop every name with `KEY` in it.
const PARAMETERS: &str = "GIT_CONFIG_PARAMETERS";

/// `text` in quotes, for a shell and for [`PARAMETERS`].
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// One setting in [`PARAMETERS`]. Every git reads the first form. A key with a
/// `=` (an address in it) needs the second, which git has read since 2.31.
fn parameter(key: &str, value: &str) -> String {
    if key.contains('=') {
        return format!("{}={}", quoted(key), quoted(value));
    }
    quoted(&format!("{key}={value}"))
}

/// A bare repository committed as plain files is not taken for the repository
/// of the folder it is in: its config would be the fork's.
const BARE: &str = "safe.bareRepository=explicit";

fn pair(setting: &str) -> (String, String) {
    let (key, value) = setting.split_once('=').unwrap_or((setting, ""));
    (key.to_owned(), value.to_owned())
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

    /// The setting, whichever of its names is written: git reads
    /// `gpg.openpgp.program` and the older `gpg.program` as one, and the last
    /// of the two counts.
    fn setting(&self) -> String {
        match self.key(&self.variable) {
            key if key == "gpg.openpgp.program" => "gpg.program".to_owned(),
            key => key,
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

/// What takes the place of the person's own settings.
#[derive(Debug, Default, PartialEq, Eq)]
struct Overrides {
    config: Vec<(String, String)>,
    /// `core.gitProxy` names something that must not run.
    no_proxy: bool,
    left_out: Vec<String>,
}

/// The settings that take back what `entries` would run from the checkout. Of
/// a setting that is there more than once git takes the last, so that one is
/// looked at; the credential helpers, the proxies and the pagers are not so.
fn overrides(entries: &[Entry], place: &Place) -> Overrides {
    let mut taken = Overrides::default();
    let is = |entry: &Entry, section: &str, variable: &str| {
        entry.section == section && entry.variable == variable
    };
    let mut seen = HashSet::new();
    let mut effective: Vec<&Entry> = entries
        .iter()
        .rev()
        .filter(|entry| seen.insert(entry.setting()))
        .collect();
    effective.reverse();
    for entry in effective {
        let key = || entry.key(&entry.variable);
        let mut set = |key: String, value: &str| {
            if !taken.config.iter().any(|(there, _)| *there == key) {
                taken.config.push((key, value.to_owned()));
            }
        };
        let value = entry.value.as_str();
        match (entry.section.as_str(), entry.variable.as_str()) {
            // Commands on the checkout's files, and the pagers. Which files a
            // filter gets is the fork's choice (`.gitattributes`), so only one
            // that is known runs.
            ("filter", "clean" | "smudge" | "process") if !is_lfs(value, place) => {
                for command in ["clean", "smudge", "process"] {
                    set(entry.key(command), "");
                }
                set(entry.key("required"), "false");
            }
            // Hooks from the config (git 2.54), which `core.hooksPath` leaves on.
            ("hook", "command") => set(entry.key("enabled"), "false"),
            ("diff", "command" | "external") => set(key(), PLAIN_DIFF),
            ("diff", "textconv") if value != "cat" => {
                set(key(), PLAIN_TEXT);
                // What it makes is not kept in the place of the real one's.
                set(entry.key("cachetextconv"), "false");
            }
            // `true` is how a person keeps their side of a file.
            ("merge", "driver") if value != "true" => set(key(), PLAIN_MERGE),
            ("core", "pager") | ("interactive", "difffilter") => set(key(), "cat"),
            // Commands that git gives to a shell, and that need nothing here.
            ("core", "sshcommand") if !value.is_empty() => {
                set(key(), &place.at_home(value));
                // Git tells by the first word how to talk to it.
                if let Some(variant) = ssh_variant(value)
                    && !entries.iter().any(|entry| is(entry, "ssh", "variant"))
                {
                    set("ssh.variant".to_owned(), variant);
                }
            }
            ("core", "editor" | "alternaterefscommand") | ("sequence", "editor")
                if !value.is_empty() =>
            {
                set(key(), &place.at_home(value));
            }
            // This one often asks git about the commit.
            ("trailer", "cmd" | "command") if !value.is_empty() => {
                let repository = r#"export GIT_DIR="$(git rev-parse --absolute-git-dir)""#;
                set(key(), &format!("{repository}; {}", place.at_home(value)));
            }
            // These add up, and none can be taken back. Git asks them before it
            // deletes objects, which it then does not do by itself.
            ("gc", "recentobjectshook") if !value.is_empty() => {
                set("gc.pruneExpire".to_owned(), "never");
            }
            // Git splits this one into words itself.
            ("gpg", "defaultkeycommand") if !value.is_empty() => {
                let start = r#"cd "$1" || exit; shift; exec "$@""#;
                let home = quoted(&place.neutral());
                set(key(), &format!("sh -c {} sh {home} {value}", quoted(start)));
            }
            // The names of programs.
            ("core", "askpass") if !place.is_program(value) => {
                set(key(), "");
                taken.left_out.push("core.askPass".to_owned());
            }
            ("gpg", "program") if !place.is_program(value) => {
                // Not signed is not what the person asked for: it fails.
                set(key(), "false");
                taken.left_out.push(key());
            }
            // Run by the other side of a connection, or here for a folder.
            ("remote", "uploadpack" | "receivepack") if !place.is_plain_program(value) => {
                let own = if entry.variable == "uploadpack" {
                    "git-upload-pack"
                } else {
                    "git-receive-pack"
                };
                set(key(), own);
                taken.left_out.push(key());
            }
            _ => {}
        }
    }
    // A pager's `false` leaves the command that an earlier one named.
    for pager in entries.iter().filter(|entry| entry.section == "pager") {
        let key = pager.key(&pager.variable);
        if !is_bool(&pager.value) && !taken.config.iter().any(|(there, _)| *there == key) {
            taken.config.push((key, "cat".to_owned()));
        }
    }
    // Git takes the first proxy whose domain fits.
    let proxies = entries.iter().filter(|entry| is(entry, "core", "gitproxy"));
    taken.no_proxy = proxies
        .map(|entry| {
            entry
                .value
                .split_once(" for ")
                .map_or(&*entry.value, |it| it.0)
        })
        .any(|proxy| !place.is_program(proxy));
    if taken.no_proxy {
        taken.left_out.push("core.gitProxy".to_owned());
    }
    // Helpers add up, and an empty one forgets those before it. So the whole
    // list is said again, in its order.
    let helpers = || {
        entries
            .iter()
            .filter(|entry| is(entry, "credential", "helper"))
    };
    if helpers().any(|helper| !helper.value.is_empty()) {
        taken
            .config
            .push(("credential.helper".to_owned(), String::new()));
        for helper in helpers() {
            taken
                .config
                .push((helper.key("helper"), place.helper(&helper.value)));
        }
    }
    taken
}

/// Shows a file's changes as git does without `diff.external`, from what git
/// tells such a command: the path, then file, hash and mode of both sides (the
/// path alone for one with a conflict). An empty value is not "none": git tries to run it.
const PLAIN_DIFF: &str = r#"f() { [ $# -lt 7 ] || git --no-pager diff --no-index --no-ext-diff -- "$2" "$5" || [ $? = 1 ]; }; f"#;

/// The text of a file as it is, and one line for a file that is not text: git
/// takes whatever comes from such a command for text.
const PLAIN_TEXT: &str = r#"f() { if [ ! -s "$1" ] || LC_ALL=C grep -qI "" "$1"; then cat "$1"; else echo "binary, $(cksum < "$1")"; fi; }; f"#;

/// Merges a file as git does without a driver. A binary one is a conflict in
/// that file, too: from 129 on, git gives up on the whole merge.
const PLAIN_MERGE: &str = "git merge-file --marker-size=%L %A %O %B || exit 1";

/// Whether git reads the value of a `pager.<command>` as yes or no.
fn is_bool(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    matches!(
        value.as_str(),
        "" | "true" | "false" | "yes" | "no" | "on" | "off"
    ) || value.parse::<i64>().is_ok()
}

/// How git talks to the ssh that `command` starts, when it tells from its
/// first word: git would find another one there. It asks an unknown one.
fn ssh_variant(command: &str) -> Option<&'static str> {
    // As git's `split_cmdline` reads it.
    let mut word = String::new();
    let mut quote = None;
    let mut letters = command.trim_start().chars();
    while let Some(letter) = letters.next() {
        match (quote, letter) {
            (Some(open), _) if open == letter => quote = None,
            (None, '\'' | '"') => quote = Some(letter),
            (None, _) if letter.is_whitespace() => break,
            (None | Some('"'), '\\') => word.extend(letters.next()),
            _ => word.push(letter),
        }
    }
    let name = word.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "ssh" => Some("ssh"),
        "plink" => Some("plink"),
        "tortoiseplink" => Some("tortoiseplink"),
        _ => None,
    }
}

/// Whether a filter command is one `git lfs install` writes, wherever the
/// person's Git LFS is. Word for word: whatever else it says is not known.
fn is_lfs(command: &str, place: &Place) -> bool {
    let arguments = [
        " clean -- %f",
        " smudge -- %f",
        " smudge --skip -- %f",
        " filter-process",
        " filter-process --skip",
    ];
    let program = arguments.iter().find_map(|it| command.strip_suffix(it));
    match program {
        None => false,
        Some("git-lfs" | "git-lfs.exe" | "git lfs") => true,
        Some(path) => unquoted(path).is_some_and(|path| {
            matches!(
                path.rsplit(['/', '\\']).next(),
                Some("git-lfs" | "git-lfs.exe")
            ) && place.is_elsewhere(&place.expanded(&path))
        }),
    }
}

/// The one word that `text` is to a shell, unless the shell would put
/// something of its own in it.
fn unquoted(text: &str) -> Option<String> {
    let inside = |quote: char| text.strip_prefix(quote)?.strip_suffix(quote);
    if let Some(text) = inside('\'') {
        return (!text.contains('\'')).then(|| text.to_owned());
    }
    if let Some(text) = inside('"') {
        return (!text.contains(['"', '$', '`'])).then(|| text.replace(r"\\", r"\"));
    }
    let word = text.replace(r"\ ", "\0");
    let plain = |c: char| c.is_alphanumeric() || "/._-+:~@,%\0".contains(c);
    word.chars().all(plain).then(|| word.replace('\0', " "))
}

/// Where a held checkout is, and the person's home.
struct Place<'a> {
    root: &'a Path,
    home: Option<String>,
    windows: bool,
}

impl Place<'_> {
    /// A folder of the person's to run their commands from.
    fn neutral(&self) -> String {
        let home = self.home.as_ref().filter(|home| self.is_elsewhere(home));
        // Git's shell takes both spellings of a path on Windows.
        home.map_or_else(
            || "/".to_owned(),
            |home| {
                if self.windows {
                    home.replace('\\', "/")
                } else {
                    home.clone()
                }
            },
        )
    }

    /// `command`, which git gives to a shell, from outside the checkout. What
    /// git adds to its end still reaches its last command.
    fn at_home(&self, command: &str) -> String {
        format!("cd {} || exit; {command}", quoted(&self.neutral()))
    }

    /// A credential helper that does the same from outside the checkout: a
    /// command after `!`, a path, or the end of the name of a git command.
    fn helper(&self, helper: &str) -> String {
        if helper.is_empty() {
            return String::new();
        }
        let command = match helper.strip_prefix('!') {
            Some(command) => command.to_owned(),
            None if self.is_absolute(helper) => helper.to_owned(),
            None => format!("git credential-{helper}"),
        };
        format!("!{}", self.at_home(&command))
    }

    /// Whether a setting that is the name of one program, spaces and all, is
    /// a name found through `PATH` or a path outside the checkout.
    fn is_program(&self, program: &str) -> bool {
        // On Windows `C:gpg` is a path as well, from where that drive is.
        if program.contains(['/', '\\']) || (self.windows && program.contains(':')) {
            return self.is_elsewhere(&self.expanded(program));
        }
        true
    }

    /// [`Self::is_program`] for a setting that goes through a shell, as one
    /// word that means nothing else to it.
    fn is_plain_program(&self, program: &str) -> bool {
        let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+".contains(c);
        !program.is_empty() && program.chars().all(plain) && self.is_program(program)
    }

    /// `path` with the home for a `~` at its start.
    fn expanded(&self, path: &str) -> String {
        match (path.strip_prefix('~'), &self.home) {
            (Some(rest), Some(home)) if rest.starts_with(['/', '\\']) => format!("{home}{rest}"),
            _ => path.to_owned(),
        }
    }

    /// The person's `PATH` without what is relative, in the checkout or no
    /// text, or `None` when there is nothing of that in it.
    fn path_elsewhere(&self, path: &std::ffi::OsStr) -> Option<String> {
        let all: Vec<PathBuf> = std::env::split_paths(path).collect();
        let kept: Vec<&PathBuf> = all
            .iter()
            .filter(|entry| {
                let text = entry.to_str();
                entry.is_absolute() && text.is_some_and(|path| !self.is_inside(path))
            })
            .collect();
        (kept.len() < all.len())
            .then(|| std::env::join_paths(kept).ok()?.into_string().ok())
            .flatten()
    }

    /// Whether `path` is absolute and outside the checkout.
    fn is_elsewhere(&self, path: &str) -> bool {
        self.is_absolute(path) && !self.is_inside(path)
    }

    fn is_absolute(&self, path: &str) -> bool {
        let drive = matches!(path.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
        // `C:x` is relative to where that drive is.
        let rooted = matches!(path.as_bytes(), [_, _, b'/' | b'\\', ..]);
        path.starts_with('/') || (self.windows && (path.starts_with(r"\\") || (drive && rooted)))
    }

    fn is_inside(&self, path: &str) -> bool {
        if !self.windows {
            return super::norm(Path::new(path)).starts_with(self.root);
        }
        let path = windows_path(path);
        let root = windows_path(&self.root.to_string_lossy());
        path.strip_prefix(&root)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            || path.contains("/../")
    }
}

/// A path of Windows in one spelling: `C:\a`, `\\?\C:\a` and `/c/a` are one.
fn windows_path(path: &str) -> String {
    let path = path.replace('\\', "/").to_lowercase();
    let path = path.strip_prefix("//?/").unwrap_or(&path);
    match path.as_bytes() {
        [b'/', letter, b'/', ..] if letter.is_ascii_alphabetic() => {
            format!("{}:{}", char::from(*letter), &path[2..])
        }
        _ => path.trim_end_matches('/').to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taken(config: &[(&str, &str)]) -> Overrides {
        let listed = config
            .iter()
            .map(|(key, value)| format!("{key}\n{value}\0"))
            .collect::<String>();
        overrides(&entries(listed.as_bytes()), &place(false))
    }

    fn overridden(config: &[(&str, &str)]) -> Vec<(String, String)> {
        taken(config).config
    }

    /// Where the tables below run: a fork's checkout of somebody at `/home/me`.
    fn place(windows: bool) -> Place<'static> {
        let (root, home) = if windows {
            (r"C:\work\fork", r"C:\Users\me")
        } else {
            ("/work/fork", "/home/me")
        };
        Place {
            root: Path::new(root),
            home: Some(home.to_owned()),
            windows,
        }
    }

    fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
        of.iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    /// Settings that are the name of one program.
    #[test]
    fn a_program_is_a_name_or_a_path_elsewhere() {
        for (windows, stays, program) in [
            (false, true, "gpg2"),
            (false, true, "/opt/my tools/gpg"),
            (false, true, "~/bin/my gpg"),
            (false, true, "/mnt/c/Program Files (x86)/GnuPG/bin/gpg.exe"),
            (false, false, "bin/gpg"),
            (false, false, "./gpg"),
            (false, false, "/work/fork/my tools/gpg"),
            (false, false, "/opt/../work/fork/gpg"),
            (false, false, "$HOME/bin/gpg"),
            (false, false, "~you/gpg"),
            (true, true, "gpg.exe"),
            (true, true, r"C:\Program Files (x86)\GnuPG\bin\gpg.exe"),
            (true, true, "C:/Program Files (x86)/GnuPG/bin/gpg.exe"),
            (true, true, r"\\wsl.localhost\Debian\usr\bin\gpg"),
            (true, false, r"c:\Work\fork\gpg.exe"),
            (true, false, r"C:\work\other\..\fork\gpg.exe"),
            (true, false, r"tools\gpg.exe"),
            (true, false, "C:gpg.exe"),
        ] {
            assert_eq!(place(windows).is_program(program), stays, "{program}");
        }
    }

    /// The one that does not fit goes, and the person can be told.
    #[test]
    fn a_program_of_the_checkout_is_left_out_by_name() {
        let own = [
            ("core.askpass", "/usr/lib/ssh/my askpass"),
            ("gpg.program", "/usr/bin/gpg2"),
            ("gpg.x509.program", "~/my tools/gpgsm"),
            ("gpg.ssh.program", "ssh-keygen"),
            ("core.gitproxy", "/opt/proxy for example.org"),
            ("remote.origin.uploadpack", "/opt/git/bin/git-upload-pack"),
        ];
        assert_eq!(taken(&own), Overrides::default());

        let theirs = [
            ("core.askpass", "scripts/ask"),
            ("gpg.program", "./gpg"),
            ("gpg.ssh.program", "/work/fork/sign"),
            ("core.gitproxy", "/opt/proxy for example.org"),
            ("core.gitproxy", "tools/proxy"),
            ("remote.origin.uploadpack", "tools/pack"),
            ("remote.origin.receivepack", "sh -c ./pack"),
        ];
        let out = taken(&theirs);
        assert_eq!(
            out.config,
            pairs(&[
                ("core.askpass", ""),
                ("gpg.program", "false"),
                ("gpg.ssh.program", "false"),
                ("remote.origin.uploadpack", "git-upload-pack"),
                ("remote.origin.receivepack", "git-receive-pack"),
            ])
        );
        assert!(out.no_proxy);
        let names = [
            "core.askPass",
            "gpg.program",
            "gpg.ssh.program",
            "remote.origin.uploadpack",
            "remote.origin.receivepack",
            "core.gitProxy",
        ];
        assert_eq!(out.left_out, names);
    }

    /// What works on the checkout's files is off, whatever it says.
    #[test]
    fn commands_on_files_and_pagers_are_off() {
        for (key, value, neutral) in [
            ("diff.external", "difft", PLAIN_DIFF),
            ("diff.image.command", "tools/diff", PLAIN_DIFF),
            ("merge.lock.driver", "npx merge-lock %A", PLAIN_MERGE),
            ("core.pager", "delta --dark", "cat"),
            ("pager.diff", "./tools/pager", "cat"),
            ("interactive.difffilter", "delta --color-only", "cat"),
        ] {
            assert_eq!(
                overridden(&[(key, value)]),
                pairs(&[(key, neutral)]),
                "{key}"
            );
        }
        assert_eq!(
            overridden(&[("diff.image.textconv", "sed -Ef strip.sed")]),
            pairs(&[
                ("diff.image.textconv", PLAIN_TEXT),
                ("diff.image.cachetextconv", "false")
            ])
        );
        assert_eq!(
            overridden(&[
                ("hook.lint.command", "lint"),
                ("hook.lint.event", "pre-commit")
            ]),
            pairs(&[("hook.lint.enabled", "false")])
        );
        let harmless = [
            ("diff.lfs.textconv", "cat"),
            ("merge.ours.driver", "true"),
            ("pager.log", "false"),
            ("pager.diff", "true"),
            ("remote.origin.url", "../upstream"),
            ("credential.useHttpPath", "true"),
        ];
        assert_eq!(taken(&harmless), Overrides::default());
        // Git keeps the command that an earlier one named.
        assert_eq!(
            overridden(&[("pager.diff", "./pager"), ("pager.diff", "true")]),
            pairs(&[("pager.diff", "cat")])
        );
    }

    #[test]
    fn a_filter_that_is_not_git_lfs_is_off() {
        for (command, stays) in [
            ("git-lfs clean -- %f", true),
            ("git lfs smudge -- %f", true),
            ("git-lfs smudge --skip -- %f", true),
            ("git-lfs.exe filter-process --skip", true),
            ("/opt/lfs/git-lfs clean -- %f", true),
            ("'/opt/my tools/git-lfs' filter-process", true),
            (r"/opt/my\ tools/git-lfs filter-process", true),
            ("~/bin/git-lfs clean -- %f", true),
            ("./clean.sh", false),
            ("sed s/a/b/", false),
            ("/opt/clean", false),
            ("git-lfs clean -- %f; ./x", false),
            ("./x; git-lfs clean -- %f", false),
            ("./git-lfs clean -- %f", false),
            ("/work/fork/git-lfs clean -- %f", false),
            ("$(./x)/git-lfs clean -- %f", false),
            ("\"$X/git-lfs\" clean -- %f", false),
            ("git-lfs clean -- $(./x)", false),
        ] {
            let config = [
                ("filter.a.B.clean", command),
                ("filter.a.B.required", "true"),
            ];
            let off = pairs(&[
                ("filter.a.B.clean", ""),
                ("filter.a.B.smudge", ""),
                ("filter.a.B.process", ""),
                ("filter.a.B.required", "false"),
            ]);
            let expected = if stays { Vec::new() } else { off };
            assert_eq!(overridden(&config), expected, "{command}");
        }
        let windows = place(true);
        for (command, stays) in [
            (
                r#""C:\\Program Files\\Git LFS\\git-lfs.exe" filter-process"#,
                true,
            ),
            (
                r#""C:/Program Files/Git LFS/git-lfs.exe" filter-process"#,
                true,
            ),
            (r"'C:\work\fork\git-lfs.exe' filter-process", false),
        ] {
            assert_eq!(is_lfs(command, &windows), stays, "{command}");
        }
    }

    /// Git takes the last value of these, wherever each was set.
    #[test]
    fn a_setting_that_another_one_replaced_changes_nothing() {
        let own = r#"ssh -i "$HOME/.ssh/work""#;
        let kept = r#"cd '/home/me' || exit; ssh -i "$HOME/.ssh/work""#;
        let keys = |first, second| [("core.sshcommand", first), ("core.sshcommand", second)];
        assert_eq!(
            overridden(&keys("./tools/plink", own)),
            pairs(&[("core.sshcommand", kept), ("ssh.variant", "ssh")])
        );
        assert_eq!(
            overridden(&keys(own, "./tools/plink")),
            pairs(&[
                ("core.sshcommand", "cd '/home/me' || exit; ./tools/plink"),
                ("ssh.variant", "plink")
            ])
        );
        let signers = |first, second| [("gpg.program", first), ("gpg.program", second)];
        assert_eq!(taken(&signers("./gpg", "gpg2")), Overrides::default());
        let out = taken(&signers("gpg2", "./gpg"));
        assert_eq!(out.config, pairs(&[("gpg.program", "false")]));
        // Two names of one setting, and two settings of their own.
        let (old, new) = ("gpg.program", "gpg.openpgp.program");
        for (first, second) in [(old, new), (new, old)] {
            let replaced = [(first, "./gpg"), (second, "/usr/bin/gpg2")];
            assert_eq!(taken(&replaced), Overrides::default(), "{second}");
            let out = taken(&[(first, "/usr/bin/gpg2"), (second, "./gpg")]);
            assert_eq!(out.config, pairs(&[(second, "false")]));
            assert_eq!(out.left_out, [second]);
        }
        for other in ["gpg.ssh.program", "gpg.x509.program"] {
            let out = taken(&[(other, "./sign"), (new, "/usr/bin/gpg2")]);
            assert_eq!(out.config, pairs(&[(other, "false")]));
        }
        let lfs = "git-lfs filter-process";
        let filters = |first, second| [("filter.x.process", first), ("filter.x.process", second)];
        assert_eq!(overridden(&filters("./x", lfs)), []);
        assert_eq!(overridden(&filters(lfs, "./x")).len(), 4);
    }

    /// Every helper is asked, in the order of the config, and an empty one
    /// forgets those before it.
    #[test]
    fn credential_helpers_keep_their_order() {
        let config = [
            ("credential.helper", "osxkeychain"),
            ("credential.https://a.example.helper", ""),
            (
                "credential.https://a.example.helper",
                "!gh auth git-credential",
            ),
            ("credential.helper", "/opt/helper --quiet"),
            ("credential.helper", "store --file=creds"),
        ];
        let home = "!cd '/home/me' || exit;";
        let expected = [
            ("credential.helper", String::new()),
            (
                "credential.helper",
                format!("{home} git credential-osxkeychain"),
            ),
            ("credential.https://a.example.helper", String::new()),
            (
                "credential.https://a.example.helper",
                format!("{home} gh auth git-credential"),
            ),
            ("credential.helper", format!("{home} /opt/helper --quiet")),
            (
                "credential.helper",
                format!("{home} git credential-store --file=creds"),
            ),
        ]
        .map(|(key, value)| (key.to_owned(), value));
        assert_eq!(overridden(&config), expected);
        assert_eq!(overridden(&[("credential.helper", "")]), []);
    }

    #[test]
    fn commands_run_from_home_or_else_from_the_root() {
        let mut place = place(true);
        assert_eq!(place.at_home("x"), "cd 'C:/Users/me' || exit; x");
        assert_eq!(
            place.helper(r"C:\tools\helper.exe"),
            r"!cd 'C:/Users/me' || exit; C:\tools\helper.exe"
        );
        place.home = Some(r"C:\work\fork\home".to_owned());
        assert_eq!(place.at_home("x"), "cd '/' || exit; x");
        place.home = None;
        assert_eq!(place.at_home("x"), "cd '/' || exit; x");
        let place = Place {
            home: Some("/home/o'neill".to_owned()),
            ..super::tests::place(false)
        };
        assert_eq!(place.at_home("x"), r"cd '/home/o'\''neill' || exit; x");
    }

    #[test]
    fn the_kind_of_ssh_is_told_as_git_tells_it() {
        for (command, variant) in [
            ("ssh", Some("ssh")),
            ("  ssh -i ~/.ssh/work", Some("ssh")),
            ("'/opt/my tools/ssh' -v", Some("ssh")),
            (r"/opt/my\ tools/ssh -v", Some("ssh")),
            (
                r#""C:\\Program Files\\PuTTY\\PLINK.EXE" -batch"#,
                Some("plink"),
            ),
            ("C:/putty/TortoisePlink.exe", Some("tortoiseplink")),
            // Git asks these what they are.
            ("sshpass -e ssh", None),
            ("f() { ssh \"$@\"; }; f", None),
            ("", None),
        ] {
            assert_eq!(ssh_variant(command), variant, "{command}");
        }
        let set = [("ssh.variant", "simple"), ("core.sshcommand", "ssh")];
        let command = "cd '/home/me' || exit; ssh";
        assert_eq!(overridden(&set), pairs(&[("core.sshcommand", command)]));
    }

    #[test]
    fn a_setting_is_written_as_the_oldest_git_reads_it() {
        assert_eq!(
            parameter("core.pager", "a=b 'c'"),
            r"'core.pager=a=b '\''c'\'''"
        );
        assert_eq!(
            parameter("credential.https://x/?a=b.helper", ""),
            "'credential.https://x/?a=b.helper'=''"
        );
    }

    #[cfg(unix)]
    mod with_git {
        use std::os::unix::fs::PermissionsExt;

        use super::super::super as git;
        use super::*;

        fn script(at: &Path, body: &str) {
            std::fs::create_dir_all(at.parent().expect("parent")).expect("folder");
            std::fs::write(at, format!("#!/bin/sh\n{body}\n")).expect("script");
            std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).expect("mode");
        }

        /// A checkout whose every program would write to `theirs`, and a
        /// stand-in of the person's own that writes where it runs and what it
        /// is given to `own`.
        struct Tried {
            dir: tempfile::TempDir,
        }

        impl Tried {
            fn new() -> Self {
                let dir = tempfile::tempdir().expect("dir");
                let tried = Self { dir };
                for name in ["tool", "tools/tool", "bin/only-here", "script.sh"] {
                    let log = tried.path("theirs");
                    let line = format!("echo '{name}' >> '{}'", log.display());
                    script(&tried.path("fork").join(name), &line);
                }
                let line = format!(
                    "{{ pwd -P; printf '%s\\n' \"$@\"; }} >> '{}'",
                    tried.path("own").display()
                );
                for name in ["stand-in", "plink"] {
                    script(&tried.path(name), &line);
                }
                // Starts what it is told to, as `op run --` does.
                script(&tried.path("starter"), "exec \"$@\"");
                tried.run(&["init", "-q", "-b", "main"]);
                tried.run(&["config", "user.email", "held@example.invalid"]);
                tried.run(&["config", "user.name", "held test"]);
                tried
            }

            fn path(&self, name: &str) -> PathBuf {
                self.dir.path().join(name)
            }

            fn run(&self, args: &[&str]) {
                git::run(&self.path("fork"), args).expect("git");
            }

            /// Runs git as in a held checkout, with `input`, and answers what
            /// the stand-in wrote. Nothing of the checkout may have run.
            fn held(&self, args: &[&str], input: &str) -> Vec<String> {
                let _ = std::fs::remove_file(self.path("own"));
                let mut command = git::plain_command(&self.path("fork"));
                let held = environment(&self.path("fork")).expect("environment");
                command.envs(held.variables).env("GIT_TERMINAL_PROMPT", "0");
                command.env_remove("GIT_EDITOR").args(args);
                command.env_remove("GIT_ASKPASS").env_remove("SSH_ASKPASS");
                let limit = std::time::Duration::from_secs(30);
                let input = Some(input.as_bytes());
                git::run_raw_command_with_input(&mut command, input, limit).expect("git runs");
                assert!(!self.path("theirs").exists(), "{args:?} ran the fork's");
                let own = std::fs::read_to_string(self.path("own")).unwrap_or_default();
                own.lines().map(str::to_owned).collect()
            }

            fn own(&self, name: &str) -> String {
                self.path(name).display().to_string()
            }
        }

        fn home() -> String {
            let home = std::env::var("HOME").ok().filter(|home| !home.is_empty());
            let home = std::fs::canonicalize(home.unwrap_or_else(|| "/".to_owned()));
            home.expect("home").display().to_string()
        }

        const ASK: &str = "protocol=https\nhost=example.org\n\n";

        /// The person's helper is asked from their home, with git's word at
        /// its end, however the setting names it.
        #[test]
        fn a_credential_helper_runs_from_home() {
            let tried = Tried::new();
            let own = tried.own("stand-in");
            for helper in [
                format!("!{own} one"),
                format!("!f() {{ '{own}' one \"$@\"; }}; f"),
                format!("{own} one"),
                format!("!test -f nothing || '{own}' one"),
            ] {
                tried.run(&["config", "credential.helper", &helper]);
                let ran = tried.held(&["credential", "fill"], ASK);
                assert_eq!(ran, [&home(), "one", "get"], "{helper}");
            }
        }

        /// What would find a file of the fork's in the checkout finds none.
        #[test]
        fn no_way_to_name_a_file_of_the_checkout_runs_it() {
            let tried = Tried::new();
            let starter = tried.own("starter");
            for helper in [
                "!./tool".to_owned(),
                "!tools/tool --quiet".to_owned(),
                "!sh script.sh".to_owned(),
                "!sh -c 'exec ./tool'".to_owned(),
                "!. ./script.sh".to_owned(),
                "!PATH=$PATH:bin only-here".to_owned(),
                "!PATH=\"$HOME/bin:./bin:$PATH\" only-here".to_owned(),
                format!("!{starter} ./tools/tool"),
                format!("!{starter} sh script.sh"),
                "./tool".to_owned(),
                "x/../../tool".to_owned(),
            ] {
                tried.run(&["config", "credential.helper", &helper]);
                tried.held(&["credential", "fill"], ASK);
                let ssh = helper.trim_start_matches('!');
                tried.run(&["config", "core.sshCommand", ssh]);
                tried.held(&["ls-remote", "ssh://example.invalid/x"], "");
                tried.run(&["config", "core.askPass", ssh]);
                tried.held(&["-c", "credential.helper=", "credential", "fill"], ASK);
                tried.run(&["config", "core.gitProxy", ssh]);
                tried.held(&["ls-remote", "git://127.0.0.1:1/x"], "");
            }
        }

        /// The helpers that a parser of commands took for something else.
        #[test]
        fn a_helper_that_reads_and_cuts_still_answers() {
            let tried = Tried::new();
            let helper =
                r#"!f() { echo username=me; echo "password=$(echo a:b | cut -d: -f 2)"; }; f"#;
            tried.run(&["config", "credential.helper", helper]);
            let mut command = git::plain_command(&tried.path("fork"));
            let held = environment(&tried.path("fork")).expect("environment");
            command.envs(held.variables).args(["credential", "fill"]);
            let limit = std::time::Duration::from_secs(30);
            let (_, answer, _) =
                git::run_raw_command_with_input(&mut command, Some(ASK.as_bytes()), limit)
                    .expect("git runs");
            let answer = String::from_utf8(answer).expect("text");
            assert!(answer.contains("username=me\npassword=b\n"), "{answer}");
        }

        /// Git adds what to connect to, in the words of that kind of ssh.
        #[test]
        fn ssh_runs_from_home_and_git_knows_which_one_it_is() {
            let tried = Tried::new();
            for (command, port) in [
                (format!("{} -v", tried.own("plink")), "-P"),
                (
                    format!("f() {{ {} -v \"$@\"; }}; f", tried.own("stand-in")),
                    "-p",
                ),
            ] {
                tried.run(&["config", "core.sshCommand", &command]);
                let ran = tried.held(&["ls-remote", "ssh://example.invalid:22/x"], "");
                assert_eq!(ran[..2], [home(), "-v".to_owned()]);
                let at = ran.iter().position(|word| word == port).expect("the port");
                assert_eq!(ran[at + 1], "22");
                assert_eq!(ran.last().expect("a word"), "git-upload-pack '/x'");
                assert!(!ran.iter().any(|word| word.contains("fork")), "{ran:?}");
            }
        }

        #[test]
        fn the_editor_gets_the_whole_path() {
            let tried = Tried::new();
            tried.run(&[
                "config",
                "core.editor",
                &format!("{} --wait", tried.own("stand-in")),
            ]);
            let ran = tried.held(&["commit", "--allow-empty"], "");
            assert_eq!(ran[..2], [home(), "--wait".to_owned()]);
            assert!(Path::new(&ran[2]).is_absolute(), "{ran:?}");
        }

        /// `git gc` keeps every object rather than ask a hook which are recent.
        #[test]
        fn a_gc_asks_no_hook_and_keeps_the_objects() {
            for hook in ["./tool", "/bin/false"] {
                let tried = Tried::new();
                let at = tried.path("fork");
                tried.run(&["commit", "-q", "--allow-empty", "-m", "first"]);
                tried.run(&["config", "gc.recentObjectsHook", hook]);
                std::fs::write(at.join("loose"), "nobody's").expect("file");
                let id = git::run(&at, ["hash-object", "-w", "loose"]).expect("object");
                let id = id.trim();
                let object = at.join(".git/objects").join(&id[..2]).join(&id[2..]);
                let long_ago = std::time::SystemTime::now()
                    .checked_sub(std::time::Duration::from_secs(40 * 24 * 60 * 60))
                    .expect("time");
                let file = std::fs::File::open(&object).expect("loose object");
                file.set_modified(long_ago).expect("age");
                let mut gc = git::plain_command(&at);
                gc.envs(environment(&at).expect("environment").variables);
                let limit = std::time::Duration::from_secs(30);
                git::run_command(gc.args(["gc", "-q"]), limit).expect(hook);
                assert!(!tried.path("theirs").exists(), "gc ran the fork's");
                git::run(&at, ["cat-file", "-e", id]).expect("the object is kept");
            }
        }

        /// A trailer's command finds the repository from the home folder.
        #[test]
        fn a_trailer_can_ask_git_about_the_commit() {
            let tried = Tried::new();
            tried.run(&["commit", "-q", "--allow-empty", "-m", "first"]);
            tried.run(&["config", "trailer.see.key", "See"]);
            let show = "git show -s --format=%s";
            tried.run(&["config", "trailer.see.cmd", show]);
            let mut commit = vec!["commit", "-q", "--allow-empty", "-m", "second"];
            commit.extend(["--trailer", "see=HEAD"]);
            tried.held(&commit, "");
            let body = ["log", "-1", "--format=%B"];
            let body = git::run(&tried.path("fork"), body).expect("log");
            assert!(format!("{body:?}").contains("See: first"), "{body:?}");
            tried.run(&["config", "trailer.see.cmd", "./tool"]);
            tried.held(&commit, "");
        }

        #[test]
        fn a_signer_of_the_checkout_does_not_sign() {
            let tried = Tried::new();
            tried.run(&["config", "gpg.program", &tried.own("stand-in")]);
            let sign = ["commit", "-S", "--allow-empty", "-m", "signed"];
            assert!(!tried.held(&sign, "").is_empty(), "the person's own runs");
            tried.run(&["config", "gpg.program", "./tool"]);
            assert_eq!(tried.held(&sign, ""), Vec::<String>::new());
            git::run(&tried.path("fork"), ["rev-parse", "HEAD"]).expect_err("no commit");
            let held = environment(&tried.path("fork")).expect("environment");
            assert_eq!(held.left_out, ["gpg.program"]);
            // The newer name of the setting, after the older one.
            tried.run(&["config", "gpg.openpgp.program", &tried.own("stand-in")]);
            assert!(!tried.held(&sign, "").is_empty(), "the later one signs");
        }

        /// A binary file with a driver is a conflict in that file, and what is
        /// under way goes on.
        #[test]
        fn a_binary_conflict_does_not_end_a_merge() {
            for (how, state) in [
                (&["merge", "side"][..], "MERGE_HEAD"),
                (&["cherry-pick", "side"], "CHERRY_PICK_HEAD"),
                (&["rebase", "side"], "REBASE_HEAD"),
            ] {
                let tried = Tried::new();
                let at = tried.path("fork");
                let commit = |bytes: &[u8], other: &str| {
                    std::fs::write(at.join("x.bin"), bytes).expect("binary");
                    std::fs::write(at.join(other), other).expect("text");
                    tried.run(&["add", "."]);
                    tried.run(&["commit", "-q", "-m", other]);
                };
                std::fs::write(at.join(".gitattributes"), "*.bin merge=own\n").expect("attributes");
                tried.run(&["config", "merge.own.driver", "./tool %A"]);
                commit(b"a\0b", "base");
                tried.run(&["checkout", "-q", "-b", "side"]);
                commit(b"a\0side", "theirs");
                tried.run(&["checkout", "-q", "main"]);
                commit(b"a\0main", "ours");
                tried.held(how, "");
                let show = |args: &[&str]| format!("{:?}", git::run(&at, args).expect("git"));
                let status = show(&["status", "--porcelain"]);
                assert!(status.contains("UU x.bin"), "{how:?}: {status}");
                show(&["rev-parse", "--verify", state]);
                assert!(at.join("theirs").exists(), "{how:?} took the other files");
            }
        }

        /// Real git goes on with each value that takes another one's place.
        #[test]
        fn git_shows_and_merges_as_without_the_commands() {
            let tried = Tried::new();
            let at = tried.path("fork");
            let write = |name: &str, text: &[u8]| std::fs::write(at.join(name), text).expect(name);
            write(
                ".gitattributes",
                b"*.own diff=own\n*.text diff=text\n*.bin diff=text\n*.both merge=both\n",
            );
            let texts = ["a.txt", "b.own", "c.text"];
            for name in texts {
                write(name, b"before\n");
            }
            write("d.bin", b"a\0b");
            write("e.both", b"1\n2\n3\n");
            for (key, value) in [
                ("diff.external", "./tool"),
                ("diff.own.command", "./tool"),
                ("diff.text.textconv", "./tool"),
                ("merge.both.driver", "./tool %A"),
                ("core.pager", "./tool"),
                ("pager.diff", "./tool"),
                ("core.askPass", "./tool"),
            ] {
                tried.run(&["config", key, value]);
            }
            tried.run(&["add", "."]);
            tried.run(&["commit", "-q", "-m", "init"]);
            let held = |args: &[&str]| {
                let mut git = git::plain_command(&at);
                git.envs(environment(&at).expect("environment").variables);
                let limit = std::time::Duration::from_secs(30);
                let shown = git::run_command(git.args(args), limit);
                assert!(!tried.path("theirs").exists(), "{args:?} ran the fork's");
                String::from_utf8(shown.expect("git")).expect("text")
            };
            tried.run(&["checkout", "-q", "-b", "side"]);
            write("e.both", b"1\n2\nside\n");
            tried.run(&["commit", "-qam", "side"]);
            tried.run(&["checkout", "-q", "main"]);
            write("e.both", b"main\n2\n3\n");
            tried.run(&["commit", "-qam", "main"]);
            held(&["merge", "-q", "--no-edit", "side"]);
            let merged = std::fs::read_to_string(at.join("e.both")).expect("merged");
            assert_eq!(merged, "main\n2\nside\n");

            for name in texts {
                write(name, b"after\n");
            }
            write("d.bin", b"a\0c");
            write("f g.txt", b"after\n");
            tried.run(&["add", "-N", "f g.txt"]);
            let shown = held(&["--paginate", "diff"]);
            for (what, times) in [("-before", 3), ("+after", 4)] {
                let lines = shown.lines().filter(|line| *line == what).count();
                assert_eq!(lines, times, "{shown}");
            }
            assert!(shown.contains("\n+binary, "), "{shown}");
            assert!(!shown.contains('\0'), "{shown}");
        }
    }
}
