//! Self-hosted admin UI and authenticated JSON API.
//!
//! The admin interface is deliberately thin: it edits the same `relay.toml` that `serve` reads,
//! stores only token hashes on disk, and returns freshly generated pairing TOML/link/QR data in
//! the response once. Plaintext device tokens are never persisted or logged by the relay.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::config::{
    constant_time_eq, hash_token, Config, DeviceConfig, RoomConfig, MAX_DEVICES_PER_ROOM,
};
use crate::pair::{self, PairingFile};
use crate::server::AppState;

const ADMIN_HTML: &str = include_str!("../admin/index.html");
const ADMIN_CSS: &str = include_str!("../admin/style.css");
const ADMIN_JS: &str = include_str!("../admin/app.js");
const ADMIN_QRCODE_JS: &str = include_str!("../admin/qrcode.min.js");

#[derive(Clone)]
pub struct AdminState {
    token_sha256: Arc<String>,
    config_path: Arc<PathBuf>,
    write_lock: Arc<Mutex<()>>,
}

impl AdminState {
    pub fn new(admin_token: &str, config_path: PathBuf) -> Self {
        Self {
            token_sha256: Arc::new(hash_token(admin_token)),
            config_path: Arc::new(config_path),
            write_lock: Arc::new(Mutex::new(())),
        }
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin", get(admin_index))
        .route("/admin/", get(admin_index))
        .route("/admin/style.css", get(admin_css))
        .route("/admin/app.js", get(admin_js))
        .route("/admin/qrcode.min.js", get(admin_qrcode))
        .route("/api/admin/rooms", get(list_rooms).post(create_room))
        .route("/api/admin/rooms/{room_id}/rotate", post(rotate_room))
        .route("/api/admin/rooms/{room_id}/devices/add", post(add_device))
        .route(
            "/api/admin/rooms/{room_id}/devices/remove",
            post(remove_device),
        )
        .route("/api/admin/rooms/{room_id}/delete", post(delete_room))
}

#[derive(Debug)]
struct AdminError {
    status: StatusCode,
    message: String,
}

impl AdminError {
    fn bad(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn unauthorized() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: "admin token required".into(),
        }
    }

    fn not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: "not found".into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }
}

impl IntoResponse for AdminError {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response();
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }
}

fn json_no_store<T: Serialize>(value: T) -> Response {
    let mut response = Json(value).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
        .headers_mut()
        .insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

fn static_response(content_type: &'static str, body: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type)
        .header(CACHE_CONTROL, "no-store")
        .header(X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(REFERRER_POLICY, "no-referrer")
        .body(Body::from(body))
        .expect("static admin response")
}

fn disabled_response() -> Response {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from("not found"))
        .expect("disabled admin response")
}

async fn admin_index(State(state): State<AppState>) -> Response {
    if state.admin_state().is_none() {
        return disabled_response();
    }
    static_response("text/html; charset=utf-8", ADMIN_HTML)
}

async fn admin_css(State(state): State<AppState>) -> Response {
    if state.admin_state().is_none() {
        return disabled_response();
    }
    static_response("text/css; charset=utf-8", ADMIN_CSS)
}

async fn admin_js(State(state): State<AppState>) -> Response {
    if state.admin_state().is_none() {
        return disabled_response();
    }
    static_response("application/javascript; charset=utf-8", ADMIN_JS)
}

async fn admin_qrcode(State(state): State<AppState>) -> Response {
    if state.admin_state().is_none() {
        return disabled_response();
    }
    static_response("application/javascript; charset=utf-8", ADMIN_QRCODE_JS)
}

fn require_admin(state: &AppState, headers: &HeaderMap) -> Result<AdminState, AdminError> {
    let admin = state
        .admin_state()
        .cloned()
        .ok_or_else(AdminError::not_found)?;
    let raw = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(AdminError::unauthorized)?;
    let token = raw
        .strip_prefix("Bearer ")
        .ok_or_else(AdminError::unauthorized)?;
    if !(16..=512).contains(&token.len()) {
        return Err(AdminError::unauthorized());
    }
    let digest = hash_token(token);
    if !constant_time_eq(digest.as_bytes(), admin.token_sha256.as_bytes()) {
        return Err(AdminError::unauthorized());
    }
    Ok(admin)
}

#[derive(Serialize)]
struct DeviceView {
    name: String,
    online: bool,
}

#[derive(Serialize)]
struct RoomView {
    id: String,
    devices: Vec<DeviceView>,
}

#[derive(Serialize)]
struct IssuedPairing {
    device_name: String,
    toml: String,
    link: String,
}

#[derive(Serialize)]
struct PairingBundle {
    room_id: String,
    relay_url: String,
    devices: Vec<String>,
    pairings: Vec<IssuedPairing>,
}

#[derive(Deserialize)]
struct CreateRoomRequest {
    devices: Vec<String>,
    relay_url: String,
}

#[derive(Deserialize)]
struct RotateRequest {
    relay_url: String,
}

#[derive(Deserialize)]
struct AddDeviceRequest {
    name: String,
    relay_url: String,
}

#[derive(Deserialize)]
struct RemoveDeviceRequest {
    name: String,
    relay_url: String,
}

fn normalize_device_names(raw: &[String]) -> Result<Vec<String>, AdminError> {
    if !(2..=MAX_DEVICES_PER_ROOM).contains(&raw.len()) {
        return Err(AdminError::bad(format!(
            "房间需要 2..={MAX_DEVICES_PER_ROOM} 台设备"
        )));
    }
    let mut names = Vec::with_capacity(raw.len());
    let mut seen = HashSet::new();
    for entry in raw {
        let name = entry.trim();
        if name.is_empty()
            || name.len() > 64
            || name == "relay"
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(AdminError::bad(format!(
                "设备名无效: {name}（仅允许 1..=64 位 A-Z a-z 0-9 _ . -，且不能为 relay）"
            )));
        }
        let owned = name.to_string();
        if !seen.insert(owned.clone()) {
            return Err(AdminError::bad(format!("设备名重复: {owned}")));
        }
        names.push(owned);
    }
    names.sort();
    Ok(names)
}

