//! How every agent harness process starts (ADR-140).
//!
//! - **Unix:** the harness leads a new process group whose id is its own
//!   pid, so one signal reaches everything it starts.
//! - **Linux:** the harness also starts with an `oom_score_adj` of
//!   [`AGENT_OOM_SCORE_ADJ`], written in the child between fork and exec.
//!   The kernel copies the score into every process the harness starts
//!   from then on (its tools, MCP servers, builds), so the whole agent tree
//!   is what the OOM killer picks before the daemon and the rest of the
//!   machine, with no moment where an early child escapes it. Raising a
//!   score needs no privilege; a harness already above it is left alone.
//!
//! The daemon itself keeps the score it was started with, and so does every
//! other process it starts (terminals, git, dev servers, previews): only
//! agents are moved.

/// An agent tree's OOM score adjustment: well above an ordinary process's 0,
/// below the 1000 that would make it the only candidate.
pub const AGENT_OOM_SCORE_ADJ: i32 = 300;

/// Makes `command` start as an agent harness: its own process group (Unix)
/// and, on Linux, the OOM score above.
pub(crate) fn as_agent(command: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // New process group whose id is the child's pid.
        command.process_group(0);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: the hook only calls open, read, write and close on a fixed
        // path with stack buffers: all async-signal-safe, no allocation and
        // no locks, as a hook between fork and exec requires. A failure is
        // ignored: the harness then starts with the score it inherited.
        unsafe {
            command.pre_exec(|| {
                raise_own_oom_score();
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = command;
}

/// Raises the calling process's `oom_score_adj` to [`AGENT_OOM_SCORE_ADJ`]
/// unless it is already at least that. Runs between fork and exec.
#[cfg(target_os = "linux")]
fn raise_own_oom_score() {
    const PATH: &std::ffi::CStr = c"/proc/self/oom_score_adj";
    // SAFETY: a NUL-terminated path; the descriptor is closed below.
    let fd = unsafe { libc::open(PATH.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if fd < 0 {
        return;
    }
    let mut buffer = [0u8; 16];
    // SAFETY: a valid descriptor and a buffer of the length given.
    let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
    let current = usize::try_from(read)
        .ok()
        .and_then(|read| parse_adjustment(&buffer[..read.min(buffer.len())]));
    if current.is_none_or(|current| current < AGENT_OOM_SCORE_ADJ) {
        let mut text = [0u8; 8];
        let length = format_adjustment(AGENT_OOM_SCORE_ADJ, &mut text);
        // SAFETY: a valid descriptor and `length` initialised bytes. The file
        // takes a whole new value at offset 0 whatever was read before.
        unsafe {
            libc::pwrite(fd, text.as_ptr().cast(), length, 0);
        }
    }
    // SAFETY: the descriptor opened above, closed once.
    unsafe {
        libc::close(fd);
    }
}

/// Parses an `oom_score_adj` value: an optional `-`, digits, then anything
/// (a newline). No allocation, so it is safe between fork and exec.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_adjustment(bytes: &[u8]) -> Option<i32> {
    let (negative, digits) = match bytes.first() {
        Some(b'-') => (true, &bytes[1..]),
        _ => (false, bytes),
    };
    let mut value: i32 = 0;
    let mut any = false;
    for byte in digits {
        if !byte.is_ascii_digit() {
            break;
        }
        any = true;
        value = value.checked_mul(10)?.checked_add(i32::from(byte - b'0'))?;
    }
    any.then_some(if negative { -value } else { value })
}

/// Writes a non-negative `value` as decimal digits into `out`; returns the
/// length. No allocation, so it is safe between fork and exec.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn format_adjustment(value: i32, out: &mut [u8; 8]) -> usize {
    let mut digits = [0u8; 8];
    let mut rest = value.unsigned_abs();
    let mut count = 0;
    loop {
        digits[count] = b'0' + (rest % 10) as u8;
        rest /= 10;
        count += 1;
        if rest == 0 || count == digits.len() {
            break;
        }
    }
    for (slot, digit) in out.iter_mut().zip(digits[..count].iter().rev()) {
        *slot = *digit;
    }
    count
}

tokio::task_local! {
    static FAMILY: String;
}

/// Run adapter startup with the root thread's budget, including a native
/// fork's separately spawned startup task. No environment key can override it.
pub async fn in_family<F: std::future::Future>(id: String, start: F) -> F::Output {
    FAMILY.scope(id, start).await
}

/// A supervised agent whose workload lives until it is reaped or dropped.
pub struct Child {
    child: tokio::process::Child,
    tree: Option<std::sync::Arc<rein_resources::Tree>>,
}

impl Drop for Child {
    fn drop(&mut self) {
        // End the tree before kill_on_drop can orphan the leader's children.
        if let Some(tree) = self.tree.take() {
            tree.end();
        }
    }
}

impl std::ops::Deref for Child {
    type Target = tokio::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.child
    }
}

impl std::ops::DerefMut for Child {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.child
    }
}

impl Child {
    pub(crate) fn workload(&self) -> std::sync::Weak<rein_resources::Tree> {
        self.tree
            .as_ref()
            .map(std::sync::Arc::downgrade)
            .unwrap_or_default()
    }

    /// Report the actual exit. A previous descendant's allocation failure
    /// need not have caused this process to exit.
    pub async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let result = self.child.wait().await;
        if let Some(tree) = self.tree.take() {
            tree.failure();
            tree.end();
        }
        result
    }
}

