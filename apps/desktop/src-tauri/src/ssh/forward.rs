//! Keeping one SSH forward up (ADR-142). The desktop shell owns an
//! `ssh -N -L 127.0.0.1:<port>:<daemon>` process per computer added over SSH,
//! started with the app and stopped when the computer is removed or the app
//! quits. When it ends (sleep, a network change, the host rebooting) it is
//! dialed again after a back-off (`flow::retry_delay`), at once when asked
//! (`reconnect`: the computer woke from sleep (`wake`), or the view asked),
//! and on the same local port while that port is free, so the app's address
//! stays put.
//!
//! A dial has two budgets, as T3 Code's (#33554, #35418): `ssh` first has
//! [`Timing::bind`] to connect (`ConnectTimeout` per address, auth, a
//! `ProxyCommand`) and bind the local port, and only then does the daemon
//! have [`Timing::reach`] to answer through it. Each check and each pause is
//! cut to what is left of its budget, so neither is ever overrun. One check
//! through the forward pays several link round trips, so it gets seconds,
//! more after one runs out of time.
//!
//! A forward that is up is checked again when the computer wakes: with a
//! budget scaled to the last answer's time, twice, before it is replaced
//! (#35874). A refused connection replaces it at once; a check that only
//! timed out is one failed check. A forward that no longer answers is
//! replaced at most two checks after the wake (up to about 40 s when its
//! last answer was slow).
//!
//! `ssh` leads a process group of its own (a job object on Windows), and
//! ending a forward ends it, so a `ProxyCommand` helper never outlives it
//! (`process`).
//!
//! A forward through the person's live master (a host behind 2FA) is a mux
//! client holding a session open on its standard input, which this module
//! keeps open; when it ends, for any reason, the master is told to cancel
//! exactly that forward, so nothing outlives Remove.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use super::askpass::{Askpass, Auth, Password};
use super::errors::{FailureKind, classify};
use super::flow::{self, ForwardState};
use super::process;
use super::runner::{self, ForwardCommand, Probe};

/// The budgets of one dial.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// How long `ssh` may take to connect and bind the local port: a few
    /// dead addresses at `ConnectTimeout` each, sign-in, a slow
    /// `ProxyCommand`.
    pub bind: Duration,
    /// How long the daemon has to answer once the port is bound.
    pub reach: Duration,
    /// The first check's budget through the forward: about four round trips
    /// of a one-second link.
    pub probe: Duration,
    /// The most one check may take; a check that runs out of time doubles
    /// the next one's budget up to this.
    pub probe_max: Duration,
}

impl Timing {
    /// The budgets every forward uses.
    pub const DEFAULT: Self = Self {
        bind: Duration::from_secs(60),
        reach: Duration::from_secs(20),
        probe: Duration::from_secs(5),
        probe_max: Duration::from_secs(20),
    };

    /// The longest a dial can take to come up or fail.
    pub const fn dial(&self) -> Duration {
        self.bind
            .saturating_add(self.reach)
            .saturating_add(self.probe_max)
    }

    /// One wake check's budget: four times the last answer's time, within
    /// the probe limits.
    fn wake_check(&self, last_answer: Duration) -> Duration {
        last_answer
            .saturating_mul(4)
            .clamp(self.probe, self.probe_max)
    }
}

/// How long a new forward may take to come up or fail, at most.
pub const DIAL_TIMEOUT: Duration = Timing::DEFAULT.dial();

/// How often a running forward is looked at.
const POLL: Duration = Duration::from_millis(250);

/// Adaptive health-poll cadence while a new forward is coming up (ADR-178).
const STARTUP_POLL_STEPS_MS: [u64; 4] = [25, 50, 100, 250];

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
    auth: Auth,
    stop: AtomicBool,
    kick: Mutex<bool>,
    wake: Condvar,
}

