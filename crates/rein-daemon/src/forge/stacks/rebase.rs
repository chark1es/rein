//! Rebases a stack of branches and publishes them together.
//!
//! Nothing here touches a checkout: commits are replayed with `merge-tree`,
//! which merges in the object store alone, so no index, worktree or local
//! branch changes and no agent is disturbed. The only visible write is one
//! push. It is atomic, and it carries for every branch the commit the forge
//! must still have (`--force-with-lease`), so it either moves all of them from
//! exactly what the person saw, or none. Git then notes the new commits in the
//! checkout's remote-tracking branches, as after any push; they are put back.
//! They say what this checkout has seen, and a later `--force-with-lease` from
//! it would otherwise overwrite a colleague's commit nobody here fetched.
//!
//! This is the one place rein forces a push (ADR-281).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use rein_forge::ForgeError;

use crate::forge::ForgeServiceError;
use crate::git_actions::{Deadline, GitActionError, redact_url_credentials};
use crate::worktrees::git;

/// Longest single local git step.
const STEP: Duration = Duration::from_secs(60);
/// Longest network step.
const NETWORK_STEP: Duration = Duration::from_secs(150);
/// Kept back from the push for reading the branches again after it.
const VERIFY_RESERVE: Duration = Duration::from_secs(30);
/// The most commits replayed in one restack.
const MAX_COMMITS: usize = 500;
/// The most conflicting files named in one message.
const NAMED_FILES: usize = 5;
/// How much of a git failure is quoted.
const DETAIL_CHARS: usize = 600;

type Result<T> = std::result::Result<T, ForgeServiceError>;

/// One branch to rebase.
#[derive(Clone, Debug)]
pub(super) struct Branch {
    /// Its pull request, for messages.
    pub number: u32,
    /// Its name on the remote.
    pub name: String,
    /// The full commit it must still end at.
    pub head: String,
    /// Index of the branch below it. `None` for the bottom one.
    pub parent: Option<usize>,
}

/// A restack to compute.
#[derive(Clone, Debug)]
pub(super) struct Plan {
    /// The branch the bottom one lands on.
    pub base: String,
    /// The branches, each after its parent.
    pub branches: Vec<Branch>,
    /// Commits whose changes `base` already has although the commits are not
    /// in it: heads of squashed pull requests.
    pub merged_heads: Vec<String>,
}

/// What the remote has for one branch after the push.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Published {
    /// Its new commit.
    Moved,
    /// It needed no new commit.
    Unchanged,
    /// Nobody knows, or it has a commit from someone else.
    Unknown,
}

/// A finished restack.
#[derive(Debug)]
pub(super) struct Restacked {
    /// The commit each branch was to end at, in the plan's order.
    pub heads: Vec<String>,
    /// What became of each branch, in the plan's order.
    pub published: Vec<Published>,
    /// Why some branches are [`Published::Unknown`].
    pub doubt: Option<String>,
}

/// Rebases and publishes `plan` through `remote` of the checkout at `dir`.
///
/// An error means no branch was changed.
pub(super) fn restack(
    dir: &Path,
    remote: &str,
    pin: &crate::git_actions::RemotePin,
    plan: &Plan,
    deadline: Deadline,
) -> Result<Restacked> {
    let _writer = crate::git_actions::Writer::claim(dir).map_err(refused)?;
    pin.verify(dir, remote).map_err(refused)?;
    let git = Git {
        dir,
        pin,
        remote,
        deadline,
    };
    let base = git.fetch(plan)?;
    let heads = git.rebase(plan, &base)?;
    git.publish(plan, heads)
}

struct Git<'a> {
    dir: &'a Path,
    remote: &'a str,
    pin: &'a crate::git_actions::RemotePin,
    deadline: Deadline,
}

/// The parts of a commit a replay reads.
struct Commit {
    /// Everything git stored.
    raw: Vec<u8>,
    tree: String,
    parent: String,
}

