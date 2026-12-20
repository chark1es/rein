//! Anchors (ADR-241): the paths, symbols, commands, errors and URLs a note or
//! a prompt names, pulled out mechanically.
//!
//! Anchors are the high-precision hop from "this prompt mentions
//! `store.rs`" to "the notes about `store.rs`". They are derived from a
//! note's title, body and tags on every write, kept locally in
//! `memory_anchors`, never synced and never edited (an editable anchor would
//! become synced data, DL-21). The rules are deliberately conservative: a
//! missed anchor costs a little recall, a wrong one injects a note into a
//! prompt it has nothing to do with.

use std::collections::HashSet;

/// Most anchors one text yields.
pub const MAX_ANCHORS: usize = 32;

/// What an anchor names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AnchorKind {
    /// A file or directory path, or a file name with a known extension.
    Path,
    /// A code identifier: camel or snake case, `a::b`, `name()`.
    Symbol,
    /// A command line's tool and subcommand: `cargo test`, `make check`.
    Command,
    /// An error code or message: `E0502`, `SQLITE_BUSY`, `database is locked`.
    Error,
    /// A web address.
    Url,
}

impl AnchorKind {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Symbol => "symbol",
            Self::Command => "command",
            Self::Error => "error",
            Self::Url => "url",
        }
    }

    /// Parses a stored name.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "path" => Self::Path,
            "symbol" => Self::Symbol,
            "command" => Self::Command,
            "error" => Self::Error,
            "url" => Self::Url,
            _ => return None,
        })
    }
}

/// One anchor.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Anchor {
    /// What it names.
    pub kind: AnchorKind,
    /// As written (suffixes such as `:12` or `#L10` stripped).
    pub value: String,
}

impl Anchor {
    /// The lowercase form anchors are matched on.
    pub fn value_lc(&self) -> String {
        self.value.to_lowercase()
    }
}

/// File extensions that make a bare word a file name.
const EXTENSIONS: &[&str] = &[
    "bash", "c", "cc", "cfg", "cjs", "conf", "cpp", "cs", "css", "dart", "db", "env", "gradle",
    "go", "h", "hpp", "html", "ini", "java", "js", "json", "jsonl", "jsx", "kt", "kts", "lock",
    "lua", "md", "mdx", "mjs", "nix", "php", "plist", "proto", "ps1", "py", "rb", "rs", "scss",
    "sh", "sql", "svelte", "swift", "toml", "ts", "tsx", "txt", "vue", "wasm", "xml", "yaml",
    "yml", "zig", "zsh",
];

/// First segments that make a two-part `a/b` a repository path.
const TOP_LEVEL_DIRS: &[&str] = &[
    ".cargo",
    ".config",
    ".github",
    "android",
    "app",
    "apps",
    "bin",
    "build",
    "cmd",
    "crates",
    "dist",
    "docs",
    "examples",
    "include",
    "internal",
    "ios",
    "lib",
    "libs",
    "migrations",
    "node_modules",
    "packages",
    "pkg",
    "scripts",
    "src",
    "target",
    "test",
    "tests",
    "tools",
    "vendor",
];

/// Generated or tool-owned first segments: never stat'ed by the
/// missing-file guard.
pub const GENERATED_DIRS: &[&str] = &["target", "node_modules", "dist", "build", ".git"];

/// Tools whose first argument is a subcommand, recognised outside
/// backticks too (they are not English words).
const TOOLS: &[&str] = &[
    "brew",
    "bun",
    "bunx",
    "cargo",
    "deno",
    "docker",
    "gh",
    "git",
    "kubectl",
    "npm",
    "npx",
    "pip",
    "pnpm",
    "poetry",
    "rustup",
    "sqlite3",
    "systemctl",
    "tauri",
    "uv",
    "yarn",
];

/// git subcommands recognised outside backticks.
const GIT_SUBCOMMANDS: &[&str] = &[
    "add",
    "bisect",
    "blame",
    "branch",
    "checkout",
    "cherry-pick",
    "clean",
    "clone",
    "commit",
    "diff",
    "fetch",
    "gc",
    "init",
    "lfs",
    "log",
    "merge",
    "mv",
    "pull",
    "push",
    "rebase",
    "reflog",
    "remote",
    "reset",
    "restore",
    "revert",
    "rm",
    "show",
    "stash",
    "status",
    "submodule",
    "switch",
    "tag",
    "worktree",
];

