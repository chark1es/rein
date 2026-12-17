//! Execution boundary for `wsl.exe` (ADR-179, ADR-125).
//!
//! All OS interaction goes through [`WslRunner`] so the install, probe, update
//! and WSL-only orchestration can be tested with an injected fake runner or
//! scoped to throwaway distros without touching any real user distributions.

use std::net::{SocketAddr, TcpListener, TcpStream};
#[cfg(windows)]
use std::path::Path;
use std::process::Child;
#[cfg(windows)]
use std::process::{Command, Stdio};
use std::time::Duration;

use super::parse::WslDistroInfo;
#[cfg(windows)]
use super::parse::parse_wsl_list_verbose;
use super::paths::translate_windows_path_for_wsl;

/// Timeout for `wsl.exe -l -v` (ADR-125: `wsl.exe` can hang when WSL is wedged).
#[cfg(windows)]
pub const LIST_TIMEOUT: Duration = Duration::from_secs(8);

/// Timeout for probing one distribution.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Timeout for installing `reind` inside a distribution (network download + verify).
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);

/// Timeout for configuring computer name / `reind service install`.
pub const CONFIGURE_TIMEOUT: Duration = Duration::from_secs(30);

/// Timeout for `wslpath -u`.
#[cfg(windows)]
pub const WSLPATH_TIMEOUT: Duration = Duration::from_secs(5);

/// Timeout for querying Windows service registry keys.
#[cfg(windows)]
const SERVICE_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Output of one bounded shell invocation inside a WSL distribution.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

impl ScriptOutput {
    pub fn success(&self) -> bool {
        !self.timed_out && self.code == Some(0)
    }

    /// Concise, user-readable reason for a failure.
    pub fn failure_reason(&self) -> String {
        if self.timed_out {
            return "WSL command timed out".to_owned();
        }
        let detail = self
            .stderr
            .lines()
            .rev()
            .chain(self.stdout.lines().rev())
            .map(|line| line.trim_matches(|ch: char| ch.is_whitespace() || ch == '\0'))
            .find(|line| !line.is_empty());
        match (detail, self.code) {
            (Some(line), _) => line.to_owned(),
            (None, Some(code)) => format!("WSL command exited with code {code}"),
            (None, None) => "WSL command did not complete".to_owned(),
        }
    }
}

/// Parsed `/healthz` JSON payload returned by a genuine `reind` listener.
///
/// Requiring `status == "ok"` and a non-empty `version` rejects arbitrary
/// HTTP 200 services occupying a saved port, and `active_turns` lets upgrades
/// wait until the daemon is idle before restarting (ADR-179).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HealthInfo {
    pub version: String,
    pub active_turns: u64,
    pub uptime_ms: u64,
}

/// Parses a raw HTTP response from `GET /healthz` into [`HealthInfo`].
/// Returns `None` for non-200 responses or non-`reind` bodies.
pub fn parse_healthz_response(raw: &str) -> Option<HealthInfo> {
    let (head, body) = raw
        .split_once("\r\n\r\n")
        .or_else(|| raw.split_once("\n\n"))?;
    let status_line = head.lines().next()?;
    if !(status_line.starts_with("HTTP/1.1 200") || status_line.starts_with("HTTP/1.0 200")) {
        return None;
    }
    let trimmed = body.trim();
    // Handle chunked transfer encoding if ever used by a proxy/server.
    let json_slice = if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        &trimmed[start..=end]
    } else {
        return None;
    };
    let parsed: serde_json::Value = serde_json::from_str(json_slice).ok()?;
    if parsed.get("status").and_then(|v| v.as_str()) != Some("ok") {
        return None;
    }
    let version = parsed
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())?
        .to_owned();
    let active_turns = parsed
        .get("active_turns")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let uptime_ms = parsed
        .get("uptime_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    Some(HealthInfo {
        version,
        active_turns,
        uptime_ms,
    })
}

/// Probes `http://127.0.0.1:<port>/healthz` on the local host and parses the
/// `reind` JSON payload under a short timeout.
pub fn fetch_loopback_health(port: u16, timeout: Duration) -> Option<HealthInfo> {
    use std::io::{Read, Write};

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let request =
        format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).ok()?;

    let mut buffer = [0_u8; 4096];
    let mut total = 0usize;
    while total < buffer.len() {
        match stream.read(&mut buffer[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(_) => break,
        }
    }
    if total == 0 {
        return None;
    }
    let text = String::from_utf8_lossy(&buffer[..total]);
    parse_healthz_response(&text)
}

