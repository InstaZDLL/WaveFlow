//! The TLS provider of the whole process, installed before anything can
//! open a connection.

/// Makes aws-lc-rs the process-wide rustls `CryptoProvider`.
///
/// Three things read that default, and each would fall back on *ring*, or
/// on nothing, if this had not run first:
///
/// - `reqwest` takes the installed provider when there is one and only
///   then its own (*ring*, in the 0.12 the app's clients are built with);
/// - the updater's client does the same, and installs *ring* itself when
///   it finds none;
/// - `tokio-tungstenite`'s `connect_async` (the remote source's wake-up
///   socket) builds its config from the default alone, and rustls can no
///   longer guess one from its crate features once two providers are
///   compiled in: it panics on the first `wss://` upgrade.
///
/// aws-lc-rs rather than *ring* for its key exchange: it offers the hybrid
/// X25519MLKEM768 first, which *ring* does not have (rustls deprecates it
/// as a provider for that since 0.23.48). The LAN listener names the same
/// provider for itself (`waveflow_core::lan`), whatever is installed here.
///
/// A second call changes nothing: `install_default` refuses once a default
/// exists, and that refusal is dropped.
pub(crate) fn install_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use super::install_crypto_provider;

    /// What the process default offers once installed, in order: the hybrid
    /// group first, so a server that has it picks it.
    #[test]
    fn the_installed_provider_offers_the_hybrid_key_exchange_first() {
        install_crypto_provider();
        let provider = rustls::crypto::CryptoProvider::get_default().expect("a default provider");
        let first = provider.kx_groups.first().expect("a key exchange group");
        assert_eq!(first.name(), rustls::NamedGroup::X25519MLKEM768);
    }
}
