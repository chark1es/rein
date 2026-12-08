//! HTTPS for the update check (ADR-120).
//!
//! `ureq` with rustls on the `ring` provider and the Mozilla roots compiled in
//! (`webpki-roots`): a blocking client with no async runtime, no OpenSSL and
//! no platform verifier to initialise through JNI on Android. `ring` already
//! cross-compiles in the Android and iOS release jobs. Calls run on a
//! background thread, never the main one.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use super::archive;

/// Manifest and signature requests are small; a slow one means the network
/// is unhealthy.
const SMALL_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the archive may take to connect.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The archive may take minutes on a slow link, but not stall.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// What the check needs from the network, so it can run against files in
/// tests.
pub trait Fetch {
    /// A small file, refused past `cap` bytes; `None` when it is not
    /// published (HTTP 404).
    fn small(&self, url: &str, cap: usize) -> Result<Option<Vec<u8>>, String>;
    /// The archive, streamed to `dest` and checked against `size` and `sha256`.
    fn archive(&self, url: &str, dest: &Path, size: u64, sha256: &str) -> Result<(), String>;
}

pub struct Http {
    small: ureq::Agent,
    download: ureq::Agent,
}

impl Http {
    /// `https_only` is false only for a build whose base URL override is a
    /// plain `http://` test server.
    pub fn new(https_only: bool) -> Self {
        let user_agent = concat!("rein-mobile/", env!("CARGO_PKG_VERSION"));
        let small = ureq::Agent::config_builder()
            .https_only(https_only)
            .user_agent(user_agent)
            .timeout_global(Some(SMALL_TIMEOUT))
            .build();
        let download = ureq::Agent::config_builder()
            .https_only(https_only)
            .user_agent(user_agent)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_per_read(Some(IDLE_TIMEOUT))
            .build();
        Self {
            small: ureq::Agent::new_with_config(small),
            download: ureq::Agent::new_with_config(download),
        }
    }
}

fn describe(url: &str, error: ureq::Error) -> String {
    match error {
        ureq::Error::StatusCode(404) => format!("{url} is not published"),
        ureq::Error::StatusCode(code) => format!("{url} answered HTTP {code}"),
        other => format!("{url}: {other}"),
    }
}

impl Fetch for Http {
    fn small(&self, url: &str, cap: usize) -> Result<Option<Vec<u8>>, String> {
        let response = match self.small.get(url).call() {
            Ok(response) => response,
            Err(ureq::Error::StatusCode(404)) => return Ok(None),
            Err(error) => return Err(describe(url, error)),
        };
        let mut body = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(cap as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|error| format!("read {url}: {error}"))?;
        if body.len() > cap {
            return Err(format!("{url} is larger than {cap} bytes"));
        }
        Ok(Some(body))
    }

    fn archive(&self, url: &str, dest: &Path, size: u64, sha256: &str) -> Result<(), String> {
        let response = self
            .download
            .get(url)
            .call()
            .map_err(|error| describe(url, error))?;
        archive::download_verified(response.into_body().into_reader(), dest, size, sha256)
    }
}
