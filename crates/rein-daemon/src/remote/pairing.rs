//! Terminal QR rendering and the direct (`--direct`) pairing hand-off.
//!
//! `reind pair` prints a QR for a new device. The normal flow creates a pairing
//! on rein-connect and renders the `rein://pair?...` URL connect returns. The
//! `--direct` flow skips connect: the daemon writes a short-lived PSK plus its
//! address candidates to `<data_dir>/direct-pairing.json`, the running daemon
//! picks that up, and the QR carries the LAN/tailnet endpoint, the daemon's
//! Noise key and the one-time secret (ADR-010).
//!
//! The PSK is single-use: the transport clears it after the first successful
//! pairing, and the daemon clears it when the file expires.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use qrcode::{Color, QrCode};
use rein_transport::keys::{KEY_LEN, read_secret_file, write_secret_file};
use rein_transport::pairing::PairingPayload;
use serde::{Deserialize, Serialize};

/// File the CLI writes and the daemon watches.
pub const DIRECT_PAIRING_FILE: &str = "direct-pairing.json";

/// Sidecar listing the hashes of consumed secrets whose file could not be
/// deleted. A restart must never re-arm one of them.
pub const DIRECT_PAIRING_CONSUMED_FILE: &str = "direct-pairing.consumed";

/// How long a direct pairing stays open.
pub const DEFAULT_DIRECT_TTL_SECS: i64 = 300;

/// A pending direct pairing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectPairingFile {
    /// One-time PSK, hex.
    pub psk: String,
    /// Expiry, Unix seconds.
    pub expires_at: i64,
    /// Advertised addresses, preferred first (`host:port`).
    pub endpoints: Vec<String>,
    /// Human label, normally the host name.
    pub label: Option<String>,
    /// Scopes the paired device is granted. `reind pair --direct` always
    /// writes them; a file that records none reads `view` and `approve`, never
    /// the full default, because nobody is known to have chosen it.
    #[serde(default = "minimal_scopes")]
    pub scopes: Vec<rein_protocol::PairScope>,
    /// Pairs only a device that reached this daemon over loopback: an SSH
    /// pairing (ADR-142), meant for the forward that ends on this machine.
    /// A LAN listener that is on never accepts its secret.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub loopback_only: bool,
}

fn minimal_scopes() -> Vec<rein_protocol::PairScope> {
    rein_protocol::PairScope::MINIMAL.to_vec()
}

impl DirectPairingFile {
    /// Whether the pairing has expired.
    pub fn expired(&self) -> bool {
        self.expires_at <= Utc::now().timestamp()
    }

    /// Decodes the PSK, rejecting a malformed file.
    pub fn psk(&self) -> Result<[u8; KEY_LEN]> {
        let bytes = hex::decode(self.psk.trim()).context("direct pairing psk is not hex")?;
        bytes
            .as_slice()
            .try_into()
            .map_err(|_| anyhow::anyhow!("direct pairing psk must be {KEY_LEN} bytes"))
    }
}

/// Path of the direct pairing file.
pub fn direct_pairing_path(data_dir: &Path) -> PathBuf {
    data_dir.join(DIRECT_PAIRING_FILE)
}

/// Path of the consumed-secret sidecar.
pub fn direct_pairing_consumed_path(data_dir: &Path) -> PathBuf {
    data_dir.join(DIRECT_PAIRING_CONSUMED_FILE)
}

/// A stable, non-secret marker for a consumed one-time secret.
fn consumed_marker(psk: &[u8; KEY_LEN]) -> String {
    blake3::hash(psk).to_hex().to_string()
}

