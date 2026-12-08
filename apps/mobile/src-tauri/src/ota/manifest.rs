//! The signed manifest a phone reads before it downloads an interface bundle
//! (ADR-120).
//!
//! `manifest.json` names one bundle: its id, the native fingerprint it was
//! built for, and the size and SHA-256 of `bundle.tar.gz`. `manifest.json.sig`
//! is a minisign signature over the exact manifest bytes, made with the same
//! key that signs the desktop updater and `SHA256SUMS`. The signature is
//! checked before any field is trusted; then the fingerprint, then whether the
//! bundle is newer than what the phone already has.
//!
//! The key and signature parsers follow `crates/rein-daemon/src/update.rs`
//! (`parse_public_key`, `parse_signature`). They are copied rather than shared:
//! the phone shell is its own Cargo workspace with no path dependency on
//! `crates/*`, and the daemon pulls in far more than a parser.

use std::cmp::Ordering;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};

/// The manifest layout this build understands.
pub const SCHEMA: u32 = 1;
/// The largest archive a phone downloads.
pub const MAX_ARCHIVE_BYTES: u64 = 50 * 1024 * 1024;
/// Manifests are a few hundred bytes; anything this large is not one.
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024;
/// A minisign signature in Tauri's base64 form is well under this.
pub const MAX_SIGNATURE_BYTES: usize = 4 * 1024;
/// The longest bundle id; ids are also directory names.
const MAX_ID_LEN: usize = 80;

/// One published interface bundle, as `manifest.json` describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    /// Layout version; only [`SCHEMA`] is accepted.
    pub schema: u32,
    /// `<createdAt>-<commit prefix>`; orders bundles and names their folder.
    pub id: String,
    /// The source commit's time in Unix seconds. Bundles order by this.
    pub created_at: u64,
    /// The native fingerprint the bundle was built against.
    pub fingerprint: String,
    /// The app version string the interface was built as.
    pub ui_version: String,
    /// Lower-case hex SHA-256 of `bundle.tar.gz`.
    pub archive_sha256: String,
    /// Exact size of `bundle.tar.gz` in bytes.
    pub archive_size: u64,
    /// The full source commit.
    pub commit: String,
    /// Optional release notes from the person who published it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// A bundle's place in the order: creation time, then id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleRef {
    pub id: String,
    pub created_at: u64,
}

impl BundleRef {
    /// Parses `<createdAt>-<suffix>`, the form every bundle id has.
    pub fn parse(id: &str) -> Option<Self> {
        if !valid_id(id) {
            return None;
        }
        let (created, _) = id.split_once('-')?;
        let created_at = created.parse().ok()?;
        Some(Self {
            id: id.to_owned(),
            created_at,
        })
    }

    /// Whether `self` was built after `other`. An equal id is not newer.
    pub fn is_newer_than(&self, other: &BundleRef) -> bool {
        order(self, other) == Ordering::Greater
    }
}

fn order(a: &BundleRef, b: &BundleRef) -> Ordering {
    a.created_at
        .cmp(&b.created_at)
        .then_with(|| a.id.cmp(&b.id))
}

/// Ids are folder names: ASCII letters, digits, `-`, `_` and `.`, never a
/// path component on their own, and must start with `<digits>-`.
pub fn valid_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_ID_LEN || id == "." || id == ".." {
        return false;
    }
    if !id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return false;
    }
    match id.split_once('-') {
        Some((created, rest)) => {
            !created.is_empty()
                && created.bytes().all(|byte| byte.is_ascii_digit())
                && !rest.is_empty()
        }
        None => false,
    }
}

/// What a manifest is checked against.
pub struct Expectation<'a> {
    /// This build's native fingerprint.
    pub fingerprint: &'a str,
    /// The newest bundle the phone already has: built-in, active or staged.
    pub newest: &'a BundleRef,
    /// Ids that failed to start here and are never taken again.
    pub blocked: &'a [String],
}

