//! Keeping one SSH forward up (ADR-142). The desktop shell owns an
//! `ssh -N -L 127.0.0.1:<port>:<daemon>` process per computer added over SSH,
//! started with the app and stopped when the computer is removed or the app
//! quits. When it ends (sleep, a network change, the host rebooting) it is
//! dialed again after a back-off (`flow::retry_delay`), at once when the app
//! asks (`reconnect`, which the view calls when it wakes), and on the same
//! local port while that port is free, so the app's address stays put.
//!
//! A forward through the person's live master (a host behind 2FA) is a mux
//! client holding a session open on its standard input, which this module
//! keeps open; when it ends, for any reason, the master is told to cancel
//! exactly that forward, so nothing outlives Remove.

use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::errors::{FailureKind, classify};
use super::flow::{self, ForwardState};
use super::runner::{self, ForwardCommand};

/// How long a new forward has to reach the daemon before it counts as failed.
pub const REACH_TIMEOUT: Duration = Duration::from_secs(20);

/// How often a running forward is looked at.
const POLL: Duration = Duration::from_millis(250);

/// Adaptive health-poll cadence while a new forward is coming up (ADR-163).
const STARTUP_POLL_STEPS_MS: [u64; 4] = [25, 50, 100, 250];

/// How long one health check through the forward may take.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

/// How long cancelling a forward in the person's master may take.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(10);

/// Builds the command for a local port; resolving it reads the person's SSH
/// config and looks for a live master, either of which may have changed
/// since the last dial.
pub type CommandFor = Box<dyn Fn(u16) -> Result<ForwardCommand, FailureKind> + Send>;

/// Hears every change: the state and the local port.
pub type Listener = Arc<dyn Fn(ForwardState, u16) + Send + Sync>;

#[derive(Default)]
struct Signal {
    stop: AtomicBool,
    kick: Mutex<bool>,
    wake: Condvar,
}

impl Signal {
    /// Sleeps for `delay`, or less when kicked or stopped. Returns whether
    /// it was stopped.
    fn sleep(&self, delay: Duration) -> bool {
        let deadline = Instant::now() + delay;
        let mut kicked = self
            .kick
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        while !*kicked && !self.stop.load(Ordering::SeqCst) {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            kicked = self
                .wake
                .wait_timeout(kicked, deadline - now)
                .unwrap_or_else(|poison| poison.into_inner())
                .0;
        }
        *kicked = false;
        self.stop.load(Ordering::SeqCst)
    }

    fn kick(&self) {
        *self
            .kick
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = true;
        self.wake.notify_all();
    }

    fn take_kick(&self) -> bool {
        std::mem::take(
            &mut *self
                .kick
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()),
        )
    }
}

