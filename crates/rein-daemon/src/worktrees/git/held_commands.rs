//! Whether a command from the person's git config may run a file of the
//! checkout git works in (ADR-266).
//!
//! What a held checkout must not do is choose the program. The person's own
//! helper, signer or ssh command keeps working wherever it is, so its words
//! are read the way git's shell reads them: with quotes, escapes, variables
//! and `~`. What cannot be known counts as leading in.

use std::path::Path;

/// Stands for what only the shell will know.
const UNKNOWN: char = '\u{1a}';

/// Programs that run the file they are given.
const INTERPRETERS: [&str; 15] = [
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "python",
    "pythonw",
    "py",
    "node",
    "nodejs",
    "ruby",
    "perl",
    "pwsh",
    "powershell",
];

/// Programs that find what they run, or how, in the folder they are in.
const RUNNERS: [&str; 24] = [
    "cmd", "php", "lua", "java", "deno", "bun", "bunx", "npx", "npm", "pnpm", "yarn", "bundle",
    "make", "just", "task", "cargo", "go", "uv", "uvx", "poetry", "pipenv", "xargs", "eval",
    "wscript",
];

/// Programs whose words are data, never a program to run.
const READERS: [&str; 17] = [
    "echo",
    "printf",
    "cat",
    "test",
    "[",
    "grep",
    "sed",
    "tr",
    "cut",
    "jq",
    "curl",
    "pass",
    "gopass",
    "op",
    "gh",
    "security",
    "secret-tool",
];

/// Words of the shell that a command may follow.
const RESERVED: [&str; 14] = [
    "!", "{", "}", "if", "then", "else", "elif", "fi", "do", "done", "while", "until", "time",
    "function",
];

/// Where a command runs, and what its words mean there.
pub(super) struct Place<'a> {
    pub(super) root: &'a Path,
    pub(super) home: Option<String>,
    pub(super) var: &'a dyn Fn(&str) -> Option<String>,
    pub(super) windows: bool,
}