/// Pluggable boundary for running WSL commands and probing loopback ports.
pub trait WslRunner: Send + Sync {
    /// Whether WSL is installed and usable on this machine.
    fn is_available(&self) -> bool;

    /// Lists user WSL distributions (internal helper distros already filtered).
    fn list_distros(&self) -> Result<Vec<WslDistroInfo>, String>;

    /// Runs a POSIX `sh` script inside `distro` by piping it to `sh -s`.
    fn run_script(
        &self,
        distro: &str,
        script: &str,
        timeout: Duration,
    ) -> Result<ScriptOutput, String>;

    /// Translates `windows_path` to a Linux path inside `distro`, using
    /// `wslpath -u` when available and falling back to pure translation.
    fn wslpath_to_linux(&self, distro: &str, windows_path: &str) -> String;

    /// Spawns `reind serve --bind 127.0.0.1:<port>` inside `distro` with the
    /// distro's captured login-shell `PATH` and returns the `wsl.exe` child
    /// handle for desktop supervision (used when systemd is not running).
    fn spawn_daemon(
        &self,
        distro: &str,
        reind_bin: &str,
        port: u16,
        login_path: Option<&str>,
    ) -> Result<Child, String>;

    /// Spawns a lightweight silent keepalive `wsl.exe` session inside a
    /// systemd-enabled distro so WSL never idle-terminates the distro (and its
    /// user `reind.service`) while the desktop runs.
    fn spawn_keepalive(&self, distro: &str) -> Result<Child, String>;

    /// Whether `127.0.0.1:<port>` can be bound right now on the Windows host.
    fn is_port_free(&self, port: u16) -> bool;

    /// Probes `/healthz` on `127.0.0.1:<port>` and parses `reind`'s JSON.
    fn probe_port_health(&self, port: u16) -> Option<HealthInfo>;
}

/// Real Windows `wsl.exe` runner. On non-Windows platforms it reports WSL
/// unavailable without spawning any processes.
#[derive(Clone, Debug)]
pub struct SystemWslRunner {
    /// Whether this desktop build is a signed release (disables dev-only env
    /// overrides such as `REIN_WSL_DISTRO_FILTER`).
    pub signed_release: bool,
}

impl SystemWslRunner {
    pub fn new(signed_release: bool) -> Self {
        Self { signed_release }
    }

    /// Optional comma-separated distro prefix allowlist for dev/testing
    /// (`REIN_WSL_DISTRO_FILTER`, ignored in signed release builds).
    fn dev_distro_filter(&self) -> Option<Vec<String>> {
        if self.signed_release {
            return None;
        }
        let raw = std::env::var("REIN_WSL_DISTRO_FILTER").ok()?;
        let items: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
            .collect();
        (!items.is_empty()).then_some(items)
    }
}

#[cfg(windows)]
fn wsl_service_registered() -> bool {
    let reg = Path::new("reg.exe");
    let query = |key: &str| -> Option<bool> {
        let out = crate::ssh::runner::run(
            reg,
            &["query".to_owned(), key.to_owned()],
            None,
            SERVICE_QUERY_TIMEOUT,
        )
        .ok()?;
        Some(!out.timed_out && out.code == Some(0))
    };

    // Match T3 Code's DesktopWslEnvironment: System32\wsl.exe is an install
    // stub when WSL isn't installed, so check WSLService / LxssManager first.
    // If registry tools are locked down (Services root unreadable), fall back
    // to trusting wsl.exe.
    let root_readable = query(r"HKLM\SYSTEM\CurrentControlSet\Services").unwrap_or(false);
    if !root_readable {
        return true;
    }
    query(r"HKLM\SYSTEM\CurrentControlSet\Services\WSLService").unwrap_or(false)
        || query(r"HKLM\SYSTEM\CurrentControlSet\Services\LxssManager").unwrap_or(false)
}

#[cfg(windows)]
fn wsl_exe_path() -> std::path::PathBuf {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_owned());
    std::path::PathBuf::from(windir)
        .join("System32")
        .join("wsl.exe")
}

