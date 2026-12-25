//! Host names to offer while adding a computer over SSH (ADR-271): the
//! literal `Host` names in the person's `~/.ssh/config` and its `Include`s.
//!
//! This only reads. It runs no program (a `Match exec` is never evaluated),
//! opens regular files only, reads each file once, and is bounded in depth,
//! files, bytes and names. A file it cannot read is skipped: a suggestion is a
//! convenience, and `ssh` itself still decides what a name means.
//!
//! `ssh` applies what an included file says only where the `Include` line's
//! own block applies, so a name found there is offered only if it matches the
//! `Host` lines around the `Include` too. A file included under several blocks
//! is evaluated under each of them.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use super::target::SshTarget;

/// How deep `Include`s nest, as in OpenSSH.
const MAX_DEPTH: usize = 16;

/// Files read, at most.
const MAX_FILES: usize = 128;

/// Times a file is evaluated, at most: once for each set of blocks around it.
const MAX_VISITS: usize = 512;

/// Bytes read of one file, at most.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Entries looked at in one folder a pattern names, at most.
const MAX_ENTRIES: usize = 4096;

/// Names offered, at most.
const MAX_HOSTS: usize = 500;

/// The host names `home`'s SSH config names, in its order. Left out: patterns,
/// what [`SshTarget`] refuses, and the hosts of `added`.
pub fn hosts(home: &Path, added: &[String]) -> Vec<String> {
    let ssh = home.join(".ssh");
    let mut reader = Reader {
        home,
        ssh: &ssh,
        files: HashMap::new(),
        seen: HashSet::new(),
        hosts: Vec::new(),
    };
    reader.file(&ssh.join("config"), &Blocks::new(), 0);
    let added: HashSet<String> = added
        .iter()
        .filter_map(|target| Some(SshTarget::parse(target).ok()?.host().to_owned()))
        .collect();
    reader.hosts.retain(|host| !added.contains(host));
    reader.hosts
}

/// The `Host` patterns of the blocks around an `Include`, without the ones
/// that every host matches.
type Blocks = BTreeSet<Vec<String>>;

/// A line this reads: its keyword and arguments.
type Directive = (String, Vec<String>);

struct Reader<'a> {
    home: &'a Path,
    ssh: &'a Path,
    /// What each file read says, by its real path.
    files: HashMap<PathBuf, Rc<[Directive]>>,
    /// The files evaluated, and under which blocks. The same once more would
    /// name the same hosts, so this also ends a loop.
    seen: HashSet<(PathBuf, Blocks)>,
    hosts: Vec<String>,
}