fn read_consumed_markers(data_dir: &Path) -> std::collections::BTreeSet<String> {
    std::fs::read_to_string(direct_pairing_consumed_path(data_dir))
        .map(|body| {
            body.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `psk` was consumed but its file could not be deleted.
pub(crate) fn direct_pairing_is_consumed(data_dir: &Path, psk: &[u8; KEY_LEN]) -> bool {
    read_consumed_markers(data_dir).contains(&consumed_marker(psk))
}

/// Records that `psk` was consumed, so the watcher refuses to arm its file
/// again. Best effort: the caller reports the failure that made this necessary.
fn mark_direct_pairing_consumed(data_dir: &Path, psk: &[u8; KEY_LEN]) -> std::io::Result<()> {
    let path = direct_pairing_consumed_path(data_dir);
    let mut markers = read_consumed_markers(data_dir);
    if !markers.insert(consumed_marker(psk)) {
        return Ok(());
    }
    let body = markers.into_iter().collect::<Vec<_>>().join("\n");
    std::fs::write(path, body)
}

/// Writes the direct pairing file with private permissions.
pub fn write_direct_pairing(data_dir: &Path, pairing: &DirectPairingFile) -> Result<PathBuf> {
    let path = direct_pairing_path(data_dir);
    let body = serde_json::to_vec(pairing).context("serialise direct pairing")?;
    write_secret_file(&path, &body)
        .with_context(|| format!("write direct pairing {}", path.display()))?;
    Ok(path)
}

/// Reads the direct pairing file, returning `None` when absent.
pub fn read_direct_pairing(data_dir: &Path) -> Result<Option<DirectPairingFile>> {
    let path = direct_pairing_path(data_dir);
    let Some(bytes) = read_secret_file(&path)
        .with_context(|| format!("read direct pairing {}", path.display()))?
    else {
        return Ok(None);
    };
    let pairing: DirectPairingFile =
        serde_json::from_slice(&bytes).context("parse direct pairing file")?;
    Ok(Some(pairing))
}

/// Deletes the direct pairing file, tolerating an already absent one.
///
/// A consumed or expired secret must not survive to be re-armed on the next
/// start, so the daemon deletes the file rather than only forgetting it.
pub fn remove_direct_pairing(data_dir: &Path) -> Result<()> {
    let path = direct_pairing_path(data_dir);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("delete direct pairing {}", path.display()))
        }
    }
}

/// Deletes the file when it carries `psk`, returning whether it did.
///
/// The one-time secret is consumed in the transport; this runs from the
/// consumed hook so the durable copy is gone before the device is authorised.
/// If the file cannot be deleted, its secret is recorded in the consumed
/// sidecar so the watcher refuses to arm it after a restart; the error is still
/// returned, which refuses the pairing.
pub fn invalidate_direct_pairing(data_dir: &Path, psk: &[u8; KEY_LEN]) -> Result<bool> {
    let Some(pairing) = read_direct_pairing(data_dir)? else {
        return Ok(false);
    };
    if pairing.psk().ok().as_ref() != Some(psk) {
        return Ok(false);
    }
    match remove_direct_pairing(data_dir) {
        Ok(()) => Ok(true),
        Err(error) => {
            if let Err(marker_error) = mark_direct_pairing_consumed(data_dir, psk) {
                tracing::warn!(
                    %marker_error,
                    "could not mark a consumed direct pairing; a restart might re-arm it"
                );
            }
            Err(error)
        }
    }
}

/// The pairing file the watcher may arm: absent, expired, or already consumed
/// files are not returned.
pub fn pending_direct_pairing(data_dir: &Path) -> Result<Option<DirectPairingFile>> {
    let Some(pairing) = read_direct_pairing(data_dir)? else {
        return Ok(None);
    };
    if pairing
        .psk()
        .ok()
        .is_some_and(|psk| direct_pairing_is_consumed(data_dir, &psk))
    {
        return Ok(None);
    }
    Ok(Some(pairing))
}

/// Builds the QR payload for a direct pairing.
pub fn direct_payload(
    endpoints: &[String],
    daemon_public: [u8; KEY_LEN],
    psk: [u8; KEY_LEN],
    label: Option<String>,
) -> Result<PairingPayload> {
    let primary = endpoints
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("a direct pairing needs at least one endpoint"))?;
    Ok(PairingPayload::new(
        primary,
        endpoints.iter().skip(1).cloned(),
        daemon_public,
        psk,
        label,
    ))
}