/// Why a manifest was not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejection {
    /// No key is compiled in, or it does not parse.
    NoKey(String),
    /// The signature does not parse or does not match.
    BadSignature(String),
    /// Too large, not JSON, or missing fields.
    Malformed(String),
    /// A layout this build does not read.
    UnsupportedSchema(u32),
    /// Built for another native build.
    WrongFingerprint,
    /// Not newer than what the phone has; nothing to do.
    NotNewer,
    /// It failed to start here before.
    Blocked,
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoKey(detail) => write!(f, "no usable update key: {detail}"),
            Self::BadSignature(detail) => write!(f, "the update signature is invalid: {detail}"),
            Self::Malformed(detail) => write!(f, "the update manifest is malformed: {detail}"),
            Self::UnsupportedSchema(schema) => {
                write!(
                    f,
                    "the update manifest uses schema {schema}, which this app cannot read"
                )
            }
            Self::WrongFingerprint => write!(f, "the update was built for a different app build"),
            Self::NotNewer => write!(f, "no newer interface is published"),
            Self::Blocked => write!(f, "the published interface failed to start on this phone"),
        }
    }
}

/// Verifies `manifest` against `signature` and `public_key`, then checks it
/// is for this build and newer than what the phone has.
///
/// The signature is checked over the exact bytes before the JSON is parsed, so
/// no unsigned field ever decides anything.
pub fn verify(
    manifest: &[u8],
    signature: &str,
    public_key: &str,
    expect: &Expectation<'_>,
) -> Result<Manifest, Rejection> {
    if manifest.len() > MAX_MANIFEST_BYTES {
        return Err(Rejection::Malformed(format!(
            "the manifest is larger than {MAX_MANIFEST_BYTES} bytes"
        )));
    }
    if signature.len() > MAX_SIGNATURE_BYTES {
        return Err(Rejection::BadSignature(
            "the signature file is too large".into(),
        ));
    }
    let key = parse_public_key(public_key).map_err(Rejection::NoKey)?;
    let signature = parse_signature(signature).map_err(Rejection::BadSignature)?;
    // Accept older non-prehashed minisign signatures, as the desktop updater
    // and `reind update` do; the key id and global signature are still checked.
    key.verify(manifest, &signature, true)
        .map_err(|error| Rejection::BadSignature(error.to_string()))?;

    let parsed: Manifest = serde_json::from_slice(manifest)
        .map_err(|error| Rejection::Malformed(error.to_string()))?;
    if parsed.schema != SCHEMA {
        return Err(Rejection::UnsupportedSchema(parsed.schema));
    }
    if parsed.fingerprint != expect.fingerprint {
        return Err(Rejection::WrongFingerprint);
    }
    let Some(bundle) = BundleRef::parse(&parsed.id) else {
        return Err(Rejection::Malformed(format!(
            "bad bundle id {:?}",
            parsed.id
        )));
    };
    if bundle.created_at != parsed.created_at {
        return Err(Rejection::Malformed(
            "the bundle id does not start with its creation time".into(),
        ));
    }
    if !is_sha256_hex(&parsed.archive_sha256) {
        return Err(Rejection::Malformed(
            "archiveSha256 is not a SHA-256".into(),
        ));
    }
    if parsed.archive_size == 0 || parsed.archive_size > MAX_ARCHIVE_BYTES {
        return Err(Rejection::Malformed(format!(
            "archiveSize {} is outside 1..={MAX_ARCHIVE_BYTES}",
            parsed.archive_size
        )));
    }
    if expect.blocked.contains(&parsed.id) {
        return Err(Rejection::Blocked);
    }
    if !bundle.is_newer_than(expect.newest) {
        return Err(Rejection::NotNewer);
    }
    Ok(parsed)
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Parses a minisign public key in `.key.pub`, base64-key or Tauri-config form.
pub fn parse_public_key(raw: &str) -> Result<PublicKey, String> {
    let raw = raw.trim();
    if raw.is_empty() || raw == crate::ota::runtime::PLACEHOLDER_PUBKEY {
        return Err("no minisign public key is compiled into this build".into());
    }
    let normalized = raw.replace("\r\n", "\n");
    let raw = normalized.trim();
    if raw.starts_with("untrusted comment:") {
        return PublicKey::decode(raw).map_err(|error| error.to_string());
    }
    // Tauri stores the base64 of the entire public-key file in its config.
    let compact: String = raw.chars().filter(|ch| !ch.is_whitespace()).collect();
    if let Ok(decoded) = BASE64.decode(&compact)
        && let Ok(text) = String::from_utf8(decoded)
        && text.contains("untrusted comment:")
    {
        return PublicKey::decode(text.trim()).map_err(|error| error.to_string());
    }
    PublicKey::from_base64(&compact).map_err(|error| error.to_string())
}

/// Parses a minisign signature in `.minisig` or Tauri `.sig` form.
pub fn parse_signature(raw: &str) -> Result<Signature, String> {
    let raw = raw.trim().replace("\r\n", "\n");
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("the signature is empty".into());
    }
    if raw.starts_with("untrusted comment:") {
        return Signature::decode(raw).map_err(|error| error.to_string());
    }
    let compact: String = raw.chars().filter(|ch| !ch.is_whitespace()).collect();
    let decoded = BASE64
        .decode(compact)
        .map_err(|_| "the signature is not minisign text or base64".to_string())?;
    let text = String::from_utf8(decoded).map_err(|_| "the signature is not UTF-8".to_string())?;
    Signature::decode(text.trim()).map_err(|error| error.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ota::test_keys::TestKey;

    pub(crate) const FINGERPRINT: &str =
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    pub(crate) fn manifest(id: &str, archive_sha256: &str, size: u64) -> Manifest {
        let created_at = id
            .split_once('-')
            .map_or(0, |(c, _)| c.parse().unwrap_or(0));
        Manifest {
            schema: SCHEMA,
            id: id.to_owned(),
            created_at,
            fingerprint: FINGERPRINT.to_owned(),
            ui_version: "2.3.0".into(),
            archive_sha256: archive_sha256.to_owned(),
            archive_size: size,
            commit: "a".repeat(40),
            notes: None,
        }
    }

    fn signed(key: &TestKey, manifest: &Manifest) -> (Vec<u8>, String) {
        let bytes = serde_json::to_vec_pretty(manifest).expect("serialise manifest");
        let signature = key.sign_tauri(&bytes);
        (bytes, signature)
    }

    fn embedded() -> BundleRef {
        BundleRef::parse("1700000000-aaaaaaaaaaaa").expect("valid id")
    }

    fn expect<'a>(newest: &'a BundleRef, blocked: &'a [String]) -> Expectation<'a> {
        Expectation {
            fingerprint: FINGERPRINT,
            newest,
            blocked,
        }
    }

    #[test]
    fn a_signed_newer_manifest_for_this_build_is_accepted() {
        let key = TestKey::generate();
        let wanted = manifest("1800000000-bbbbbbbbbbbb", &"c".repeat(64), 1024);
        let (bytes, signature) = signed(&key, &wanted);
        let newest = embedded();
        let got = verify(
            &bytes,
            &signature,
            &key.public_tauri(),
            &expect(&newest, &[]),
        )
        .expect("a valid manifest");
        assert_eq!(got, wanted);
        // The bare minisign text forms work too.
        let got = verify(
            &bytes,
            &key.sign_text(&bytes),
            &key.public_text(),
            &expect(&newest, &[]),
        )
        .expect("minisign text forms");
        assert_eq!(got.id, wanted.id);
    }

    #[test]
    fn another_key_is_refused() {
        let key = TestKey::generate();
        let other = TestKey::generate();
        let (bytes, signature) = signed(
            &key,
            &manifest("1800000000-bbbbbbbbbbbb", &"c".repeat(64), 1),
        );
        let newest = embedded();
        let error = verify(
            &bytes,
            &signature,
            &other.public_tauri(),
            &expect(&newest, &[]),
        )
        .expect_err("wrong key");
        assert!(matches!(error, Rejection::BadSignature(_)), "{error:?}");
    }

    #[test]
    fn a_changed_byte_is_refused() {
        let key = TestKey::generate();
        let (mut bytes, signature) = signed(
            &key,
            &manifest("1800000000-bbbbbbbbbbbb", &"c".repeat(64), 1),
        );
        // Bump the size without re-signing.
        let text = String::from_utf8(bytes.clone()).expect("utf8");
        bytes = text
            .replace("\"archiveSize\": 1", "\"archiveSize\": 2")
            .into_bytes();
        let newest = embedded();
        let error = verify(
            &bytes,
            &signature,
            &key.public_tauri(),
            &expect(&newest, &[]),
        )
        .expect_err("tampered");
        assert!(matches!(error, Rejection::BadSignature(_)), "{error:?}");
    }

    #[test]
    fn a_missing_key_disables_verification() {
        let key = TestKey::generate();
        let (bytes, signature) = signed(
            &key,
            &manifest("1800000000-bbbbbbbbbbbb", &"c".repeat(64), 1),
        );
        let newest = embedded();
        for public in ["", crate::ota::runtime::PLACEHOLDER_PUBKEY] {
            let error =
                verify(&bytes, &signature, public, &expect(&newest, &[])).expect_err("no key");
            assert!(matches!(error, Rejection::NoKey(_)), "{error:?}");
        }
    }

    #[test]
    fn another_fingerprint_is_refused() {
        let key = TestKey::generate();
        let mut other = manifest("1800000000-bbbbbbbbbbbb", &"c".repeat(64), 1);
        other.fingerprint = "f".repeat(64);
        let (bytes, signature) = signed(&key, &other);
        let newest = embedded();
        assert_eq!(
            verify(
                &bytes,
                &signature,
                &key.public_tauri(),
                &expect(&newest, &[])
            ),
            Err(Rejection::WrongFingerprint)
        );
    }

    #[test]
    fn an_older_or_equal_bundle_is_refused() {
        let key = TestKey::generate();
        let newest = BundleRef::parse("1800000000-bbbbbbbbbbbb").expect("id");
        for id in ["1800000000-bbbbbbbbbbbb", "1700000000-cccccccccccc"] {
            let (bytes, signature) = signed(&key, &manifest(id, &"c".repeat(64), 1));
            assert_eq!(
                verify(
                    &bytes,
                    &signature,
                    &key.public_tauri(),
                    &expect(&newest, &[])
                ),
                Err(Rejection::NotNewer),
                "{id}"
            );
        }
    }

    #[test]
    fn a_blocked_bundle_is_refused() {
        let key = TestKey::generate();
        let id = "1800000000-bbbbbbbbbbbb";
        let (bytes, signature) = signed(&key, &manifest(id, &"c".repeat(64), 1));
        let newest = embedded();
        let blocked = vec![id.to_owned()];
        assert_eq!(
            verify(
                &bytes,
                &signature,
                &key.public_tauri(),
                &expect(&newest, &blocked)
            ),
            Err(Rejection::Blocked)
        );
    }

    #[test]
    fn sizes_hashes_ids_and_schemas_are_checked_after_the_signature() {
        let key = TestKey::generate();
        let newest = embedded();
        let cases: Vec<(Manifest, &str)> = vec![
            (
                manifest("1800000000-b", &"c".repeat(64), 0),
                "empty archive",
            ),
            (
                manifest("1800000000-b", &"c".repeat(64), MAX_ARCHIVE_BYTES + 1),
                "over the cap",
            ),
            (
                manifest("1800000000-b", &"C".repeat(64), 1),
                "upper-case hash",
            ),
            (manifest("1800000000-b", "abc", 1), "short hash"),
            (manifest("1800000000-../x", &"c".repeat(64), 1), "path id"),
            (
                Manifest {
                    created_at: 1,
                    ..manifest("1800000000-b", &"c".repeat(64), 1)
                },
                "id and createdAt disagree",
            ),
        ];
        for (candidate, why) in cases {
            let (bytes, signature) = signed(&key, &candidate);
            let error = verify(
                &bytes,
                &signature,
                &key.public_tauri(),
                &expect(&newest, &[]),
            )
            .expect_err(why);
            assert!(matches!(error, Rejection::Malformed(_)), "{why}: {error:?}");
        }
        let mut future = manifest("1800000000-b", &"c".repeat(64), 1);
        future.schema = 2;
        let (bytes, signature) = signed(&key, &future);
        assert_eq!(
            verify(
                &bytes,
                &signature,
                &key.public_tauri(),
                &expect(&newest, &[])
            ),
            Err(Rejection::UnsupportedSchema(2))
        );
    }

    #[test]
    fn ids_order_by_time_then_text() {
        let a = BundleRef::parse("1700000000-zzz").expect("id");
        let b = BundleRef::parse("1800000000-aaa").expect("id");
        let c = BundleRef::parse("1800000000-bbb").expect("id");
        assert!(b.is_newer_than(&a));
        assert!(c.is_newer_than(&b));
        assert!(!b.is_newer_than(&b));
        for bad in [
            "", "-x", "17-", "abc-def", "17/x", "17-a/b", "17-a\\b", "..",
        ] {
            assert!(BundleRef::parse(bad).is_none(), "{bad:?}");
        }
    }
}
