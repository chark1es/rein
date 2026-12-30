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
}

impl<'a> Publish<'a> {
    pub(super) fn prepare(
        dir: &'a Path,
        remote: &'a str,
        pin: &'a RemotePin,
        branch: &'a str,
        head: &'a str,
    ) -> Result<Self, GitActionError> {
        let policy = raw_config(dir, "push.recurseSubmodules")?;
        let recurse = match policy.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("only") => return Err(GitActionError::Conflict(
                "Git is configured to push only submodules. Push the parent branch explicitly in a terminal.".into()
            )),
            Some("no" | "off" | "false" | "0") => false,
            Some("on-demand" | "check" | "yes" | "on" | "true" | "1" | "") => true,
            Some(_) => return Err(GitActionError::InvalidRequest("Check push.recurseSubmodules in Git configuration.".into())),
            None => config_bool(dir, "submodule.recurse")?,
        };
        Ok(Self {
            dir,
            remote,
            pin,
            branch,
            head,
            default_ssh: git::uses_default_ssh(dir),
            recurse,
        })
    }

    fn send(
        &self,
        args: Vec<String>,
        limit: Duration,
        cancel: &Cancel,
    ) -> Result<(), GitActionError> {
        let mut command = git::network_command(self.dir, true, self.default_ssh);
        command.args(args);
        if limit.is_zero() {
            return Err(GitActionError::Git("git push timed out".into()));
        }
        self.pin.verify_push(self.dir, self.remote)?;
        crate::server::check_effect().map_err(|e| GitActionError::Conflict(e.message))?;
        let output = git::run_long_write(&mut command, cancel, limit);
        if output.is_err() {
            return Err(GitActionError::PushUnconfirmed("Git stopped without confirming the push. It may have landed. Check the remote branch before trying again.".into()));
        }
        self.pin.after_push(self.dir, self.remote)?;
        push_result(output)
    }

    pub(super) fn run(self, limit: Duration, cancel: &Cancel) -> Result<(), GitActionError> {
        let mut args = push_args(self.branch, self.remote, self.head);
        // Even an unpinned request names only the parent. Never let Git
        // publish a submodule ahead of the parent's pre-push hook.
        args.insert(
            3,
            if self.recurse {
                "--recurse-submodules=check"
            } else {
                "--recurse-submodules=no"
            }
            .into(),
        );
        self.send(args, limit, cancel).map_err(|error| {
            if self.recurse && !matches!(error,GitActionError::PushUnconfirmed(_)) && error.to_string().to_ascii_lowercase().contains("submodule") {
                GitActionError::Conflict(format!("This push covers only the parent branch. Publish the listed submodule commits separately. {error}"))
            } else {
                error
            }
        })
    }
}