/// Renders `text` as a QR code using Unicode half blocks.
///
/// Two module rows share one terminal row: `▀` is dark on top, `▄` dark on the
/// bottom, `█` both and a space neither. A two-module quiet zone keeps scanners
/// happy on a white-on-black terminal without doubling the output height.
pub fn render_qr(text: &str) -> Result<String> {
    let code = QrCode::new(text.as_bytes()).context("encode the QR code")?;
    let width = code.width();
    let colors = code.to_colors();
    let dark = |x: usize, y: usize| -> bool {
        if x >= width || y >= width {
            return false;
        }
        colors[y * width + x] == Color::Dark
    };
    let quiet = 2;
    let mut out = String::new();
    for row in 0..width.div_ceil(2) {
        let top = row * 2;
        let bottom = top + 1;
        for x in 0..(width + quiet * 2) {
            if x < quiet || x >= width + quiet {
                out.push(' ');
                continue;
            }
            let column = x - quiet;
            match (dark(column, top), dark(column, bottom)) {
                (true, true) => out.push('█'),
                (true, false) => out.push('▀'),
                (false, true) => out.push('▄'),
                (false, false) => out.push(' '),
            }
        }
        out.push('\n');
    }
    Ok(out.trim_end_matches('\n').to_owned())
}

/// Formats an expiry as a short local-time hint.
pub fn expiry_hint(expires_at: i64) -> String {
    DateTime::from_timestamp(expires_at, 0)
        .map(|at| at.format("%H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "soon".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_rendering_uses_half_blocks_and_a_quiet_zone() {
        let code = render_qr("rein://pair?e=192.168.1.20:47800").unwrap();
        assert!(code.contains('█') || code.contains('▀') || code.contains('▄'));
        assert!(code.lines().count() > 4);
        assert!(!code.ends_with('\n'));
    }

    #[test]
    fn direct_pairing_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let pairing = DirectPairingFile {
            psk: "11".repeat(KEY_LEN),
            expires_at: Utc::now().timestamp() + 60,
            endpoints: vec!["192.168.1.20:47800".into()],
            label: Some("studio".into()),
            scopes: vec![rein_protocol::PairScope::View],
            loopback_only: false,
        };
        write_direct_pairing(dir.path(), &pairing).unwrap();
        assert_eq!(
            read_direct_pairing(dir.path()).unwrap(),
            Some(pairing.clone())
        );
        assert!(!pairing.expired());
        assert_eq!(pairing.psk().unwrap(), [0x11u8; KEY_LEN]);
    }

    #[test]
    fn a_file_without_scopes_reads_the_safe_default() {
        // Regression for E7: a file from before scopes existed (or one written
        // by a caller that omits the field) must not grant every scope.
        let dir = tempfile::tempdir().unwrap();
        let body = format!(
            r#"{{"psk":"{}","expires_at":{},"endpoints":["192.168.1.20:47800"]}}"#,
            "11".repeat(KEY_LEN),
            Utc::now().timestamp() + 60
        );
        write_secret_file(&direct_pairing_path(dir.path()), body.as_bytes()).unwrap();
        let pairing = read_direct_pairing(dir.path()).unwrap().unwrap();
        assert_eq!(
            pairing.scopes,
            vec![
                rein_protocol::PairScope::View,
                rein_protocol::PairScope::Approve
            ]
        );
    }

    #[test]
    fn the_consumed_secret_deletes_only_its_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let pairing = DirectPairingFile {
            psk: "11".repeat(KEY_LEN),
            expires_at: Utc::now().timestamp() + 60,
            endpoints: vec!["192.168.1.20:47800".into()],
            label: None,
            scopes: rein_protocol::PairScope::MINIMAL.to_vec(),
            loopback_only: false,
        };
        write_direct_pairing(dir.path(), &pairing).unwrap();
        assert!(
            !invalidate_direct_pairing(dir.path(), &[0x22u8; KEY_LEN]).unwrap(),
            "a different secret must not delete the file"
        );
        assert!(direct_pairing_path(dir.path()).exists());
        assert!(invalidate_direct_pairing(dir.path(), &[0x11u8; KEY_LEN]).unwrap());
        assert!(!direct_pairing_path(dir.path()).exists());
    }

    #[test]
    fn payload_puts_the_first_endpoint_in_front() {
        let payload = direct_payload(
            &["100.64.1.5:47800".into(), "192.168.1.20:47800".into()],
            [1u8; KEY_LEN],
            [2u8; KEY_LEN],
            Some("studio".into()),
        )
        .unwrap();
        assert_eq!(
            payload.candidates().collect::<Vec<_>>(),
            vec!["100.64.1.5:47800", "192.168.1.20:47800"]
        );
    }
}
