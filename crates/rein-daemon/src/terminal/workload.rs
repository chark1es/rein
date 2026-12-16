//! portable-pty has no suspended spawn / pre-exec hook. Launch the daemon
//! binary in a small waiting mode, attach it, then release the real command.
//! No shell quoting or control data on the terminal's stdin.
use portable_pty::{Child, CommandBuilder};
use rein_harness::resources::Tree;
use std::io;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

static LAUNCHER: OnceLock<std::path::PathBuf> = OnceLock::new();
const FLAG: &str = "--rein-pty-exec";

/// Called before building the runtime. Only the reind executable supports
/// the trampoline. Library embeddings keep their own PTY launcher.
pub fn init_launcher(executable: std::path::PathBuf) -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(FLAG)) {
        let _ = LAUNCHER.set(executable);
        return Ok(());
    }
    let path = args
        .next()
        .ok_or_else(|| io::Error::other("missing terminal gate"))?;
    let shell = args
        .next()
        .ok_or_else(|| io::Error::other("missing terminal shell"))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::path::Path::new(&path).is_file() {
        if Instant::now() >= deadline {
            return Err(io::Error::other("terminal workload assignment timed out"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut command = std::process::Command::new(shell);
    command.args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: lower only this worker's scheduling priority.
        unsafe {
            libc::nice(5);
        }
        Err(command.exec())
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{
            CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler,
        };
        // Console events are broadcast to the shell and this waiting parent.
        // A custom handler is local to the parent. Setting the inherited
        // ignore-Ctrl+C flag instead would also disable shell interrupts.
        unsafe extern "system" fn handle_interrupt(event: u32) -> i32 {
            i32::from(matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT))
        }
        // SAFETY: a static handler with no shared state or allocations.
        if unsafe { SetConsoleCtrlHandler(Some(handle_interrupt), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        std::process::exit(command.status()?.code().unwrap_or(1))
    }
}

pub(super) struct Workload {
    tree: Arc<Tree>,
    gate: tempfile::TempDir,
}

impl Workload {
    pub(super) fn command(family: &str, shell: &str) -> io::Result<(CommandBuilder, Option<Self>)> {
        let Some(launcher) = LAUNCHER.get() else {
            return Ok((CommandBuilder::new(shell), None));
        };
        let tree = Tree::prepare(family)?;
        let gate = tempfile::tempdir()?;
        let mut command = CommandBuilder::new(launcher);
        command.arg(FLAG);
        command.arg(gate.path().join("ready"));
        command.arg(shell);
        Ok((command, Some(Self { tree, gate })))
    }

    pub(super) fn prepare_close(&self) {
        #[cfg(unix)]
        self.tree.capture_descendants();
    }

    pub(super) fn release(&self, child: &dyn Child) -> io::Result<()> {
        let pid = child
            .process_id()
            .ok_or_else(|| io::Error::other("terminal process has no pid"))?;
        #[cfg(windows)]
        self.tree.attach(pid, child.as_raw_handle(), false)?;
        #[cfg(unix)]
        self.tree.attach(pid, true)?;
        std::fs::write(self.gate.path().join("ready"), [])
    }
}

impl Drop for Workload {
    fn drop(&mut self) {
        self.tree.failure();
        self.tree.end();
    }
}