impl Reader<'_> {
    /// Evaluates one file under the blocks an `Include` led here from.
    fn file(&mut self, path: &Path, around: &Blocks, depth: usize) {
        if depth > MAX_DEPTH || self.seen.len() >= MAX_VISITS || self.hosts.len() >= MAX_HOSTS {
            return;
        }
        let Ok(real) = path.canonicalize() else {
            return;
        };
        let Some(directives) = self.directives(&real) else {
            return;
        };
        if !self.seen.insert((real, around.clone())) {
            return;
        }
        // The block the line is in: its `Host` patterns, or none where only
        // `ssh` could say whether it applies (`Match`).
        let every = vec!["*".to_owned()];
        let mut block = Some(&every);
        for (keyword, args) in directives.iter() {
            match keyword.as_str() {
                "host" => {
                    for name in args {
                        if self.hosts.len() < MAX_HOSTS
                            && offered(name)
                            && applies(args, name)
                            && around.iter().all(|patterns| applies(patterns, name))
                            && !self.hosts.contains(name)
                        {
                            self.hosts.push(name.clone());
                        }
                    }
                    block = Some(args);
                }
                "match" => {
                    let all = matches!(args.as_slice(), [only] if only.eq_ignore_ascii_case("all"));
                    block = all.then_some(&every);
                }
                "include" => {
                    let Some(patterns) = block else {
                        continue;
                    };
                    let mut around = around.clone();
                    let any = patterns.iter().any(|pattern| pattern == "*")
                        && !patterns.iter().any(|pattern| pattern.starts_with('!'));
                    if !any {
                        around.insert(patterns.clone());
                    }
                    let paths: Vec<PathBuf> =
                        args.iter().flat_map(|arg| self.included(arg)).collect();
                    for path in paths {
                        self.file(&path, &around, depth + 1);
                    }
                }
                _ => {}
            }
        }
    }

    /// The lines of the file at `real` that matter here, read once.
    fn directives(&mut self, real: &Path) -> Option<Rc<[Directive]>> {
        if let Some(known) = self.files.get(real) {
            return Some(Rc::clone(known));
        }
        if self.files.len() >= MAX_FILES {
            return None;
        }
        let directives: Rc<[Directive]> = read(real)
            .unwrap_or_default()
            .lines()
            .filter_map(directive)
            .filter(|(keyword, _)| matches!(keyword.as_str(), "host" | "match" | "include"))
            .collect();
        self.files.insert(real.to_owned(), Rc::clone(&directives));
        Some(directives)
    }

    /// The files an `Include` argument names: `~/` is the home folder, a
    /// relative path starts in `~/.ssh`, and `*`, `?` and `[…]` match names.
    fn included(&self, arg: &str) -> Vec<PathBuf> {
        let path = match arg.strip_prefix('~') {
            Some(rest) if rest.starts_with(std::path::is_separator) => self
                .home
                .join(rest.trim_start_matches(std::path::is_separator)),
            // Another person's home folder.
            Some(_) => return Vec::new(),
            None => self.ssh.join(arg),
        };
        // Opening the form must not reach for a file server.
        if cfg!(windows) && (arg.starts_with(r"\\") || arg.starts_with("//")) {
            return Vec::new();
        }
        let mut found = vec![PathBuf::new()];
        for part in path.components() {
            let pattern = match part {
                Component::Normal(name) => {
                    name.to_str().filter(|name| name.contains(['*', '?', '[']))
                }
                _ => None,
            };
            match pattern {
                None => found.iter_mut().for_each(|path| path.push(part)),
                Some(pattern) => {
                    let tokens = tokens(pattern, true);
                    found = found
                        .iter()
                        .flat_map(|folder| names(folder, pattern.starts_with('.')))
                        .filter(|path| {
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| matches(&tokens, name))
                        })
                        .take(MAX_FILES)
                        .collect();
                }
            }
        }
        found
    }
}

/// What `folder` holds, by name; hidden files only when `hidden`.
fn names(folder: &Path, hidden: bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .take(MAX_ENTRIES)
        .flatten()
        .filter(|entry| hidden || !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

/// The text of a regular file, up to [`MAX_FILE_BYTES`]. Asked before opening,
/// since opening a device can act on it, and again of the open file; a pipe
/// put there in between does not block.
fn read(path: &Path) -> Option<String> {
    if !path.metadata().ok()?.is_file() {
        return None;
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let file = options.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// A name to offer: no pattern, and a plain host to rein as well, not a user
/// or a port.
fn offered(name: &str) -> bool {
    !name.contains(['*', '?', '!'])
        && SshTarget::parse(name).is_ok_and(|target| target.host() == name)
}

/// Whether a block with these `Host` patterns applies to `name`: one matches,
/// and none that is negated does.
fn applies(patterns: &[String], name: &str) -> bool {
    let mut applies = false;
    for pattern in patterns {
        match pattern.strip_prefix('!') {
            Some(not) if matches(&tokens(not, false), name) => return false,
            Some(_) => {}
            None => applies = applies || matches(&tokens(pattern, false), name),
        }
    }
    applies
}

/// A line's keyword, in lower case, and its arguments; none for a comment or
/// an empty line.
fn directive(line: &str) -> Option<Directive> {
    let line = line.trim_start_matches('\u{feff}').trim();
    let end = line
        .find(|ch: char| ch.is_whitespace() || ch == '=')
        .unwrap_or(line.len());
    let (keyword, rest) = line.split_at(end);
    if keyword.is_empty() || keyword.starts_with('#') {
        return None;
    }
    // `Host box`, `Host=box` and `Host = box` are one.
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest);
    Some((keyword.to_ascii_lowercase(), words(rest)))
}

/// Splits arguments as OpenSSH does: quotes hold spaces, a backslash escapes a
/// quote, a backslash or a space and is itself elsewhere (`C:\Users`), and a
/// `#` that starts a word starts a comment.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                let escaped = chars.next_if(|next| {
                    matches!(next, '"' | '\'' | '\\') || (quote.is_none() && *next == ' ')
                });
                word.get_or_insert_default().push(escaped.unwrap_or('\\'));
            }
            _ if quote == Some(ch) => quote = None,
            '"' | '\'' if quote.is_none() => {
                quote = Some(ch);
                word.get_or_insert_default();
            }
            _ if quote.is_none() && ch.is_whitespace() => words.extend(word.take()),
            '#' if word.is_none() => break,
            _ => word.get_or_insert_default().push(ch),
        }
    }
    // An unfinished quote is an error to ssh.
    if quote.is_none() {
        words.extend(word);
    }
    words
}