impl Signal {
    /// Waits for a kick or stop, optionally with a deadline.
    fn sleep(&self, delay: Option<Duration>) -> bool {
        let deadline = delay.map(|delay| Instant::now() + delay);
        let mut kicked = self
            .kick
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        while !*kicked && !self.stop.load(Ordering::SeqCst) {
            let Some(deadline) = deadline else {
                kicked = self.wake.wait(kicked).unwrap_or_else(|p| p.into_inner());
                continue;
            };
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
    pub fn start(port: u16, auth: Auth, command_for: CommandFor, listener: Listener) -> Self {
        Self::start_timed(port, auth, command_for, listener, Timing::DEFAULT)
    }

    /// [`Forward::start`] with its own budgets.
    pub fn start_timed(
        port: u16,
        auth: Auth,
        command_for: CommandFor,
        listener: Listener,
        timing: Timing,
    ) -> Self {
        let signal = Arc::new(Signal {
            auth,
            ..Signal::default()
        });
        let status = Arc::new(Mutex::new((ForwardState::Connecting, port)));
        let thread = {
            let signal = Arc::clone(&signal);
            let status = Arc::clone(&status);
            std::thread::Builder::new()
                .name("rein-ssh-forward".to_owned())
                .spawn(move || supervise(port, command_for, &signal, &status, &listener, timing))
                .ok()
        };
        Self {
            signal,
            status,
            thread,
        }
    }

    pub fn auth(&self) -> Auth {
        self.signal.auth.clone()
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
    timing: Timing,
) {
    let mut failures = 0u32;
    loop {
        if signal.stop.load(Ordering::SeqCst) {
            break;
        }
        // This dial consumes any earlier wake request.
        signal.take_kick();
        let (ended, attempted) = dial(&mut port, &command_for, signal, status, listener, timing);
        let (reason, uptime) = match ended {
            Ended::Stopped => break,
            Ended::Failed { reason, uptime } => (reason, uptime),
        };
        failures = flow::failures_after(failures, uptime);
        // Keys may become available as the agent unlocks. Only a refused
        // password pauses retries, and only that password is forgotten.
        let rejected = attempted.filter(|_| reason == FailureKind::AuthNeeded);
        if let Some(password) = &rejected {
            signal.auth.clear_if(password);
        }
        // Startup polling can consume a wake request. If the user signed in
        // during the failed dial, try the replacement before going to sleep.
        if reason == FailureKind::AuthNeeded && signal.auth.current().is_some() {
            continue;
        }
        let needs_login = rejected.is_some();
        let delay = flow::retry_delay(failures);
        publish(
            status,
            listener,
            ForwardState::Waiting {
                retry_in_ms: if needs_login {
                    0
                } else {
                    u64::try_from(delay.as_millis()).unwrap_or(u64::MAX)
                },
                reason,
            },
            port,
        );
        if signal.sleep((!needs_login).then_some(delay)) {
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
    timing: Timing,
) -> (Ended, Option<Weak<Password>>) {
    // The kept port while it is free, else a new one; the app follows.
    *port = match runner::free_port(Some(*port)) {
        Ok(free) => free,
        Err(_) => {
            return (
                Ended::Failed {
                    reason: FailureKind::ForwardFailed,
                    uptime: Duration::ZERO,
                },
                None,
            );
        }
    };
    publish(status, listener, ForwardState::Connecting, *port);
    // Resolving an alias can itself refuse an old password.
    let resolving = signal.auth.current();
    let mut forward = match command_for(*port) {
        Ok(command) => command,
        Err(reason) => {
            return (
                Ended::Failed {
                    reason,
                    uptime: Duration::ZERO,
                },
                resolving,
            );
        }
    };
    let attempted = forward.password.as_ref().map(Arc::downgrade);
    let ended = run_forward(*port, &mut forward, signal, status, listener, timing);
    // A master keeps the forward after its mux client exits, whatever ended
    // it: stopped, removed, dropped or replaced.
    cancel_in_master(&forward.program, forward.cancel.as_deref());
    (ended, attempted)
}

/// Whether a forward still answers on a wake: a check with `budget` (scaled
/// to the last answer's time), and a second one before giving up on a forward
/// whose port still listens. A refused connection means the forward is gone
/// and is replaced at once; a check that timed out or could not connect for
/// another reason is only one failed check. Returns the answer's time when it
/// does.
fn still_answers(
    budget: Duration,
    check: &mut dyn FnMut(Duration) -> Probe,
) -> Result<Option<Duration>, Stopped> {
    for _ in 0..2 {
        let began = Instant::now();
        match check(budget) {
            Probe::Up(_) => return Ok(Some(began.elapsed())),
            Probe::Cancelled => return Err(Stopped),
            // Nothing listens any more: the forward is gone.
            Probe::Closed => return Ok(None),
            Probe::NoAnswer { .. } | Probe::NoConnection => {}
        }
    }
    Ok(None)
}

/// A stop arrived during a check.
struct Stopped;

/// Runs one forward's command until it ends.
fn run_forward(
    port: u16,
    forward: &mut ForwardCommand,
    signal: &Signal,
    status: &Mutex<(ForwardState, u16)>,
    listener: &Listener,
    timing: Timing,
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
    let Ok(mut askpass) = Askpass::prepare(&mut command, forward.password.take()) else {
        return Ended::Failed {
            reason: FailureKind::AuthNeeded,
            uptime: Duration::ZERO,
        };
    };
    runner::hide_console(&mut command);
    let mut child = match process::spawn(&mut command) {
        Ok(owned) => owned,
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
    let _held_stdin = child.child.stdin.take();
    // Drained for the forward's life, so ssh never blocks on a full pipe.
    let stderr = process::Reader::start(child.child.stderr.take());
    let reason_of = |child: &mut process::Owned, stderr: process::Reader| {
        process::end(child);
        match classify(&stderr.finish(process::DRAIN_GRACE)) {
            FailureKind::Other => FailureKind::ForwardFailed,
            kind => kind,
        }
    };
    let failed = |child: &mut process::Owned, stderr: process::Reader| {
        let _ = reason_of(child, stderr);
        Ended::Failed {
            reason: FailureKind::ForwardFailed,
            uptime: Duration::ZERO,
        }
    };
    let cancelled = || signal.stop.load(Ordering::SeqCst);

    // Up once the daemon answers through it: first `ssh` binds the port
    // (`timing.bind` from the start), then the daemon answers
    // (`timing.reach` from the bind).
    let started = Instant::now();
    let mut bound_at: Option<Instant> = None;
    let mut probe_budget = timing.probe;
    let mut last_answer = Duration::ZERO;
    let mut up_since: Option<Instant> = None;
    let mut startup_poll_step: usize = 0;
    loop {
        if cancelled() {
            process::end(&mut child);
            return Ended::Stopped;
        }
        Askpass::poll(&mut askpass);
        if process::exited(&mut child) {
            let uptime = up_since.map(|since| since.elapsed()).unwrap_or_default();
            return Ended::Failed {
                reason: reason_of(&mut child, stderr),
                uptime,
            };
        }
        match up_since {
            None => {
                // The phase this attempt runs in: `ssh` binding the port, or
                // the daemon answering once it has. An attempt that finds the
                // port bound starts the second, so it gets at most that.
                let phase_end = match bound_at {
                    None => started + timing.bind,
                    Some(at) => at + timing.reach,
                };
                let budget = match bound_at {
                    None => probe_budget.min(timing.reach),
                    Some(_) => {
                        probe_budget.min(phase_end.saturating_duration_since(Instant::now()))
                    }
                };
                if budget.is_zero() {
                    return failed(&mut child, stderr);
                }
                let began = Instant::now();
                match runner::probe_health(port, budget, &cancelled) {
                    Probe::Up(_) => {
                        askpass = None;
                        last_answer = began.elapsed();
                        up_since = Some(Instant::now());
                        publish(status, listener, ForwardState::Up, port);
                    }
                    Probe::Cancelled => {
                        process::end(&mut child);
                        return Ended::Stopped;
                    }
                    Probe::Closed | Probe::NoConnection => {
                        if Instant::now() >= phase_end {
                            return failed(&mut child, stderr);
                        }
                    }
                    Probe::NoAnswer { timed_out } => {
                        let at = *bound_at.get_or_insert(began);
                        if timed_out {
                            // A slow link, not a missing daemon.
                            probe_budget = probe_budget.saturating_mul(2).min(timing.probe_max);
                        }
                        if at.elapsed() >= timing.reach {
                            return failed(&mut child, stderr);
                        }
                    }
                }
            }
            Some(since) => {
                // Asked to reconnect (the computer or the app woke): keep a
                // forward that still answers, replace one that does not.
                if signal.take_kick() {
                    let budget = timing.wake_check(last_answer);
                    let mut check =
                        |budget: Duration| runner::probe_health(port, budget, &cancelled);
                    match still_answers(budget, &mut check) {
                        Ok(Some(took)) => last_answer = took,
                        Ok(None) => {
                            let _ = reason_of(&mut child, stderr);
                            return Ended::Failed {
                                reason: FailureKind::Unreachable,
                                // A forward that stopped answering starts its back-off over.
                                uptime: since.elapsed().max(flow::HEALTHY_AFTER),
                            };
                        }
                        Err(Stopped) => {
                            process::end(&mut child);
                            return Ended::Stopped;
                        }
                    }
                }
            }
        }
        if up_since.is_none() {
            let phase_end = match bound_at {
                None => started + timing.bind,
                Some(at) => at + timing.reach,
            };
            let delay = Duration::from_millis(
                STARTUP_POLL_STEPS_MS[startup_poll_step.min(STARTUP_POLL_STEPS_MS.len() - 1)],
            )
            .min(phase_end.saturating_duration_since(Instant::now()));
            startup_poll_step = startup_poll_step.saturating_add(1);
            if signal.sleep(Some(delay)) {
                process::end(&mut child);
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
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicU8, AtomicUsize};
    use std::sync::mpsc;

    fn direct(program: &std::path::Path) -> ForwardCommand {
        ForwardCommand {
            password: None,
            program: program.to_path_buf(),
            args: Vec::new(),
            hold_stdin: false,
            cancel: None,
        }
    }

    #[test]
    fn refused_password_is_forgotten_and_retries_wait_for_sign_in() {
        let _ports = hold_test_ports();
        let auth = Auth::default();
        auth.set(Some("first".into())).unwrap();
        let (events, received) = mpsc::channel();
        let forward = Forward::start(
            0,
            auth,
            Box::new(move |_| Err(FailureKind::AuthNeeded)),
            Arc::new(move |state, _| {
                let _ = events.send(state);
            }),
        );
        for attempt in 0..2 {
            if attempt == 1 {
                assert!(received.recv_timeout(flow::RETRY_FIRST + POLL).is_err());
                forward.auth().set(Some("second".into())).unwrap();
                forward.reconnect();
            }
            let states = states_until(&received, Duration::from_secs(5), |states| {
                states
                    .iter()
                    .any(|state| matches!(state, ForwardState::Waiting { .. }))
            });
            assert_eq!(
                states.last(),
                Some(&ForwardState::Waiting {
                    reason: FailureKind::AuthNeeded,
                    retry_in_ms: 0
                })
            );
            assert!(
                forward
                    .auth()
                    .for_host(&Default::default())
                    .unwrap()
                    .is_none()
            );
        }
        // With keys alone a locked agent should recover on its own.
        forward.reconnect();
        let states = states_until(&received, Duration::from_secs(5), |states| {
            states
                .iter()
                .any(|s| matches!(s, ForwardState::Waiting { retry_in_ms, .. } if *retry_in_ms > 0))
        });
        assert!(
            matches!(states.last(), Some(ForwardState::Waiting { retry_in_ms, .. }) if *retry_in_ms > 0)
        );
        forward.stop();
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
        slow_daemon(listener, Duration::ZERO)
    }

    /// Answers `/healthz` `delay` after each request, as a daemon behind a
    /// link of a second or more of round trip seems to, until told to stop.
    fn slow_daemon(listener: TcpListener, delay: Duration) -> Arc<AtomicBool> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        listener.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        std::thread::spawn(move || {
                            socket.set_nonblocking(false).unwrap();
                            let mut request = [0u8; 512];
                            let _ = socket.read(&mut request);
                            std::thread::sleep(delay);
                            let body = r#"{"status":"ok","version":"2.7.0"}"#;
                            let _ = write!(
                                socket,
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            );
                        });
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        stop
    }

    /// The states a forward reports, for `within`, until `done` says so.
    fn states_until(
        received: &mpsc::Receiver<ForwardState>,
        within: Duration,
        done: impl Fn(&[ForwardState]) -> bool,
    ) -> Vec<ForwardState> {
        let deadline = Instant::now() + within;
        let mut states = Vec::new();
        while Instant::now() < deadline && !done(&states) {
            if let Ok(state) = received.recv_timeout(Duration::from_millis(100)) {
                states.push(state);
            }
        }
        states
    }

    #[test]
    fn a_link_with_seconds_of_round_trip_comes_up_and_a_wake_keeps_it() {
        // Each check through the forward takes 2.5 s, as on a link with
        // about a second of round trip. A 2 s check never saw the daemon and
        // a wake replaced the forward every time (t3code #35418, #35874).
        let _ports = hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_forward(dir.path(), 60);
        let daemons = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::clone(&daemons);
        let (events, received) = mpsc::channel();
        let forward = Forward::start(
            0,
            Default::default(),
            Box::new(move |port| {
                let socket = listen_on(port);
                started
                    .lock()
                    .unwrap()
                    .push(slow_daemon(socket, Duration::from_millis(2500)));
                Ok(direct(&ssh))
            }),
            Arc::new(move |state, _| {
                let _ = events.send(state);
            }),
        );
        let states = states_until(&received, Duration::from_secs(15), |states| {
            states.last() == Some(&ForwardState::Up)
        });
        assert_eq!(states.last(), Some(&ForwardState::Up), "{states:?}");

        // The app woke: the forward still answers, slowly, and is kept.
        forward.reconnect();
        let since = states_until(&received, Duration::from_secs(8), |_| false);
        assert!(since.is_empty(), "kept without a redial: {since:?}");
        assert_eq!(daemons.lock().unwrap().len(), 1, "dialed once");
        assert_eq!(forward.status().0, ForwardState::Up);

        let stopping = Instant::now();
        forward.stop();
        assert!(
            stopping.elapsed() < Duration::from_secs(3),
            "stop is prompt"
        );
        for stop in daemons.lock().unwrap().iter() {
            stop.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn the_reach_budget_starts_once_ssh_has_bound_its_port() {
        // `ssh` binds the forward only after it connected, which can take
        // `ConnectTimeout` per dead address; that time no longer counts
        // against the daemon's budget (t3code #33554).
        let _ports = hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_forward(dir.path(), 60);
        let daemons = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::clone(&daemons);
        let (events, received) = mpsc::channel();
        let timing = Timing {
            bind: Duration::from_secs(10),
            reach: Duration::from_secs(1),
            probe: Duration::from_millis(500),
            probe_max: Duration::from_secs(1),
        };
        let forward = Forward::start_timed(
            0,
            Default::default(),
            Box::new(move |port| {
                let started = Arc::clone(&started);
                // Bound twice the reach budget after the dial began.
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(2));
                    let socket = listen_on(port);
                    started.lock().unwrap().push(daemon(socket));
                });
                Ok(direct(&ssh))
            }),
            Arc::new(move |state, _| {
                let _ = events.send(state);
            }),
            timing,
        );
        let states = states_until(&received, Duration::from_secs(8), |states| {
            states.last() == Some(&ForwardState::Up)
                || states
                    .iter()
                    .any(|state| matches!(state, ForwardState::Waiting { .. }))
        });
        forward.stop();
        for stop in daemons.lock().unwrap().iter() {
            stop.store(true, Ordering::SeqCst);
        }
        assert_eq!(states.last(), Some(&ForwardState::Up), "{states:?}");
    }

    #[test]
    fn a_forward_whose_ssh_never_binds_fails_after_the_bind_budget() {
        let _ports = hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_forward(dir.path(), 60);
        let (events, received) = mpsc::channel();
        let timing = Timing {
            bind: Duration::from_millis(800),
            reach: Duration::from_secs(1),
            probe: Duration::from_millis(500),
            probe_max: Duration::from_secs(1),
        };
        let started = Instant::now();
        let forward = Forward::start_timed(
            0,
            Default::default(),
            Box::new(move |_| Ok(direct(&ssh))),
            Arc::new(move |state, _| {
                let _ = events.send(state);
            }),
            timing,
        );
        let states = states_until(&received, Duration::from_secs(5), |states| {
            states
                .iter()
                .any(|state| matches!(state, ForwardState::Waiting { .. }))
        });
        let failed_after = started.elapsed();
        forward.stop();
        assert!(
            states.iter().any(|state| matches!(
                state,
                ForwardState::Waiting {
                    reason: FailureKind::ForwardFailed,
                    ..
                }
            )),
            "{states:?}"
        );
        assert!(
            failed_after >= Duration::from_millis(800),
            "{failed_after:?}"
        );
    }

    #[test]
    fn a_stop_during_a_long_check_is_prompt() {
        // A daemon that never answers holds each check for its whole budget;
        // a stop still ends the forward at once.
        let _ports = hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_forward(dir.path(), 60);
        let daemons = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::clone(&daemons);
        let (events, received) = mpsc::channel();
        let forward = Forward::start(
            0,
            Default::default(),
            Box::new(move |port| {
                let socket = listen_on(port);
                started
                    .lock()
                    .unwrap()
                    .push(slow_daemon(socket, Duration::from_secs(60)));
                Ok(direct(&ssh))
            }),
            Arc::new(move |state, _| {
                let _ = events.send(state);
            }),
        );
        std::thread::sleep(Duration::from_secs(1));
        let stopping = Instant::now();
        forward.stop();
        assert!(
            stopping.elapsed() < Duration::from_secs(3),
            "stopped in {:?}",
            stopping.elapsed()
        );
        assert_eq!(received.try_iter().last(), Some(ForwardState::Stopped));
        for stop in daemons.lock().unwrap().iter() {
            stop.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn stopping_a_forward_ends_its_proxy_helper() {
        // `ssh` through a `ProxyCommand` that ignores SIGTERM: killing `ssh`
        // alone left the helper running after Remove (t3code #35775).
        use std::os::unix::fs::PermissionsExt;
        let _ports = hold_test_ports();
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("helper");
        let ssh = dir.path().join("ssh");
        std::fs::write(
            &ssh,
            format!(
                "#!/bin/sh\nsh -c 'trap \"\" TERM; i=0; while [ $i -lt 30 ]; do sleep 1; i=$((i+1)); done' &\necho $! > {}\nsleep 60\n",
                pid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let daemons = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::clone(&daemons);
        let (events, received) = mpsc::channel();
        let forward = Forward::start(
            0,
            Default::default(),
            Box::new(move |port| {
                let socket = listen_on(port);
                started.lock().unwrap().push(daemon(socket));
                Ok(direct(&ssh))
            }),
            Arc::new(move |state, _| {
                let _ = events.send(state);
            }),
        );
        let states = states_until(&received, Duration::from_secs(10), |states| {
            states.last() == Some(&ForwardState::Up)
        });
        assert_eq!(states.last(), Some(&ForwardState::Up), "{states:?}");
        let helper = process::tests::wait_for_pid(&pid_file);
        assert!(process::tests::running(helper));
        forward.stop();
        for stop in daemons.lock().unwrap().iter() {
            stop.store(true, Ordering::SeqCst);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while process::tests::running(helper) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !process::tests::running(helper),
            "the helper ended with the forward"
        );
    }

    /// How a [`scripted_daemon`] treats each check.
    const ANSWER: u8 = 0;
    /// Accepts and reads the check, then never answers.
    const SILENT: u8 = 1;
    /// Closes the next check unanswered, then answers again.
    const DROP_ONCE: u8 = 2;
    /// Starts an answer, then sends a byte every 50 ms and never ends it.
    const TRICKLE: u8 = 3;

    /// A daemon whose behaviour `mode` sets, counting the checks it sees in
    /// `seen`, until told to stop (which closes its port).
    fn scripted_daemon(
        listener: TcpListener,
        mode: Arc<AtomicU8>,
        seen: Arc<AtomicUsize>,
    ) -> Arc<AtomicBool> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        listener.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                let Ok((mut socket, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                };
                seen.fetch_add(1, Ordering::SeqCst);
                let mode = Arc::clone(&mode);
                let flag = Arc::clone(&flag);
                std::thread::spawn(move || {
                    socket.set_nonblocking(false).unwrap();
                    if mode
                        .compare_exchange(DROP_ONCE, ANSWER, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        return;
                    }
                    let mut request = [0u8; 512];
                    let _ = socket.read(&mut request);
                    match mode.load(Ordering::SeqCst) {
                        SILENT => {
                            let until = Instant::now() + Duration::from_secs(30);
                            while !flag.load(Ordering::SeqCst) && Instant::now() < until {
                                std::thread::sleep(Duration::from_millis(50));
                            }
                        }
                        TRICKLE => {
                            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\n");
                            let until = Instant::now() + Duration::from_secs(30);
                            while !flag.load(Ordering::SeqCst) && Instant::now() < until {
                                if socket.write_all(b"X").is_err() {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(50));
                            }
                        }
                        _ => {
                            let body = r#"{"status":"ok","version":"2.7.0"}"#;
                            let _ = write!(
                                socket,
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            );
                        }
                    }
                });
            }
        });
        stop
    }

    /// A forward with a scripted daemon behind it: its mode, its checks
    /// seen, one stop flag per dial, and the states it reports.
    struct Scripted {
        forward: Forward,
        mode: Arc<AtomicU8>,
        seen: Arc<AtomicUsize>,
        daemons: Arc<Mutex<Vec<Arc<AtomicBool>>>>,
        states: mpsc::Receiver<ForwardState>,
        port: Arc<Mutex<u16>>,
        _dir: tempfile::TempDir,
    }

    impl Scripted {
        fn start(mode: u8, timing: Timing) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let ssh = fake_forward(dir.path(), 60);
            let mode = Arc::new(AtomicU8::new(mode));
            let seen = Arc::new(AtomicUsize::new(0));
            let daemons = Arc::new(Mutex::new(Vec::new()));
            let port = Arc::new(Mutex::new(0));
            let (events, states) = mpsc::channel();
            let forward = Forward::start_timed(
                0,
                Default::default(),
                Box::new({
                    let (mode, seen, daemons, port) = (
                        Arc::clone(&mode),
                        Arc::clone(&seen),
                        Arc::clone(&daemons),
                        Arc::clone(&port),
                    );
                    move |local| {
                        *port.lock().unwrap() = local;
                        let socket = listen_on(local);
                        daemons.lock().unwrap().push(scripted_daemon(
                            socket,
                            Arc::clone(&mode),
                            Arc::clone(&seen),
                        ));
                        Ok(direct(&ssh))
                    }
                }),
                Arc::new(move |state, _| {
                    let _ = events.send(state);
                }),
                timing,
            );
            Self {
                forward,
                mode,
                seen,
                daemons,
                states,
                port,
                _dir: dir,
            }
        }

        fn wait_up(&self) {
            let states = states_until(&self.states, Duration::from_secs(10), |states| {
                states.last() == Some(&ForwardState::Up)
            });
            assert_eq!(states.last(), Some(&ForwardState::Up), "{states:?}");
        }

        fn dials(&self) -> usize {
            self.daemons.lock().unwrap().len()
        }

        fn finish(self) {
            self.forward.stop();
            for stop in self.daemons.lock().unwrap().iter() {
                stop.store(true, Ordering::SeqCst);
            }
        }
    }

    fn wake_timing(check: Duration) -> Timing {
        Timing {
            bind: Duration::from_secs(10),
            reach: Duration::from_secs(5),
            probe: check,
            probe_max: check,
        }
    }

    #[test]
    fn a_wake_replaces_a_forward_that_listens_but_never_answers_after_two_checks() {
        // After sleep the ssh process can live on while its tunnel is dead:
        // the port still accepts, and nothing ever answers.
        let _ports = hold_test_ports();
        let scripted = Scripted::start(ANSWER, wake_timing(Duration::from_millis(500)));
        scripted.wait_up();
        scripted.mode.store(SILENT, Ordering::SeqCst);
        let before = scripted.seen.load(Ordering::SeqCst);
        let woke = Instant::now();
        scripted.forward.reconnect();
        let states = states_until(&scripted.states, Duration::from_secs(5), |states| {
            states
                .iter()
                .any(|state| matches!(state, ForwardState::Waiting { .. }))
        });
        let replaced_after = woke.elapsed();
        assert!(
            matches!(
                states.last(),
                Some(ForwardState::Waiting {
                    reason: FailureKind::Unreachable,
                    ..
                })
            ),
            "{states:?}"
        );
        assert_eq!(
            scripted.seen.load(Ordering::SeqCst),
            before + 2,
            "two checks"
        );
        assert!(
            replaced_after >= Duration::from_secs(1),
            "{replaced_after:?}"
        );
        assert!(
            replaced_after < Duration::from_millis(2500),
            "{replaced_after:?}"
        );
        // Dialed again, and up through the new forward.
        scripted.mode.store(ANSWER, Ordering::SeqCst);
        scripted.wait_up();
        assert_eq!(scripted.dials(), 2);
        scripted.finish();
    }

    #[test]
    fn a_wake_replaces_a_forward_whose_port_is_closed_at_once() {
        let _ports = hold_test_ports();
        // Long checks: a second one would show in the time taken.
        let scripted = Scripted::start(ANSWER, wake_timing(Duration::from_secs(3)));
        scripted.wait_up();
        let port = *scripted.port.lock().unwrap();
        for stop in scripted.daemons.lock().unwrap().iter() {
            stop.store(true, Ordering::SeqCst);
        }
        let closed_by = Instant::now() + Duration::from_secs(2);
        while TcpStream::connect(("127.0.0.1", port)).is_ok() {
            assert!(Instant::now() < closed_by, "the port closes");
            std::thread::sleep(Duration::from_millis(10));
        }
        let woke = Instant::now();
        scripted.forward.reconnect();
        let states = states_until(&scripted.states, Duration::from_secs(5), |states| {
            states
                .iter()
                .any(|state| matches!(state, ForwardState::Waiting { .. }))
        });
        let replaced_after = woke.elapsed();
        assert!(
            states
                .iter()
                .any(|state| matches!(state, ForwardState::Waiting { .. })),
            "{states:?}"
        );
        assert!(
            replaced_after < Duration::from_millis(800),
            "{replaced_after:?}"
        );
        scripted.finish();
    }

    #[test]
    fn a_wake_keeps_a_forward_whose_second_check_answers() {
        let _ports = hold_test_ports();
        let scripted = Scripted::start(ANSWER, wake_timing(Duration::from_secs(1)));
        scripted.wait_up();
        scripted.mode.store(DROP_ONCE, Ordering::SeqCst);
        let before = scripted.seen.load(Ordering::SeqCst);
        scripted.forward.reconnect();
        let since = states_until(&scripted.states, Duration::from_secs(3), |_| false);
        assert!(since.is_empty(), "kept without a redial: {since:?}");
        assert_eq!(
            scripted.seen.load(Ordering::SeqCst),
            before + 2,
            "two checks"
        );
        assert_eq!(scripted.dials(), 1);
        assert_eq!(scripted.forward.status().0, ForwardState::Up);
        scripted.finish();
    }

    #[test]
    fn a_stop_during_the_second_wake_check_is_prompt() {
        let _ports = hold_test_ports();
        let scripted = Scripted::start(ANSWER, wake_timing(Duration::from_secs(2)));
        scripted.wait_up();
        scripted.mode.store(SILENT, Ordering::SeqCst);
        let before = scripted.seen.load(Ordering::SeqCst);
        scripted.forward.reconnect();
        let second = Instant::now() + Duration::from_secs(5);
        while scripted.seen.load(Ordering::SeqCst) < before + 2 {
            assert!(Instant::now() < second, "a second check starts");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(300));
        let Scripted {
            forward,
            daemons,
            states,
            ..
        } = scripted;
        let stopping = Instant::now();
        forward.stop();
        assert!(
            stopping.elapsed() < Duration::from_millis(600),
            "stopped in {:?}",
            stopping.elapsed()
        );
        let after: Vec<ForwardState> = states.try_iter().collect();
        assert_eq!(after, [ForwardState::Stopped], "never replaced");
        for stop in daemons.lock().unwrap().iter() {
            stop.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn the_reach_budget_holds_against_a_daemon_that_never_finishes_answering() {
        // A silent daemon got 0.8 + 1.6 s of checks against a 1 s budget,
        // and one trickling bytes held a check open for as long as it went.
        for mode in [SILENT, TRICKLE] {
            let _ports = hold_test_ports();
            let timing = Timing {
                bind: Duration::from_secs(10),
                reach: Duration::from_secs(1),
                probe: Duration::from_millis(800),
                probe_max: Duration::from_secs(4),
            };
            let started = Instant::now();
            let scripted = Scripted::start(mode, timing);
            let states = states_until(&scripted.states, Duration::from_secs(12), |states| {
                states
                    .iter()
                    .any(|state| matches!(state, ForwardState::Waiting { .. }))
            });
            let failed_after = started.elapsed();
            scripted.finish();
            assert!(
                states
                    .iter()
                    .any(|state| matches!(state, ForwardState::Waiting { .. })),
                "mode {mode}: {states:?}"
            );
            assert!(
                failed_after >= Duration::from_secs(1),
                "mode {mode}: {failed_after:?}"
            );
            assert!(
                failed_after < Duration::from_millis(1600),
                "mode {mode}: {failed_after:?}"
            );
        }
    }

    #[test]
    fn a_sleep_the_watcher_sees_replaces_a_forward_that_is_up_but_dead() {
        // The view offers Reconnect only while a forward waits, so a forward
        // that looked up after sleep was never checked. The sleep watcher
        // now wakes every forward in the registry.
        let _ports = hold_test_ports();
        let scripted = Scripted::start(ANSWER, wake_timing(Duration::from_millis(500)));
        scripted.wait_up();
        scripted.mode.store(SILENT, Ordering::SeqCst);
        let Scripted {
            forward,
            mode,
            daemons,
            states,
            ..
        } = scripted;
        let mut registry = super::super::session::Forwards::default();
        assert!(matches!(
            registry.start_one("c1", || Some(forward)),
            super::super::session::StartOne::Started(None)
        ));
        // The wall clock moves an hour during the third tick.
        let start = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let readings = [0u64, 5, 3605, 3610];
        let next = std::cell::Cell::new(0);
        let mut woke = 0;
        super::super::wake::watch(
            super::super::wake::TICK,
            || {
                let index = next.get();
                next.set(index + 1);
                start + Duration::from_secs(readings[index])
            },
            |_| next.get() >= readings.len(),
            |_| woke += registry.wake(),
        );
        assert_eq!(woke, 1, "one forward woken, once");
        let seen = states_until(&states, Duration::from_secs(5), |states| {
            states
                .iter()
                .any(|state| matches!(state, ForwardState::Waiting { .. }))
        });
        assert!(
            seen.iter().any(|state| matches!(
                state,
                ForwardState::Waiting {
                    reason: FailureKind::Unreachable,
                    ..
                }
            )),
            "{seen:?}"
        );
        mode.store(ANSWER, Ordering::SeqCst);
        let seen = states_until(&states, Duration::from_secs(10), |states| {
            states.last() == Some(&ForwardState::Up)
        });
        assert_eq!(
            seen.last(),
            Some(&ForwardState::Up),
            "dialed again: {seen:?}"
        );
        assert_eq!(daemons.lock().unwrap().len(), 2);
        for forward in registry.take_all() {
            forward.stop();
        }
        for stop in daemons.lock().unwrap().iter() {
            stop.store(true, Ordering::SeqCst);
        }
    }

    /// Runs [`still_answers`] on `results` in turn; returns its outcome
    /// (`None` for a stop) and how many checks it made.
    fn wake_checks(results: &[Probe]) -> (Option<Option<Duration>>, usize) {
        let mut results = results.iter().cloned();
        let mut made = 0;
        let mut check = |_: Duration| {
            made += 1;
            results.next().expect("no check past the scripted ones")
        };
        let outcome = still_answers(Duration::from_secs(1), &mut check).ok();
        (outcome, made)
    }

    #[test]
    fn a_wake_check_that_only_timed_out_is_tried_again() {
        let up = Probe::Up("2.7.0".into());
        // A connection that timed out on a busy computer, then an answer.
        let (outcome, made) = wake_checks(&[Probe::NoConnection, up.clone()]);
        assert!(matches!(outcome, Some(Some(_))), "kept");
        assert_eq!(made, 2);
        let (outcome, made) = wake_checks(&[Probe::NoAnswer { timed_out: true }, up]);
        assert!(matches!(outcome, Some(Some(_))), "kept");
        assert_eq!(made, 2);
        // Twice is enough to give up.
        for results in [
            [Probe::NoConnection, Probe::NoConnection],
            [Probe::NoAnswer { timed_out: true }, Probe::NoConnection],
        ] {
            let (outcome, made) = wake_checks(&results);
            assert_eq!(outcome, Some(None), "{results:?}");
            assert_eq!(made, 2);
        }
        // Refused: gone, without a second check.
        let (outcome, made) = wake_checks(&[Probe::Closed]);
        assert_eq!(outcome, Some(None));
        assert_eq!(made, 1);
        // A stop during the second check.
        let (outcome, made) = wake_checks(&[Probe::NoConnection, Probe::Cancelled]);
        assert_eq!(outcome, None);
        assert_eq!(made, 2);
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
            Default::default(),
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
            Default::default(),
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
            Default::default(),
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
                        password: None,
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
