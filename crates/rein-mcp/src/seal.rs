//! Sealing MCP secret values to one of the account's machines (ADR-136).
//!
//! A machine that holds a server's values seals them, once per recipient
//! machine, so that rein-connect stores and forwards only ciphertext it has
//! no key for. The recipient's key is its daemon's long-term X25519 static
//! key, the one its Noise transport already uses and rein-connect already
//! lists for the account (ADR-031): no new key material is published.
//!
//! The construction is the authenticated shape of RFC 9180 (HPKE `mode_auth`
//! with DHKEM(X25519)), built only from primitives already in the tree, not
//! byte-compatible with RFC 9180:
//!
//! 1. The sender makes a fresh ephemeral X25519 key `e`.
//! 2. `ikm = DH(e, R) || DH(S, R)`, where `R` is the recipient's static
//!    key and `S` the sender's. Both must be contributory (no low-order
//!    point).
//! 3. `key || nonce = HKDF-SHA256(salt = e_pub || S_pub || R_pub, ikm,
//!    info = "rein mcp secrets seal v1")`, 32 + 12 bytes.
//! 4. ChaCha20-Poly1305 over the values with the context below as
//!    associated data.
//!
//! The second DH authenticates the sender: only a holder of `S` (or of `R`)
//! can make a packet the recipient opens under `S_pub`. So rein-connect,
//! which knows every public key, can neither read a packet nor forge one.
//!
//! The associated data binds the packet to the account, the server, the
//! definition revision, version and edit, the sender and the recipient. A packet
//! moved to another server, another machine, another account or another
//! revision fails to open; a revision older than the one a machine holds is
//! refused by the caller ([`crate::sync`]), so an old packet cannot roll a
//! value back.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroize;

/// The format byte every sealed packet starts with.
pub const SEAL_V1: u8 = 1;

/// HKDF `info` for [`SEAL_V1`].
const INFO_V1: &[u8] = b"rein mcp secrets seal v1";

/// Domain label at the start of the associated data of a secrets packet.
const AAD_LABEL: &[u8] = b"rein-mcp-secrets-v1";
/// Domain label at the start of the associated data of a confirmation
/// statement, so neither can ever pass as the other.
const AAD_CONFIRM_LABEL: &[u8] = b"rein-mcp-confirm-v1";

/// What a sealed message is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// One server's secret values (or a removal) at one edit.
    Secrets,
    /// "I confirmed this machine's key" ([`rein_protocol::McpSealedConfirmation`]).
    Confirmation,
}

/// Length of an X25519 key.
pub const KEY_LEN: usize = 32;

/// The longest plaintext a packet may carry.
pub const MAX_PLAINTEXT: usize = 64 * 1024;

/// The most bytes of secret values (names and values together) one server
/// may hold, checked when the person saves them, so its packet always fits
/// under [`MAX_PLAINTEXT`] with room for its framing.
pub const MAX_VALUES: usize = 48 * 1024;

/// What a packet belongs to. Every field is bound into the seal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealContext<'a> {
    /// What it is.
    pub purpose: Purpose,
    /// The account (rein-connect user id).
    pub user_id: &'a str,
    /// The server id.
    pub server_id: &'a str,
    /// The definition revision the values belong to.
    pub revision: i64,
    /// The definition version the values belong to.
    pub version: &'a str,
    /// The edit the values belong to (ADR-136 rule 2).
    pub edit_id: &'a str,
    /// The sealing machine's connect device id.
    pub sender_device_id: &'a str,
    /// The opening machine's connect device id.
    pub recipient_device_id: &'a str,
}

impl SealContext<'_> {
    /// The associated data: a label, then every field length-prefixed, so
    /// no two contexts encode the same.
    fn aad(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(match self.purpose {
            Purpose::Secrets => AAD_LABEL,
            Purpose::Confirmation => AAD_CONFIRM_LABEL,
        });
        for field in [
            self.user_id.as_bytes(),
            self.server_id.as_bytes(),
            &self.revision.to_be_bytes(),
            self.version.as_bytes(),
            self.edit_id.as_bytes(),
            self.sender_device_id.as_bytes(),
            self.recipient_device_id.as_bytes(),
        ] {
            out.extend_from_slice(&(field.len() as u32).to_be_bytes());
            out.extend_from_slice(field);
        }
        out
    }
}