/// One step of a pattern.
enum Token {
    /// `*`
    Any,
    /// `?`
    One,
    Is(char),
    /// `[a-z]`, or none of them (`[!a-z]`).
    Class {
        not: bool,
        ranges: Vec<(char, char)>,
    },
}

/// Reads a pattern. `classes` is whether `[…]` is one: in file names it is, in
/// `Host` patterns it is not.
fn tokens(pattern: &str, classes: bool) -> Vec<Token> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let (token, next) = match chars[at] {
            '*' => (Token::Any, at + 1),
            '?' => (Token::One, at + 1),
            '[' if classes => class(&chars, at).unwrap_or((Token::Is('['), at + 1)),
            ch => (Token::Is(ch), at + 1),
        };
        tokens.push(token);
        at = next;
    }
    tokens
}

/// The class that opens at `at`, and where the pattern goes on after it. None
/// when it never closes: the bracket is then an ordinary character.
fn class(chars: &[char], at: usize) -> Option<(Token, usize)> {
    let not = matches!(chars.get(at + 1), Some('!' | '^'));
    let first = at + 1 + usize::from(not);
    // A `]` right at the start is one of the characters.
    let end = (first + 1..chars.len()).find(|&index| chars[index] == ']')?;
    let mut ranges = Vec::new();
    let mut index = first;
    while index < end {
        if index + 2 < end && chars[index + 1] == '-' {
            ranges.push((chars[index], chars[index + 2]));
            index += 3;
        } else {
            ranges.push((chars[index], chars[index]));
            index += 1;
        }
    }
    Some((Token::Class { not, ranges }, end + 1))
}