/// Tools recognised only inside backticks or after `$ `.
const CODE_TOOLS: &[&str] = &[
    "bash", "biome", "curl", "go", "just", "kill", "killall", "make", "node", "nohup", "pkill",
    "python", "python3", "rsync", "scp", "setsid", "sh", "ssh", "tsc", "vitest", "wsl",
];

/// Camel-case words that are product names, not code symbols.
const NOT_SYMBOLS: &[&str] = &[
    "chatgpt",
    "claudecode",
    "cloudflare",
    "deepseek",
    "devtools",
    "github",
    "gitlab",
    "iphone",
    "ipados",
    "javascript",
    "linkedin",
    "macos",
    "mysql",
    "nodejs",
    "oauth",
    "openai",
    "opencode",
    "postgresql",
    "powershell",
    "sqlite",
    "typescript",
    "vscode",
    "webkit",
    "websocket",
    "websockets",
    "webview",
    "youtube",
];

/// errno names recognised as error codes.
const ERRNO: &[&str] = &[
    "EACCES",
    "EADDRINUSE",
    "EADDRNOTAVAIL",
    "EAGAIN",
    "EBADF",
    "EBUSY",
    "ECONNABORTED",
    "ECONNREFUSED",
    "ECONNRESET",
    "EEXIST",
    "EHOSTUNREACH",
    "EINTR",
    "EINVAL",
    "EIO",
    "EISDIR",
    "EMFILE",
    "ENETUNREACH",
    "ENOENT",
    "ENOMEM",
    "ENOSPC",
    "ENOTDIR",
    "ENOTEMPTY",
    "EPERM",
    "EPIPE",
    "ETIMEDOUT",
    "EXDEV",
];

/// Words that make a quoted phrase an error message.
const ERROR_CUES: &[&str] = &[
    "aborted",
    "cannot",
    "can't",
    "denied",
    "error",
    "exception",
    "failed",
    "failure",
    "fatal",
    "invalid",
    "locked",
    "missing",
    "mismatched",
    "panicked",
    "refused",
    "timed",
    "timeout",
    "unable",
    "undefined",
    "unexpected",
    "unhandled",
    "unknown",
    "unresolved",
    "unsupported",
];

/// Error phrases recognised anywhere, quoted or not.
const ERROR_PHRASES: &[&str] = &[
    "address already in use",
    "already borrowed",
    "borrow of moved value",
    "broken pipe",
    "cannot find module",
    "certificate verify failed",
    "command not found",
    "connection refused",
    "connection reset by peer",
    "deadlock detected",
    "does not live long enough",
    "is not a function",
    "is not defined",
    "mismatched types",
    "module not found",
    "no such file or directory",
    "not a git repository",
    "operation timed out",
    "out of memory",
    "permission denied",
    "segmentation fault",
    "stack overflow",
    "too many open files",
    "type annotations needed",
    "unresolved import",
    "use of moved value",
];

struct Collector {
    seen: HashSet<(AnchorKind, String)>,
    anchors: Vec<Anchor>,
}

impl Collector {
    fn push(&mut self, kind: AnchorKind, value: &str) {
        let value = value.trim();
        if value.is_empty() || value.chars().count() > 200 || self.anchors.len() >= MAX_ANCHORS {
            return;
        }
        if self.seen.insert((kind, value.to_lowercase())) {
            self.anchors.push(Anchor {
                kind,
                value: value.to_owned(),
            });
        }
    }
}

/// Every anchor in `text`, in order of appearance, without duplicates
/// (compared lowercase), at most [`MAX_ANCHORS`].
pub fn extract(text: &str) -> Vec<Anchor> {
    let mut out = Collector {
        seen: HashSet::new(),
        anchors: Vec::new(),
    };
    let mut prose = String::with_capacity(text.len());
    for (index, piece) in code_split(text).into_iter().enumerate() {
        if index % 2 == 1 {
            code_span(piece, &mut out);
            prose.push(' ');
        } else {
            prose.push_str(piece);
        }
    }
    for line in prose.lines() {
        let line = line.trim_start();
        if let Some(command) = line.strip_prefix("$ ") {
            command_anchor(command, true, &mut out);
        }
        error_line(line, &mut out);
    }
    quoted(&prose, &mut out);
    phrases(&prose, &mut out);
    let words: Vec<&str> = prose.split_whitespace().collect();
    for (index, raw) in words.iter().enumerate() {
        let word = raw.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '"'
                    | '\''
                    | ','
                    | ';'
                    | '<'
                    | '>'
                    | '“'
                    | '”'
                    | '‘'
                    | '’'
            )
        });
        if word.starts_with("http://") || word.starts_with("https://") {
            out.push(AnchorKind::Url, trim_url(word));
            continue;
        }
        if TOOLS.contains(&word) {
            let end = (index + 3).min(words.len());
            command_anchor(&words[index..end].join(" "), false, &mut out);
        }
        token(raw, &mut out);
    }
    out.anchors
}

