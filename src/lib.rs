pub mod bencode;
pub mod create;
pub mod limiter;
pub mod meta;
pub mod peer;
pub mod pool;
pub mod scaler;
pub mod session;
pub mod storage;
pub mod swarm;
pub mod torrent;
pub mod tracker;
pub mod ui;
pub mod wire;

/// Quantidade máxima de motores trabalhando no mesmo torrent.
pub const MOTORES: usize = 8;
/// Quantos começam ligados.
pub const INICIAIS: usize = 4;
