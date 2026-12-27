//! PasteSpan Relay: a single-instance, in-memory, binary-transparent WebSocket relay.
//!
//! The relay stores no payloads, never persists message history, and only keeps room
//! membership and bounded outgoing queues in memory. It never logs payloads or tokens.

pub mod admin;
pub mod config;
pub mod invite;
pub mod pair;
pub mod server;

pub use admin::AdminState;
pub use config::{Config, ConfigError};
pub use server::{router, router_with_admin, serve, AppState};
