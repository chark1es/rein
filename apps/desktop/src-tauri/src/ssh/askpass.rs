//! Password sign-in for the system OpenSSH client. SSH's stdin carries
//! scripts or a binary, and arguments and environment can show up in logs.
//! Instead the desktop binary doubles as SSH_ASKPASS. A single-use random
//! ticket lets it read one answer over loopback, only for the requested
//! user's password prompt. The SSH process's existing wait loop serves it.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::errors::{Failure, FailureKind};
use super::hostkeys::Resolved;

const TICKET: &str = "REIN_SSH_ASKPASS";
const PROMPT: &str = "REIN_SSH_PROMPT";
const MAX_BYTES: usize = 1023;

/// Shared only by one computer's commands and forward. The stored computer
/// has no credential field. Replacing or dropping the last copy wipes it.
#[derive(Clone, Default)]
pub struct Auth(Arc<Mutex<Option<Arc<Password>>>>);

pub struct Password {
    value: Zeroizing<String>,
    destination: OnceLock<(String, String, u16)>,
}

impl Auth {
    pub fn set(&self, value: Option<String>) -> Result<(), Failure> {
        let value = value.map(Zeroizing::new);
        if value
            .as_ref()
            .is_some_and(|v| v.is_empty() || v.len() > MAX_BYTES || v.contains(['\0', '\r', '\n']))
        {
            return Err(Failure::new(
                FailureKind::AuthNeeded,
                "Invalid SSH password",
            ));
        }
        *super::lock(&self.0) = value.map(|value| {
            Arc::new(Password {
                value,
                destination: OnceLock::new(),
            })
        });
        Ok(())
    }

    pub fn current(&self) -> Option<Weak<Password>> {
        super::lock(&self.0).as_ref().map(Arc::downgrade)
    }

    /// A late refusal must not discard a newer sign-in.
    pub fn clear_if(&self, attempted: &Weak<Password>) {
        let mut current = super::lock(&self.0);
        if current
            .as_ref()
            .is_some_and(|p| attempted.ptr_eq(&Arc::downgrade(p)))
        {
            *current = None;
        }
    }

    pub fn for_host(&self, host: &Resolved) -> Result<Option<Arc<Password>>, Failure> {
        let Some(password) = super::lock(&self.0).clone() else {
            return Ok(None);
        };
        // An alias can change in ~/.ssh/config between dials. Never carry a
        // password over to the new destination, even if it too is trusted.
        let prompt_host = host.host_key_alias.as_ref().unwrap_or(&host.hostname);
        let expected = (
            format!("{}@{prompt_host}'s password:", host.user),
            host.hostname.clone(),
            host.port,
        );
        if password.destination.get_or_init(|| expected.clone()) != &expected {
            return Err(Failure::new(
                FailureKind::AuthNeeded,
                "SSH destination changed",
            ));
        }
        Ok(Some(password))
    }
}

pub struct Askpass {
    listener: TcpListener,
    ticket: String,
    password: Arc<Password>,
}

impl Askpass {
    pub fn prepare(
        command: &mut Command,
        password: Option<Arc<Password>>,
    ) -> io::Result<Option<Self>> {
        let Some(password) = password else {
            return Ok(None);
        };
        let (prompt, ..) = password
            .destination
            .get()
            .ok_or_else(|| io::Error::other("Missing SSH destination"))?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| io::Error::other("No SSH askpass ticket"))?;
        let ticket: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        // Older OpenSSH checks DISPLAY even for a non-graphical helper.
        if std::env::var_os("DISPLAY").is_none_or(|value| value.is_empty()) {
            command.env("DISPLAY", ":0");
        }
        command
            .env("SSH_ASKPASS", std::env::current_exe()?)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(PROMPT, prompt)
            .env(
                TICKET,
                format!("{}:{ticket}", listener.local_addr()?.port()),
            );
        Ok(Some(Self {
            listener,
            ticket,
            password,
        }))
    }

    /// A failed or unrelated local connection gets no answer. Stop
    /// listening on the first valid request or when the child exits.
    pub fn poll(pending: &mut Option<Self>) {
        let Some(ask) = pending else { return };
        let Ok((mut stream, _)) = ask.listener.accept() else {
            return;
        };
        if ask.answer(&mut stream).is_ok() {
            *pending = None;
        }
    }

    fn answer(&self, stream: &mut TcpStream) -> io::Result<()> {
        // Share a deadline across partial reads so an unrelated connection
        // cannot hold the SSH supervisor up by trickling bytes.
        let deadline = Instant::now() + Duration::from_millis(250);
        stream.set_nonblocking(false)?;
        let mut received = [0; 64];
        let mut rest = &mut received[..];
        while !rest.is_empty() {
            stream.set_read_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
            let n = stream.read(rest)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            rest = &mut rest[n..];
        }
        if received != self.ticket.as_bytes() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        stream.set_write_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
        stream.write_all(self.password.value.as_bytes())
    }
}