/// One forward and the thread keeping it up.
pub struct Forward {
    signal: Arc<Signal>,
    status: Arc<Mutex<(ForwardState, u16)>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Forward {
    /// Starts keeping a forward up, preferring `port` on this computer.
    pub fn start(port: u16, command_for: CommandFor, listener: Listener) -> Self {
        let signal = Arc::new(Signal::default());
        let status = Arc::new(Mutex::new((ForwardState::Connecting, port)));
        let thread = {
            let signal = Arc::clone(&signal);
            let status = Arc::clone(&status);
            std::thread::Builder::new()
                .name("rein-ssh-forward".to_owned())
                .spawn(move || supervise(port, command_for, &signal, &status, &listener))
                .ok()
        };
        Self {
            signal,
            status,
            thread,
        }
    }

    /// The state and local port now.
    pub fn status(&self) -> (ForwardState, u16) {
        *self
            .status
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Dials again now: skips a back-off, or replaces a forward that no
    /// longer reaches the daemon (after the computer slept).
    pub fn reconnect(&self) {
        self.signal.kick();
    }

    /// Stops the forward and waits for its thread.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.signal.stop.store(true, Ordering::SeqCst);
        self.signal.kick();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn publish(
    status: &Mutex<(ForwardState, u16)>,
    listener: &Listener,
    state: ForwardState,
    port: u16,
) {
    let mut current = status.lock().unwrap_or_else(|poison| poison.into_inner());
    if *current == (state, port) {
        return;
    }
    *current = (state, port);
    drop(current);
    listener(state, port);
}

fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Ends the forward a master kept after its mux client: `ssh -O cancel`
/// for exactly this forward. A master that is gone has nothing to cancel.
fn cancel_in_master(program: &std::path::Path, cancel: Option<&[String]>) {
    if let Some(arguments) = cancel {
        let _ = runner::run(program, arguments, None, CANCEL_TIMEOUT);
    }
}

/// What ended one dial.
enum Ended {
    Stopped,
    Failed {
        reason: FailureKind,
        uptime: Duration,
    },
}

fn supervise(
    mut port: u16,
    command_for: CommandFor,
    signal: &Signal,
    status: &Mutex<(ForwardState, u16)>,
    listener: &Listener,
) {
    let mut failures = 0u32;
    loop {
        if signal.stop.load(Ordering::SeqCst) {
            break;
        }
        let ended = dial(&mut port, &command_for, signal, status, listener);
        let (reason, uptime) = match ended {
            Ended::Stopped => break,
            Ended::Failed { reason, uptime } => (reason, uptime),
        };
        failures = flow::failures_after(failures, uptime);
        let delay = flow::retry_delay(failures);
        publish(
            status,
            listener,
            ForwardState::Waiting {
                retry_in_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                reason,
            },
            port,
        );
        if signal.sleep(delay) {
            break;
        }
    }
    let port = status.lock().map(|current| current.1).unwrap_or(port);
    publish(status, listener, ForwardState::Stopped, port);
}

/// Opens one forward and keeps it until it ends.
fn dial(
    port: &mut u16,
    command_for: &CommandFor,
    signal: &Signal,
    status: &Mutex<(ForwardState, u16)>,
    listener: &Listener,
) -> Ended {
    // The kept port while it is free, else a new one; the app follows.
    *port = match runner::free_port(Some(*port)) {
        Ok(free) => free,
        Err(_) => {
            return Ended::Failed {
                reason: FailureKind::ForwardFailed,
                uptime: Duration::ZERO,
            };
        }
    };
    publish(status, listener, ForwardState::Connecting, *port);
    let forward = match command_for(*port) {
        Ok(command) => command,
        Err(reason) => {
            return Ended::Failed {
                reason,
                uptime: Duration::ZERO,
            };
        }
    };
    let ended = run_forward(port, &forward, signal, status, listener);
    // A master keeps the forward after its mux client exits, whatever ended
    // it: stopped, removed, dropped or replaced.
    cancel_in_master(&forward.program, forward.cancel.as_deref());
    ended
}

/// Runs one forward's command until it ends.
fn run_forward(
    port: &mut u16,
    forward: &ForwardCommand,
    signal: &Signal,
    status: &Mutex<(ForwardState, u16)>,
    listener: &Listener,
) -> Ended {
    let mut command = Command::new(&forward.program);
    command
        .args(&forward.args)
        .stdin(if forward.hold_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    runner::hide_console(&mut command);
    let mut child = match runner::spawn(&mut command) {
        Ok(child) => child,
        Err(error) => {
            return Ended::Failed {
                reason: if error.kind() == std::io::ErrorKind::NotFound {
                    FailureKind::SshMissing
                } else {
                    FailureKind::ForwardFailed
                },
                uptime: Duration::ZERO,
            };
        }
    };
    // Held for the life of this dial: the mux client's session reads it
    // until it closes, so its exit means the tunnel is gone.
    let _held_stdin = child.stdin.take();
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut pipe, &mut text);
            text
        })
    });
    let reason_of = |child: &mut Child, stderr: Option<std::thread::JoinHandle<String>>| {
        stop_child(child);
        let text = stderr
            .and_then(|thread| thread.join().ok())
            .unwrap_or_default();
        match classify(&text) {
            FailureKind::Other => FailureKind::ForwardFailed,
            kind => kind,
        }
    };

    // Up once the daemon answers through it.
    let started = Instant::now();
    let mut up_since: Option<Instant> = None;
    let mut startup_poll_step: usize = 0;
    // A kick that arrived before this dial is spent by it.
    signal.take_kick();
    loop {
        if signal.stop.load(Ordering::SeqCst) {
            stop_child(&mut child);
            return Ended::Stopped;
        }
        if let Ok(Some(_)) = child.try_wait() {
            let uptime = up_since.map(|since| since.elapsed()).unwrap_or_default();
            return Ended::Failed {
                reason: reason_of(&mut child, stderr),
                uptime,
            };
        }
        match up_since {
            None => {
                if runner::health(*port, HEALTH_TIMEOUT).is_some() {
                    up_since = Some(Instant::now());
                    publish(status, listener, ForwardState::Up, *port);
                } else if started.elapsed() >= REACH_TIMEOUT {
                    let _ = reason_of(&mut child, stderr);
                    return Ended::Failed {
                        reason: FailureKind::ForwardFailed,
                        uptime: Duration::ZERO,
                    };
                }
            }
            Some(since) => {
                // Asked to reconnect (the app woke): keep a forward that
                // still answers, replace one that does not.
                if signal.take_kick() && runner::health(*port, HEALTH_TIMEOUT).is_none() {
                    let _ = reason_of(&mut child, stderr);
                    return Ended::Failed {
                        reason: FailureKind::Unreachable,
                        // A forward that stopped answering starts its back-off over.
                        uptime: since.elapsed().max(flow::HEALTHY_AFTER),
                    };
                }
            }
        }
        if up_since.is_none() {
            let delay = Duration::from_millis(
                STARTUP_POLL_STEPS_MS[startup_poll_step.min(STARTUP_POLL_STEPS_MS.len() - 1)],
            );
            startup_poll_step = startup_poll_step.saturating_add(1);
            if signal.sleep(delay) {
                stop_child(&mut child);
                return Ended::Stopped;
            }
        } else {
            std::thread::sleep(POLL);
        }
    }
}