impl Place<'_> {
    /// Whether a setting that git runs through a shell may run a file of the
    /// checkout: it names a path that is relative or in there, or a program
    /// that runs whatever it finds there. A plain name is found through `PATH`.
    pub(super) fn shell_leads_in(&self, command: &str) -> bool {
        self.command(command, 0)
    }

    /// The same for a setting that is the name of one program, spaces and all.
    pub(super) fn program_leads_in(&self, program: &str) -> bool {
        let program = match (program.strip_prefix('~'), &self.home) {
            (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
                format!("{home}{rest}")
            }
            _ => program.to_owned(),
        };
        self.path(&program, true)
    }

    /// The words of `command`, when it is one simple command that needs
    /// nothing from the shell but quotes.
    pub(super) fn plain_words(&self, command: &str) -> Option<Vec<String>> {
        let mut nested = Vec::new();
        let words = self.words(command, &mut nested);
        let words: Option<Vec<String>> = words.into_iter().collect();
        words.filter(|words| nested.is_empty() && !words.iter().any(|it| it.contains(UNKNOWN)))
    }

    /// Whether `path` is absolute and outside the checkout.
    pub(super) fn is_elsewhere(&self, path: &str) -> bool {
        self.absolute(path, true) && !self.inside(path)
    }

    fn command(&self, command: &str, depth: u8) -> bool {
        if depth > 8 {
            return true;
        }
        let mut nested = Vec::new();
        let words = self.words(command, &mut nested);
        if nested.iter().any(|inner| self.command(inner, depth + 1)) {
            return true;
        }
        // One simple command after the other.
        words
            .split(Option::is_none)
            .any(|simple| self.simple(&simple.iter().flatten().collect::<Vec<_>>(), depth))
    }

    fn simple(&self, words: &[&String], depth: u8) -> bool {
        let mut program: Option<String> = None;
        for (at, word) in words.iter().enumerate() {
            let before = at.checked_sub(1).map_or("", |at| words[at].as_str());
            if program.is_none() {
                if RESERVED.contains(&word.as_str()) {
                    continue;
                }
                if let Some((name, value)) = word.split_once('=')
                    && is_name(name)
                {
                    if self.argument(value, depth) {
                        return true;
                    }
                    continue;
                }
            }
            let first = program.is_none();
            if first && (word.starts_with(UNKNOWN) || self.path(word, true)) {
                return true;
            }
            let running = program.get_or_insert_with(|| name_of(word));
            let reader = READERS.contains(&running.as_str());
            // `ssh -F` names a config, which names commands.
            if running == "ssh" && before == "-F" && *word != "none" && !self.is_elsewhere(word) {
                return true;
            }
            if reader {
                // But for a script or a config they are told to read.
                if matches!(before, "-f" | "-K" | "--config") && !self.is_elsewhere(word) {
                    return true;
                }
                continue;
            }
            if !first && self.argument(word, depth) {
                return true;
            }
            // A file, not a program that this one starts.
            if matches!(before, "-i" | "-F") && running == "ssh" {
                continue;
            }
            let name = name_of(word);
            let sourced = first && matches!(word.as_str(), "." | "source");
            if RUNNERS.contains(&name.as_str())
                || ((sourced || INTERPRETERS.contains(&name.as_str()))
                    && self.runs_from_here(&name, &words[at + 1..], depth))
            {
                return true;
            }
        }
        false
    }

    /// Whether the interpreter `name` with `arguments` runs anything but a
    /// script somewhere else.
    fn runs_from_here(&self, name: &str, arguments: &[&String], depth: u8) -> bool {
        let shell = name.ends_with("sh") && name != "pwsh";
        for (at, word) in arguments.iter().enumerate() {
            let Some(flag) = word.strip_prefix('-') else {
                return !self.is_elsewhere(word);
            };
            if shell && !flag.starts_with('-') && flag.contains('c') {
                return arguments
                    .get(at + 1)
                    .is_none_or(|script| self.command(script, depth + 1));
            }
        }
        true
    }

    /// Whether a word after the program names something in the checkout.
    fn argument(&self, word: &str, depth: u8) -> bool {
        let (key, value) = match word.split_once('=') {
            Some((key, value)) if !key.contains(['/', '\\', ' ']) => (key, value),
            _ => ("", word),
        };
        // `ssh -o ProxyCommand=…`
        if key.to_ascii_lowercase().contains("command") {
            return self.command(value, depth + 1);
        }
        if value.contains(char::is_whitespace) && !self.absolute(value, false) {
            return self.command(value, depth + 1);
        }
        self.path(value, false)
    }

    /// Whether `word` is a path that is relative or in the checkout.
    fn path(&self, word: &str, program: bool) -> bool {
        if self.absolute(word, program) {
            return self.inside(word) || word.contains(" ./") || word.contains(" ../");
        }
        if let Some((scheme, _)) = word.split_once("://")
            && !scheme.is_empty()
            && scheme.chars().all(|c| c.is_ascii_alphanumeric())
        {
            return scheme.eq_ignore_ascii_case("file");
        }
        word.contains(['/', '\\']) || word == ".."
    }

    fn absolute(&self, word: &str, program: bool) -> bool {
        let drive = matches!(word.as_bytes(), [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic());
        // Where there are no drives, `C:/x` is a relative path. A program of
        // Windows that WSL starts gets one as an argument all the same.
        let drive = drive && (self.windows || !program || word.as_bytes()[2] == b'\\');
        word.starts_with('/') || word.starts_with(r"\\") || drive
    }

    fn inside(&self, path: &str) -> bool {
        if !self.windows {
            return super::norm(Path::new(path)).starts_with(self.root);
        }
        let path = windows_path(path);
        let root = windows_path(&self.root.to_string_lossy());
        path.strip_prefix(&root)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            || path.contains("/../")
    }

    fn variable(&self, name: &str) -> String {
        let known = match name {
            "HOME" => self.home.clone(),
            // Git and the shell set these to where they are.
            "PWD" | "OLDPWD" => None,
            _ if name.starts_with("GIT_") => None,
            _ => (self.var)(name),
        };
        known.unwrap_or_else(|| UNKNOWN.to_string())
    }

    /// The words of `text`, and `None` where a simple command ends. Commands
    /// in it whose output it uses go to `nested`.
    fn words(&self, text: &str, nested: &mut Vec<String>) -> Vec<Option<String>> {
        let text: Vec<char> = text.chars().collect();
        let mut words = Vec::new();
        let mut word: Option<String> = None;
        let mut at = 0;
        while let Some(&c) = text.get(at) {
            at += 1;
            match c {
                '\n' | ';' | '|' | '&' | '(' | ')' => {
                    words.extend(word.take().map(Some));
                    words.push(None);
                }
                '<' | '>' => words.extend(word.take().map(Some)),
                c if c.is_whitespace() => words.extend(word.take().map(Some)),
                '#' if word.is_none() => {
                    while text.get(at).is_some_and(|c| *c != '\n') {
                        at += 1;
                    }
                }
                '\'' => {
                    let word = word.get_or_insert_default();
                    while let Some(&c) = text.get(at) {
                        at += 1;
                        if c == '\'' {
                            break;
                        }
                        word.push(c);
                    }
                }
                '"' => {
                    let word = word.get_or_insert_default();
                    while let Some(&c) = text.get(at) {
                        at += 1;
                        match c {
                            '"' => break,
                            '\\' if matches!(text.get(at), Some('$' | '`' | '"' | '\\' | '\n')) => {
                                word.push(text[at]);
                                at += 1;
                            }
                            '$' | '`' => self.expand(c, &text, &mut at, word, nested),
                            c => word.push(c),
                        }
                    }
                }
                '\\' => {
                    if let Some(&c) = text.get(at) {
                        at += 1;
                        if c != '\n' {
                            word.get_or_insert_default().push(c);
                        }
                    }
                }
                '$' | '`' => {
                    let word = word.get_or_insert_default();
                    self.expand(c, &text, &mut at, word, nested);
                }
                '~' if word.as_ref().is_none_or(|word| word.ends_with('=')) => {
                    let word = word.get_or_insert_default();
                    if text.get(at).is_none_or(|c| *c == '/' || c.is_whitespace()) {
                        word.push_str(&self.variable("HOME"));
                    } else {
                        // Another user's home.
                        word.push_str("/~");
                    }
                }
                c => word.get_or_insert_default().push(c),
            }
        }
        words.extend(word.map(Some));
        words
    }

    /// Puts what `$…` or `` `…` `` at `at` stands for in `word`.
    fn expand(
        &self,
        opening: char,
        text: &[char],
        at: &mut usize,
        word: &mut String,
        nested: &mut Vec<String>,
    ) {
        let name_from = |from: usize| -> String {
            let name = text.iter().skip(from);
            name.take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                .collect()
        };
        match text.get(*at) {
            _ if opening == '`' => {
                nested.push(within(text, at, '`', '`'));
                word.push(UNKNOWN);
            }
            Some('(') => {
                *at += 1;
                nested.push(within(text, at, '(', ')'));
                word.push(UNKNOWN);
            }
            Some('{') => {
                *at += 1;
                let name = name_from(*at);
                let inner = within(text, at, '{', '}');
                if inner == name {
                    word.push_str(&self.variable(&name));
                } else {
                    // `${name:-other}`
                    let other = inner.strip_prefix(name.as_str()).unwrap_or(&inner);
                    let other = other.trim_start_matches([':', '-', '+', '=', '?', '#', '%']);
                    nested.push(other.to_owned());
                    word.push(UNKNOWN);
                }
            }
            Some(c) if c.is_ascii_alphabetic() || *c == '_' => {
                let name = name_from(*at);
                *at += name.len();
                word.push_str(&self.variable(&name));
            }
            Some(c) if c.is_ascii_digit() || "@*#?!$-".contains(*c) => {
                *at += 1;
                word.push(UNKNOWN);
            }
            // `$'…'` is a quoted word; a lone `$` is itself.
            Some('\'' | '"') => {}
            _ => word.push('$'),
        }
    }
}

/// What is up to the `closing` that belongs to an `opening` before `at`,
/// leaving `at` behind it.
fn within(text: &[char], at: &mut usize, opening: char, closing: char) -> String {
    let mut inner = String::new();
    let mut depth = 1;
    let mut quote = None;
    while let Some(&c) = text.get(*at) {
        *at += 1;
        match (quote, c) {
            (_, '\\') if quote != Some('\'') => {
                inner.push(c);
                if let Some(&next) = text.get(*at) {
                    inner.push(next);
                    *at += 1;
                }
                continue;
            }
            (Some(open), c) if open == c => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (None, c) if c == closing => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            (None, c) if c == opening => depth += 1,
            _ => {}
        }
        inner.push(c);
    }
    inner
}

fn is_name(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The name of the program at `path`, without a version.
fn name_of(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
        .to_owned()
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