/// Called before Tauri, including its single-instance handler. Reject
/// passphrase, confirmation, password-change and jump-host prompts.
pub fn run_if_requested() {
    if let Some(request) = std::env::var_os(TICKET) {
        let answer = request.to_str().and_then(|request| {
            let expected = std::env::var(PROMPT).ok()?;
            let prompt = std::env::args_os().nth(1)?;
            if prompt.to_str()?.trim_end() != expected
                || std::env::var_os("SSH_ASKPASS_PROMPT").is_some()
            {
                return None;
            }
            read_answer(request, &mut io::stdout().lock()).ok()
        });
        std::process::exit(if answer.is_some() { 0 } else { 1 });
    }
}

fn read_answer(request: &str, out: &mut impl Write) -> io::Result<()> {
    let (port, ticket) = request.split_once(':').ok_or(io::ErrorKind::InvalidInput)?;
    let port: u16 = port.parse().map_err(|_| io::ErrorKind::InvalidInput)?;
    let timeout = Duration::from_secs(5);
    let mut stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(ticket.as_bytes())?;
    let mut answer = Zeroizing::new(Vec::with_capacity(MAX_BYTES + 1));
    stream
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut answer)?;
    if answer.is_empty() || answer.len() > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    out.write_all(&answer)?;
    out.write_all(b"\n")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> Resolved {
        Resolved {
            user: "me".into(),
            hostname: "box.internal".into(),
            host_key_alias: Some("box".into()),
            port: 22,
            ..Default::default()
        }
    }

    #[test]
    fn credentials_never_follow_a_retargeted_alias() {
        let auth = Auth::default();
        assert!(auth.for_host(&host()).unwrap().is_none());
        auth.set(Some("secret".into())).unwrap();
        let forward = auth.clone();
        assert!(forward.for_host(&host()).unwrap().is_some());
        for other in [
            Resolved {
                port: 2222,
                ..host()
            },
            Resolved {
                hostname: "other".into(),
                ..host()
            },
            Resolved {
                user: "other".into(),
                ..host()
            },
        ] {
            assert!(matches!(
                auth.for_host(&other),
                Err(Failure {
                    kind: FailureKind::AuthNeeded,
                    ..
                })
            ));
        }
        let first = forward.current().unwrap();
        auth.set(Some("second".into())).unwrap();
        forward.clear_if(&first);
        forward.clear_if(&auth.current().unwrap());
        assert!(auth.for_host(&host()).unwrap().is_none());
        for bad in [
            "",
            "first\nsecond",
            "first\rsecond",
            "one\0two",
            &"x".repeat(MAX_BYTES + 1),
        ] {
            assert!(auth.set(Some(bad.into())).is_err());
        }
    }

    #[test]
    fn only_the_single_use_ticket_gets_the_password_and_spaces_survive() {
        let auth = Auth::default();
        let secret = "  test $ ' password  ";
        auth.set(Some(secret.into())).unwrap();
        let mut command = Command::new("ssh");
        let mut pending = Askpass::prepare(&mut command, auth.for_host(&host()).unwrap()).unwrap();
        assert!(!format!("{command:?}").contains(secret));
        let env = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == name)
                .unwrap()
                .1
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(env("SSH_ASKPASS_REQUIRE"), "force");
        assert_eq!(env(PROMPT), "me@box's password:");
        let request = env(TICKET);
        let address = pending.as_ref().unwrap().listener.local_addr().unwrap();
        assert!(address.ip().is_loopback());
        let mut unrelated = TcpStream::connect(address).unwrap();
        unrelated
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        unrelated.write_all(&[0; 64]).unwrap();
        Askpass::poll(&mut pending);
        let mut buf = [0; 1];
        assert_eq!(unrelated.read(&mut buf).unwrap(), 0);
        let helper = std::thread::spawn(move || {
            let mut out = Vec::new();
            read_answer(&request, &mut out).unwrap();
            out
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while pending.is_some() && Instant::now() < deadline {
            Askpass::poll(&mut pending);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(pending.is_none());
        assert_eq!(helper.join().unwrap(), format!("{secret}\n").as_bytes());
    }
}
