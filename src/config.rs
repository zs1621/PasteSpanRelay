use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

pub const MAX_DEVICES_PER_ROOM: usize = 32;

fn default_listen() -> SocketAddr {
    "0.0.0.0:8080"
        .parse()
        .expect("valid default listen address")
}
fn default_heartbeat_interval() -> u64 {
    15
}
fn default_heartbeat_timeout() -> u64 {
    45
}
fn default_max_frame() -> usize {
    64 * 1024
}
fn default_rate() -> u32 {
    40
}
fn default_burst() -> u32 {
    80
}
fn default_outbound() -> usize {
    64
}

/// Relay configuration. Tokens are never stored here; only their SHA-256 hex digest.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    #[serde(default = "default_heartbeat_interval")]
    pub heartbeat_interval_secs: u64,
    #[serde(default = "default_heartbeat_timeout")]
    pub heartbeat_timeout_secs: u64,
    #[serde(default = "default_max_frame")]
    pub max_frame_bytes: usize,
    #[serde(default = "default_rate")]
    pub max_messages_per_second: u32,
    #[serde(default = "default_burst")]
    pub rate_burst: u32,
    #[serde(default = "default_outbound")]
    pub max_outbound_queue: usize,
    pub rooms: Vec<RoomConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomConfig {
    pub id: String,
    pub devices: Vec<DeviceConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    pub name: String,
    pub token_sha256: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            heartbeat_interval_secs: default_heartbeat_interval(),
            heartbeat_timeout_secs: default_heartbeat_timeout(),
            max_frame_bytes: default_max_frame(),
            max_messages_per_second: default_rate(),
            rate_burst: default_burst(),
            max_outbound_queue: default_outbound(),
            rooms: Vec::new(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| ConfigError::Read(format!("{}: {e}", path.display())))?;
        let config: Config = toml::from_str(&raw)
            .map_err(|e| ConfigError::Parse(format!("{}: {e}", path.display())))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.heartbeat_interval_secs == 0 || self.heartbeat_interval_secs > 3600 {
            return Err(ConfigError::Invalid(
                "heartbeat_interval_secs must be 1..=3600".into(),
            ));
        }
        if self.heartbeat_timeout_secs <= self.heartbeat_interval_secs
            || self.heartbeat_timeout_secs > 7200
        {
            return Err(ConfigError::Invalid(
                "heartbeat_timeout_secs must be greater than heartbeat_interval_secs and <= 7200"
                    .into(),
            ));
        }
        if self.max_frame_bytes < 64 || self.max_frame_bytes > 1024 * 1024 {
            return Err(ConfigError::Invalid(
                "max_frame_bytes must be 64..=1048576".into(),
            ));
        }
        if self.max_messages_per_second == 0 || self.rate_burst == 0 {
            return Err(ConfigError::Invalid(
                "max_messages_per_second and rate_burst must be non-zero".into(),
            ));
        }
        if self.rate_burst > 100_000 {
            return Err(ConfigError::Invalid("rate_burst is too large".into()));
        }
        if self.max_outbound_queue == 0 || self.max_outbound_queue > 1024 {
            return Err(ConfigError::Invalid(
                "max_outbound_queue must be 1..=1024".into(),
            ));
        }
        // An empty room list is valid for a fresh self-hosted deployment; the admin interface
        // creates rooms on demand. Requests for unknown rooms are rejected with HTTP 401.
        let mut room_ids = HashSet::new();
        let mut token_hashes = HashSet::new();
        for room in &self.rooms {
            if !valid_room_id(&room.id) {
                return Err(ConfigError::Invalid(format!(
                    "room id must be 32..=128 characters of [A-Za-z0-9_-], got {} chars",
                    room.id.len()
                )));
            }
            if !room_ids.insert(room.id.as_str()) {
                return Err(ConfigError::Invalid("duplicate room id".into()));
            }
            if room.devices.len() < 2 || room.devices.len() > MAX_DEVICES_PER_ROOM {
                return Err(ConfigError::Invalid(format!(
                    "room {} must contain 2..={MAX_DEVICES_PER_ROOM} devices",
                    room.id
                )));
            }
            let mut names = HashSet::new();
            for device in &room.devices {
                if device.name.is_empty() || device.name.len() > 64 {
                    return Err(ConfigError::Invalid(
                        "device name must be 1..=64 characters".into(),
                    ));
                }
                if device.name == "relay" {
                    return Err(ConfigError::Invalid(
                        "device name 'relay' is reserved for relay control frames".into(),
                    ));
                }
                if !names.insert(device.name.as_str()) {
                    return Err(ConfigError::Invalid(format!(
                        "duplicate device name in room {}",
                        room.id
                    )));
                }
                if device.token_sha256.len() != 64
                    || !device
                        .token_sha256
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                {
                    return Err(ConfigError::Invalid(format!(
                        "device {} token_sha256 must be 64 lowercase hex characters",
                        device.name
                    )));
                }
                if !token_hashes.insert(device.token_sha256.as_str()) {
                    return Err(ConfigError::Invalid(
                        "token_sha256 must be unique across all devices".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn find_room(&self, room_id: &str) -> Option<&RoomConfig> {
        self.rooms
            .iter()
            .find(|r| constant_time_eq(r.id.as_bytes(), room_id.as_bytes()))
    }
}

pub fn valid_room_id(id: &str) -> bool {
    (32..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Validate a single device name: 1..=64 ASCII characters of `[A-Za-z0-9_.-]`, not `relay`.
pub fn valid_device_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "relay"
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Persist the relay configuration atomically with mode 0600 (temporary file + rename).
pub fn write_config_atomic(path: &Path, config: &Config) -> Result<(), String> {
    let rendered =
        toml::to_string_pretty(config).map_err(|e| format!("serialize relay config: {e}"))?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create config directory {}: {e}", parent.display()))?;
        }
    }
    let mut temp_name = path.as_os_str().to_os_string();
    temp_name.push(".tmp");
    let temp_path = PathBuf::from(temp_name);
    std::fs::write(&temp_path, rendered.as_bytes())
        .map_err(|e| format!("write temporary relay config: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp_path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod relay config: {e}"))?;
    }
    std::fs::rename(&temp_path, path).map_err(|e| format!("replace relay config: {e}"))?;
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

pub fn hash_token(token: &str) -> String {
    sha256_hex(token.as_bytes())
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && a.ct_eq(b).into()
}

#[derive(Debug)]
pub enum ConfigError {
    Read(String),
    Parse(String),
    Invalid(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Read(m) | ConfigError::Parse(m) | ConfigError::Invalid(m) => {
                f.write_str(m)
            }
        }
    }
}

impl std::error::Error for ConfigError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_config() -> Config {
        Config {
            rooms: vec![RoomConfig {
                id: "a".repeat(43),
                devices: vec![
                    DeviceConfig {
                        name: "device-a".into(),
                        token_sha256: "0".repeat(64),
                    },
                    DeviceConfig {
                        name: "device-b".into(),
                        token_sha256: "1".repeat(64),
                    },
                ],
            }],
            ..Config::default()
        }
    }

    #[test]
    fn accepts_valid_config() {
        valid_config().validate().unwrap();
        assert!(valid_config().find_room(&"a".repeat(43)).is_some());
    }

    #[test]
    fn rejects_weak_room_ids() {
        let mut c = valid_config();
        c.rooms[0].id = "short".into();
        assert!(c.validate().is_err());
        c.rooms[0].id = "a".repeat(31) + "!";
        assert!(c.validate().is_err());
    }

    #[test]
    fn validates_device_count_names_and_unique_hashes() {
        let mut c = valid_config();
        c.rooms[0].devices.pop();
        assert!(c.validate().is_err());
        let mut c = valid_config();
        c.rooms[0].devices[1].token_sha256 = "0".repeat(64);
        assert!(c.validate().is_err());
        let mut c = valid_config();
        c.rooms[0].devices[1].token_sha256 = "A".repeat(64);
        assert!(c.validate().is_err());

        // Three devices are valid now (v2 routed rooms).
        let mut c = valid_config();
        c.rooms[0].devices.push(DeviceConfig {
            name: "device-c".into(),
            token_sha256: "2".repeat(64),
        });
        c.validate().unwrap();

        // Too many devices and reserved relay name are rejected.
        let mut c = valid_config();
        for i in 2..=MAX_DEVICES_PER_ROOM {
            c.rooms[0].devices.push(DeviceConfig {
                name: format!("device-{i}"),
                token_sha256: format!("{:064x}", i),
            });
        }
        assert!(c.validate().is_err());
        let mut c = valid_config();
        c.rooms[0].devices[1].name = "relay".into();
        assert!(c.validate().is_err());
    }

    #[test]
    fn rejects_unsafe_limits() {
        let mut c = valid_config();
        c.heartbeat_timeout_secs = c.heartbeat_interval_secs;
        assert!(c.validate().is_err());
        let mut c = valid_config();
        c.max_frame_bytes = 1024 * 1024 + 1;
        assert!(c.validate().is_err());
        let mut c = valid_config();
        c.rate_burst = 0;
        assert!(c.validate().is_err());
    }

    #[test]
    fn token_hash_is_sha256() {
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
