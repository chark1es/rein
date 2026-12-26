//! Gathering a moving thread's finished subagents, finding where each one's
//! branch landed, and answering for them on the computer the thread moved to
//! (ADR-265). [`crate::threads::moves::carried`] cleans, bounds and stores
//! the records.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rein_protocol::{
    MoveFailure as Failure, NativeSubagent, SubagentId, SubagentIsolation, SubagentLanding,
    SubagentLandingState as State, SubagentRemote, SubagentView, ThreadId,
};

use crate::mcp_server::Redactor;
use crate::subagents::{Inner, SubagentError};
use crate::threads::moves::carried::{MAX_CHILDREN, MAX_NESTED, Work, thread_of};
use crate::worktrees::git;

/// How long finding every branch may take, and one git call of it. Past it
/// the rest are reported as not known: the move never fails over this.
const LANDING_LIMIT: Duration = Duration::from_secs(30);
const GIT_LIMIT: Duration = Duration::from_secs(10);
/// How many moved threads' records are kept in memory.
const CACHE_MAX: usize = 32;

/// The records of threads that moved here. They never change.
pub(in crate::subagents) type Cache = std::sync::Mutex<HashMap<ThreadId, Arc<Vec<SubagentView>>>>;

/// A thread's finished subagents before they are cleaned.
pub(super) struct Gathered {
    children: Vec<SubagentView>,
    natives: Vec<NativeSubagent>,
    omitted: usize,
    /// The repository of each child that had a worktree, by subagent id.
    repos: HashMap<String, PathBuf>,
    home: SubagentRemote,
    redactor: Arc<Redactor>,
}

impl Gathered {
    /// Finds each branch and cleans the records. Runs git, so call it off the
    /// async runtime.
    pub(super) fn settle(self, workspace: &Path) -> Work {
        let probe = Probe {
            until: Instant::now() + LANDING_LIMIT,
            workspace,
            repos: &self.repos,
            computer: &self.home.machine_name,
        };
        let mut children = self.children;
        for child in &mut children {
            let landing = probe.landing(child, None);
            let path = child.workspace_path.clone();
            for kid in child.nested.iter_mut().flat_map(|n| &mut n.subagents) {
                let found = probe.landing(kid, Some((&path, &landing)));
                kid.result.get_or_insert_default().landing = Some(found);
            }
            if let Some(remote) = &mut child.remote {
                for kid in &mut remote.subagents {
                    let found = probe.elsewhere(kid, &remote.machine_name);
                    kid.result.get_or_insert_default().landing = Some(found);
                }
            }
            child.result.get_or_insert_default().landing = Some(landing);
        }
        Work::collect(
            children,
            self.natives,
            self.omitted,
            &self.home,
            &self.redactor,
        )
    }

    pub(super) fn computer(&self) -> String {
        self.home.machine_name.clone()
    }
}

/// Reads where branches are. It changes no ref and fetches nothing.
struct Probe<'a> {
    until: Instant,
    /// The checkout that moves.
    workspace: &'a Path,
    repos: &'a HashMap<String, PathBuf>,
    computer: &'a str,
}

