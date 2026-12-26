//! Whether a shell nobody is typing in is running something (ADR-258).
//!
//! Pure: [`super::TerminalManager`] reads the process table and this module
//! decides. A shell waiting at its prompt has started nothing that does work,
//! but it can have helpers: a prompt theme's git daemon, or a copy of the
//! shell itself forked for an asynchronous prompt.
//!
//! Closing a terminal ends its whole workload, so a program that left the
//! shell's tree (a tmux server, a `setsid` job) counts like its children.

use std::collections::{HashMap, HashSet};

use rein_harness::resources::Member;

use crate::local_servers::scan::ProcessRow;

/// Prompt helpers that live as long as their shell, by the start of their
/// name: powerlevel10k's `gitstatusd-linux-x86_64`.
const HELPERS: &[&str] = &["gitstatusd"];

/// Programs that leave the shell's tree to serve it from the background and
/// never end by themselves: key agents a profile starts, and git's file
/// watcher and maintenance. As the shell's own children they are commands.
const DAEMONS: &[&str] = &["ssh-agent", "gpg-agent", "keyboxd", "scdaemon", "git"];

/// Shells whose process carries their own name.
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ash", "ksh", "mksh", "tcsh", "csh", "nu", "pwsh",
    "elvish", "busybox",
];

/// The longest process name Linux keeps (`TASK_COMM_LEN` less its NUL).
const LINUX_NAME_LEN: usize = 15;

/// A program's name as a process table may show it: lowercased, without its
/// folder, a login shell's leading `-` or a Windows `.exe`.
fn program(name: &str) -> String {
    let name = name
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .trim_start_matches('-')
        .to_ascii_lowercase();
    match name.strip_suffix(".exe") {
        Some(stem) => stem.to_owned(),
        None => name,
    }
}

/// Whether the process table cannot show what `shell` runs: `wsl.exe` starts
/// it inside the distribution's own system.
pub(super) fn is_opaque(shell: &str) -> bool {
    program(shell) == "wsl"
}

/// The process table, by process and by parent.
pub(super) struct Processes<'a> {
    rows: HashMap<u32, &'a ProcessRow>,
    children: HashMap<u32, Vec<&'a ProcessRow>>,
}

impl<'a> Processes<'a> {
    pub(super) fn of(table: &'a [ProcessRow]) -> Self {
        let mut rows = HashMap::new();
        let mut children: HashMap<u32, Vec<&ProcessRow>> = HashMap::new();
        for row in table {
            rows.insert(row.pid, row);
            children.entry(row.ppid).or_default().push(row);
        }
        Self { rows, children }
    }

    /// Whether the shell `shell` with process `pid` runs a command, in the
    /// foreground, as a job or as a program that left its tree. `members` are
    /// the processes of the terminal's workload, where the system tracks it.
    ///
    /// A descendant with the shell's own name is not a command by itself (a
    /// prompt's worker, the launcher a Windows terminal starts through, Git
    /// Bash's `bash.exe` that starts another), but whatever it runs is. The
    /// table's own name for the shell counts too: a wrapped shell runs as
    /// something like `.zsh-wrapped`.
    pub(super) fn runs_command(&self, pid: u32, shell: &str, members: &[Member]) -> bool {
        let shell = program(shell);
        let shown = self.rows.get(&pid).and_then(|row| row.name.as_deref());
        let shown = shown.map(program);
        let same_shell = |name: &str| {
            name == shell
                || shown.as_deref() == Some(name)
                || (name.len() == LINUX_NAME_LEN && shell.starts_with(name))
        };
        if self.replaced(pid, &shell) {
            return true;
        }
        let is_helper = |name: &str| HELPERS.iter().any(|helper| name.starts_with(helper));
        let mut seen = HashSet::from([pid]);
        // Each with whether it belongs to a helper, whose children do too.
        let mut next = vec![(pid, false)];
        while let Some((parent, helps)) = next.pop() {
            for child in self.children.get(&parent).into_iter().flatten() {
                if !seen.insert(child.pid) {
                    continue;
                }
                let name = child.name.as_deref().map(program).unwrap_or_default();
                let helps = helps || is_helper(&name);
                if !helps && !same_shell(&name) {
                    return true;
                }
                next.push((child.pid, helps));
            }
        }
        // What left the tree is no prompt's worker, even as a copy of the
        // shell. Without a tracked workload, the close still ends the shell's
        // own process group.
        let tracked = members.iter().filter_map(|member| {
            let row = self.rows.get(&member.pid)?;
            let reused = matches!(
                (member.start, row.identity),
                (Some(start), Some(identity)) if start != identity
            );
            (!reused).then_some(*row)
        });
        let grouped = self
            .rows
            .values()
            .filter(|row| row.pgid == Some(pid))
            .copied();
        tracked.chain(grouped).any(|row| {
            let name = row.name.as_deref().map(program).unwrap_or_default();
            !seen.contains(&row.pid) && !is_helper(&name) && !DAEMONS.contains(&name.as_str())
        })
    }

