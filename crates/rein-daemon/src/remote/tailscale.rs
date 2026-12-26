//! Tailscale detection.
//!
//! Tailscale is optional: while it is up, the daemon binds its secure listener
//! on the tailnet address and advertises that address ahead of the relay (see
//! [`super::tailnet`]). Detection is best-effort: "not found" simply means
//! "off".
//!
//! The interface list answers first: it needs no `tailscale` command, which
//! the macOS app does not install. The CLI is asked only when no interface has
//! Tailscale's IPv6 range (IPv6 is off on this computer). `tailscale status
//! --json` is preferred because it also names the node, and `tailscale ip -4`
//! is the fallback for older CLIs.
//!
//! The CLI talks to `tailscaled`, which can wedge; the whole detection shares
//! one [`DETECT_TIMEOUT`] and a child that outlives it is killed, so a stuck
//! Tailscale reads as "off" instead of hanging the daemon.

use std::io::Read;
use std::net::IpAddr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::network::{Interface, enumerate_interfaces};

/// How the daemon should treat Tailscale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TailscaleMode {
    /// Detect and use Tailscale when available (default).
    #[default]
    Auto,
    /// Never bind or advertise a tailnet address.
    Off,
}

impl TailscaleMode {
    /// Parses `auto` or `off`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" | "on" | "1" | "true" => Some(Self::Auto),
            "off" | "0" | "false" | "none" => Some(Self::Off),
            _ => None,
        }
    }

    /// Stable spelling for diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }
}

/// What Tailscale reports about this node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TailscaleStatus {
    /// Stable node name, when the status JSON names one.
    pub hostname: Option<String>,
    /// Tailnet IPv4 address.
    pub ipv4: Option<IpAddr>,
    /// Whether the backend reports the node online and logged in.
    pub online: bool,
}

impl TailscaleStatus {
    /// Whether a usable tailnet address was found.
    pub fn usable(&self) -> bool {
        self.online && self.ipv4.is_some()
    }
}

/// Upper bound on one whole detection, across every CLI invocation it tries.
pub const DETECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Detects the local Tailscale node, trying the platform binaries in order.
///
/// Blocks for at most [`DETECT_TIMEOUT`]; async callers should run it on the
/// blocking pool.
pub fn detect() -> Option<TailscaleStatus> {
    let deadline = Instant::now() + DETECT_TIMEOUT;
    status_json(deadline).or_else(|| ip_command(deadline))
}

/// The tailnet IPv4 address, when Tailscale is up.
pub fn tailnet_ip() -> Option<IpAddr> {
    if let Some(ip) = interface_ip(&enumerate_interfaces()) {
        return Some(ip);
    }
    let status = detect()?;
    status
        .usable()
        .then_some(status.ipv4?)
        .filter(|ip| !ip.is_loopback())
}

/// [`tailnet_ip`] without blocking the async runtime.
pub async fn tailnet_ip_async() -> Option<IpAddr> {
    tokio::task::spawn_blocking(tailnet_ip).await.ok().flatten()
}

/// The tailnet IPv4 address in the interface list.
///
/// Tailscale's interface is the one with an address in its own IPv6 range,
/// `fd7a:115c:a1e0::/48`. The IPv4 range `100.64.0.0/10` alone proves nothing:
/// Cloudflare WARP and carrier-grade NAT use it too.
fn interface_ip(interfaces: &[(Interface, IpAddr)]) -> Option<IpAddr> {
    let is_tailscale = |name: &str| {
        interfaces.iter().any(|(interface, ip)| {
            interface.name == name
                && matches!(ip, IpAddr::V6(ip) if ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0])
        })
    };
    interfaces
        .iter()
        .find(|(interface, ip)| {
            matches!(ip, IpAddr::V4(ip) if ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64)
                && is_tailscale(&interface.name)
        })
        .map(|(_, ip)| *ip)
}

/// Runs `tailscale status --json` and parses the self node.
fn status_json(deadline: Instant) -> Option<TailscaleStatus> {
    let output = run(&["status", "--json"], deadline)?;
    parse_status_json(&output)
}

