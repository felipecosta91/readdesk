//! Redesk: acesso remoto de código aberto para a rede local.

pub mod capture;
pub mod client;
pub mod clipboard;
pub mod config;
pub mod discovery;
pub mod files;
pub mod host;
pub mod input;
pub mod keys;
pub mod outbox;
pub mod platform;
pub mod proto;
pub mod secure;
pub mod ui;

/// Porta padrão, usada em TCP (sessões) e UDP (descoberta).
pub const DEFAULT_PORT: u16 = 47110;

pub fn port() -> u16 {
    std::env::var("REDESK_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}
