use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::config::{hash_token, valid_room_id, Config, DeviceConfig, RoomConfig};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingFile {
    pub protocol_version: u32,
    pub relay_url: String,
    pub room_id: String,
    pub device_name: String,
    /// `initiator` is device-a, `responder` is device-b for the Noise XX handshake.
    pub role: String,
    /// Plaintext per-device access token. Keep this file private.
    pub token: String,
}

#[derive(Debug)]
pub struct GeneratedPair {
    pub relay_config_path: PathBuf,
    pub device_a_path: PathBuf,
    pub device_b_path: PathBuf,
    pub room_id: String,
}

fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    OsRng.fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

pub fn generate_pair(
    relay_url: &str,
    out_dir: &Path,
    force: bool,
) -> Result<GeneratedPair, String> {
    generate_pair_with_listen(relay_url, out_dir, force, None)
}

pub fn generate_pair_with_listen(
    relay_url: &str,
    out_dir: &Path,
    force: bool,
    listen: Option<SocketAddr>,
) -> Result<GeneratedPair, String> {
    if !(relay_url.starts_with("wss://") || relay_url.starts_with("ws://")) {
        return Err("relay_url must start with wss:// (or ws:// for local testing)".into());
    }
    if relay_url.ends_with('/') {
        return Err("relay_url must point at /v1/ws".into());
    }
    let room_id = random_token(32);
    if !valid_room_id(&room_id) {
        return Err("generated room id failed validation".into());
    }
    let token_a = random_token(32);
    let token_b = random_token(32);
    let config = Config {
        listen: listen.unwrap_or_else(|| Config::default().listen),
        rooms: vec![RoomConfig {
            id: room_id.clone(),
            devices: vec![
                DeviceConfig {
                    name: "device-a".into(),
                    token_sha256: hash_token(&token_a),
                },
                DeviceConfig {
                    name: "device-b".into(),
                    token_sha256: hash_token(&token_b),
                },
            ],
        }],
        ..Config::default()
    };
    config.validate().map_err(|e| e.to_string())?;

    let relay_config_path = out_dir.join("relay.toml");
    let device_a_path = out_dir.join("device-a.toml");
    let device_b_path = out_dir.join("device-b.toml");
    for path in [&relay_config_path, &device_a_path, &device_b_path] {
        if path.exists() && !force {
            return Err(format!(
                "{} already exists (pass --force to overwrite)",
                path.display()
            ));
        }
    }
    std::fs::create_dir_all(out_dir).map_err(|e| format!("create {}: {e}", out_dir.display()))?;

    let relay_toml = toml::to_string_pretty(&config).map_err(|e| e.to_string())?;
    let pair_a = PairingFile {
        protocol_version: 1,
        relay_url: relay_url.to_string(),
        room_id: room_id.clone(),
        device_name: "device-a".into(),
        role: "initiator".into(),
        token: token_a,
    };
    let pair_b = PairingFile {
        protocol_version: 1,
        relay_url: relay_url.to_string(),
        room_id: room_id.clone(),
        device_name: "device-b".into(),
        role: "responder".into(),
        token: token_b,
    };
    write_private(&relay_config_path, relay_toml.as_bytes())?;
    write_private(
        &device_a_path,
        toml::to_string_pretty(&pair_a)
            .map_err(|e| e.to_string())?
            .as_bytes(),
    )?;
    write_private(
        &device_b_path,
        toml::to_string_pretty(&pair_b)
            .map_err(|e| e.to_string())?
            .as_bytes(),
    )?;
    Ok(GeneratedPair {
        relay_config_path,
        device_a_path,
        device_b_path,
        room_id,
    })
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod {}: {e}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_loadable_config_and_two_pairing_files() {
        let dir = std::env::temp_dir().join(format!(
            "clipx-relay-pair-test-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let generated = generate_pair("wss://relay.example.test/v1/ws", &dir, false).unwrap();
        assert_eq!(generated.room_id.len(), 43);
        let cfg = Config::load(&generated.relay_config_path).unwrap();
        assert_eq!(cfg.rooms.len(), 1);
        assert_eq!(cfg.rooms[0].devices.len(), 2);
        let a: PairingFile =
            toml::from_str(&std::fs::read_to_string(&generated.device_a_path).unwrap()).unwrap();
        let b: PairingFile =
            toml::from_str(&std::fs::read_to_string(&generated.device_b_path).unwrap()).unwrap();
        assert_eq!(a.room_id, generated.room_id);
        assert_eq!(b.room_id, generated.room_id);
        assert_eq!(a.protocol_version, 1);
        assert_eq!(b.protocol_version, 1);
        assert_eq!(a.role, "initiator");
        assert_eq!(b.role, "responder");
        assert_ne!(a.token, b.token);
        assert_eq!(hash_token(&a.token), cfg.rooms[0].devices[0].token_sha256);
        assert_eq!(hash_token(&b.token), cfg.rooms[0].devices[1].token_sha256);
        assert!(generate_pair("wss://relay.example.test/v1/ws", &dir, false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_bad_relay_urls() {
        let dir = std::env::temp_dir().join("clipx-relay-pair-bad-url");
        assert!(generate_pair("http://relay.example.test/v1/ws", &dir, true).is_err());
        assert!(generate_pair("wss://relay.example.test/v1/ws/", &dir, true).is_err());
    }
}
