use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

use pastespan_relay::config::Config;
use pastespan_relay::pair::{generate_mesh, generate_pair_with_listen};
use pastespan_relay::server::AppState;

#[derive(Parser)]
#[command(
    name = "pastespan-relay",
    version,
    about = "PasteSpan binary WebSocket relay"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the relay.
    Serve {
        #[arg(long, default_value = "relay.toml")]
        config: PathBuf,
    },
    /// Validate a relay configuration without starting the server.
    CheckConfig {
        #[arg(long, default_value = "relay.toml")]
        config: PathBuf,
    },
    /// Probe a running relay's /healthz endpoint (used by container/service health checks).
    Health {
        #[arg(long, default_value = "127.0.0.1:8080")]
        addr: std::net::SocketAddr,
    },
    /// Generate relay.toml (token hashes only) and two pairing files with plaintext tokens.
    GenPair {
        #[arg(long)]
        ws_url: String,
        #[arg(long, default_value = ".")]
        out_dir: PathBuf,
        #[arg(long)]
        force: bool,
        /// Bind/listen address written to relay.toml (e.g. 127.0.0.1:18080 for local tests).
        #[arg(long)]
        listen: Option<std::net::SocketAddr>,
        /// v2 routed room: comma-separated device names (2..=32), e.g. mac,windows,android.
        /// Requires --ws-url ending in /v2/ws; writes one pairing file per device.
        #[arg(long)]
        devices: Option<String>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    match Cli::parse().command {
        Command::CheckConfig { config } => {
            let cfg = Config::load(&config).map_err(|e| e.to_string())?;
            println!(
                "config ok: {} room(s), listen={}",
                cfg.rooms.len(),
                cfg.listen
            );
            Ok(())
        }
        Command::Health { addr } => {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut stream = tokio::net::TcpStream::connect(addr)
                .await
                .map_err(|e| format!("connect {addr}: {e}"))?;
            stream
                .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .await
                .map_err(|e| format!("write health request: {e}"))?;
            let mut response = Vec::new();
            stream
                .read_to_end(&mut response)
                .await
                .map_err(|e| format!("read health response: {e}"))?;
            let text = String::from_utf8_lossy(&response);
            if text.starts_with("HTTP/1.1 200") && text.contains("\"status\":\"ok\"") {
                println!("healthy: {addr}");
                Ok(())
            } else {
                Err(format!("unhealthy response from {addr}"))
            }
        }
        Command::GenPair {
            ws_url,
            out_dir,
            force,
            listen,
            devices,
        } => {
            if let Some(device_list) = devices {
                let names: Vec<String> = device_list
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let generated = generate_mesh(&ws_url, &out_dir, force, listen, &names)?;
                println!(
                    "generated v2 relay config: {}",
                    generated.relay_config_path.display()
                );
                for (name, path) in &generated.pairing_paths {
                    println!("generated pairing {name}: {}", path.display());
                }
                println!("room id (also in pairing files): {}", generated.room_id);
                println!("Keep all pairing files private; relay.toml contains only token hashes.");
            } else {
                let generated = generate_pair_with_listen(&ws_url, &out_dir, force, listen)?;
                println!(
                    "generated relay config: {}",
                    generated.relay_config_path.display()
                );
                println!("generated pairing A: {}", generated.device_a_path.display());
                println!("generated pairing B: {}", generated.device_b_path.display());
                println!("room id (also in pairing files): {}", generated.room_id);
                println!("Keep both pairing files private; relay.toml contains only token hashes.");
            }
            Ok(())
        }
        Command::Serve { config } => {
            let cfg = Config::load(&config).map_err(|e| e.to_string())?;
            let listen = cfg.listen;
            let listener = tokio::net::TcpListener::bind(listen)
                .await
                .map_err(|e| format!("bind {listen}: {e}"))?;
            let admin = match std::env::var("PASTESPAN_ADMIN_TOKEN") {
                Ok(raw) if !raw.trim().is_empty() => {
                    let token = raw.trim();
                    if token.len() < 16 {
                        return Err("PASTESPAN_ADMIN_TOKEN must be at least 16 characters".into());
                    }
                    Some(pastespan_relay::AdminState::new(token))
                }
                _ => None,
            };
            let admin_enabled = admin.is_some();
            let (router, state) = pastespan_relay::router_with_admin(cfg, admin, config.clone());
            spawn_reload(config, state.clone());
            spawn_invite_gc(state);
            if admin_enabled {
                tracing::info!(%listen, "pastespan-relay listening (self-host admin enabled)");
            } else {
                tracing::info!(%listen, "pastespan-relay listening");
            }
            axum::serve(listener, router)
                .await
                .map_err(|e| format!("server: {e}"))
        }
    }
}

/// Periodically remove expired, unclaimed self-invited devices from the relay configuration.
fn spawn_invite_gc(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(10));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume the immediate first tick so the sweep runs every ~10s after startup.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let removed = state.gc_expired_invites();
            if removed > 0 {
                tracing::info!(removed, "expired pending invites cleaned up");
            }
        }
    });
}

#[cfg(unix)]
fn spawn_reload(path: PathBuf, state: AppState) {
    use tokio::signal::unix::{signal, SignalKind};
    tokio::spawn(async move {
        let Ok(mut hup) = signal(SignalKind::hangup()) else {
            return;
        };
        while hup.recv().await.is_some() {
            match Config::load(&path) {
                Ok(cfg) => {
                    state.replace_config(cfg);
                    tracing::info!(path = %path.display(), "configuration reloaded");
                }
                Err(_) => {
                    // Never print raw config/token material; only the path and a generic error.
                    tracing::error!(path = %path.display(), "configuration reload rejected; keeping previous config");
                }
            }
        }
    });
}

#[cfg(not(unix))]
fn spawn_reload(_path: PathBuf, _state: AppState) {}