/// Held by every test that runs forwards: their health checks dial out from
/// ephemeral ports, which can land on the port another test just picked.
#[cfg(all(test, unix))]
pub(crate) static TEST_PORTS: Mutex<()> = Mutex::new(());

#[cfg(all(test, unix))]
pub(crate) fn hold_test_ports() -> std::sync::MutexGuard<'static, ()> {
    TEST_PORTS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn direct(program: &std::path::Path) -> ForwardCommand {
        ForwardCommand {
            program: program.to_path_buf(),
            args: Vec::new(),
            hold_stdin: false,
            cancel: None,
        }
    }

    /// Listens on the port a dial just picked, as `ssh -L` or a master
    /// would. `runner::free_port` found it with a probe socket it has closed,
    /// but a process another test spawns at that moment inherits a copy of
    /// that socket from its fork until its exec closes it, so the port can
    /// read busy for a fraction of a millisecond. A real `ssh` binds long
    /// after (and redials if it cannot); the fakes bind at once, so they
    /// wait the moment out instead of failing the dial.
    fn listen_on(port: u16) -> TcpListener {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match TcpListener::bind(("127.0.0.1", port)) {
                Ok(listener) => return listener,
                Err(error)
                    if error.kind() == std::io::ErrorKind::AddrInUse
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("port {port} stayed busy: {error}"),
            }
        }
    }

    /// A fake `ssh -N -L`: forwards nothing, but a tiny daemon answers
    /// `/healthz` on the port it was given until the fake exits.
    fn fake_forward(dir: &std::path::Path, exit_after_secs: u32) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("ssh");
        std::fs::write(
            &path,
            format!("#!/bin/sh\nsleep {exit_after_secs}\necho 'Connection closed by remote host' >&2\nexit 255\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Answers `/healthz` on `listener` until told to stop.
    fn daemon(listener: TcpListener) -> Arc<AtomicBool> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        listener.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        socket.set_nonblocking(false).unwrap();
                        let mut request = [0u8; 512];
                        let _ = socket.read(&mut request);
                        let body = r#"{"status":"ok","version":"2.7.0"}"#;
                        let _ = write!(
                            socket,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        );
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        stop
    }

    #[test]
    fn a_forward_comes_up_drops_and_is_dialed_again_until_stopped() {
        let _ports = hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        // The fake `ssh` stays up a second, then drops as a lost link does.
        let ssh = fake_forward(dir.path(), 1);
        let (events, received) = mpsc::channel();
        let listener: Listener = Arc::new(move |state, port| {
            let _ = events.send((state, port));
        });
        // Each dial gets a "daemon" on the port the forward was given, as a
        // real forward would make it answer there.
        let daemons = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::clone(&daemons);
        let forward = Forward::start(
            0,
            Box::new(move |port| {
                let socket = listen_on(port);
                started.lock().unwrap().push(daemon(socket));
                Ok(direct(&ssh))
            }),
            listener,
        );

        let mut states = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Ok((state, _)) = received.recv_timeout(Duration::from_millis(200)) {
                states.push(state);
                let waited = states
                    .iter()
                    .any(|state| matches!(state, ForwardState::Waiting { .. }));
                if waited && states.last() == Some(&ForwardState::Up) {
                    break;
                }
            }
        }
        forward.stop();
        for stop in daemons.lock().unwrap().iter() {
            stop.store(true, Ordering::SeqCst);
        }

        // Up, dropped by the fake's exit, then dialed again and up again.
        assert!(
            states.iter().any(|state| matches!(
                state,
                ForwardState::Waiting {
                    reason: FailureKind::Unreachable,
                    ..
                }
            )),
            "{states:?}"
        );
        assert_eq!(states.last(), Some(&ForwardState::Up), "{states:?}");
        assert!(daemons.lock().unwrap().len() >= 2, "dialed again");
        let last = received.try_iter().last().map(|(state, _)| state);
        assert_eq!(last, Some(ForwardState::Stopped));
    }

    #[test]
    fn a_forward_that_never_reaches_a_daemon_waits_and_stops_on_request() {
        let _ports = hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_forward(dir.path(), 0);
        let (events, received) = mpsc::channel();
        let forward = Forward::start(
            0,
            Box::new(move |_| Ok(direct(&ssh))),
            Arc::new(move |state, _| {
                let _ = events.send(state);
            }),
        );
        let waiting = (0..50).find_map(|_| {
            received
                .recv_timeout(Duration::from_millis(200))
                .ok()
                .filter(|state| matches!(state, ForwardState::Waiting { .. }))
        });
        assert!(waiting.is_some());
        let stopped_at = Instant::now();
        forward.stop();
        assert!(
            stopped_at.elapsed() < Duration::from_secs(2),
            "stop is prompt"
        );
        assert_eq!(received.try_iter().last(), Some(ForwardState::Stopped));
    }

    #[test]
    fn a_forward_through_a_master_holds_its_session_and_cancels_its_forward_on_stop() {
        let _ports = hold_test_ports();
        // The person's live master took the forward, so the port keeps
        // answering whatever the mux client does. The fake mux client is
        // `cat`: it exits at once unless its standard input is held open, as
        // `ssh -T … "sh -c 'exec cat >/dev/null'"` does. Held, the forward
        // stays Up without flapping; stopped (Remove), the master is told to
        // cancel exactly that forward.
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let ssh = dir.path().join("ssh");
        std::fs::write(
            &ssh,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$*\" in *'-O cancel'*) exit 0;; esac\nexec cat >/dev/null\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let master_port = Arc::new(Mutex::new(None::<(u16, Arc<AtomicBool>)>));
        let (events, received) = mpsc::channel();
        let forward = Forward::start(
            0,
            Box::new({
                let master_port = Arc::clone(&master_port);
                let ssh = ssh.clone();
                move |port| {
                    // The master answers on the forward's port for as long
                    // as it keeps it, independent of the mux client.
                    let mut master = master_port.lock().unwrap();
                    if master.is_none() {
                        let socket = listen_on(port);
                        *master = Some((port, daemon(socket)));
                    }
                    Ok(ForwardCommand {
                        program: ssh.clone(),
                        args: vec!["-T".into(), "mux".into()],
                        hold_stdin: true,
                        cancel: Some(vec![
                            "-O".into(),
                            "cancel".into(),
                            "-L".into(),
                            format!("127.0.0.1:{port}:127.0.0.1:47800"),
                        ]),
                    })
                }
            }),
            Arc::new(move |state, _| {
                let _ = events.send(state);
            }),
        );
        let up = (0..50).any(|_| {
            received
                .recv_timeout(Duration::from_millis(200))
                .is_ok_and(|state| state == ForwardState::Up)
        });
        assert!(up, "the forward comes up");
        // A mux client that exited would show here as a drop and a redial.
        std::thread::sleep(Duration::from_secs(2));
        let since: Vec<ForwardState> = received.try_iter().collect();
        assert!(since.is_empty(), "stays up without flapping: {since:?}");

        forward.stop();
        let (port, stop_master) = master_port.lock().unwrap().take().unwrap();
        stop_master.store(true, Ordering::SeqCst);
        let lines = std::fs::read_to_string(&log).unwrap();
        let cancels: Vec<&str> = lines
            .lines()
            .filter(|line| line.contains("-O cancel"))
            .collect();
        assert_eq!(
            cancels,
            vec![format!("-O cancel -L 127.0.0.1:{port}:127.0.0.1:47800").as_str()],
            "{lines}"
        );
        assert_eq!(
            lines.lines().filter(|line| line.contains("mux")).count(),
            1,
            "dialed once: {lines}"
        );
    }
}
