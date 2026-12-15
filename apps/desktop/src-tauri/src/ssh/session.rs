//! Which saved SSH forwards run (ADR-142).
//!
//! The shell starts none on its own. The normal desktop session asks for them
//! once the view knows it is not the demo (`ssh_forwards_run`); demo mode and
//! the dev mock stop every one (`ssh_forwards_stop`), so no `ssh` reaches the
//! person's hosts behind a demo. Asking again is harmless: a forward already
//! running is kept, and only the missing ones start.

use std::collections::HashMap;

use super::forward::Forward;
use super::store::SshComputer;

/// The forwards the shell keeps up, by computer id.
#[derive(Default)]
pub struct Forwards {
    running: HashMap<String, Forward>,
}

impl Forwards {
    /// The normal session asked: starts the forward of every saved computer
    /// that has none running. `start` gives `None` for one it cannot start.
    /// Returns how many started.
    pub fn run<'a>(
        &mut self,
        computers: impl IntoIterator<Item = &'a SshComputer>,
        mut start: impl FnMut(&SshComputer) -> Option<Forward>,
    ) -> usize {
        let mut started = 0;
        for computer in computers {
            if self.running.contains_key(&computer.id) {
                continue;
            }
            if let Some(forward) = start(computer) {
                self.running.insert(computer.id.clone(), forward);
                started += 1;
            }
        }
        started
    }

    /// Takes every forward out, for the caller to stop outside its lock: the
    /// app entered demo mode, or is quitting.
    pub fn take_all(&mut self) -> Vec<Forward> {
        self.running.drain().map(|(_, forward)| forward).collect()
    }

    /// Keeps `forward` for `id` (a computer just added, or its daemon moved),
    /// handing back the one it replaces.
    pub fn insert(&mut self, id: String, forward: Forward) -> Option<Forward> {
        self.running.insert(id, forward)
    }

    pub fn get(&self, id: &str) -> Option<&Forward> {
        self.running.get(id)
    }

    pub fn remove(&mut self, id: &str) -> Option<Forward> {
        self.running.remove(id)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::ssh::runner::ForwardCommand;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// A fake `ssh` that writes its pid to `log` each time it runs, then
    /// holds the forward open until it is killed.
    fn fake_ssh(dir: &Path) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("spawned");
        let ssh = dir.join("ssh");
        std::fs::write(
            &ssh,
            format!("#!/bin/sh\necho $$ >> '{}'\nexec sleep 30\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        (ssh, log)
    }

    fn saved(id: &str) -> SshComputer {
        SshComputer {
            id: id.to_owned(),
            target: "me@box".to_owned(),
            label: "box".to_owned(),
            remote_host: "127.0.0.1".to_owned(),
            remote_port: 47800,
            local_port: 0,
            daemon_key: "ab".repeat(32),
            added_at: 0,
            binary: None,
        }
    }

    /// How the shell starts one computer's forward, with the fake `ssh`.
    fn starter(ssh: &Path) -> impl FnMut(&SshComputer) -> Option<Forward> + '_ {
        move |_computer| {
            let program = ssh.to_path_buf();
            Some(Forward::start(
                0,
                Box::new(move |_port| {
                    Ok(ForwardCommand {
                        program: program.clone(),
                        args: Vec::new(),
                        hold_stdin: false,
                        cancel: None,
                    })
                }),
                Arc::new(|_, _| {}),
            ))
        }
    }

    fn pids(log: &Path) -> Vec<String> {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn wait_for_spawns(log: &Path, count: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let spawned = pids(log);
            if spawned.len() >= count {
                return spawned;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        pids(log)
    }

    fn alive(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn stop(forwards: &mut Forwards) {
        for forward in forwards.take_all() {
            forward.stop();
        }
    }

    #[test]
    fn a_demo_start_spawns_no_ssh_for_a_saved_computer() {
        let _ports = crate::ssh::forward::hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let (_ssh, log) = fake_ssh(dir.path());
        // The shell started with a saved computer, and the view said demo.
        let mut forwards = Forwards::default();
        stop(&mut forwards);
        std::thread::sleep(Duration::from_millis(500));
        assert!(pids(&log).is_empty(), "no ssh ran: {:?}", pids(&log));
        assert!(forwards.get("c1").is_none());
    }

    #[test]
    fn normal_then_demo_stops_the_forwards() {
        let _ports = crate::ssh::forward::hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let (ssh, log) = fake_ssh(dir.path());
        let computers = [saved("c1"), saved("c2")];
        let mut forwards = Forwards::default();
        assert_eq!(forwards.run(&computers, starter(&ssh)), 2);
        let spawned = wait_for_spawns(&log, 2);
        assert_eq!(spawned.len(), 2, "{spawned:?}");
        assert!(spawned.iter().all(|pid| alive(pid)));

        // The app reloads into demo mode.
        stop(&mut forwards);
        assert!(
            spawned.iter().all(|pid| !alive(pid)),
            "every ssh ended: {spawned:?}"
        );
        assert!(forwards.get("c1").is_none() && forwards.get("c2").is_none());
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(pids(&log), spawned, "and none dialed again");
    }

    #[test]
    fn demo_then_normal_starts_them_once() {
        let _ports = crate::ssh::forward::hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let (ssh, log) = fake_ssh(dir.path());
        let computers = [saved("c1")];
        let mut forwards = Forwards::default();
        stop(&mut forwards);
        assert!(pids(&log).is_empty());

        // The app leaves the demo: the normal session asks for its forwards.
        assert_eq!(forwards.run(&computers, starter(&ssh)), 1);
        let spawned = wait_for_spawns(&log, 1);
        assert_eq!(spawned.len(), 1, "{spawned:?}");
        // A second ask (the view reloaded) keeps the running one.
        assert_eq!(forwards.run(&computers, starter(&ssh)), 0);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(pids(&log), spawned, "not dialed twice");
        stop(&mut forwards);
    }
}