/// Parses the subset of `tailscale status --json` the daemon needs.
pub fn parse_status_json(text: &str) -> Option<TailscaleStatus> {
    #[derive(Deserialize)]
    struct Wrapper {
        #[serde(rename = "BackendState", default)]
        backend_state: Option<String>,
        #[serde(rename = "Self", default)]
        this: Option<Node>,
    }
    #[derive(Deserialize)]
    struct Node {
        #[serde(rename = "HostName", default)]
        hostname: Option<String>,
        #[serde(rename = "DNSName", default)]
        dns_name: Option<String>,
        #[serde(rename = "TailscaleIPs", default)]
        ips: Vec<String>,
        #[serde(rename = "Online", default)]
        online: Option<bool>,
    }

    let wrapper: Wrapper = serde_json::from_str(text).ok()?;
    let backend = wrapper.backend_state.unwrap_or_default();
    let node = wrapper.this?;
    let ipv4 = node
        .ips
        .iter()
        .find_map(|value| value.parse::<IpAddr>().ok())
        .filter(|ip| ip.is_ipv4());
    Some(TailscaleStatus {
        hostname: node.hostname.or_else(|| {
            node.dns_name
                .map(|name| name.trim_end_matches('.').to_owned())
        }),
        ipv4,
        online: node.online.unwrap_or(false)
            && matches!(backend.as_str(), "Running" | "NeedsLogin" | ""),
    })
}

/// Runs `tailscale ip -4` for older CLIs without a usable status JSON.
fn ip_command(deadline: Instant) -> Option<TailscaleStatus> {
    let output = run(&["ip", "-4"], deadline)?;
    let ipv4 = output
        .lines()
        .find_map(|line| line.trim().parse::<IpAddr>().ok())
        .filter(|ip| ip.is_ipv4());
    Some(TailscaleStatus {
        hostname: None,
        ipv4,
        online: true,
    })
}

fn run(args: &[&str], deadline: Instant) -> Option<String> {
    // The macOS app carries its CLI inside and puts nothing on `PATH`.
    const BINARIES: [&str; 3] = [
        "tailscale",
        "tailscale.exe",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ];
    BINARIES
        .into_iter()
        .find_map(|binary| run_until(Path::new(binary), args, deadline))
}

