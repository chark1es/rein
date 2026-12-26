//! Names for the branches rein makes (ADR-280).
//!
//! A generated name is a prefix and a short slug of the first prompt. The
//! prefix is the fixed one from Settings, or (semantic) the kind of work the
//! prompt asks for: `fix/login-loop`. Both are worked out here, on this
//! computer, with no model.
//!
//! Only when the person wrote naming instructions does a model name the
//! branch: the one they picked for commit messages, asked once before the
//! checkout is made. Its answer is data. It is reduced to the characters a
//! branch may hold, still gets a free suffix, and anything unusable (or no
//! answer in time) falls back to the name worked out here.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rein_protocol::{
    BranchNaming, BranchPrefixStyle, HarnessKind, MAX_BRANCH_INSTRUCTIONS, WorktreeRequest,
    WorktreeSettings,
};

use super::create::{branch_prefix, is_valid_branch_name, prompt_slug};
use crate::text_generation::TextGeneration;

/// The longest name taken from a model, in characters, before any suffix.
const MAX_NAME_CHARS: usize = 60;
/// A longer answer is a model that ignored the question.
const REJECT_CHARS: usize = 240;
/// How many starts' names are remembered at once.
const KEEP_NAMES: usize = 16;
/// How many words of the prompt say what kind of work it is.
const WORDS_READ: usize = 40;

/// Trims and checks naming settings before they are saved.
pub(super) fn normalize(naming: &mut BranchNaming) -> Result<(), String> {
    let text = naming.instructions.take().unwrap_or_default();
    let text = text.trim();
    if text.chars().count() > MAX_BRANCH_INSTRUCTIONS {
        return Err(format!(
            "the branch naming instructions are longer than {MAX_BRANCH_INSTRUCTIONS} characters"
        ));
    }
    naming.instructions = (!text.is_empty()).then(|| text.to_owned());
    Ok(())
}

fn semantic(settings: &WorktreeSettings) -> bool {
    settings
        .naming
        .as_ref()
        .is_some_and(|naming| naming.style == BranchPrefixStyle::Semantic)
}