    /// Whether the process `pid`, which started as `shell`, is another program
    /// now (`exec vim`). Only where a process can become another one, which a
    /// table that shows process groups says, and only for a shell whose own
    /// name the table shows.
    fn replaced(&self, pid: u32, shell: &str) -> bool {
        let Some(row) = self.rows.get(&pid).filter(|row| row.pgid.is_some()) else {
            return false;
        };
        let Some(name) = row.name.as_deref().map(program) else {
            return false;
        };
        // Nix starts `zsh` as `.zsh-wrapped`.
        let name = name.trim_start_matches('.');
        let name = name.split_once("-wrap").map_or(name, |(name, _)| name);
        SHELLS.contains(&shell) && !SHELLS.contains(&name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, ppid: u32, name: &str) -> ProcessRow {
        ProcessRow {
            pid,
            ppid,
            name: Some(name.to_owned()),
            ..ProcessRow::default()
        }
    }

    #[test]
    fn a_shell_at_its_prompt_is_idle_whatever_helpers_it_has() {
        let rows = [
            row(10, 1, "zsh"),
            row(11, 10, "gitstatusd-linu"),
            row(12, 10, "zsh"),
            row(20, 1, "bash"),
            row(21, 20, "node"),
            row(30, 1, ".fish-wrapped"),
            row(31, 30, ".fish-wrapped"),
        ];
        let processes = Processes::of(&rows);
        assert!(!processes.runs_command(10, "/bin/zsh", &[]));
        assert!(processes.runs_command(20, "/bin/bash", &[]));
        assert!(!processes.runs_command(30, "/run/current-system/sw/bin/fish", &[]));
        // Nothing is known of a shell that is gone.
        assert!(!processes.runs_command(99, "/bin/zsh", &[]));
    }

    #[test]
    fn a_command_counts_below_a_copy_of_the_shell() {
        let rows = [
            // macOS shows a login shell with a dash.
            row(10, 1, "-zsh"),
            row(11, 10, "-zsh"),
            row(12, 11, "sleep"),
            // Windows: the launcher, then Git Bash's two processes.
            row(20, 1, "reind"),
            row(21, 20, "bash"),
            row(22, 21, "bash"),
            row(30, 1, "reind"),
            row(31, 30, "bash"),
            row(32, 31, "bash"),
            row(33, 32, "vim"),
        ];
        let processes = Processes::of(&rows);
        let git_bash = "C:\\Program Files\\Git\\bin\\bash.exe";
        assert!(processes.runs_command(10, "/bin/zsh", &[]));
        assert!(!processes.runs_command(20, git_bash, &[]));
        assert!(processes.runs_command(30, git_bash, &[]));
    }

    fn members(pids: &[u32]) -> Vec<Member> {
        pids.iter()
            .map(|pid| Member {
                pid: *pid,
                start: None,
            })
            .collect()
    }

    /// `tmux` detached, `setsid ./serve &`: closing the terminal ends them, so
    /// they count although they are no longer below the shell.
    #[test]
    fn a_program_that_left_the_shell_s_tree_counts() {
        let rows = [
            row(10, 1, "zsh"),
            row(11, 10, "gitstatusd"),
            row(12, 11, "sh"),
            row(20, 1, "tmux: server"),
            row(21, 20, "zsh"),
            row(30, 1, "ssh-agent"),
            row(31, 1, "git"),
            row(40, 1, "zsh"),
        ];
        let processes = Processes::of(&rows);
        let runs = |pids: &[u32]| processes.runs_command(10, "/bin/zsh", &members(pids));
        assert!(runs(&[10, 11, 20, 21]));
        assert!(runs(&[10, 40]), "a script of the shell's own kind");
        assert!(!runs(&[10, 11, 12]), "a helper's child is no command");
        assert!(!runs(&[10, 30, 31]), "daemons that serve the shell");
        assert!(!runs(&[10, 99]), "a member that is gone");
    }

    #[test]
    fn a_pid_reused_since_the_sample_is_not_the_terminal_s() {
        let rows = [
            row(10, 1, "zsh"),
            ProcessRow {
                identity: Some(700),
                ..row(20, 1, "node")
            },
        ];
        let processes = Processes::of(&rows);
        let sampled = |start| {
            [Member {
                pid: 20,
                start: Some(start),
            }]
        };
        assert!(!processes.runs_command(10, "/bin/zsh", &sampled(500)));
        assert!(processes.runs_command(10, "/bin/zsh", &sampled(700)));
    }

    /// The close signals the shell's group too, whether or not the system
    /// tracks the workload.
    #[test]
    fn an_orphan_in_the_shell_s_group_counts() {
        let grouped = |pid, name, pgid| ProcessRow {
            pgid: Some(pgid),
            ..row(pid, 1, name)
        };
        let rows = [
            grouped(10, "zsh", 10),
            grouped(20, "node", 10),
            grouped(30, "zsh", 30),
            grouped(40, "node", 40),
        ];
        let processes = Processes::of(&rows);
        assert!(processes.runs_command(10, "/bin/zsh", &[]));
        assert!(!processes.runs_command(30, "/bin/zsh", &[]));
    }

    #[test]
    fn a_shell_replaced_by_a_program_runs_it() {
        let shown_as = |name: &str, shell: &str| {
            let rows = [ProcessRow {
                pgid: Some(10),
                ..row(10, 1, name)
            }];
            Processes::of(&rows).runs_command(10, shell, &[])
        };
        assert!(shown_as("vim", "/bin/zsh"));
        assert!(!shown_as("-zsh", "/bin/zsh"));
        assert!(!shown_as("fish", "/bin/bash"), "exec fish");
        assert!(!shown_as(".zsh-wrapped", "/run/current-system/sw/bin/zsh"));
        // A shell written in Python never shows its own name.
        assert!(!shown_as("python3", "/usr/bin/xonsh"));
    }

    #[test]
    fn a_process_table_with_a_loop_ends() {
        let rows = [row(10, 11, "zsh"), row(11, 10, "zsh")];
        assert!(!Processes::of(&rows).runs_command(10, "zsh", &[]));
    }

    #[test]
    fn a_wsl_shell_cannot_be_seen_into() {
        assert!(is_opaque("C:\\WINDOWS\\System32\\wsl.exe"));
        assert!(!is_opaque("/bin/bash"));
    }
}
