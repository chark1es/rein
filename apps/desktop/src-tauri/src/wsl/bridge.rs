//! Per-dial loopback bridge. The WebView gets a single-use random capability,
//! never the distro token. Windows and WSL may have unrelated listeners on the
//! same port. Even a successful health proof is about a *different connection*.
//! Open the actual socket in the selected distro and check its accepted peer
//! before copying the upgrade request, including on pre-proof daemons.

use super::{WslManager, WslVerifiedEndpoint, runner};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(6);

const FORWARD: &str = r#"
cat <&3 &
reader=$!
exec 4<&0
cat <&4 >&3 &
writer=$!
wait -n || true
kill "$reader" "$writer" 2>/dev/null || true
"#;

pub(super) fn open(
    mut endpoint: WslVerifiedEndpoint,
    manager: Arc<WslManager>,
) -> Result<WslVerifiedEndpoint, String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let capability = runner::generate_nonce_hex().ok_or("WSL randomness unavailable")?;
    let grant = WslVerifiedEndpoint {
        ws_url: format!("ws://{addr}/ws"),
        token: capability.clone(),
        ..endpoint.clone()
    };
    // Keep the bearer out of command arguments, browser history and logs.
    let bearer = std::mem::take(&mut endpoint.token);
    thread::spawn(move || {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((stream, _)) => {
                    drop(listener);
                    let _ = forward(stream, &endpoint, &capability, &bearer, manager);
                    return;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10))
                }
                Err(_) => return,
            }
        }
    });
    Ok(grant)
}

fn forward(
    mut stream: TcpStream,
    endpoint: &WslVerifiedEndpoint,
    capability: &str,
    bearer: &str,
    manager: Arc<WslManager>,
) -> io::Result<()> {
    // Winsock inherits the listener's nonblocking mode. A WouldBlock while
    // waiting for the browser's first frame would tear down the WSL pipe.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_nodelay(true)?;
    let mut header = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    while header.len() < 16384 && Instant::now() < deadline {
        let mut buf = [0; 2048];
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        header.extend_from_slice(&buf[..n]);
        if header.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let request = std::str::from_utf8(&header).map_err(io::Error::other)?;
    if !request.starts_with("GET /ws HTTP/1.1\r\n")
        || !request.ends_with("\r\n\r\n")
        || !request.lines().any(|line| {
            line.split_once(':').is_some_and(|(key, value)| {
                key.eq_ignore_ascii_case("sec-websocket-protocol")
                    && value
                        .split(',')
                        .map(str::trim)
                        .eq(["rein.v1", "bearer", capability])
            })
        })
        || bearer.contains(['\r', '\n'])
    {
        return Ok(());
    }
    stream.set_read_timeout(None)?;
    let mut cmd = Command::new(runner::wsl_exe_path());
    cmd.args([
        "-d",
        &endpoint.distro,
        "--cd",
        "~",
        "-e",
        "bash",
        "--noprofile",
        "--norc",
        "-c",
        &format!("{}{}", super::scripts::BRIDGE_CHECK, FORWARD),
        "rein",
        &endpoint.port.to_string(),
        &endpoint.owner.pid.to_string(),
        &endpoint.owner.start_ticks.to_string(),
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    crate::ssh::runner::hide_console(&mut cmd);
    let mut writer = stream.try_clone()?;
    let mut child = cmd.spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let distro = endpoint.distro.clone();
    let owner = endpoint.owner.clone();
    thread::spawn(move || {
        // A failed accepted-socket check exits before forwarding any bytes.
        // Mark this generation before the browser sees EOF and can redial.
        if matches!(output.fill_buf(), Ok([]) | Err(_)) {
            manager.recheck_bridge_owner(&distro, &owner);
        } else {
            // Errors after the upgrade began say nothing about ownership.
            drop(manager);
            let _ = io::copy(&mut output, &mut writer);
        }
        let _ = writer.shutdown(Shutdown::Both);
    });
    if input
        .write_all(request.replace(capability, bearer).as_bytes())
        .is_ok()
    {
        let _ = io::copy(&mut stream, &mut input);
    }
    drop(input);
    let _ = child.kill();
    let _ = child.wait();
    Ok(())
}
