//! Push an immutable object via Git's own named remote, hooks and transport.
use super::*;

pub(super) struct Publish<'a> {
    dir: &'a Path,
    remote: &'a str,
    pin: &'a RemotePin,
    branch: &'a str,
    head: &'a str,
    default_ssh: bool,
    recurse: bool,
    confirmed: bool,
}

impl<'a> Publish<'a> {
    pub(super) fn prepare(
        dir: &'a Path,
        remote: &'a str,
        pin: &'a RemotePin,
        branch: &'a str,
        head: &'a str,
        confirmed: bool,
    ) -> Result<Self, GitActionError> {
        let settings = optional_answer(
            dir,
            &[
                "config",
                "-z",
                "--get-regexp",
                r"^(push\.recursesubmodules|submodule\.recurse)$",
            ],
            STATUS_TIMEOUT,
        )
        .map_err(GitActionError::Git)?
        .unwrap_or_default();
        let mut policy = None;
        let mut submodules = false;
        for row in settings.split_terminator('\0') {
            let (key, value) = row.split_once('\n').unwrap_or((row, "true"));
            if key == "push.recursesubmodules" {
                policy = Some(value);
            } else if key == "submodule.recurse" {
                submodules = matches!(
                    value.to_ascii_lowercase().as_str(),
                    "true" | "on" | "yes" | "1"
                );
            }
        }
        let recurse = match policy {
            Some(value) if value.eq_ignore_ascii_case("only") => {
                return Err(GitActionError::Conflict("Git is configured to push only submodules. Push the parent branch explicitly in a terminal.".into()));
            }
            Some(value) => value.eq_ignore_ascii_case("on-demand"),
            None => submodules,
        };
        Ok(Self {
            dir,
            remote,
            pin,
            branch,
            head,
            default_ssh: git::uses_default_ssh(dir),
            recurse,
            confirmed,
        })
    }

    fn send(&self, args: Vec<String>, limit: Duration) -> Result<(), GitActionError> {
        let mut command = git::network_command(self.dir, true, self.default_ssh);
        command.args(args);
        if limit.is_zero() {
            return Err(GitActionError::Git("git push timed out".into()));
        }
        self.pin.verify(self.dir, self.remote)?;
        crate::server::check_effect().map_err(|e| GitActionError::Conflict(e.message))?;
        let output = git::run_raw_command_with_input(&mut command, None, limit);
        self.pin.after_push(self.dir, self.remote)?;
        push_result(output)
    }

    pub(super) fn run(self, limit: Duration) -> Result<(), GitActionError> {
        let started = std::time::Instant::now();
        let mut args = push_args(self.branch, self.remote, self.head);
        if self.recurse {
            // A submodule cannot resolve its parent's object ID. Only a
            // legacy push without a confirmation can delegate the named
            // branch to Git. A confirmed push covers the parent alone.
            if !self.confirmed && checked_ref(self.dir, &format!("{}:.gitmodules", self.head))? {
                if git_text(
                    self.dir,
                    &["rev-parse", &format!("refs/heads/{}", self.branch)],
                    STATUS_TIMEOUT,
                )? != self.head
                {
                    return Err(target_changed());
                }
                let mut subs = push_command_args(self.branch, self.remote);
                subs.insert(3, "--recurse-submodules=only".into());
                subs.insert(4, "--no-verify".into());
                self.send(subs, limit.saturating_sub(started.elapsed())).map_err(|error| GitActionError::Git(format!(
                    "The parent branch was not pushed. Git could not publish its submodules. {error}"
                )))?;
            }
            args.insert(3, "--recurse-submodules=check".into());
        }
        self.send(args, limit.saturating_sub(started.elapsed())).map_err(|error| {
            if self.confirmed && self.recurse && error.to_string().to_ascii_lowercase().contains("submodule") {
                GitActionError::Conflict(format!("The confirmation covers only the parent branch. Publish the listed submodule commits separately. {error}"))
            } else {
                error
            }
        })
    }
}