/// Splits on single backticks: odd pieces are inline code. Fenced blocks
/// (```) are code too.
fn code_split(text: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = text;
    loop {
        let Some(open) = rest.find('`') else {
            pieces.push(rest);
            break;
        };
        let fence = rest[open..].starts_with("```");
        let marker = if fence { "```" } else { "`" };
        let after = &rest[open + marker.len()..];
        let Some(close) = after.find(marker) else {
            pieces.push(rest);
            break;
        };
        pieces.push(&rest[..open]);
        let inner = &after[..close];
        // A fence's first line names its language.
        let inner = if fence {
            inner.split_once('\n').map_or("", |(_, body)| body)
        } else {
            inner
        };
        pieces.push(inner);
        rest = &after[close + marker.len()..];
    }
    pieces
}

/// Inline code: a command, or a path, symbol or error.
fn code_span(code: &str, out: &mut Collector) {
    for line in code.lines() {
        let line = line.trim().trim_start_matches("$ ");
        if line.is_empty() {
            continue;
        }
        let first = line.split_whitespace().next().unwrap_or_default();
        if TOOLS.contains(&first) || CODE_TOOLS.contains(&first) {
            command_anchor(line, true, out);
            continue;
        }
        if line.split_whitespace().count() == 1 {
            token(line, out);
            // `retrieve()`: a call names a function even when it is one word.
            if let Some(name) = line.strip_suffix("()")
                && is_plain_name(name)
            {
                out.push(AnchorKind::Symbol, name);
            }
        } else {
            error_line(line, out);
            if has_error_cue(line) {
                out.push(AnchorKind::Error, &normalise_phrase(line));
            }
            for word in line.split_whitespace() {
                token(word, out);
            }
        }
    }
}

/// `tool subcommand`: `cargo test -p x` → `cargo test`; `pnpm run build`
/// → `pnpm run build`. `strict` is false for an unquoted tool word, whose
/// subcommand must then be a plain lowercase word.
fn command_anchor(line: &str, strict: bool, out: &mut Collector) {
    let mut words = line
        .split_whitespace()
        .map(|word| word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '`']));
    let Some(tool) = words.next() else {
        return;
    };
    let is_sub = |word: &str| {
        word.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && word.chars().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | ':' | '_')
            })
    };
    let mut value = tool.to_owned();
    match words.next() {
        Some(sub) if !strict && tool == "git" && !GIT_SUBCOMMANDS.contains(&sub) => return,
        Some(sub) if is_sub(sub) => {
            value.push(' ');
            value.push_str(sub);
            if matches!(sub, "run" | "exec" | "x" | "dlx")
                && let Some(script) = words.next().filter(|word| is_sub(word))
            {
                value.push(' ');
                value.push_str(script);
            }
        }
        Some(_) if !strict => return,
        None if !strict => return,
        _ => {}
    }
    out.push(AnchorKind::Command, &value);
}

/// One whitespace-free word: a URL, path, symbol or error code.
fn token(word: &str, out: &mut Collector) {
    let unwrapped = word.trim_matches(|c: char| matches!(c, ',' | ';' | '.' | ':' | '(' | ')'));
    if let Some(code) = unwrapped
        .strip_prefix("error[")
        .and_then(|rest| rest.strip_suffix(']'))
    {
        if is_error_code(code) {
            out.push(AnchorKind::Error, code);
        }
        return;
    }
    let word = word.trim_matches(|c: char| {
        matches!(
            c,
            '(' | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '"'
                | '\''
                | ','
                | ';'
                | '<'
                | '>'
                | '“'
                | '”'
                | '‘'
                | '’'
        )
    });
    let word = word.trim_end_matches(['.', ':', '!', '?']);
    if word.is_empty() {
        return;
    }
    if word.starts_with("http://") || word.starts_with("https://") {
        out.push(AnchorKind::Url, trim_url(word));
        return;
    }
    if let Some(path) = as_path(word) {
        out.push(AnchorKind::Path, &path);
        return;
    }
    if is_error_code(word) {
        out.push(AnchorKind::Error, word);
        return;
    }
    let bare = word.trim_end_matches("()");
    if is_symbol(bare) {
        out.push(AnchorKind::Symbol, bare);
        // `MemoryStore::begin_write` also names `MemoryStore` and
        // `begin_write`, so a prompt naming either finds it.
        if bare.contains("::") {
            for part in bare.split("::").filter(|part| is_symbol(part)) {
                out.push(AnchorKind::Symbol, part);
            }
        }
    }
}