/// Why a packet could not be sealed or opened. Deliberately coarse: an
/// opening failure says nothing about which check failed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SealError {
    /// The system had no randomness.
    #[error("no randomness for a sealing key")]
    NoRandomness,
    /// A key was a low-order point.
    #[error("a machine key is not usable for sealing")]
    BadKey,
    /// The values are too large.
    #[error("the secret values are too large to seal")]
    TooLarge,
    /// The packet is malformed, for another context, for another key,
    /// from another sender, or was changed.
    #[error("the sealed secrets could not be opened")]
    Open,
}

/// Seals `plaintext` from `sender_secret` to `recipient_public`.
pub fn seal(
    sender_secret: &[u8; KEY_LEN],
    recipient_public: &[u8; KEY_LEN],
    context: &SealContext<'_>,
    plaintext: &[u8],
) -> Result<Vec<u8>, SealError> {
    seal_with(
        sender_secret,
        recipient_public,
        INFO_V1,
        &context.aad(),
        plaintext,
    )
}

/// Opens a packet sealed by `sender_public` to `recipient_secret` for
/// exactly `context`.
pub fn open(
    recipient_secret: &[u8; KEY_LEN],
    sender_public: &[u8; KEY_LEN],
    context: &SealContext<'_>,
    sealed: &[u8],
) -> Result<Vec<u8>, SealError> {
    open_with(
        recipient_secret,
        sender_public,
        INFO_V1,
        &context.aad(),
        sealed,
    )
}

/// The same construction for another purpose, which names its own HKDF
/// `info` and associated data (ADR-248: the account vault key wrap). A
/// different `info` gives different keys for the same pair of machines, so
/// a packet of one purpose never opens as another; the caller's associated
/// data binds it to its context the way [`SealContext`] does for MCP.
pub fn seal_with(
    sender_secret: &[u8; KEY_LEN],
    recipient_public: &[u8; KEY_LEN],
    info: &[u8],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, SealError> {
    if plaintext.len() > MAX_PLAINTEXT {
        return Err(SealError::TooLarge);
    }
    let mut ephemeral_bytes = [0u8; KEY_LEN];
    getrandom::fill(&mut ephemeral_bytes).map_err(|_| SealError::NoRandomness)?;
    let ephemeral = StaticSecret::from(ephemeral_bytes);
    ephemeral_bytes.zeroize();
    let ephemeral_public = PublicKey::from(&ephemeral);
    let sender = StaticSecret::from(*sender_secret);
    let sender_public = PublicKey::from(&sender);
    let recipient = PublicKey::from(*recipient_public);

    let first = ephemeral.diffie_hellman(&recipient);
    let second = sender.diffie_hellman(&recipient);
    if !first.was_contributory() || !second.was_contributory() {
        return Err(SealError::BadKey);
    }
    let (mut key, nonce) = derive(
        info,
        first.as_bytes(),
        second.as_bytes(),
        ephemeral_public.as_bytes(),
        sender_public.as_bytes(),
        recipient_public,
    );
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
    key.zeroize();
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| SealError::TooLarge)?;
    let mut out = Vec::with_capacity(1 + KEY_LEN + ciphertext.len());
    out.push(SEAL_V1);
    out.extend_from_slice(ephemeral_public.as_bytes());
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Opens a packet made by [`seal_with`] under the same `info` and `aad`.
pub fn open_with(
    recipient_secret: &[u8; KEY_LEN],
    sender_public: &[u8; KEY_LEN],
    info: &[u8],
    aad: &[u8],
    sealed: &[u8],
) -> Result<Vec<u8>, SealError> {
    if sealed.len() < 1 + KEY_LEN + 16 || sealed[0] != SEAL_V1 {
        return Err(SealError::Open);
    }
    let ephemeral_public: [u8; KEY_LEN] = sealed[1..1 + KEY_LEN]
        .try_into()
        .map_err(|_| SealError::Open)?;
    let recipient = StaticSecret::from(*recipient_secret);
    let recipient_public = PublicKey::from(&recipient);
    let first = recipient.diffie_hellman(&PublicKey::from(ephemeral_public));
    let second = recipient.diffie_hellman(&PublicKey::from(*sender_public));
    if !first.was_contributory() || !second.was_contributory() {
        return Err(SealError::Open);
    }
    let (mut key, nonce) = derive(
        info,
        first.as_bytes(),
        second.as_bytes(),
        &ephemeral_public,
        sender_public,
        recipient_public.as_bytes(),
    );
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
    key.zeroize();
    cipher
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &sealed[1 + KEY_LEN..],
                aad,
            },
        )
        .map_err(|_| SealError::Open)
}

