//! ClipX Relay: a single-instance, in-memory, binary-transparent WebSocket relay.
//!
//! The relay stores no payloads, never persists message history, and only keeps room
//! membership and bounded outgoing queues in memory. It never logs payloads or tokens.

pub mod config;
pub mod pair;
pub mod server;

pub use config::{Config, ConfigError};
pub use server::{router, serve, AppState};