/// Whether `text` matches all of the pattern. Goes back to the last `*` only,
/// so no pattern takes longer than its length times the text's.
fn matches(tokens: &[Token], text: &str) -> bool {
    let text: Vec<char> = text.chars().collect();
    let (mut token, mut at) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while at < text.len() {
        let one = match tokens.get(token) {
            Some(Token::Any) => {
                star = Some((token, at));
                token += 1;
                continue;
            }
            Some(Token::One) => true,
            Some(Token::Is(ch)) => *ch == text[at],
            Some(Token::Class { not, ranges }) => {
                ranges
                    .iter()
                    .any(|(from, to)| (*from..=*to).contains(&text[at]))
                    != *not
            }
            None => false,
        };
        if one {
            token += 1;
            at += 1;
        } else if let Some((any, from)) = star {
            star = Some((any, from + 1));
            token = any + 1;
            at = from + 1;
        } else {
            return false;
        }
    }
    tokens[token..]
        .iter()
        .all(|token| matches!(token, Token::Any))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A home folder whose `.ssh` holds these files.
    fn home(files: &[(&str, &str)]) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = home.path().join(".ssh").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        home
    }

    fn found(files: &[(&str, &str)]) -> Vec<String> {
        hosts(home(files).path(), &[])
    }

    #[test]
    fn literal_names_are_offered_in_the_configs_order() {
        for (config, expected) in [
            ("Host box\n  HostName 10.0.0.4\n  Port 2222\n", vec!["box"]),
            ("Host web db  cache\n", vec!["web", "db", "cache"]),
            (
                "host=one\nHOST = two\n\tHost\tthree\n",
                vec!["one", "two", "three"],
            ),
            (
                "Host box\r\n  User me\r\nHost next\r\n",
                vec!["box", "next"],
            ),
            ("\u{feff}Host box\n", vec!["box"]),
            ("Host box # the big one\n#Host old\n", vec!["box"]),
            ("Host \"quoted\" 'single'\n", vec!["quoted", "single"]),
            ("Host box\nHost box web\n", vec!["box", "web"]),
            // Patterns name no computer.
            ("Host * *.lan web-? !web-1\n", vec![]),
            ("Host web !web\n", vec![]),
            // What the form would refuse or read as something else.
            ("Host -oProxyCommand=x a;b me@box box:22 a%h\n", vec![]),
            ("Host \"open\n", vec![]),
            ("HostName box\nHostKeyAlias other\n", vec![]),
            ("", vec![]),
        ] {
            assert_eq!(found(&[("config", config)]), expected, "{config:?}");
        }
    }

    #[test]
    fn no_config_offers_nothing() {
        let empty = tempfile::tempdir().unwrap();
        assert!(hosts(empty.path(), &[]).is_empty());
    }

    #[test]
    fn a_host_already_added_is_left_out() {
        let home = home(&[("config", "Host box web db\n")]);
        let added = ["me@box".to_owned(), "web:2222".to_owned(), "??".to_owned()];
        assert_eq!(hosts(home.path(), &added), ["db"]);
    }

    #[test]
    fn includes_are_followed_where_ssh_would() {
        let files = [
            (
                "config",
                "Include \"my hosts/work\" conf.d/*.conf ~/.ssh/extra missing [ab]?\nHost last\n",
            ),
            ("my hosts/work", "Host work\n"),
            ("conf.d/20.conf", "Host twenty\n"),
            ("conf.d/10.conf", "Host ten\n"),
            ("conf.d/.hidden.conf", "Host hidden\n"),
            ("conf.d/notes.txt", "Host notes\n"),
            // `ssh` reads `nested` for `extra` only, and `open` for any host.
            (
                "extra",
                "Host extra\nInclude nested\nHost *\nInclude open\n",
            ),
            ("nested", "Host nested\n"),
            ("open", "Host open\n"),
            ("a1", "Host a1\n"),
            ("c1", "Host c1\n"),
        ];
        assert_eq!(
            found(&files),
            ["work", "ten", "twenty", "extra", "open", "a1", "last"]
        );
    }

    #[test]
    fn an_include_inside_a_block_counts_only_for_that_blocks_hosts() {
        let inner = ("inner", "Host web-1 db-1\n");
        for (config, expected) in [
            ("Host web-*\n  Include inner\n", vec!["web-1"]),
            ("Host * !db-*\n  Include inner\n", vec!["web-1"]),
            ("Host other\n  Include inner\n", vec!["other"]),
            (
                "Host other\nHost *\n  Include inner\n",
                vec!["other", "web-1", "db-1"],
            ),
            ("Match all\n  Include inner\n", vec!["web-1", "db-1"]),
            // Only ssh could say, and nothing is run to find out.
            ("Match exec \"touch ran\"\n  Include inner\n", vec![]),
        ] {
            assert_eq!(found(&[("config", config), inner]), expected, "{config:?}");
        }
    }

    #[test]
    fn a_file_included_under_several_blocks_counts_under_each() {
        let aliases = ("aliases", "Host dev-one prod-one other\nInclude more\n");
        let more = ("more", "Host dev-one prod-one prod-two\n");
        assert_eq!(
            found(&[
                (
                    "config",
                    "Host dev-*\nInclude aliases\nHost prod-*\nInclude aliases more\n",
                ),
                aliases,
                more,
            ]),
            ["dev-one", "prod-one", "prod-two"]
        );
    }

    /// Every file includes every other one, each time under another block.
    #[test]
    fn files_that_include_each_other_are_evaluated_a_bounded_number_of_times() {
        let all: String = (0..12)
            .map(|n| format!("Host *{n}*\nInclude f{n}\n"))
            .collect();
        let files: Vec<(String, String)> = (0..12)
            .map(|n| (format!("f{n}"), format!("{all}Host box-{n}\n")))
            .collect();
        let mut files: Vec<(&str, &str)> = files
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        files.push(("config", all.as_str()));
        assert!(found(&files).contains(&"box-0".to_owned()));
    }

    #[test]
    fn a_loop_and_deep_nesting_end() {
        assert_eq!(
            found(&[
                ("config", "Host a\nHost *\nInclude config other\n"),
                ("other", "Host b\nHost *\nInclude config other\n"),
            ]),
            ["a", "b"]
        );
        let files: Vec<(String, String)> = (0..40)
            .map(|n| {
                let name = if n == 0 {
                    "config".to_owned()
                } else {
                    format!("f{n}")
                };
                (name, format!("Include f{}\nHost h{n}\n", n + 1))
            })
            .collect();
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        assert_eq!(found(&files).len(), MAX_DEPTH + 1);
    }

    #[test]
    fn folders_and_large_files_do_no_harm() {
        let home = home(&[
            ("config", "Include conf.d conf.d/* big\nHost box\n"),
            ("conf.d/folder/inner", "Host inner\n"),
            ("conf.d/file", "Host file\n"),
        ]);
        let big = format!(
            "Host early\n{}\nHost late\n",
            "#".repeat(MAX_FILE_BYTES as usize)
        );
        std::fs::write(home.path().join(".ssh/big"), big).unwrap();
        assert_eq!(hosts(home.path(), &[]), ["file", "early", "box"]);
        let many: String = (0..MAX_HOSTS + 9).map(|n| format!("Host h{n}\n")).collect();
        assert_eq!(found(&[("config", many.as_str())]).len(), MAX_HOSTS);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_read_once_and_only_regular_files_are_opened() {
        let home = home(&[
            (
                "config",
                "Include real link loop dev pipe socket\nHost box\n",
            ),
            ("real", "Host real\n"),
        ]);
        let ssh = home.path().join(".ssh");
        std::os::unix::fs::symlink(ssh.join("real"), ssh.join("link")).unwrap();
        std::os::unix::fs::symlink(ssh.join("loop"), ssh.join("loop")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", ssh.join("dev")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(ssh.join("socket")).unwrap();
        // Opening a pipe nobody writes to would wait for ever.
        let pipe = std::ffi::CString::new(ssh.join("pipe").to_str().unwrap()).unwrap();
        // SAFETY: a valid path of this test's own.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        assert_eq!(hosts(home.path(), &[]), ["real", "box"]);
    }

    #[test]
    fn windows_paths_keep_their_backslashes() {
        assert_eq!(
            words(r#""C:\Users\me\my conf" a\ b "say \"x\"" d#e"#),
            [r"C:\Users\me\my conf", "a b", "say \"x\"", "d#e"]
        );
    }

    #[test]
    fn patterns_match_whole_names() {
        for (pattern, text, expected) in [
            ("*.conf", "a.conf", true),
            ("*.conf", "a.conf.bak", false),
            ("a*b*c", "a-b-b-c", true),
            ("[0-9][!a]", "1b", true),
            ("[0-9][!a]", "1a", false),
            ("[]]", "]", true),
            ("[a", "[a", true),
            ("", "", true),
            ("*", "", true),
            ("?", "", false),
        ] {
            assert_eq!(
                matches(&tokens(pattern, true), text),
                expected,
                "{pattern} {text}"
            );
        }
        assert!(!matches(&tokens("[a]", false), "a"));
        let stars = "*a".repeat(200);
        assert!(!matches(&tokens(&stars, true), &"a".repeat(199)));
    }
}