impl Probe<'_> {
    /// `within` is the folder and landing of the child `view` is nested in.
    fn landing(
        &self,
        view: &SubagentView,
        within: Option<(&str, &SubagentLanding)>,
    ) -> SubagentLanding {
        if let Some(remote) = &view.remote {
            return self.elsewhere(view, &remote.machine_name);
        }
        let mut landing = SubagentLanding {
            computer: self.computer.to_owned(),
            ..SubagentLanding::default()
        };
        if view.isolation == SubagentIsolation::Shared {
            if git::norm(Path::new(&view.workspace_path)) == git::norm(self.workspace) {
                landing.state = State::InThread;
            } else if let Some((path, parent)) = within
                && path == view.workspace_path
            {
                return parent.clone();
            }
            return landing;
        }
        let (Some(branch), Some(repo)) = (&view.branch, self.repos.get(view.subagent_id.as_str()))
        else {
            return landing;
        };
        match self.tip(repo, branch) {
            Ok(Some(commit)) => {
                match self.place(&commit) {
                    Ok(Some((state, remote_ref))) => {
                        landing.state = state;
                        landing.remote_ref = remote_ref;
                    }
                    Ok(None) => landing.state = State::LeftBehind,
                    Err(()) => {}
                }
                landing.commit = Some(commit);
            }
            Ok(None) => landing.state = State::Missing,
            Err(()) => {}
        }
        landing
    }

    /// The landing of a child that ran on `computer`. Its folder and branch
    /// are that computer's, whatever they are called, so only what an earlier
    /// move reported says anything.
    fn elsewhere(&self, view: &SubagentView, computer: &str) -> SubagentLanding {
        let known = view
            .result
            .as_ref()
            .and_then(|result| result.landing.clone());
        match known {
            Some(known) => self.again(known),
            None => SubagentLanding {
                computer: computer.to_owned(),
                ..SubagentLanding::default()
            },
        }
    }

    /// A landing that came with an earlier move: the work may have been
    /// merged or pushed since. What cannot be seen from here stays as it was
    /// reported, except that it is no longer known to be in the thread.
    fn again(&self, known: SubagentLanding) -> SubagentLanding {
        let Some(commit) = &known.commit else {
            return known;
        };
        match self.place(commit) {
            Ok(Some((state, remote_ref))) => SubagentLanding {
                state,
                remote_ref,
                ..known
            },
            _ if known.state == State::InThread => SubagentLanding {
                state: State::Unknown,
                ..known
            },
            _ => known,
        }
    }

    /// The last commit of `branch`, or `None` when there is no such branch.
    fn tip(&self, repo: &Path, branch: &str) -> Result<Option<String>, ()> {
        let name = format!("refs/heads/{branch}^{{commit}}");
        let (code, out) = self.git(repo, &["rev-parse", "--verify", "--quiet", &name])?;
        match code {
            Some(0) => Ok(Some(out.trim().to_owned())),
            Some(1) => Ok(None),
            _ => Err(()),
        }
    }

    /// Whether the moving checkout, else a remote branch, holds `commit`.
    fn place(&self, commit: &str) -> Result<Option<(State, Option<String>)>, ()> {
        let ancestor = ["merge-base", "--is-ancestor", commit, "HEAD"];
        match self.git(self.workspace, &ancestor)?.0 {
            Some(0) => return Ok(Some((State::InThread, None))),
            Some(1) => {}
            // The commit is not in this repository.
            _ => return Err(()),
        }
        let refs = [
            "for-each-ref",
            "--count=5",
            "--format=%(refname)",
            "--contains",
            commit,
            "refs/remotes",
        ];
        let (code, out) = self.git(self.workspace, &refs)?;
        if code != Some(0) {
            return Err(());
        }
        Ok(out
            .lines()
            .filter_map(|name| name.strip_prefix("refs/remotes/"))
            .find(|name| !name.ends_with("/HEAD"))
            .map(|name| (State::Pushed, Some(name.to_owned()))))
    }

    fn git(&self, dir: &Path, args: &[&str]) -> Result<(Option<i32>, String), ()> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(());
        }
        let mut command = git::git_command();
        command
            .env("GIT_NO_LAZY_FETCH", "1")
            .arg("-C")
            .arg(dir)
            .args(args);
        let (status, out, _) =
            git::run_raw_command_with_input(&mut command, None, left.min(GIT_LIMIT))
                .map_err(drop)?;
        Ok((status.code(), String::from_utf8_lossy(&out).into_owned()))
    }
}

impl Inner {
    fn move_redactor(&self) -> Arc<Redactor> {
        self.listing
            .get()
            .map(|listing| Arc::clone(&listing.redactor))
            .unwrap_or_default()
    }

    /// The records another computer sent, cleaned again here.
    pub(super) fn received_work(&self, sent: Option<serde_json::Value>) -> Work {
        sent.map(|sent| Work::receive(sent, &self.move_redactor()))
            .unwrap_or_default()
    }

