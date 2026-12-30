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
        let output = launch(&mut command, cancel, limit)?;
        self.pin.after_push(self.dir, self.remote)?;
        push_result(Ok(output))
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

fn launch(
    command: &mut std::process::Command,
    cancel: &Cancel,
    limit: Duration,
) -> Result<git::RawOutput, GitActionError> {
    let mut started = false;
    git::run_observed_write(command, None, cancel, limit, || started = true)
        .map_err(|error| {
            if started {
                GitActionError::PushUnconfirmed("Git stopped without confirming the push. It may have landed. Check the remote branch before trying again.".into())
            } else {
                GitActionError::Local(format!("The push did not start. {error}"))
            }
        })
}

#[test]
fn failure_to_start_git_leaves_no_uncertainty_about_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let mut missing = std::process::Command::new(dir.path().join("no-such-git"));
    let error = launch(&mut missing, &Cancel::new(), PUSH_TIMEOUT).unwrap_err();
    assert!(matches!(error, GitActionError::Local(_)), "{error}");
    assert!(error.to_string().contains("did not start"));
}
