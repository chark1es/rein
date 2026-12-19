//! The account vault (ADR-248).
//!
//! Memory notes, project records and instruction layers sync between the
//! account's daemons as records sealed under the **account vault key**
//! (AVK): 32 random bytes per epoch, which only daemons hold. rein-connect
//! stores ciphertext and orders writes per record by compare-and-swap on
//! opaque metadata; it never holds a key that opens a record.
//!
//! - [`crypto`]: the AVK, its HKDF subkeys, record sealing with the bound
//!   associated data, 256-byte padding and HMAC record ids.
//! - [`keys`]: genesis and epoch claims, and wrapping each epoch's key from
//!   one daemon to another over the person's mutual fingerprint trust
//!   (ADR-136), through [`keys::TrustedPeers`].
//! - [`keystore`]: where a daemon keeps its keys: the OS keychain, or a
//!   `0600` encrypted file next to the Noise identity.
//! - [`client`]: the typed HTTP client for `/v1/vault/*`.
//!
//! Phones and browsers never hold the AVK; they read through daemons.

#![deny(missing_docs)]

pub mod client;
pub mod crypto;
pub mod keys;
pub mod keystore;

pub use crypto::{CryptoError, IndexKey, RecordAad, SealedRecord, VaultKey};
pub use keys::{KeyError, LocalMachine, TrustedPeers, VaultKeyRing};
pub use keystore::{StoredKeys, VaultKeyStore};