/// Local text generation shares the originating thread's workload. Standalone
/// generation requests share a single auxiliary budget under the device limit.
pub fn spawn_auxiliary(command: std::process::Command) -> std::io::Result<Child> {
    spawn_with_family(command, Some("auxiliary-text-generation"))
}

pub(crate) fn spawn(command: std::process::Command) -> std::io::Result<Child> {
    spawn_with_family(command, None)
}

fn spawn_with_family(
    mut command: std::process::Command,
    fallback: Option<&str>,
) -> std::io::Result<Child> {
    as_agent(&mut command);
    let tree = match FAMILY.try_with(|id| rein_resources::Tree::prepare(id)) {
        Ok(tree) => Some(tree?),
        Err(_) => fallback.map(rein_resources::Tree::prepare).transpose()?,
    };
    if let Some(tree) = &tree {
        for key in ["CARGO_BUILD_JOBS", "RAYON_NUM_THREADS", "RUST_TEST_THREADS"] {
            if std::env::var_os(key).is_none() && !command.get_envs().any(|(k, _)| k == key) {
                command.env(key, tree.workers().to_string());
            }
        }
        #[cfg(unix)]
        tree.configure(&mut command)?;
    }
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            BELOW_NORMAL_PRIORITY_CLASS, CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED,
        };
        let flags = if tree.is_some() {
            CREATE_SUSPENDED | BELOW_NORMAL_PRIORITY_CLASS
        } else {
            0
        };
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | flags);
    }
    let child = command
        .spawn()
        .inspect_err(|error| tracing::warn!(%error, "agent process launch failed"))?;
    if let Some(tree) = &tree {
        let pid = child
            .id()
            .ok_or_else(|| std::io::Error::other("missing workload pid"))?;
        #[cfg(windows)]
        tree.attach(pid, child.raw_handle(), true)?;
        #[cfg(unix)]
        tree.attach(pid, false)?;
    }
    Ok(Child { child, tree })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn a_scoped_adapter_launch_limits_tools_and_releases_its_guard() {
        let mut command = std::process::Command::new("sh");
        command
            .args(["-c", r#"sh -c 'printf %s "$RAYON_NUM_THREADS"'"#])
            .stdout(std::process::Stdio::piped());
        let mut child = in_family("adapter-test".into(), async { spawn(command) })
            .await
            .unwrap();
        let guard = std::sync::Arc::downgrade(child.tree.as_ref().unwrap());
        let mut text = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut child.stdout.take().unwrap(), &mut text)
            .await
            .unwrap();
        assert!(!text.is_empty());
        assert!(child.wait().await.unwrap().success());
        assert!(guard.upgrade().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn standalone_text_generation_is_supervised_and_preserves_exit_status() {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "exit 17"]);
        let mut child = spawn_auxiliary(command).unwrap();
        assert!(child.workload().upgrade().is_some());
        assert_eq!(child.wait().await.unwrap().code(), Some(17));
    }

    #[test]
    fn adjustments_parse_and_format_without_allocating() {
        assert_eq!(parse_adjustment(b"0\n"), Some(0));
        assert_eq!(parse_adjustment(b"-500\n"), Some(-500));
        assert_eq!(parse_adjustment(b"1000"), Some(1000));
        assert_eq!(parse_adjustment(b"\n"), None);
        assert_eq!(parse_adjustment(b""), None);
        let mut out = [0u8; 8];
        let length = format_adjustment(AGENT_OOM_SCORE_ADJ, &mut out);
        assert_eq!(&out[..length], b"300");
        let length = format_adjustment(0, &mut out);
        assert_eq!(&out[..length], b"0");
    }

    /// The harness and a process it starts (its grandchild here) both start
    /// at the agent score, while the daemon's own score, which every other
    /// child it starts inherits, does not move.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_agent_tree_starts_with_the_agent_score_and_the_daemon_keeps_its_own() {
        let read_own = || {
            std::fs::read_to_string("/proc/self/oom_score_adj")
                .expect("readable")
                .trim()
                .parse::<i32>()
                .expect("number")
        };
        let daemon_before = read_own();
        let mut command = std::process::Command::new("sh");
        command.args([
            "-c",
            "cat /proc/self/oom_score_adj; sh -c 'cat /proc/self/oom_score_adj'",
        ]);
        as_agent(&mut command);
        let child = command.output().expect("sh");
        assert!(child.status.success());
        let text = String::from_utf8(child.stdout).expect("utf-8");
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        let expected = daemon_before.max(AGENT_OOM_SCORE_ADJ).to_string();
        assert_eq!(lines[0], expected, "the harness");
        assert_eq!(lines[1], expected, "a process the harness started");
        assert_eq!(read_own(), daemon_before, "the daemon was not moved");
        // A plain child of the daemon (a terminal, git) starts at its score.
        let plain = std::process::Command::new("cat")
            .arg("/proc/self/oom_score_adj")
            .output()
            .expect("cat");
        assert_eq!(
            String::from_utf8_lossy(&plain.stdout).trim(),
            daemon_before.to_string()
        );
    }
}
