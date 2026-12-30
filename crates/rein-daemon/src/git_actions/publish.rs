//! A push whose source and destination are values, not mutable names.
//!
//! Git rewrites even a literal URL and would put embedded credentials in
//! argv. Give this invocation a private remote, with one exact rewrite from
//! a fresh token to the already resolved push URL. An explicit pushurl skips
//! pushInsteadOf, and insteadOf is applied only once. Nothing is persisted.

use super::*;

pub(crate) struct Publish {
    name: String,
    command: std::process::Command,
    _hooks: tempfile::TempDir,
}

impl Publish {
    pub(crate) fn prepare(
        dir: &Path,
        remote: &str,
        pin: &RemotePin,
        branch: Option<(&str, &str)>,
    ) -> Result<Self, GitActionError> {
        let name = format!("rein-{}", uuid::Uuid::now_v7());
        let address = format!("{name}:");
        let mut command = git::network_command(dir, true, git::uses_default_ssh(dir));
        for key in [
            "REIN_PUSH_SUBMODULES",
            "REIN_PUSH_CONFIG_HOOKS",
            "REIN_PUSH_REF",
            "REIN_PUSH_OID",
        ] {
            command.env_remove(key);
        }
        let mut config = vec![
            (format!("remote.{name}.url"), address.clone()),
            (format!("remote.{name}.pushurl"), address.clone()),
            (format!("url.{}.insteadOf", pin.push), address),
        ];
        // Preserve configured transports, the fetch mapping and hook names
        // in a single read. Never inherit mirror or push refspecs.
        let settings = optional_answer(dir, &["config", "-z", "--get-regexp",
            r"^(remote\..*\.(receivepack|proxy|proxyauthmethod|fetch)|push\.recursesubmodules|submodule\.recurse|hook\..*\.event)$"
        ], STATUS_TIMEOUT).map_err(GitActionError::Git)?.unwrap_or_default();
        let prefix = format!("remote.{remote}.");
        let mut policy = None;
        let mut submodules = false;
        for row in settings.split_terminator('\0') {
            let (key, value) = row.split_once('\n').unwrap_or((row, "true"));
            if let Some(field) = key.strip_prefix(&prefix) {
                if matches!(field, "receivepack" | "proxy" | "proxyauthmethod")
                    || (branch.is_some() && field == "fetch")
                {
                    config.push((format!("remote.{name}.{field}"), value.to_owned()));
                }
            } else if key == "push.recursesubmodules" {
                policy = Some(value);
            } else if key == "submodule.recurse" {
                submodules = matches!(
                    value.to_ascii_lowercase().as_str(),
                    "true" | "on" | "yes" | "1"
                );
            } else if value == "pre-push"
                && let Some(hook) = key.strip_suffix(".event")
            {
                // Configured hooks (Git 2.54+) run once, with the original
                // arguments, when the adapter restores the config.
                config.push((format!("{hook}.enabled"), "false".into()));
                command.env("REIN_PUSH_CONFIG_HOOKS", "1");
            }
        }
        if let Some((branch, head)) = branch {
            command
                .env("REIN_PUSH_REF", format!("refs/heads/{branch}"))
                .env("REIN_PUSH_OID", head);
            // A submodule has its own branch and remote of the original
            // name. Never pass it the parent's OID or private remote.
            let recurse = match policy {
                Some(value) if value.eq_ignore_ascii_case("only") => {
                    return Err(GitActionError::Conflict("Git is configured to push only submodules. Push the parent branch explicitly in a terminal.".into()));
                }
                Some(value) => value.eq_ignore_ascii_case("on-demand"),
                None => submodules,
            };
            if recurse {
                command
                    .env("REIN_PUSH_SUBMODULES", "1")
                    .arg("-c")
                    .arg("push.recurseSubmodules=check");
            }
        }
        let hooks = tempfile::tempdir().map_err(|e| GitActionError::Local(e.to_string()))?;
        let adapter = hooks.path().join("pre-push");
        std::fs::write(&adapter, HOOK).map_err(|e| GitActionError::Local(e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&adapter, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| GitActionError::Local(e.to_string()))?;
            // A noexec temp directory would silently suppress Git's hook.
            let path = std::ffi::CString::new(adapter.as_os_str().as_bytes())
                .map_err(|_| target_changed())?;
            // SAFETY: path is NUL-terminated and lives through access.
            if unsafe { libc::access(path.as_ptr(), libc::X_OK) } != 0 {
                return Err(GitActionError::Local(
                    "Git cannot run the pre-push hook from the temporary directory.".into(),
                ));
            }
        }
        config.push((
            "core.hooksPath".into(),
            hooks.path().to_str().ok_or_else(target_changed)?.to_owned(),
        ));
        command.env("GIT_CONFIG_COUNT", config.len().to_string());
        for (index, (key, value)) in config.into_iter().enumerate() {
            command
                .env(format!("GIT_CONFIG_KEY_{index}"), key)
                .env(format!("GIT_CONFIG_VALUE_{index}"), value);
        }
        command
            .env("REIN_PUSH_REMOTE", remote)
            .env("REIN_PUSH_URL", &pin.push);
        Ok(Self {
            name,
            command,
            _hooks: hooks,
        })
    }

    pub(crate) fn run(
        mut self,
        args: &[String],
        limit: Duration,
    ) -> Result<git::RawOutput, String> {
        if limit.is_zero() {
            return Err("git push timed out".into());
        }
        let split = args
            .iter()
            .position(|s| s == "--")
            .ok_or("missing push destination")?;
        self.command
            .args(&args[..=split])
            .arg(self.name)
            .args(&args[split + 2..]);
        crate::server::check_effect().map_err(|e| e.message)?;
        git::run_raw_command_with_input(&mut self.command, None, limit)
    }
}

// Give the original hook (including Git LFS) the named remote, effective
// URL and the branch name on stdin. Restack already used raw object ids.
// All values are data, never interpolated into a shell program.
const HOOK: &str = r#"#!/bin/sh
set -eu
[ "$2" = "$REIN_PUSH_URL" ] || exit 1
unset GIT_CONFIG_COUNT
input="$0.input"
while read -r src oid dst old
do
    if [ "$dst" = "${REIN_PUSH_REF-}" ]; then
        [ "$oid" = "$REIN_PUSH_OID" ] || exit 1
        src="$REIN_PUSH_REF"
    fi
    printf '%s %s %s %s\n' "$src" "$oid" "$dst" "$old"
done >"$input"
if [ "${REIN_PUSH_CONFIG_HOOKS-}" = 1 ]; then
    git hook run --ignore-missing --to-stdin="$input" pre-push -- "$REIN_PUSH_REMOTE" "$2"
else
    hook=$(git rev-parse --git-path hooks/pre-push)
    if [ -x "$hook" ]; then
        "$hook" "$REIN_PUSH_REMOTE" "$2" <"$input"
    fi
fi
if [ "${REIN_PUSH_SUBMODULES-}" = 1 ]; then
    [ "$(git rev-parse --verify "$REIN_PUSH_REF")" = "$REIN_PUSH_OID" ] || exit 1
    git push --no-verify --recurse-submodules=only -- "$REIN_PUSH_REMOTE" "$REIN_PUSH_REF:$REIN_PUSH_REF" >&2
fi
"#;