fn validate_relay_url(raw: &str) -> Result<String, AdminError> {
    let url = raw.trim();
    let rest = url
        .strip_prefix("wss://")
        .or_else(|| url.strip_prefix("ws://"))
        .ok_or_else(|| AdminError::bad("relay_url 必须以 wss:// 或 ws:// 开头"))?;
    if url.len() > 512
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
        || rest.len() <= "/v2/ws".len()
        || rest.starts_with('/')
        || !rest.ends_with("/v2/ws")
    {
        return Err(AdminError::bad("relay_url 必须指向 /v2/ws"));
    }
    Ok(url.to_string())
}

fn find_room_pos(cfg: &Config, room_id: &str) -> Result<usize, AdminError> {
    cfg.rooms
        .iter()
        .position(|room| room.id == room_id)
        .ok_or_else(AdminError::not_found)
}

fn build_room_bundle(
    room_id: String,
    relay_url: &str,
    names: &[String],
) -> Result<(RoomConfig, PairingBundle), AdminError> {
    let mut devices = Vec::with_capacity(names.len());
    let mut pairings = Vec::with_capacity(names.len());
    for name in names {
        let token = pair::random_token(32);
        devices.push(DeviceConfig {
            name: name.clone(),
            token_sha256: hash_token(&token),
        });
        let pairing = PairingFile {
            protocol_version: 2,
            relay_url: relay_url.to_string(),
            room_id: room_id.clone(),
            device_name: name.clone(),
            role: String::new(),
            token,
            devices: names.to_vec(),
        };
        let rendered = toml::to_string_pretty(&pairing)
            .map_err(|e| AdminError::internal(format!("serialize pairing: {e}")))?;
        let link = pair::encode_pairing_link(&rendered);
        pairings.push(IssuedPairing {
            device_name: name.clone(),
            toml: rendered,
            link,
        });
    }
    let room = RoomConfig {
        id: room_id.clone(),
        devices,
    };
    let bundle = PairingBundle {
        room_id,
        relay_url: relay_url.to_string(),
        devices: names.to_vec(),
        pairings,
    };
    Ok((room, bundle))
}

