//! Per-dial loopback bridge. The WebView gets a single-use random capability,
//! never the distro token. Windows and WSL may have unrelated listeners on the
//! same port. Even a successful health proof is about a *different connection*.
//! Open the actual socket in the selected distro and check its accepted peer
//! before copying the upgrade request, including on pre-proof daemons.

use super::{WslVerifiedEndpoint, runner};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(6);

// Bind the accepted socket (not just the listening socket) to the installed
// executable. procfs inside this distro can only see its own PIDs. During a
// staged upgrade Linux appends " (deleted)" to the original executable path.
const FORWARD: &str = r#"
set -eu
export PATH="$HOME/.local/bin:$HOME/.rein/bin:$PATH"
bin=$(command -v reind || command -v h4rnd)
exe=$(readlink -f "$bin")
exec 3<>/dev/tcp/127.0.0.1/$1
sock=$(readlink /proc/$$/fd/3)
client=$(awk -v sock="$sock" '$4=="01" && "socket:[" $10 "]"==sock {print $2}' /proc/net/tcp)
[ -n "$client" ]
server=$(printf '0100007F:%04X' "$1")
for attempt in {1..10}; do
    inode=$(awk -v c="$client" -v s="$server" '$2==s && $3==c && $4=="01" && $10!=0 {print $10}' /proc/net/tcp)
    [ -z "$inode" ] || break
    sleep 0.02
done
[ -n "$inode" ]
for p in /proc/[0-9]*; do
    actual=$(readlink "$p/exe" 2>/dev/null) || continue
    [ "${actual% (deleted)}" = "$exe" ] || continue
    readlink "$p"/fd/* 2>/dev/null | grep -Fxq "socket:[$inode]" || continue
    cat <&3 &
    reader=$!
    exec 4<&0
    cat <&4 >&3 &
    writer=$!
    wait -n || true
    kill "$reader" "$writer" 2>/dev/null || true
    exit 0
done
exit 1
"#;

pub(super) fn open(mut endpoint: WslVerifiedEndpoint) -> Result<WslVerifiedEndpoint, String> {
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
                    let _ = forward(stream, &endpoint, &capability, &bearer);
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
        FORWARD,
        "rein",
        &endpoint.port.to_string(),
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    crate::ssh::runner::hide_console(&mut cmd);
    let mut writer = stream.try_clone()?;
    let mut child = cmd.spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    thread::spawn(move || {
        let _ = io::copy(&mut output, &mut writer);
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