/// The public half of an X25519 secret.
pub fn public_key(secret: &[u8; KEY_LEN]) -> [u8; KEY_LEN] {
    PublicKey::from(&StaticSecret::from(*secret)).to_bytes()
}

fn derive(
    info: &[u8],
    first: &[u8; KEY_LEN],
    second: &[u8; KEY_LEN],
    ephemeral_public: &[u8; KEY_LEN],
    sender_public: &[u8; KEY_LEN],
    recipient_public: &[u8; KEY_LEN],
) -> ([u8; 32], [u8; 12]) {
    let mut ikm = [0u8; 2 * KEY_LEN];
    ikm[..KEY_LEN].copy_from_slice(first);
    ikm[KEY_LEN..].copy_from_slice(second);
    let mut salt = [0u8; 3 * KEY_LEN];
    salt[..KEY_LEN].copy_from_slice(ephemeral_public);
    salt[KEY_LEN..2 * KEY_LEN].copy_from_slice(sender_public);
    salt[2 * KEY_LEN..].copy_from_slice(recipient_public);
    let hkdf = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    ikm.zeroize();
    let mut okm = [0u8; 44];
    hkdf.expand(info, &mut okm)
        .expect("44 bytes is a valid HKDF-SHA256 output length");
    let mut key = [0u8; 32];
    let mut nonce = [0u8; 12];
    key.copy_from_slice(&okm[..32]);
    nonce.copy_from_slice(&okm[32..]);
    okm.zeroize();
    (key, nonce)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret() -> [u8; KEY_LEN] {
        let mut bytes = [0u8; KEY_LEN];
        getrandom::fill(&mut bytes).unwrap();
        bytes
    }

    fn context<'a>(recipient: &'a str, revision: i64) -> SealContext<'a> {
        SealContext {
            purpose: Purpose::Secrets,
            user_id: "user-1",
            server_id: "srv_1",
            revision,
            version: "v1",
            edit_id: "edit-1",
            sender_device_id: "dev-a",
            recipient_device_id: recipient,
        }
    }

    // Built at runtime: the repository holds no secret-shaped literal.
    fn value() -> Vec<u8> {
        format!("{{\"env/TOKEN\":\"{}\"}}", "x7".repeat(20)).into_bytes()
    }

    #[test]
    fn a_sealed_value_opens_for_its_recipient() {
        let (sender, recipient) = (secret(), secret());
        let sealed = seal(
            &sender,
            &public_key(&recipient),
            &context("dev-b", 3),
            &value(),
        )
        .unwrap();
        let opened = open(
            &recipient,
            &public_key(&sender),
            &context("dev-b", 3),
            &sealed,
        )
        .unwrap();
        assert_eq!(opened, value());
        // The ciphertext does not carry the value in the clear.
        let needle = "x7".repeat(20);
        assert!(!String::from_utf8_lossy(&sealed).contains(&needle));
    }

    #[test]
    fn another_machine_cannot_open_it() {
        let (sender, recipient, other) = (secret(), secret(), secret());
        let sealed = seal(
            &sender,
            &public_key(&recipient),
            &context("dev-b", 3),
            &value(),
        )
        .unwrap();
        assert_eq!(
            open(&other, &public_key(&sender), &context("dev-b", 3), &sealed),
            Err(SealError::Open)
        );
    }

    #[test]
    fn a_packet_from_someone_else_is_refused() {
        // rein-connect knows the recipient's public key and could seal to
        // it; without a machine's own secret it cannot pass as that machine.
        let (sender, recipient, forger) = (secret(), secret(), secret());
        let forged = seal(
            &forger,
            &public_key(&recipient),
            &context("dev-b", 3),
            &value(),
        )
        .unwrap();
        assert_eq!(
            open(
                &recipient,
                &public_key(&sender),
                &context("dev-b", 3),
                &forged
            ),
            Err(SealError::Open)
        );
    }

    #[test]
    fn a_changed_context_or_byte_fails() {
        let (sender, recipient) = (secret(), secret());
        let sealed = seal(
            &sender,
            &public_key(&recipient),
            &context("dev-b", 3),
            &value(),
        )
        .unwrap();
        let sender_public = public_key(&sender);
        // An older revision: a replayed packet cannot pass as the current one.
        assert!(open(&recipient, &sender_public, &context("dev-b", 2), &sealed).is_err());
        // Another recipient id, another server, another account.
        assert!(open(&recipient, &sender_public, &context("dev-c", 3), &sealed).is_err());
        let mut moved = context("dev-b", 3);
        moved.server_id = "srv_2";
        assert!(open(&recipient, &sender_public, &moved, &sealed).is_err());
        let mut account = context("dev-b", 3);
        account.user_id = "user-2";
        assert!(open(&recipient, &sender_public, &account, &sealed).is_err());
        let mut version = context("dev-b", 3);
        version.version = "v2";
        assert!(open(&recipient, &sender_public, &version, &sealed).is_err());
        // The same fields for another purpose: a secrets packet never passes
        // as a confirmation statement.
        let mut purpose = context("dev-b", 3);
        purpose.purpose = Purpose::Confirmation;
        assert!(open(&recipient, &sender_public, &purpose, &sealed).is_err());
        // Another edit at the same revision and version (two machines that
        // rotated one token): it does not pass as the stored one.
        let mut edit = context("dev-b", 3);
        edit.edit_id = "edit-2";
        assert!(open(&recipient, &sender_public, &edit, &sealed).is_err());
        // A flipped ciphertext byte.
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(open(&recipient, &sender_public, &context("dev-b", 3), &tampered).is_err());
        // Truncated, or another format.
        assert!(
            open(
                &recipient,
                &sender_public,
                &context("dev-b", 3),
                &sealed[..20]
            )
            .is_err()
        );
        let mut format = sealed;
        format[0] = 9;
        assert!(open(&recipient, &sender_public, &context("dev-b", 3), &format).is_err());
    }

    #[test]
    fn another_purpose_never_opens_as_mcp() {
        // The vault key wrap (ADR-248) uses the same construction under its
        // own info: a packet of one never opens as the other.
        let (sender, recipient) = (secret(), secret());
        let ctx = context("dev-b", 3);
        let sealed = seal(&sender, &public_key(&recipient), &ctx, &value()).unwrap();
        let sender_public = public_key(&sender);
        assert!(open_with(&recipient, &sender_public, b"other v1", &ctx.aad(), &sealed).is_err());
        let other = seal_with(
            &sender,
            &public_key(&recipient),
            b"other v1",
            &ctx.aad(),
            &value(),
        )
        .unwrap();
        assert!(open(&recipient, &sender_public, &ctx, &other).is_err());
        assert_eq!(
            open_with(&recipient, &sender_public, b"other v1", &ctx.aad(), &other).unwrap(),
            value()
        );
    }

    #[test]
    fn a_low_order_key_is_refused() {
        let sender = secret();
        assert_eq!(
            seal(&sender, &[0u8; KEY_LEN], &context("dev-b", 1), b"{}"),
            Err(SealError::BadKey)
        );
    }

    #[test]
    fn two_seals_of_one_value_differ() {
        let (sender, recipient) = (secret(), secret());
        let one = seal(
            &sender,
            &public_key(&recipient),
            &context("dev-b", 1),
            &value(),
        )
        .unwrap();
        let two = seal(
            &sender,
            &public_key(&recipient),
            &context("dev-b", 1),
            &value(),
        )
        .unwrap();
        assert_ne!(one, two);
    }
}