fn instructions(settings: &WorktreeSettings) -> Option<&str> {
    settings
        .naming
        .as_ref()
        .and_then(|naming| naming.instructions.as_deref())
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// The prefix of a name generated for `prompt`, with its slash.
pub(super) fn prefix(settings: &WorktreeSettings, prompt: &str) -> String {
    if semantic(settings) {
        format!("{}/", semantic_type(prompt))
    } else {
        branch_prefix(&settings.branch_prefix)
    }
}

/// The name to try first for `prompt`. `suggested` is a model's cleaned-up
/// answer ([`Names::get`]).
pub(super) fn base_name(
    settings: &WorktreeSettings,
    prompt: &str,
    suggested: Option<&str>,
) -> String {
    let prefix = prefix(settings, prompt);
    if let Some(suggested) = suggested {
        // The person's rules may name kinds of their own (`bugfix/…`), so a
        // semantic answer that has a prefix keeps it. The fixed prefix is
        // rein's to add, and is not added twice.
        let name = if semantic(settings) && suggested.contains('/') {
            suggested.to_owned()
        } else {
            let rest = suggested.strip_prefix(prefix.as_str()).unwrap_or(suggested);
            format!("{prefix}{rest}")
        };
        if is_valid_branch_name(&name) {
            return name;
        }
    }
    let slug = prompt_slug(prompt);
    // `fix: the login loop` already says its kind once.
    let slug = if semantic(settings) {
        prefix
            .strip_suffix('/')
            .and_then(|kind| slug.strip_prefix(kind))
            .and_then(|rest| rest.strip_prefix('-'))
            .filter(|rest| !rest.is_empty())
            .unwrap_or(&slug)
    } else {
        slug.as_str()
    };
    format!("{prefix}{slug}")
}

/// Words that say what a request is about, by the type they mean.
const KEYWORDS: &[(&str, &[&str])] = &[
    (
        "fix",
        &[
            "fix",
            "fixes",
            "fixing",
            "bug",
            "bugs",
            "bugfix",
            "hotfix",
            "broken",
            "crash",
            "crashes",
            "crashing",
            "error",
            "errors",
            "fails",
            "failing",
            "failure",
            "regression",
            "repair",
            "wrong",
            "leak",
        ],
    ),
    (
        "docs",
        &["docs", "doc", "documentation", "document", "readme"],
    ),
    (
        "refactor",
        &[
            "refactor",
            "refactoring",
            "restructure",
            "simplify",
            "rename",
            "cleanup",
            "extract",
            "reorganize",
            "reorganise",
            "deduplicate",
        ],
    ),
    (
        "perf",
        &[
            "perf",
            "performance",
            "optimize",
            "optimise",
            "faster",
            "slow",
            "speed",
            "latency",
        ],
    ),
    (
        "test",
        &["test", "tests", "testing", "coverage", "flaky", "e2e"],
    ),
    (
        "build",
        &["ci", "pipeline", "docker", "dockerfile", "packaging"],
    ),
    (
        "chore",
        &[
            "chore",
            "bump",
            "upgrade",
            "deps",
            "dependency",
            "dependencies",
            "lint",
        ],
    ),
];

/// Verbs that ask for something new.
const NEW_WORK: &[&str] = &[
    "add",
    "implement",
    "create",
    "build",
    "introduce",
    "support",
    "allow",
    "enable",
    "write",
    "make",
    "feat",
    "feature",
];

/// What kind of work `prompt` asks for, one of
/// [`rein_protocol::SEMANTIC_BRANCH_TYPES`]; `feat` when it does not say.
///
/// A Conventional Commits opening (`fix(auth): …`) is taken at its word.
/// Otherwise the first telling word decides. After a verb for new work only
/// what is being made counts: "add tests" is `test`, but "add error
/// handling" is `feat`.
pub(super) fn semantic_type(prompt: &str) -> &'static str {
    let prompt = prompt.trim_start();
    if let Some((head, _)) = prompt.split_once(':') {
        let kind = head.split('(').next().unwrap_or(head).trim_end_matches('!');
        if let Some(kind) = rein_protocol::SEMANTIC_BRANCH_TYPES
            .into_iter()
            .find(|known| known.eq_ignore_ascii_case(kind.trim()))
        {
            return kind;
        }
    }
    let words: Vec<String> = prompt
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(WORDS_READ)
        .map(str::to_lowercase)
        .collect();
    let kind_of = |word: &String| {
        KEYWORDS
            .iter()
            .find(|(_, keywords)| keywords.contains(&word.as_str()))
            .map(|(kind, _)| *kind)
    };
    for (index, word) in words.iter().enumerate() {
        if NEW_WORK.contains(&word.as_str()) {
            return words[index + 1..]
                .iter()
                .take(3)
                .filter_map(kind_of)
                .find(|kind| matches!(*kind, "test" | "docs" | "build"))
                .unwrap_or("feat");
        }
        if let Some(kind) = kind_of(word) {
            return kind;
        }
    }
    "feat"
}

/// Reduces a model's answer to a usable name, or `None`.
fn clean(answer: &str) -> Option<String> {
    let line = answer
        .lines()
        .map(|line| line.trim().trim_matches(['`', '"', '\'']))
        .find(|line| !line.is_empty())?;
    if line.chars().count() > REJECT_CHARS {
        return None;
    }
    let mut name = String::new();
    for part in line.split('/') {
        let mut cleaned = String::new();
        for c in part.chars() {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.') {
                cleaned.push(c);
            } else if !cleaned.ends_with('-') {
                cleaned.push('-');
            }
        }
        let cleaned = cleaned.trim_matches(['-', '.']);
        if cleaned.is_empty() {
            continue;
        }
        if !name.is_empty() {
            name.push('/');
        }
        name.push_str(cleaned);
    }
    let name: String = name.chars().take(MAX_NAME_CHARS).collect();
    let name = name.trim_end_matches(['-', '.', '/', '_']);
    is_valid_branch_name(name).then(|| name.to_owned())
}