    /// Everything the thread's subagents were asked and answered: rein's own
    /// at any depth, the harness's own, and what the thread brought from an
    /// earlier move.
    pub(super) async fn gather_work(&self, id: &ThreadId) -> Result<Gathered, Failure> {
        let (mut children, repos) = {
            let records = self.records.lock().await;
            let children: Vec<SubagentView> = records
                .values()
                .filter(|record| &record.view.parent_thread_id == id && record.origin.is_none())
                .map(|record| record.view.clone())
                .collect();
            let repos = records
                .iter()
                .filter_map(|(id, record)| Some((id.clone(), record.repo.clone()?)))
                .collect();
            (children, repos)
        };
        children.extend(
            self.threads
                .carried_subagents(id)
                .await
                .map_err(|_| Failure::Interrupted)?
                .unwrap_or_default(),
        );
        children.sort_by_key(|view| std::cmp::Reverse(view.created_at));
        let mut omitted = children.len().saturating_sub(MAX_CHILDREN);
        children.truncate(MAX_CHILDREN);
        for child in &mut children {
            self.gather_nested(child, &mut omitted).await?;
        }
        let mut natives = self
            .threads
            .native_subagents(id)
            .await
            .map_err(|_| Failure::Interrupted)?;
        natives.reverse();
        let (machine_id, machine_name) = match self.here.get() {
            Some(here) => ((here.machine_id)(), (here.name)()),
            None => (None, self.threads.local_host().as_str().to_owned()),
        };
        let home = SubagentRemote {
            machine_id,
            machine_name,
            reachable: false,
            last_seen: None,
            native_subagents: Vec::new(),
            subagents: Vec::new(),
        };
        Ok(Gathered {
            children,
            natives,
            omitted,
            repos,
            home,
            redactor: self.move_redactor(),
        })
    }

    /// Lists every subagent under a child that ran here in one flat list. A
    /// child on another computer already carries what that one reported.
    async fn gather_nested(
        &self,
        child: &mut SubagentView,
        omitted: &mut usize,
    ) -> Result<(), Failure> {
        if child.remote.is_some() {
            return Ok(());
        }
        let Some(mut nested) = self.with_nested(child.clone()).await.nested else {
            return Ok(());
        };
        let mut waiting = VecDeque::from(std::mem::take(&mut nested.subagents));
        while let Some(kid) = waiting.pop_front() {
            // Its result would reach only the thread left behind.
            if !kid.is_terminal() {
                return Err(Failure::Busy);
            }
            if nested.subagents.len() == MAX_NESTED {
                *omitted += 1;
                continue;
            }
            let mut kid = self.with_nested(kid).await;
            if let Some(below) = kid.nested.take() {
                nested.native_subagents.extend(below.native_subagents);
                waiting.extend(below.subagents);
            }
            nested.subagents.push(kid);
        }
        child.nested = Some(nested);
        Ok(())
    }

    /// The records `thread` brought from another computer.
    pub(in crate::subagents) async fn carried(&self, thread: &ThreadId) -> Arc<Vec<SubagentView>> {
        let cache = || {
            self.moves
                .carried
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        };
        if let Some(kept) = cache().get(thread) {
            return Arc::clone(kept);
        }
        let views = match self.threads.carried_subagents(thread).await {
            Ok(Some(views)) => Arc::new(views),
            Ok(None) => return Arc::default(),
            Err(error) => {
                tracing::warn!(%error, "could not read a moved thread's subagents");
                return Arc::default();
            }
        };
        let mut kept = cache();
        if kept.len() >= CACHE_MAX {
            kept.clear();
        }
        kept.insert(thread.clone(), Arc::clone(&views));
        views
    }

    /// The carried record `id` names, when it names one.
    pub(in crate::subagents) async fn carried_by_id(
        &self,
        id: &SubagentId,
    ) -> Option<SubagentView> {
        let thread = thread_of(id)?;
        self.carried(&thread)
            .await
            .iter()
            .find(|view| &view.subagent_id == id)
            .cloned()
    }
}

/// Refuses to continue a child whose thread stayed on another computer.
pub(in crate::subagents) fn refuse_carried(id: &SubagentId) -> Result<(), SubagentError> {
    if thread_of(id).is_some() {
        return Err(SubagentError::Conflict(
            "this subagent finished before the thread moved to this computer, and its own thread \
             stayed on the computer it ran on; start a new subagent here"
                .into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
