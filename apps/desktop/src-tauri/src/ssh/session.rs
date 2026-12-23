//! Which saved SSH forwards run (ADR-142).
//!
//! The shell starts none on its own. The normal desktop session asks for them
//! once the view knows it is not the demo (`ssh_forwards_run`); demo mode and
//! the dev mock stop every one (`ssh_forwards_stop`), so no `ssh` reaches the
//! person's hosts behind a demo. Asking again is harmless: a forward already
//! running is kept, and only the missing ones start.
//!
//! Quitting and an update install [`Forwards::close`] the registry: from then
//! on nothing starts a forward, so a start that was waiting for the lock, a
//! queued restore or an add finishing meanwhile can't leave an `ssh` running
//! behind an app that exits without another drain (the Windows installer).
//! An install that did not start [`Forwards::reopen`]s it, and only the
//! restore queued by that reopen may run.

use std::collections::HashMap;

use super::forward::Forward;
use super::store::SshComputer;

/// The forwards the shell keeps up, by computer id.
#[derive(Default)]
pub struct Forwards {
    running: HashMap<String, Forward>,
    /// No forward starts while closed.
    closed: bool,
    /// Goes up on every close and reopen, so a restore queued before either
    /// starts nothing.
    generation: u64,
}

/// What [`Forwards::start_one`] did.
pub enum StartOne {
    /// The registry is closed: nothing was started.
    Closed,
    /// The forward could not be started.
    Failed,
    /// Started and kept, with the forward it replaced.
    Started(Option<Forward>),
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
        if self.closed {
            return 0;
        }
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

    /// [`Forwards::run`] for a restore queued when the registry reopened in
    /// `generation`: nothing starts once it closed or reopened since.
    pub fn run_in<'a>(
        &mut self,
        generation: u64,
        computers: impl IntoIterator<Item = &'a SshComputer>,
        start: impl FnMut(&SshComputer) -> Option<Forward>,
    ) -> usize {
        if generation != self.generation {
            return 0;
        }
        self.run(computers, start)
    }

    /// Takes every forward out, for the caller to stop outside its lock: the
    /// app entered demo mode.
    pub fn take_all(&mut self) -> Vec<Forward> {
        self.running.drain().map(|(_, forward)| forward).collect()
    }

    /// Closes the registry to new forwards and takes every forward out, for
    /// the caller to stop outside its lock: the app is quitting or installing
    /// an update.
    pub fn close(&mut self) -> Vec<Forward> {
        self.closed = true;
        self.generation = self.generation.wrapping_add(1);
        self.take_all()
    }

    /// Opens the registry again after [`Forwards::close`] (an update install
    /// that did not start). Returns the generation a queued restore passes to
    /// [`Forwards::run_in`].
    pub fn reopen(&mut self) -> u64 {
        self.closed = false;
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// Starts `id`'s forward with `start` (a computer just added, or its
    /// daemon moved) and keeps it, unless the registry is closed. The caller
    /// holds the registry's lock, so a close either takes this forward or
    /// comes first and `start` never runs.
    pub fn start_one(&mut self, id: &str, start: impl FnOnce() -> Option<Forward>) -> StartOne {
        if self.closed {
            return StartOne::Closed;
        }
        match start() {
            Some(forward) => StartOne::Started(self.running.insert(id.to_owned(), forward)),
            None => StartOne::Failed,
        }
    }

    /// The computer woke from sleep: every forward checks that it still
    /// answers (and is replaced if not), and one waiting to dial again dials
    /// now. Returns how many there are.
    pub fn wake(&self) -> usize {
        for forward in self.running.values() {
            forward.reconnect();
        }
        self.running.len()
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
                Default::default(),
                Box::new(move |_port| {
                    Ok(ForwardCommand {
                        password: None,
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
    fn a_closed_registry_starts_nothing_until_it_reopens() {
        let _ports = crate::ssh::forward::hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let (ssh, log) = fake_ssh(dir.path());
        let computers = [saved("c1")];
        let mut forwards = Forwards::default();
        // An update install closed it: the view asking, an add finishing or
        // a moved daemon all start nothing.
        assert!(forwards.close().is_empty());
        assert_eq!(forwards.run(&computers, starter(&ssh)), 0);
        let mut called = false;
        assert!(matches!(
            forwards.start_one("c1", || {
                called = true;
                None
            }),
            StartOne::Closed
        ));
        assert!(!called, "a closed registry never calls start");
        std::thread::sleep(Duration::from_millis(300));
        assert!(pids(&log).is_empty(), "no ssh ran: {:?}", pids(&log));

        // The install did not start: the restore it queued runs.
        let generation = forwards.reopen();
        assert_eq!(forwards.run_in(generation, &computers, starter(&ssh)), 1);
        assert_eq!(wait_for_spawns(&log, 1).len(), 1);
        stop(&mut forwards);
    }

    #[test]
    fn a_restore_queued_before_a_quit_starts_nothing() {
        let _ports = crate::ssh::forward::hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let (ssh, log) = fake_ssh(dir.path());
        let computers = [saved("c1")];
        let mut forwards = Forwards::default();
        let _ = forwards.close();
        let queued = forwards.reopen();
        // The person quits before the queued restore runs.
        let _ = forwards.close();
        assert_eq!(forwards.run_in(queued, &computers, starter(&ssh)), 0);
        // Or a second install stopped and restored them meanwhile: the first
        // restore is stale and leaves that one's work alone.
        let current = forwards.reopen();
        assert_eq!(forwards.run_in(queued, &computers, starter(&ssh)), 0);
        std::thread::sleep(Duration::from_millis(300));
        assert!(pids(&log).is_empty(), "no ssh ran: {:?}", pids(&log));
        assert_eq!(forwards.run_in(current, &computers, starter(&ssh)), 1);
        assert_eq!(wait_for_spawns(&log, 1).len(), 1);
        stop(&mut forwards);
    }

    #[test]
    fn a_start_paused_across_a_stop_is_stopped_with_the_rest() {
        use std::sync::{Barrier, Mutex};
        let _ports = crate::ssh::forward::hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let (ssh, log) = fake_ssh(dir.path());
        let forwards = Arc::new(Mutex::new(Forwards::default()));
        let paused = Arc::new(Barrier::new(2));
        // An add is starting its forward when the update install stops the
        // children: the stop waits for it and then stops it too.
        let adding = {
            let forwards = forwards.clone();
            let paused = paused.clone();
            let ssh = ssh.clone();
            std::thread::spawn(move || {
                let mut registry = forwards.lock().unwrap();
                let started = registry.start_one("c1", || {
                    paused.wait();
                    std::thread::sleep(Duration::from_millis(200));
                    starter(&ssh)(&saved("c1"))
                });
                assert!(matches!(started, StartOne::Started(None)));
            })
        };
        paused.wait();
        let stopped = forwards.lock().unwrap().close();
        adding.join().unwrap();
        assert_eq!(stopped.len(), 1, "the stop took the paused start's forward");
        let spawned = wait_for_spawns(&log, 1);
        for forward in stopped {
            forward.stop();
        }
        assert!(
            spawned.iter().all(|pid| !alive(pid)),
            "its ssh ended: {spawned:?}"
        );
        // And nothing starts after the stop.
        let mut registry = forwards.lock().unwrap();
        assert!(matches!(
            registry.start_one("c2", || starter(&ssh)(&saved("c2"))),
            StartOne::Closed
        ));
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