/// Names a model gave to starts under way, by first prompt.
///
/// The name is asked for once per start and used by each checkout the start
/// makes, so a thread in several repositories has one branch name.
#[derive(Clone, Default)]
pub(super) struct Names(Arc<Mutex<VecDeque<(String, String)>>>);

impl Names {
    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<(String, String)>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Asks the model for a name when the settings hold instructions and
    /// `request` leaves the name to rein. Never fails: without an answer the
    /// create uses the name worked out here.
    pub(super) async fn prepare(
        &self,
        settings: &WorktreeSettings,
        service: &dyn TextGeneration,
        request: &WorktreeRequest,
        prompt: &str,
        harness: HarnessKind,
    ) {
        let prompt = prompt.trim();
        self.lock().retain(|(known, _)| known != prompt);
        let named = request.branch().is_some_and(|name| !name.trim().is_empty());
        let Some(instructions) = instructions(settings).filter(|_| !named && !prompt.is_empty())
        else {
            return;
        };
        let answer = service
            .branch_name(harness, prompt, semantic(settings), instructions)
            .await;
        let name = match answer {
            Ok(answer) => clean(&answer),
            Err(error) => {
                tracing::info!(%error, "no model named the branch; using the first prompt");
                return;
            }
        };
        let Some(name) = name else {
            tracing::info!("the model's branch name is not usable; using the first prompt");
            return;
        };
        let mut names = self.lock();
        names.push_back((prompt.to_owned(), name));
        while names.len() > KEEP_NAMES {
            names.pop_front();
        }
    }