fn write_config_atomic(path: &PathBuf, config: &Config) -> Result<(), AdminError> {
    let rendered = toml::to_string_pretty(config)
        .map_err(|e| AdminError::internal(format!("serialize relay config: {e}")))?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                AdminError::internal(format!("create config directory {}: {e}", parent.display()))
            })?;
        }
    }
    let mut temp_name = path.as_os_str().to_os_string();
    temp_name.push(".tmp");
    let temp_path = PathBuf::from(temp_name);
    std::fs::write(&temp_path, rendered.as_bytes())
        .map_err(|e| AdminError::internal(format!("write temporary relay config: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp_path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| AdminError::internal(format!("chmod relay config: {e}")))?;
    }
    std::fs::rename(&temp_path, path)
        .map_err(|e| AdminError::internal(format!("replace relay config: {e}")))?;
    Ok(())
}

fn mutate_config<R>(
    state: &AppState,
    admin: &AdminState,
    change: impl FnOnce(&mut Config) -> Result<R, AdminError>,
) -> Result<R, AdminError> {
    let _guard = admin
        .write_lock
        .lock()
        .map_err(|_| AdminError::internal("config write lock poisoned"))?;
    let mut config = state.config_snapshot();
    let result = change(&mut config)?;
    config
        .validate()
        .map_err(|e| AdminError::bad(format!("配置校验失败: {e}")))?;
    write_config_atomic(&admin.config_path, &config)?;
    state.replace_config(config);
    Ok(result)
}

async fn list_rooms(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AdminError> {
    require_admin(&state, &headers)?;
    let config = state.config_snapshot();
    let rooms: Vec<RoomView> = config
        .rooms
        .iter()
        .map(|room| {
            let online = state.online_devices(&room.id);
            RoomView {
                id: room.id.clone(),
                devices: room
                    .devices
                    .iter()
                    .map(|device| DeviceView {
                        name: device.name.clone(),
                        online: online.iter().any(|name| name == &device.name),
                    })
                    .collect(),
            }
        })
        .collect();
    Ok(json_no_store(rooms))
}

async fn create_room(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateRoomRequest>,
) -> Result<Response, AdminError> {
    let admin = require_admin(&state, &headers)?;
    let relay_url = validate_relay_url(&request.relay_url)?;
    let names = normalize_device_names(&request.devices)?;
    let bundle = mutate_config(&state, &admin, |config| {
        let room_id = pair::random_token(32);
        let (room, bundle) = build_room_bundle(room_id, &relay_url, &names)?;
        config.rooms.push(room);
        Ok(bundle)
    })?;
    Ok(json_no_store(bundle))
}

async fn rotate_room(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<RotateRequest>,
) -> Result<Response, AdminError> {
    let admin = require_admin(&state, &headers)?;
    let relay_url = validate_relay_url(&request.relay_url)?;
    let bundle = mutate_config(&state, &admin, |config| {
        let index = find_room_pos(config, &room_id)?;
        let names: Vec<String> = config.rooms[index]
            .devices
            .iter()
            .map(|device| device.name.clone())
            .collect();
        let (room, bundle) = build_room_bundle(room_id.clone(), &relay_url, &names)?;
        config.rooms[index] = room;
        Ok(bundle)
    })?;
    Ok(json_no_store(bundle))
}

async fn add_device(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<AddDeviceRequest>,
) -> Result<Response, AdminError> {
    let admin = require_admin(&state, &headers)?;
    let relay_url = validate_relay_url(&request.relay_url)?;
    let added = request.name.trim().to_string();
    if added.is_empty() {
        return Err(AdminError::bad("设备名不能为空"));
    }
    let bundle = mutate_config(&state, &admin, |config| {
        let index = find_room_pos(config, &room_id)?;
        let mut names: Vec<String> = config.rooms[index]
            .devices
            .iter()
            .map(|device| device.name.clone())
            .collect();
        if names.iter().any(|name| name == &added) {
            return Err(AdminError::bad(format!("设备已存在: {added}")));
        }
        names.push(added.clone());
        let names = normalize_device_names(&names)?;
        let (room, bundle) = build_room_bundle(room_id.clone(), &relay_url, &names)?;
        config.rooms[index] = room;
        Ok(bundle)
    })?;
    Ok(json_no_store(bundle))
}

async fn remove_device(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<RemoveDeviceRequest>,
) -> Result<Response, AdminError> {
    let admin = require_admin(&state, &headers)?;
    let relay_url = validate_relay_url(&request.relay_url)?;
    let removed = request.name.trim().to_string();
    let bundle = mutate_config(&state, &admin, |config| {
        let index = find_room_pos(config, &room_id)?;
        let names: Vec<String> = config.rooms[index]
            .devices
            .iter()
            .map(|device| device.name.clone())
            .collect();
        if !names.iter().any(|name| name == &removed) {
            return Err(AdminError::bad(format!("设备不存在: {removed}")));
        }
        let remaining: Vec<String> = names.into_iter().filter(|name| name != &removed).collect();
        if remaining.len() < 2 {
            return Err(AdminError::bad("房间至少保留 2 台设备；如需解散请删除房间"));
        }
        let remaining = normalize_device_names(&remaining)?;
        let (room, bundle) = build_room_bundle(room_id.clone(), &relay_url, &remaining)?;
        config.rooms[index] = room;
        Ok(bundle)
    })?;
    Ok(json_no_store(bundle))
}

async fn delete_room(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(_request): Json<serde_json::Value>,
) -> Result<Response, AdminError> {
    let admin = require_admin(&state, &headers)?;
    mutate_config(&state, &admin, |config| {
        let index = find_room_pos(config, &room_id)?;
        config.rooms.remove(index);
        Ok(())
    })?;
    Ok(json_no_store(serde_json::json!({ "ok": true })))
}