impl WslRunner for SystemWslRunner {
    fn is_available(&self) -> bool {
        #[cfg(windows)]
        {
            wsl_exe_path().is_file() && wsl_service_registered()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    fn list_distros(&self) -> Result<Vec<WslDistroInfo>, String> {
        #[cfg(windows)]
        {
            let wsl = wsl_exe_path();
            let output = run_raw_bytes(&wsl, &["-l", "-v"], LIST_TIMEOUT)?;
            if output.timed_out {
                return Err("wsl.exe -l -v timed out".to_owned());
            }
            if output.code != Some(0) {
                // `wsl.exe -l -v` exits non-zero when no distributions are installed.
                let text = super::parse::decode_wsl_output(&output.stdout);
                let err = super::parse::decode_wsl_output(&output.stderr);
                let combined = format!("{text} {err}").to_ascii_lowercase();
                if combined.contains("no installed distributions")
                    || combined.contains("has no installed distributions")
                {
                    return Ok(Vec::new());
                }
                return Err(format!(
                    "wsl.exe -l -v failed (code {:?}): {}",
                    output.code,
                    text.trim()
                ));
            }
            let mut distros = parse_wsl_list_verbose(&output.stdout);
            if let Some(filters) = self.dev_distro_filter() {
                distros.retain(|d| {
                    let lower = d.name.to_ascii_lowercase();
                    filters.iter().any(|prefix| lower.starts_with(prefix))
                });
            }
            Ok(distros)
        }
        #[cfg(not(windows))]
        {
            let _ = self.dev_distro_filter();
            Ok(Vec::new())
        }
    }

    fn run_script(
        &self,
        distro: &str,
        script: &str,
        timeout: Duration,
    ) -> Result<ScriptOutput, String> {
        #[cfg(windows)]
        {
            let wsl = wsl_exe_path();
            // Use `-e` (`--exec`) instead of `--` so we invoke POSIX `sh`
            // directly without going through the user's login shell, and pass
            // `--cd ~` so Windows cwd translation warnings never interfere.
            let args = ["-d", distro, "--cd", "~", "-e", "sh", "-s"];
            let output =
                run_raw_bytes_with_stdin(&wsl, &args, Some(script.as_bytes().to_vec()), timeout)?;
            Ok(ScriptOutput {
                code: output.code,
                stdout: super::parse::decode_wsl_output(&output.stdout),
                stderr: super::parse::decode_wsl_output(&output.stderr),
                timed_out: output.timed_out,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (distro, script, timeout);
            Err("WSL is only available on Windows".to_owned())
        }
    }

    fn wslpath_to_linux(&self, distro: &str, windows_path: &str) -> String {
        #[cfg(windows)]
        {
            let wsl = wsl_exe_path();
            // `-e` preserves Windows backslashes in `windows_path` (whereas
            // `--` routes through a Linux shell that strips backslashes).
            let args = ["-d", distro, "-e", "wslpath", "-u", windows_path];
            if let Ok(output) = run_raw_bytes(&wsl, &args, WSLPATH_TIMEOUT) {
                if !output.timed_out && output.code == Some(0) {
                    let decoded = super::parse::decode_wsl_output(&output.stdout);
                    let trimmed = decoded.trim();
                    if trimmed.starts_with('/') {
                        return trimmed.to_owned();
                    }
                }
            }
            translate_windows_path_for_wsl(windows_path, Some(distro))
        }
        #[cfg(not(windows))]
        {
            translate_windows_path_for_wsl(windows_path, Some(distro))
        }
    }

    fn spawn_daemon(
        &self,
        distro: &str,
        reind_bin: &str,
        port: u16,
        login_path: Option<&str>,
    ) -> Result<Child, String> {
        #[cfg(windows)]
        {
            let wsl = wsl_exe_path();
            let cmd = super::scripts::build_supervised_serve_command(reind_bin, port, login_path);
            let mut command = Command::new(wsl);
            command
                .args(["-d", distro, "--cd", "~", "-e", "sh", "-c", &cmd])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            crate::ssh::runner::hide_console(&mut command);
            command
                .spawn()
                .map_err(|error| format!("could not start reind in {distro}: {error}"))
        }
        #[cfg(not(windows))]
        {
            let _ = (distro, reind_bin, port, login_path);
            Err("WSL is only available on Windows".to_owned())
        }
    }

    fn spawn_keepalive(&self, distro: &str) -> Result<Child, String> {
        #[cfg(windows)]
        {
            let wsl = wsl_exe_path();
            let mut command = Command::new(wsl);
            command
                .args([
                    "-d",
                    distro,
                    "--cd",
                    "~",
                    "-e",
                    "sh",
                    "-c",
                    "trap 'exit 0' TERM INT; while :; do sleep 3600 & wait $!; done",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            crate::ssh::runner::hide_console(&mut command);
            command
                .spawn()
                .map_err(|error| format!("could not start WSL keepalive for {distro}: {error}"))
        }
        #[cfg(not(windows))]
        {
            let _ = distro;
            Err("WSL is only available on Windows".to_owned())
        }
    }

    fn is_port_free(&self, port: u16) -> bool {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        // If something already answers on the port, or bind fails, it is not free.
        if TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok() {
            return false;
        }
        TcpListener::bind(addr).is_ok()
    }

    fn probe_port_health(&self, port: u16) -> Option<HealthInfo> {
        fetch_loopback_health(port, Duration::from_millis(800))
    }
}

/// Raw byte output from a bounded child process (needed for UTF-16LE `wsl.exe` output).
#[cfg(windows)]
struct RawOutput {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    timed_out: bool,
}

#[cfg(windows)]
fn run_raw_bytes(program: &Path, args: &[&str], timeout: Duration) -> Result<RawOutput, String> {
    run_raw_bytes_with_stdin(program, args, None, timeout)
}

#[cfg(windows)]
fn run_raw_bytes_with_stdin(
    program: &Path,
    args: &[&str],
    stdin_bytes: Option<Vec<u8>>,
    timeout: Duration,
) -> Result<RawOutput, String> {
    use std::io::{Read, Write};
    use std::time::Instant;

    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::ssh::runner::hide_console(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not start {}: {error}", program.display()))?;

    let writer = stdin_bytes.and_then(|bytes| {
        let mut pipe = child.stdin.take()?;
        Some(std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        }))
    });

    let read_pipe = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        })
    };
    let stdout = read_pipe(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let stderr = read_pipe(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(format!("could not wait for {}: {error}", program.display())),
        }
    };

    if let Some(writer) = writer {
        let _ = writer.join();
    }

    Ok(RawOutput {
        code: if timed_out {
            None
        } else {
            status.and_then(|s| s.code())
        },
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
        timed_out,
    })
}

/// Computes lowercase hex SHA-256 of `data` without pulling in an extra crate
/// dependency for the desktop shell (FIPS 180-4).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9 + 63) & !63);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let vals = [a, b, c, d, e, f, g, hh];
        for (slot, val) in h.iter_mut().zip(vals) {
            *slot = slot.wrapping_add(val);
        }
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{word:08x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_test_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn script_output_summarizes_failure_reason() {
        let timeout = ScriptOutput {
            timed_out: true,
            ..Default::default()
        };
        assert_eq!(timeout.failure_reason(), "WSL command timed out");

        let err = ScriptOutput {
            code: Some(1),
            stderr: "line one\nrein install: curl missing\n\0\n".into(),
            ..Default::default()
        };
        assert_eq!(err.failure_reason(), "rein install: curl missing");

        let only_nuls = ScriptOutput {
            code: Some(1),
            stderr: "\0\0\n\0".into(),
            ..Default::default()
        };
        assert_eq!(only_nuls.failure_reason(), "WSL command exited with code 1");
    }

    #[test]
    fn parse_healthz_response_validates_rein_json_and_rejects_other_http_200() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n\
                  {\"status\":\"ok\",\"version\":\"2.7.0\",\"threads\":2,\"active_turns\":1,\"uptime_ms\":4200}";
        assert_eq!(
            parse_healthz_response(ok),
            Some(HealthInfo {
                version: "2.7.0".into(),
                active_turns: 1,
                uptime_ms: 4200,
            })
        );

        let wrong_service = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html>ok</html>";
        assert_eq!(parse_healthz_response(wrong_service), None);

        let non_200 =
            "HTTP/1.1 503 Service Unavailable\r\n\r\n{\"status\":\"ok\",\"version\":\"2.7.0\"}";
        assert_eq!(parse_healthz_response(non_200), None);
    }
}
