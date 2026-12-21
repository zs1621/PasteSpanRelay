use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::config::{
    hash_token, valid_room_id, Config, DeviceConfig, RoomConfig, MAX_DEVICES_PER_ROOM,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingFile {
    pub protocol_version: u32,
    pub relay_url: String,
    pub room_id: String,
    pub device_name: String,
    /// Legacy v1 only: `initiator` is device-a, `responder` is device-b.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// Plaintext per-device access token. Keep this file private.
    pub token: String,
    /// v2 routed rooms: every device name in the room (including this device). Noise roles are
    /// derived deterministically by comparing device names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<String>,
}

#[derive(Debug)]
pub struct GeneratedPair {
    pub relay_config_path: PathBuf,
    pub device_a_path: PathBuf,
    pub device_b_path: PathBuf,
    pub room_id: String,
}

#[derive(Debug)]
pub struct GeneratedMesh {
    pub relay_config_path: PathBuf,
    pub pairing_paths: Vec<(String, PathBuf)>,
    pub room_id: String,
}

pub(crate) fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    OsRng.fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

/// Encode a pairing TOML document as a link that can be shown as a QR code or passed to a
/// client deep link handler. The payload is base64url without padding so it is URL-safe.
pub fn encode_pairing_link(toml_text: &str) -> String {
    format!(
        "pastespan://pair?data={}",
        URL_SAFE_NO_PAD.encode(toml_text.as_bytes())
    )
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
        devices: Vec::new(),
    };
    let pair_b = PairingFile {
        protocol_version: 1,
        relay_url: relay_url.to_string(),
        room_id: room_id.clone(),
        device_name: "device-b".into(),
        role: "responder".into(),
        token: token_b,
        devices: Vec::new(),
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

/// Generate a v2 routed room with 2..=32 devices. Pairing files contain the full device roster
/// and each device's own token; Noise roles are derived from device-name ordering.
pub fn generate_mesh(
    relay_url: &str,
    out_dir: &Path,
    force: bool,
    listen: Option<SocketAddr>,
    device_names: &[String],
) -> Result<GeneratedMesh, String> {
    if !(relay_url.starts_with("wss://") || relay_url.starts_with("ws://")) {
        return Err("relay_url must start with wss:// (or ws:// for local testing)".into());
    }
    if !relay_url.ends_with("/v2/ws") {
        return Err("v2 relay_url must point at /v2/ws".into());
    }
    if device_names.len() < 2 || device_names.len() > MAX_DEVICES_PER_ROOM {
        return Err(format!(
            "room requires 2..={MAX_DEVICES_PER_ROOM} device names"
        ));
    }
    let mut names: Vec<String> = device_names.iter().map(|s| s.trim().to_string()).collect();
    names.sort();
    let mut unique = std::collections::HashSet::new();
    for name in &names {
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        {
            return Err(format!(
                "invalid device name '{name}' (use 1..=64 chars of [A-Za-z0-9_.-])"
            ));
        }
        if name == "relay" {
            return Err("device name 'relay' is reserved".into());
        }
        if !unique.insert(name.as_str()) {
            return Err(format!("duplicate device name '{name}'"));
        }
    }
    let room_id = random_token(32);
    if !valid_room_id(&room_id) {
        return Err("generated room id failed validation".into());
    }
    let mut tokens = Vec::new();
    let mut devices = Vec::new();
    for name in &names {
        let token = random_token(32);
        devices.push(DeviceConfig {
            name: name.clone(),
            token_sha256: hash_token(&token),
        });
        tokens.push(token);
    }
    let config = Config {
        listen: listen.unwrap_or_else(|| Config::default().listen),
        rooms: vec![RoomConfig {
            id: room_id.clone(),
            devices,
        }],
        ..Config::default()
    };
    config.validate().map_err(|e| e.to_string())?;

    let relay_config_path = out_dir.join("relay.toml");
    let pairing_paths: Vec<(String, PathBuf)> = names
        .iter()
        .map(|name| (name.clone(), out_dir.join(format!("device-{name}.toml"))))
        .collect();
    for path in std::iter::once(&relay_config_path).chain(pairing_paths.iter().map(|(_, p)| p)) {
        if path.exists() && !force {
            return Err(format!(
                "{} already exists (pass --force to overwrite)",
                path.display()
            ));
        }
    }
    std::fs::create_dir_all(out_dir).map_err(|e| format!("create {}: {e}", out_dir.display()))?;
    let relay_toml = toml::to_string_pretty(&config).map_err(|e| e.to_string())?;
    write_private(&relay_config_path, relay_toml.as_bytes())?;
    for (name, token) in names.iter().zip(tokens) {
        let pair = PairingFile {
            protocol_version: 2,
            relay_url: relay_url.to_string(),
            room_id: room_id.clone(),
            device_name: name.clone(),
            role: String::new(),
            token,
            devices: names.clone(),
        };
        let path = out_dir.join(format!("device-{name}.toml"));
        write_private(
            &path,
            toml::to_string_pretty(&pair)
                .map_err(|e| e.to_string())?
                .as_bytes(),
        )?;
    }
    Ok(GeneratedMesh {
        relay_config_path,
        pairing_paths,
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
            "pastespan-relay-pair-test-{}-{}",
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
        let dir = std::env::temp_dir().join("pastespan-relay-pair-bad-url");
        assert!(generate_pair("http://relay.example.test/v1/ws", &dir, true).is_err());
        assert!(generate_pair("wss://relay.example.test/v1/ws/", &dir, true).is_err());
    }

    #[test]
    fn generates_v2_mesh_room_for_three_devices() {
        let dir = std::env::temp_dir().join(format!(
            "pastespan-relay-mesh-test-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let names = vec![
            "windows".to_string(),
            "mac".to_string(),
            "android".to_string(),
        ];
        let generated =
            generate_mesh("wss://relay.example.test/v2/ws", &dir, false, None, &names).unwrap();
        let cfg = Config::load(&generated.relay_config_path).unwrap();
        assert_eq!(cfg.rooms[0].devices.len(), 3);
        let names_in_cfg: Vec<&str> = cfg.rooms[0]
            .devices
            .iter()
            .map(|d| d.name.as_str())
            .collect();
        assert_eq!(names_in_cfg, vec!["android", "mac", "windows"]);
        let mut tokens = std::collections::HashSet::new();
        for (name, path) in &generated.pairing_paths {
            let pair: PairingFile =
                toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(pair.protocol_version, 2);
            assert_eq!(pair.device_name, *name);
            assert_eq!(pair.devices, vec!["android", "mac", "windows"]);
            assert!(pair.role.is_empty());
            assert!(tokens.insert(pair.token.clone()));
            let device = cfg.rooms[0]
                .devices
                .iter()
                .find(|d| d.name == *name)
                .unwrap();
            assert_eq!(device.token_sha256, hash_token(&pair.token));
        }
        assert!(generate_mesh("wss://relay.example.test/v1/ws", &dir, true, None, &names).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