impl Git<'_> {
    fn limit(&self, cap: Duration) -> Result<Duration> {
        let limit = self.deadline.step(cap);
        if limit.is_zero() {
            return Err(refused("the restack took too long"));
        }
        Ok(limit)
    }

    fn text(&self, args: &[&str]) -> Result<String> {
        git::run_with_timeout(self.dir, args, self.limit(STEP)?).map_err(failed)
    }

    /// A question git answers with its exit status: 0 yes, 1 no.
    fn asks(&self, args: &[&str]) -> Result<bool> {
        let mut command = git::command_in(self.dir);
        command.args(args);
        let (status, _, stderr) =
            git::run_raw_command_with_input(&mut command, None, self.limit(STEP)?)
                .map_err(failed)?;
        match status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failed(git::failure_message(status, &stderr))),
        }
    }

    /// The commit each named branch ends at on the remote.
    fn remote_heads<'b>(
        &self,
        branches: impl Iterator<Item = &'b str>,
    ) -> Result<HashMap<String, String>> {
        let refs: Vec<String> = branches.map(full_ref).collect();
        let mut args = vec!["ls-remote", "--", self.remote];
        args.extend(refs.iter().map(String::as_str));
        let output = git::run_network_read(self.dir, &args, self.limit(NETWORK_STEP)?)
            .and_then(git::into_text)
            .map_err(failed)?;
        // A pattern also matches a longer ref that ends with it, so only the
        // refs that were asked for count.
        Ok(output
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(_, name)| refs.iter().any(|asked| asked == name))
            .map(|(sha, name)| {
                let name = name.strip_prefix("refs/heads/").unwrap_or(name);
                (name.to_owned(), sha.to_ascii_lowercase())
            })
            .collect())
    }

    /// Checks every branch against its pin, brings the commits in and returns
    /// the commit the stack lands on. No ref is written.
    fn fetch(&self, plan: &Plan) -> Result<String> {
        if self.text(&["rev-parse", "--is-shallow-repository"])? == "true" {
            return Err(refused(
                "this checkout is shallow, so the commits a rebase needs may be missing; run \
                 `git fetch --unshallow` in it first",
            ));
        }
        let names = || {
            std::iter::once(plan.base.as_str())
                .chain(plan.branches.iter().map(|branch| branch.name.as_str()))
        };
        let heads = self.remote_heads(names())?;
        let base = heads
            .get(&plan.base)
            .ok_or_else(|| refused(format!("{} has no branch {}", self.remote, plan.base)))?
            .clone();
        for branch in &plan.branches {
            let now = heads.get(&branch.name).map(String::as_str);
            if now != Some(branch.head.as_str()) {
                return Err(refused(format!(
                    "{} (#{}) now ends at {}, not {}; read the stack again",
                    branch.name,
                    branch.number,
                    now.unwrap_or("no commit"),
                    branch.head
                )));
            }
        }
        let refs: Vec<String> = names().map(full_ref).collect();
        let mut args = vec![
            "-c",
            "gc.auto=0",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-prune",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            // Without this the configured refspec still moves the
            // remote-tracking branches.
            "--refmap=",
            "--",
            self.remote,
        ];
        args.extend(refs.iter().map(String::as_str));
        git::run_network_read(self.dir, &args, self.limit(NETWORK_STEP)?)
            .and_then(git::into_text)
            .map_err(failed)?;
        for sha in std::iter::once(&base).chain(plan.branches.iter().map(|branch| &branch.head)) {
            self.text(&["cat-file", "-e", &format!("{sha}^{{commit}}")])?;
        }
        Ok(base)
    }

    /// The new commit of every branch. Creates objects and nothing else.
    fn rebase(&self, plan: &Plan, base: &str) -> Result<Vec<String>> {
        let mut heads: Vec<String> = Vec::with_capacity(plan.branches.len());
        let mut committer = None;
        let mut replayed = 0;
        for branch in &plan.branches {
            // Where it sat, and where it goes.
            let (old, new) = match branch.parent {
                Some(parent) => (plan.branches[parent].head.as_str(), heads[parent].clone()),
                None => (base, base.to_owned()),
            };
            if self.asks(&["merge-base", "--is-ancestor", &new, &branch.head])? {
                heads.push(branch.head.clone());
                continue;
            }
            let commits = self.own_commits(branch, old, base, &plan.merged_heads)?;
            replayed += commits.len();
            if replayed > MAX_COMMITS {
                return Err(refused(format!(
                    "the stack has more than {MAX_COMMITS} commits to rebase"
                )));
            }
            if committer.is_none() && !commits.is_empty() {
                committer = Some(self.text(&["var", "GIT_COMMITTER_IDENT"])?);
            }
            let committer = committer.as_deref().unwrap_or_default();
            let mut tip = new.clone();
            for commit in &commits {
                tip = self.replay(branch, commit, &tip, committer)?;
            }
            if tip == new {
                return Err(refused(format!(
                    "every change of #{} is already below it, so nothing would be left of it; \
                     close it, or merge it as it is",
                    branch.number
                )));
            }
            heads.push(tip);
        }
        Ok(heads)
    }

    /// The commits `branch` adds itself, oldest first.
    fn own_commits(
        &self,
        branch: &Branch,
        old: &str,
        base: &str,
        merged: &[String],
    ) -> Result<Vec<String>> {
        // Everything the branch has and neither its old base nor the stack's
        // base do.
        let mut without: Vec<String> = vec![format!("^{base}")];
        let reach = self.text(&["rev-list", &branch.head, &format!("^{old}"), &without[0]])?;
        let reach: HashSet<&str> = reach.lines().collect();
        without.extend(
            merged
                .iter()
                .filter(|head| reach.contains(head.as_str()))
                .map(|head| format!("^{head}")),
        );
        let without: Vec<&str> = without.iter().map(String::as_str).collect();

        let not_old = format!("^{old}");
        let mut args = vec!["rev-list", "--min-parents=2", "--max-count=1"];
        args.extend([branch.head.as_str(), not_old.as_str()]);
        args.extend(&without);
        let merge = self.text(&args)?;
        if !merge.is_empty() {
            return Err(refused(format!(
                "#{} has a merge commit ({}), and rebasing would lose how it was resolved; \
                 rebase {} yourself",
                branch.number,
                short(&merge),
                branch.name
            )));
        }
        // `--cherry-pick` leaves out a commit the old base has under another
        // id, as when the layer below was amended.
        let range = format!("{old}...{}", branch.head);
        let mut args = vec![
            "rev-list",
            "--reverse",
            "--topo-order",
            "--right-only",
            "--cherry-pick",
            range.as_str(),
        ];
        args.extend(&without);
        Ok(self.text(&args)?.lines().map(str::to_owned).collect())
    }

    /// Puts one commit on top of `tip` and returns the new tip: `tip` itself
    /// when the commit has nothing left to add.
    fn replay(&self, branch: &Branch, sha: &str, tip: &str, committer: &str) -> Result<String> {
        let commit = self.commit(sha)?;
        if commit.parent == tip {
            return Ok(sha.to_owned());
        }
        let merge_base = format!("--merge-base={}", commit.parent);
        let mut command = git::command_in(self.dir);
        command.args([
            "-c",
            "core.quotePath=false",
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            merge_base.as_str(),
            tip,
            sha,
        ]);
        let (status, stdout, stderr) =
            git::run_raw_command_with_input(&mut command, None, self.limit(STEP)?)
                .map_err(failed)?;
        let stdout = String::from_utf8_lossy(&stdout);
        let mut lines = stdout.lines();
        let tree = lines.next().unwrap_or_default().trim();
        match status.code() {
            Some(0) if !tree.is_empty() => {}
            Some(1) => {
                let files: Vec<&str> = lines.take_while(|line| !line.is_empty()).collect();
                let more = files.len().saturating_sub(NAMED_FILES);
                let mut named = files[..files.len().min(NAMED_FILES)].join(", ");
                if more > 0 {
                    named.push_str(&format!(" and {more} more"));
                }
                return Err(refused(format!(
                    "#{} conflicts at commit {} in {named}; rebase {} yourself",
                    branch.number,
                    short(sha),
                    branch.name
                )));
            }
            _ => {
                let error = git::failure_message(status, &stderr);
                return Err(
                    if error.contains("merge-base") || error.contains("usage:") {
                        refused("a restack needs git 2.40 or newer on this computer")
                    } else {
                        failed(error)
                    },
                );
            }
        }
        let empties = tree == self.text(&["rev-parse", &format!("{tip}^{{tree}}")])?;
        if empties {
            let before = self.text(&["rev-parse", &format!("{}^{{tree}}", commit.parent)])?;
            // One that was empty from the start was meant to be.
            if before != commit.tree {
                return Ok(tip.to_owned());
            }
        }
        self.write_commit(&rewrite(&commit.raw, tree, tip, committer))
    }

    fn commit(&self, sha: &str) -> Result<Commit> {
        let raw =
            git::run_bytes_with_timeout(self.dir, ["cat-file", "commit", sha], self.limit(STEP)?)
                .map_err(failed)?;
        let header = |key: &str| {
            headers(&raw)
                .find_map(|line| line.strip_prefix(key.as_bytes())?.strip_prefix(b" "))
                .map(|value| String::from_utf8_lossy(value).trim().to_owned())
        };
        let (Some(tree), Some(parent)) = (header("tree"), header("parent")) else {
            return Err(refused(format!(
                "commit {} has no parent, so it cannot be rebased",
                short(sha)
            )));
        };
        Ok(Commit { tree, parent, raw })
    }

    fn write_commit(&self, raw: &[u8]) -> Result<String> {
        let mut command = git::command_in(self.dir);
        command.args(["hash-object", "-t", "commit", "-w", "--stdin"]);
        git::run_raw_command_with_input(&mut command, Some(raw), self.limit(STEP)?)
            .and_then(git::into_text)
            .map_err(failed)
    }

    /// Puts the remote-tracking branches back to what this checkout had seen
    /// before the push. Each only from the commit the push wrote there, so a
    /// fetch that ran meanwhile wins. Best effort: the push itself is done.
    fn unsee(&self, seen: &[(String, Option<String>)], moves: &[(&Branch, &String)]) {
        for ((tracking, before), (_, head)) in seen.iter().zip(moves) {
            let undone = match before {
                Some(before) => self.text(&["update-ref", tracking, before, head]),
                None => self.text(&["update-ref", "-d", tracking, head]),
            };
            if let Err(error) = undone {
                tracing::debug!(%error, tracking, "could not put a remote-tracking branch back");
            }
        }
    }

    /// Moves every changed branch at once, then says what the remote has.
    fn publish(&self, plan: &Plan, heads: Vec<String>) -> Result<Restacked> {
        let moves: Vec<(&Branch, &String)> = plan
            .branches
            .iter()
            .zip(&heads)
            .filter(|(branch, head)| branch.head != **head)
            .collect();
        let report = |moved: &dyn Fn(&Branch, &str) -> Published| {
            plan.branches
                .iter()
                .zip(&heads)
                .map(|(branch, head)| {
                    if branch.head == *head {
                        Published::Unchanged
                    } else {
                        moved(branch, head)
                    }
                })
                .collect::<Vec<_>>()
        };
        if moves.is_empty() {
            let published = report(&|_, _| Published::Unchanged);
            return Ok(Restacked {
                heads,
                published,
                doubt: None,
            });
        }
        let seen: Vec<(String, Option<String>)> = moves
            .iter()
            .map(|(branch, _)| {
                let tracking = format!("refs/remotes/{}/{}", self.remote, branch.name);
                let at = self
                    .text(&["rev-parse", "--verify", "--quiet", &tracking])
                    .ok()
                    .map(|sha| sha.trim().to_owned())
                    .filter(|sha| !sha.is_empty());
                (tracking, at)
            })
            .collect();
        let args = push_args(self.remote, &moves);
        let mut command = git::network_command(self.dir, true, git::uses_default_ssh(self.dir));
        command.args(args);
        // Time to look at the branches again is kept back before the push, so
        // a push that uses up its own time can still be explained.
        let limit = self
            .deadline
            .step(NETWORK_STEP + VERIFY_RESERVE)
            .saturating_sub(VERIFY_RESERVE);
        if limit.is_zero() {
            return Err(refused("the restack took too long"));
        }
        // `Err` is a push nobody saw the end of.
        self.pin
            .verify_push(self.dir, self.remote)
            .map_err(refused)?;
        crate::server::check_effect().map_err(|e| refused(e.message))?;
        let output = git::run_raw_command_with_input(&mut command, None, limit);
        let verified = self.pin.after_push(self.dir, self.remote);
        if output.as_ref().is_ok_and(|(status, _, _)| status.success()) {
            self.unsee(&seen, &moves);
        }
        verified?;
        let answer = match output {
            Ok((status, _, _)) if status.success() => {
                let published = report(&|_, _| Published::Moved);
                return Ok(Restacked {
                    heads,
                    published,
                    doubt: None,
                });
            }
            Ok((_, stdout, stderr)) => {
                let stderr = String::from_utf8_lossy(&stderr);
                let text = format!("{}\n{stderr}", String::from_utf8_lossy(&stdout));
                if git::transfer_dropped(&stderr) {
                    Err(text)
                } else {
                    Ok(text)
                }
            }
            Err(error) => Err(error),
        };
        let now = self.remote_heads(moves.iter().map(|(branch, _)| branch.name.as_str()));
        let has = |branch: &Branch, sha: &str| {
            now.as_ref()
                .is_ok_and(|now| now.get(&branch.name).is_some_and(|head| head == sha))
        };
        // A rejection is the remote's own word, and an atomic one covers every
        // branch. Any other failure has to show on the remote: a connection
        // can also close after the branches moved.
        if let Ok(refusal) = &answer
            && (now.is_ok() || refusal.contains("rejected]"))
            && moves.iter().all(|(branch, head)| !has(branch, head))
        {
            return Err(push_refusal(refusal));
        }
        let published = report(&|branch, head| {
            if has(branch, head) {
                Published::Moved
            } else {
                Published::Unknown
            }
        });
        let doubt = published.contains(&Published::Unknown).then(|| {
            let detail = match answer {
                Ok(text) | Err(text) => detail(&text),
            };
            format!("the push was sent but not confirmed: {detail}")
        });
        Ok(Restacked {
            heads,
            published,
            doubt,
        })
    }
}