fn trim_url(word: &str) -> &str {
    word.trim_end_matches(['.', ',', ';', ':', ')', '!', '?', ']', '/'])
}

/// Strips `:12`, `:12:5`, `#L10` and `#L10-L20` from a path.
fn strip_location(word: &str) -> &str {
    let mut word = word;
    if let Some(at) = word.find("#L") {
        word = &word[..at];
    }
    loop {
        match word.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) => {
                word = head;
            }
            _ => break,
        }
    }
    word.trim_end_matches(':')
}

fn is_path_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(
            c,
            '.' | '_'
                | '-'
                | '/'
                | '\\'
                | '~'
                | '@'
                | '+'
                | ':'
                | '*'
                | '?'
                | '['
                | ']'
                | '{'
                | '}'
        )
}

/// `word` as a path, when it is one.
fn as_path(word: &str) -> Option<String> {
    let word = strip_location(word);
    let word = word.strip_prefix("./").unwrap_or(word);
    if word.is_empty() || !word.chars().all(is_path_char) || word.contains("::") {
        return None;
    }
    let has_extension = |segment: &str| {
        segment.rsplit_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty() && EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
        })
    };
    let normal = word.replace('\\', "/");
    let segments: Vec<&str> = normal
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if normal.contains('/') {
        if segments.is_empty() {
            return None;
        }
        let rooted = normal.starts_with('/')
            || normal.starts_with("~/")
            || normal.starts_with("../")
            || is_drive(&normal);
        let last = segments.last().copied().unwrap_or_default();
        let known_root = TOP_LEVEL_DIRS.contains(&segments[0]);
        if rooted && segments.len() >= 2
            || known_root
            || has_extension(last)
            || segments.len() >= 3
                && segments
                    .iter()
                    .all(|segment| segment.chars().any(char::is_alphabetic))
        {
            return Some(word.trim_end_matches('/').to_owned());
        }
        return None;
    }
    // A bare file name: `store.rs`, `Cargo.toml`, `.env` is too vague.
    if has_extension(word) && word.chars().next().is_some_and(char::is_alphanumeric) {
        return Some(word.to_owned());
    }
    None
}

fn is_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/'
}

/// A code identifier: camelCase, PascalCase with two humps, snake_case,
/// `a::b`.
fn is_symbol(word: &str) -> bool {
    let length = word.chars().count();
    if !(4..=80).contains(&length)
        || !word
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_')
    {
        return false;
    }
    if word.contains("::") {
        return word
            .split("::")
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_'));
    }
    if !word.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return false;
    }
    if NOT_SYMBOLS.contains(&word.to_lowercase().as_str()) {
        return false;
    }
    let inner_underscore = word.trim_matches('_').contains('_');
    if inner_underscore {
        return word.chars().any(char::is_alphabetic);
    }
    let humps = crate::tokens::camel_parts(word);
    let has_lower = word.chars().any(char::is_lowercase);
    let starts_lower = word.chars().next().is_some_and(char::is_lowercase);
    has_lower
        && (humps.len() >= 3
            || humps.len() == 2
                && (starts_lower || humps[1].chars().count() >= 2 && humps[0].chars().count() >= 2))
}

