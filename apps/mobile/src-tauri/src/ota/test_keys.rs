//! A minisign key made at test time, so no key material is ever committed.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

pub(crate) struct TestKey {
    pair: minisign::KeyPair,
}

impl TestKey {
    pub(crate) fn generate() -> Self {
        Self {
            // Ed25519, as Tauri's signer uses and `minisign-verify` checks.
            pair: minisign::KeyPair::generate_unencrypted_keypair(minisign::KeyAlgorithm::Ed25519)
                .expect("generate a test key"),
        }
    }

    /// The `.key.pub` text.
    pub(crate) fn public_text(&self) -> String {
        self.pair
            .pk
            .to_box()
            .expect("box the public key")
            .into_string()
    }

    /// The form Tauri's config and `REIN_UPDATER_PUBKEY` carry: base64 of the
    /// whole public-key file.
    pub(crate) fn public_tauri(&self) -> String {
        BASE64.encode(self.public_text())
    }

    /// A `.minisig` text signature over `data`.
    pub(crate) fn sign_text(&self, data: &[u8]) -> String {
        minisign::sign(
            Some(&self.pair.pk),
            &self.pair.sk,
            std::io::Cursor::new(data),
            Some("timestamp:0\tfile:manifest.json"),
            Some("test signature"),
        )
        .expect("sign")
        .into_string()
    }

    /// The `.sig` form `tauri signer sign` writes: base64 of the text.
    pub(crate) fn sign_tauri(&self, data: &[u8]) -> String {
        BASE64.encode(self.sign_text(data))
    }
}