/// The one push of a restack: all branches or none, each only from the commit
/// it was pinned to. The refspecs carry no `+`, which would drop the lease.
fn push_args(remote: &str, moves: &[(&Branch, &String)]) -> Vec<String> {
    let mut args: Vec<String> = [
        "-c",
        "push.default=nothing",
        "push",
        "--porcelain",
        "--atomic",
        "--no-follow-tags",
        "--recurse-submodules=no",
    ]
    .map(str::to_owned)
    .into();
    args.extend(moves.iter().map(|(branch, _)| {
        format!(
            "--force-with-lease={}:{}",
            full_ref(&branch.name),
            branch.head
        )
    }));
    args.extend(["--".to_owned(), remote.to_owned()]);
    args.extend(
        moves
            .iter()
            .map(|(branch, head)| format!("{head}:{}", full_ref(&branch.name))),
    );
    args
}

fn full_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

fn short(sha: &str) -> &str {
    sha.get(..9).unwrap_or(sha)
}

/// A commit's header lines, without the continuation lines of a signature.
fn headers(raw: &[u8]) -> impl Iterator<Item = &[u8]> {
    raw.split(|byte| *byte == b'\n')
        .take_while(|line| !line.is_empty())
        .filter(|line| !line.starts_with(b" "))
}

/// The commit with another tree, parent and committer. Its author, encoding
/// and message stay byte for byte. A signature covers the old content, so it
/// is left out.
fn rewrite(raw: &[u8], tree: &str, parent: &str, committer: &str) -> Vec<u8> {
    let mut out = format!("tree {tree}\nparent {parent}\n").into_bytes();
    let kept = |key: &'static [u8]| headers(raw).filter(move |line| line.starts_with(key));
    for line in kept(b"author ") {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out.extend_from_slice(format!("committer {committer}\n").as_bytes());
    for line in kept(b"encoding ") {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    let message = raw
        .windows(2)
        .position(|pair| pair == b"\n\n")
        .map_or(&b"\n"[..], |at| &raw[at + 1..]);
    out.extend_from_slice(message);
    out
}

/// A restack that stopped before it changed anything.
fn refused(why: impl std::fmt::Display) -> ForgeServiceError {
    ForgeError::Conflict(format!("{why}. No branch was changed.")).into()
}

/// A git command that failed before anything was pushed.
fn failed(error: String) -> ForgeServiceError {
    GitActionError::Git(format!("{}. No branch was changed.", detail(&error))).into()
}

/// The end of git's text, without credentials.
fn detail(text: &str) -> String {
    let text = rein_forge::redact(&redact_url_credentials(text.trim()));
    let skip = text.chars().count().saturating_sub(DETAIL_CHARS);
    text.chars().skip(skip).collect()
}

fn push_refusal(text: &str) -> ForgeServiceError {
    let lowered = text.to_ascii_lowercase();
    if lowered.contains("stale info") {
        return refused("someone pushed to a branch of the stack meanwhile; read the stack again");
    }
    if [
        "authentication failed",
        "could not read username",
        "could not read password",
        "permission denied",
        "terminal prompts disabled",
        "returned error: 401",
        "returned error: 403",
    ]
    .iter()
    .any(|needle| lowered.contains(needle))
    {
        return GitActionError::Unauthorized(format!(
            "the remote rejected the credential, so no branch was changed: {}",
            detail(text)
        ))
        .into();
    }
    // A protected branch, a rule or a hook. Its own words say which.
    refused(format!("the push was refused: {}", detail(text)))
}

#[cfg(test)]
mod tests;