    /// The prepared name for `prompt`, while the instructions still stand.
    pub(super) fn get(&self, settings: &WorktreeSettings, prompt: &str) -> Option<String> {
        instructions(settings)?;
        let prompt = prompt.trim();
        self.lock()
            .iter()
            .find(|(known, _)| known == prompt)
            .map(|(_, name)| name.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_generation::TextGenerationError;

    fn settings(style: BranchPrefixStyle, instructions: Option<&str>) -> WorktreeSettings {
        WorktreeSettings {
            naming: Some(BranchNaming {
                style,
                instructions: instructions.map(str::to_owned),
            }),
            ..WorktreeSettings::default()
        }
    }

    #[test]
    fn the_kind_of_work_comes_from_the_prompt() {
        for (prompt, kind) in [
            ("Fix the login loop", "fix"),
            ("The app crashes when I open settings", "fix"),
            ("Add dark mode", "feat"),
            ("Add error handling to the uploader", "feat"),
            ("Add tests for the parser", "test"),
            ("Write docs for the CLI", "docs"),
            ("Refactor the session store", "refactor"),
            ("Startup is slow, look into it", "perf"),
            ("bump tokio to 1.50", "chore"),
            ("docs(readme): say how to install", "docs"),
            ("feat!: drop the old API", "feat"),
            ("ログインを直して", "feat"),
            ("", "feat"),
        ] {
            assert_eq!(semantic_type(prompt), kind, "{prompt:?}");
            assert!(rein_protocol::SEMANTIC_BRANCH_TYPES.contains(&kind));
        }
    }

    #[test]
    fn a_semantic_prefix_replaces_the_fixed_one() {
        let fixed = WorktreeSettings::default();
        assert_eq!(
            base_name(&fixed, "Fix the login loop", None),
            "rein/fix-the-login-loop"
        );
        let semantic = settings(BranchPrefixStyle::Semantic, None);
        assert_eq!(
            base_name(&semantic, "Fix the login loop", None),
            "fix/the-login-loop"
        );
        assert_eq!(
            base_name(&semantic, "Dark mode please", None),
            "feat/dark-mode-please"
        );
        assert_eq!(base_name(&semantic, "fix", None), "fix/fix");
    }

    #[test]
    fn a_model_name_gets_the_prefix_once() {
        let fixed = settings(BranchPrefixStyle::Fixed, Some("ticket first"));
        for answer in ["ABC-12-login", "rein/ABC-12-login"] {
            assert_eq!(base_name(&fixed, "x", Some(answer)), "rein/ABC-12-login");
        }
        let semantic = settings(BranchPrefixStyle::Semantic, Some("use bugfix/"));
        assert_eq!(
            base_name(&semantic, "Fix it", Some("bugfix/login")),
            "bugfix/login"
        );
        assert_eq!(base_name(&semantic, "Fix it", Some("login")), "fix/login");
    }

    #[test]
    fn a_model_answer_is_reduced_to_a_branch_name() {
        for (answer, name) in [
            ("`fix/login loop`\n\nBecause…", Some("fix/login-loop")),
            ("  \"ABC-12_login\" ", Some("ABC-12_login")),
            ("../../etc/passwd", Some("etc/passwd")),
            ("--force", Some("force")),
            ("a; rm -rf $HOME", Some("a-rm-rf-HOME")),
            ("fix//x..y", None),
            ("", None),
            ("…", None),
        ] {
            assert_eq!(clean(answer).as_deref(), name, "{answer:?}");
        }
        assert_eq!(clean(&"a".repeat(REJECT_CHARS + 1)), None);
        assert_eq!(
            clean(&"a".repeat(REJECT_CHARS)).map(|name| name.len()),
            Some(MAX_NAME_CHARS)
        );
    }

    #[test]
    fn long_instructions_are_refused_and_blank_ones_are_none() {
        let mut naming = BranchNaming {
            instructions: Some("  \n ".into()),
            ..BranchNaming::default()
        };
        normalize(&mut naming).expect("blank");
        assert_eq!(naming.instructions, None);
        naming.instructions = Some("x".repeat(MAX_BRANCH_INSTRUCTIONS + 1));
        assert!(normalize(&mut naming).is_err());
    }

    struct Model(Result<&'static str, ()>);

    #[async_trait::async_trait]
    impl TextGeneration for Model {
        async fn thread_title(
            &self,
            _first_prompt: &str,
            _workspace: &str,
            _harness: HarnessKind,
        ) -> Result<String, TextGenerationError> {
            Err(TextGenerationError::Disabled)
        }

        async fn branch_name(
            &self,
            _harness: HarnessKind,
            _first_prompt: &str,
            _semantic: bool,
            _instructions: &str,
        ) -> Result<String, TextGenerationError> {
            self.0
                .map(str::to_owned)
                .map_err(|()| TextGenerationError::Timeout)
        }
    }

    #[tokio::test]
    async fn a_model_is_asked_only_with_instructions_and_for_a_name_rein_makes() {
        let names = Names::default();
        let generated = WorktreeRequest::Generated(true);
        let model = Model(Ok("ABC-12-login"));
        let with = settings(BranchPrefixStyle::Fixed, Some("ticket first"));
        let ask = |settings: WorktreeSettings, request: WorktreeRequest, model: Model| {
            let names = names.clone();
            async move {
                names
                    .prepare(
                        &settings,
                        &model,
                        &request,
                        " Fix ABC-12 ",
                        HarnessKind::ClaudeCode,
                    )
                    .await;
                names.get(&settings, "Fix ABC-12")
            }
        };
        assert_eq!(
            ask(
                WorktreeSettings::default(),
                generated.clone(),
                Model(Ok("x"))
            )
            .await,
            None
        );
        assert_eq!(
            ask(
                with.clone(),
                WorktreeRequest::Named("mine".into()),
                Model(Ok("x"))
            )
            .await,
            None
        );
        assert_eq!(
            ask(with.clone(), generated.clone(), model).await.as_deref(),
            Some("ABC-12-login")
        );
        // Turned off since: the remembered name is not used.
        assert_eq!(names.get(&WorktreeSettings::default(), "Fix ABC-12"), None);
        // A failed ask forgets the earlier answer.
        assert_eq!(ask(with, generated, Model(Err(()))).await, None);
    }
}
