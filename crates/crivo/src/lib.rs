//! Crivo: a home network DNS filter.

pub mod auth;
pub mod blocklist;
pub mod cache;
pub mod companies;
pub mod config;
pub mod dashboard;
pub mod lists;
pub mod live;
pub mod server;
pub mod stats;
pub mod storage;
pub mod upstream;

/// Selects `ring` as the TLS crypto backend for outgoing HTTPS (blocklist
/// downloads). `ring` cross-compiles to the Raspberry Pi with just a C
/// compiler. Safe to call more than once.
pub fn install_crypto_provider() {
    // Fails only if a provider is already installed, which is fine.
    let _ = rustls::crypto::ring::default_provider().install_default();
}