/// A single lowercase name inside backticks, followed by `()`.
fn is_plain_name(word: &str) -> bool {
    word.chars().count() >= 3
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// `E0502`, errno names, and `SQLITE_BUSY`-style codes naming a failure.
fn is_error_code(word: &str) -> bool {
    let bytes = word.as_bytes();
    if bytes.len() == 5 && bytes[0] == b'E' && bytes[1..].iter().all(u8::is_ascii_digit) {
        return true;
    }
    if ERRNO.contains(&word) {
        return true;
    }
    let screaming = word.contains('_')
        && word
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && word.chars().any(|c| c.is_ascii_uppercase());
    screaming
        && word.split('_').any(|part| {
            matches!(
                part,
                "BUSY"
                    | "LOCKED"
                    | "ERR"
                    | "ERROR"
                    | "FAILED"
                    | "FAILURE"
                    | "TIMEOUT"
                    | "DENIED"
                    | "REFUSED"
                    | "INVALID"
                    | "CORRUPT"
                    | "CONSTRAINT"
                    | "MISUSE"
                    | "NOTFOUND"
                    | "ABORT"
                    | "FULL"
                    | "CANTOPEN"
                    | "PROTOCOL"
                    | "MISMATCH"
            )
        })
}

fn has_error_cue(text: &str) -> bool {
    let lowered = text.to_lowercase();
    lowered
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .any(|word| ERROR_CUES.contains(&word))
}

/// Lowercase, single-spaced, without wrapping punctuation.
fn normalise_phrase(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// `error: …`, `fatal: …`, `panicked at …`: the message, up to 12 words.
fn error_line(line: &str, out: &mut Collector) {
    let lowered = line.to_lowercase();
    for marker in ["error: ", "fatal: ", "panicked at "] {
        if let Some(at) = lowered.find(marker) {
            let message: Vec<&str> = lowered[at + marker.len()..]
                .split(['.', ';', '\n'])
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .take(12)
                .collect();
            if message.len() >= 2 {
                out.push(AnchorKind::Error, &normalise_phrase(&message.join(" ")));
            }
        }
    }
}

/// Quoted phrases of 2 to 12 words that read as an error message.
fn quoted(text: &str, out: &mut Collector) {
    for (open, close) in [('"', '"'), ('“', '”')] {
        let mut rest = text;
        while let Some(start) = rest.find(open) {
            let after = &rest[start + open.len_utf8()..];
            let Some(end) = after.find(close) else {
                break;
            };
            let inner = &after[..end];
            let count = inner.split_whitespace().count();
            if (2..=12).contains(&count) && !inner.contains('\n') && has_error_cue(inner) {
                out.push(AnchorKind::Error, &normalise_phrase(inner));
            }
            rest = &after[end + close.len_utf8()..];
        }
    }
}

/// The fixed error phrases, and `<word> is locked`.
fn phrases(text: &str, out: &mut Collector) {
    let lowered = normalise_phrase(&text.replace(
        |c: char| !(c.is_alphanumeric() || c == ' ' || c == '\'' || c == '\n'),
        " ",
    ));
    let padded = format!(
        " {} ",
        lowered.split_whitespace().collect::<Vec<_>>().join(" ")
    );
    for phrase in ERROR_PHRASES {
        if padded.contains(&format!(" {phrase} ")) {
            out.push(AnchorKind::Error, phrase);
        }
    }
    let words: Vec<&str> = padded.split_whitespace().collect();
    for window in words.windows(3) {
        if window[1] == "is" && window[2] == "locked" && !crate::tokens::is_stop_word(window[0]) {
            out.push(AnchorKind::Error, &window.join(" "));
        }
    }
}

/// Whether a path anchor may be checked under the workspace root: relative
/// (no leading `/`, `~` or drive letter), no `..`, no glob characters,
/// containing a directory (a bare file name could live anywhere), and not
/// under a generated directory.
pub fn is_repo_relative(path: &str) -> bool {
    let path = path.strip_prefix("./").unwrap_or(path);
    if path.is_empty()
        || path.starts_with(['/', '\\', '~'])
        || is_drive(&path.replace('\\', "/"))
        || path.contains(['*', '?', '[', ']', '{', '}'])
        || path.contains("://")
    {
        return false;
    }
    let normal = path.replace('\\', "/");
    let segments: Vec<&str> = normal
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    segments.len() >= 2 && !segments.contains(&"..") && !GENERATED_DIRS.contains(&segments[0])
}

/// The Jaccard similarity of two anchor sets, compared lowercase; 0 when
/// both are empty.
pub fn jaccard(a: &[Anchor], b: &[Anchor]) -> f64 {
    let set = |anchors: &[Anchor]| -> HashSet<(AnchorKind, String)> {
        anchors
            .iter()
            .map(|anchor| (anchor.kind, anchor.value_lc()))
            .collect()
    };
    let (a, b) = (set(a), set(b));
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    a.intersection(&b).count() as f64 / a.union(&b).count() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(text: &str, kind: AnchorKind) -> Vec<String> {
        extract(text)
            .into_iter()
            .filter(|anchor| anchor.kind == kind)
            .map(|anchor| anchor.value)
            .collect()
    }

    #[test]
    fn paths_keep_their_shape_and_lose_line_suffixes() {
        assert_eq!(
            of(
                "See crates/rein-memory/src/store.rs:1295 and apps/ui/src/App.tsx#L10-L20, also store.rs.",
                AnchorKind::Path
            ),
            vec![
                "crates/rein-memory/src/store.rs",
                "apps/ui/src/App.tsx",
                "store.rs"
            ]
        );
        assert_eq!(
            of(
                "keys in ~/.rein-release-secrets/keys.json",
                AnchorKind::Path
            ),
            vec!["~/.rein-release-secrets/keys.json"]
        );
        assert!(of("and/or, I/O, w/o, TCP/IP", AnchorKind::Path).is_empty());
        assert_eq!(
            of("apps/ui is the client", AnchorKind::Path),
            vec!["apps/ui"]
        );
    }

    #[test]
    fn symbols_are_code_identifiers_not_product_names() {
        assert_eq!(
            of(
                "MemoryStore calls begin_write via rein_memory::store and parseJson(); GitHub and macOS are not symbols",
                AnchorKind::Symbol
            ),
            vec![
                "MemoryStore",
                "begin_write",
                "rein_memory::store",
                "rein_memory",
                "parseJson"
            ]
        );
        assert!(of("Plain English Words Here", AnchorKind::Symbol).is_empty());
    }

    #[test]
    fn commands_come_from_code_and_unambiguous_tools() {
        assert_eq!(
            of(
                "Run `cargo test -p rein-memory` then `make check`, or pnpm run build. Make sure git rebase works.",
                AnchorKind::Command
            ),
            vec!["cargo test", "make check", "pnpm run build", "git rebase"]
        );
        assert!(of("make sure it works", AnchorKind::Command).is_empty());
        assert_eq!(of("$ pkill -f server", AnchorKind::Command), vec!["pkill"]);
    }

    #[test]
    fn errors_are_codes_quoted_messages_and_known_phrases() {
        assert_eq!(
            of(
                "\"database is locked\" despite busy_timeout; error[E0502] and SQLITE_BUSY, ENOENT",
                AnchorKind::Error
            ),
            vec!["database is locked", "E0502", "SQLITE_BUSY", "ENOENT"]
        );
        assert_eq!(
            of("database is locked", AnchorKind::Error),
            vec!["database is locked"]
        );
        assert_eq!(
            of(
                "Error: connection refused by the relay. Retry later",
                AnchorKind::Error
            ),
            vec!["connection refused by the relay", "connection refused"]
        );
        assert!(of("\"Saved to memory\" row", AnchorKind::Error).is_empty());
        assert!(of("SCREAMING_CASE_CONSTANT", AnchorKind::Error).is_empty());
    }

    #[test]
    fn urls_are_trimmed() {
        assert_eq!(
            of(
                "docs at https://sqlite.org/fts5.html. Thanks",
                AnchorKind::Url
            ),
            vec!["https://sqlite.org/fts5.html"]
        );
    }

    #[test]
    fn only_repo_relative_paths_with_a_directory_are_checked() {
        assert!(is_repo_relative("crates/rein-memory/src/store.rs"));
        assert!(is_repo_relative("./apps/ui/package.json"));
        for path in [
            "/etc/hosts",
            "~/.rein-release-secrets/keys.json",
            "C:/Users/x/a.rs",
            "../other/repo.rs",
            "src/**/*.rs",
            "target/debug/reind",
            "node_modules/x/index.js",
            "store.rs",
            "https://a.b/c",
        ] {
            assert!(!is_repo_relative(path), "{path}");
        }
    }

    #[test]
    fn jaccard_compares_lowercase_sets() {
        let a = extract("crates/x/src/a.rs and MemoryStore");
        let b = extract("CRATES/X/SRC/A.RS");
        assert!((jaccard(&a, &b) - 0.5).abs() < 1e-9);
        assert_eq!(jaccard(&[], &[]), 0.0);
    }
}
