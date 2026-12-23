//! A `wss://` relay link builds its TLS config from rustls' process default.
//! With two providers linked (aws-lc-rs via reqwest, ring via sqlx) there is no
//! default until the daemon installs one, and building the config panicked.

#[test]
fn a_tls_client_config_builds_once_the_daemon_has_chosen_a_provider() {
    rein_daemon::install_tls_crypto_provider();
    // Installing again is harmless.
    rein_daemon::install_tls_crypto_provider();

    assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    // What tokio-tungstenite does for a `wss://` URL with native roots; rustls
    // deprecates this builder, but the test must take the same path.
    #[allow(deprecated)]
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    assert!(!config.alpn_protocols.contains(&b"h2".to_vec()));
}