/// Runs `binary` and returns its stdout when it exits successfully before
/// `deadline`. A child still running at the deadline is killed.
fn run_until(binary: &Path, args: &[&str], deadline: Instant) -> Option<String> {
    if Instant::now() >= deadline {
        return None;
    }
    let mut child = Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Drain stdout on its own thread so a large status JSON cannot fill the
    // pipe and stall the child. The thread is not joined on a timeout: a
    // grandchild holding the pipe open must not block the caller either.
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        let _ = tx.send(buffer);
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                tracing::debug!(binary = %binary.display(), "tailscale CLI timed out");
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    let output = rx
        .recv_timeout(remaining.max(Duration::from_millis(100)))
        .ok()?;
    Some(String::from_utf8_lossy(&output).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Budget for a fake CLI that is supposed to answer promptly.
    ///
    /// The tests below exercise "does a prompt CLI still answer", not the
    /// production [`DETECT_TIMEOUT`]. Injecting that budget would make the
    /// assertion about the machine's scheduling speed: a loaded runner can
    /// delay a `sh` that echoes by more than two seconds, and `run_until` would
    /// then correctly report a CLI that outlived its budget as off. The
    /// deadline itself is covered by
    /// [`a_hung_cli_is_killed_at_the_deadline`], which keeps a short one.
    #[cfg(unix)]
    const ANSWER_BUDGET: Duration = Duration::from_secs(60);

    /// Runs `/bin/sh -c <command>` through [`run_until`], with the budget
    /// starting after the preflight.
    ///
    /// The tests used to write a fresh executable script and spawn it at once.
    /// When another test thread forks while that write handle is still open,
    /// the child inherits it and the spawn fails with `Text file busy` (os
    /// error 26) - and `run_until` reports every spawn failure as `None`, which
    /// is exactly the answer the hung and failing tests expect. `/bin/sh` is
    /// never freshly written, so these tests exercise detection, not the
    /// filesystem.
    ///
    /// The preflight has its own budget so it can never spend the command's:
    /// the hung test's short deadline must be measured from the moment its own
    /// command is spawned, or a slow preflight would make `run_until` return
    /// `None` before starting it and the test would pass without a hung child.
    ///
    /// The positive control keeps a spawn failure from passing for a command's
    /// outcome in the tests that expect `None`: the shell really runs here, so
    /// a `None` from the command below is the command's own result.
    #[cfg(unix)]
    fn run_shell(args: &[&str], budget: Duration) -> Option<String> {
        let shell = Path::new("/bin/sh");
        assert!(
            shell.is_file(),
            "these tests need /bin/sh to stand in for the tailscale CLI"
        );
        assert!(
            run_until(shell, &["-c", "true"], Instant::now() + ANSWER_BUDGET).is_some(),
            "the test process could not run /bin/sh, so `None` below would be a spawn failure"
        );
        run_until(shell, args, Instant::now() + budget)
    }

    #[test]
    fn the_interface_list_tells_tailscale_from_other_networks() {
        let on = |name: &str, address: &str| {
            let interface = Interface {
                name: name.to_owned(),
                ..Interface::default()
            };
            (interface, address.parse::<IpAddr>().unwrap())
        };
        let lan = on("en0", "192.168.1.20");
        let warp = [
            on("CloudflareWARP", "100.96.0.7"),
            on("CloudflareWARP", "2606:4700:110:8a36::1"),
        ];
        let carrier = on("wwan0", "100.72.3.4");
        let found = Some("100.64.1.5".parse().unwrap());
        for name in ["tailscale0", "Tailscale", "utun4"] {
            let mut interfaces = vec![lan.clone(), carrier.clone()];
            interfaces.extend(warp.clone());
            assert_eq!(interface_ip(&interfaces), None);
            interfaces.push(on(name, "100.64.1.5"));
            assert_eq!(interface_ip(&interfaces), None, "IPv4 alone proves nothing");
            interfaces.push(on(name, "fd7a:115c:a1e0::5"));
            assert_eq!(interface_ip(&interfaces), found, "{name}");
        }
        // Another private IPv6 range is not Tailscale's.
        let other = [on("wg0", "100.64.1.5"), on("wg0", "fd7a:115c:a1e1::5")];
        assert_eq!(interface_ip(&other), None);
    }

    #[test]
    fn modes_parse_strictly() {
        assert_eq!(TailscaleMode::parse("AUTO"), Some(TailscaleMode::Auto));
        assert_eq!(TailscaleMode::parse("off"), Some(TailscaleMode::Off));
        assert_eq!(TailscaleMode::parse("sometimes"), None);
    }

    #[test]
    fn status_json_yields_the_tailnet_address() {
        let status = parse_status_json(
            r#"{
              "BackendState": "Running",
              "Self": {
                "HostName": "studio",
                "DNSName": "studio.tailnet.ts.net.",
                "TailscaleIPs": ["100.64.1.5", "fd7a:115c:a1e0::5"],
                "Online": true
              }
            }"#,
        )
        .unwrap();
        assert_eq!(status.ipv4, Some("100.64.1.5".parse().unwrap()));
        assert_eq!(status.hostname.as_deref(), Some("studio"));
        assert!(status.usable());
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_cli_is_killed_at_the_deadline() {
        let workspace = tempfile::tempdir().unwrap();
        let marker = workspace.path().join("started");
        // The marker proves the command under test really ran: without it, a
        // `None` from `run_until` could be the already-expired deadline, a
        // spawn failure or a preflight that ate the budget.
        let command = format!(": > '{}'; exec sleep 30", marker.display());
        let started = Instant::now();
        let output = run_shell(&["-c", &command], Duration::from_millis(300));
        assert_eq!(output, None);
        assert!(
            marker.exists(),
            "the hung command never started, so this proves nothing about the deadline"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(300),
            "the hung command was not given its deadline: {:?}",
            started.elapsed()
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "a hung tailscale CLI must not stall detection: {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_prompt_cli_still_answers() {
        let output = run_shell(&["-c", "echo 100.64.1.5"], ANSWER_BUDGET);
        assert_eq!(output.as_deref().map(str::trim), Some("100.64.1.5"));
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_cli_reads_as_off() {
        assert_eq!(run_shell(&["-c", "exit 1"], ANSWER_BUDGET), None);
    }

    #[test]
    fn a_stopped_node_is_not_usable() {
        let status = parse_status_json(
            r#"{"BackendState": "Stopped", "Self": {"TailscaleIPs": ["100.64.1.5"], "Online": false}}"#,
        )
        .unwrap();
        assert!(!status.usable());
    }
}
