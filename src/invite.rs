//! Self-service device invite endpoint (`POST /v2/invite`).
//!
//! An authenticated device token may issue one new device entry (with a fresh random token)
//! without rotating any existing device token. The plaintext token is returned exactly once;
//! the relay persists only its SHA-256 digest. Unclaimed invites expire after 10 minutes and
//! are swept from the configuration by a periodic background task.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::admin::validate_relay_url;
use crate::config::{
    hash_token, valid_device_name, write_config_atomic, DeviceConfig, MAX_DEVICES_PER_ROOM,
};
use crate::pair::{self, PairingFile};
use crate::server::{
    authenticate_any_room, AppState, PendingInvite, INVITE_TTL_SECS, MAX_PENDING_INVITES_PER_ROOM,
};

pub fn routes() -> Router<AppState> {
    Router::new().route("/v2/invite", post(create_invite))
}

#[derive(Debug, Deserialize)]
struct InviteRequest {
    device_name: String,
    relay_url: String,
}

#[derive(Debug, Serialize)]
struct InviteResponse {
    room_id: String,
    relay_url: String,
    device_name: String,
    devices: Vec<String>,
    token: String,
    toml: String,
    expires_at: u64,
}

fn insert_security_headers(response: &mut Response) {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
        .headers_mut()
        .insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
}

fn json_response<T: Serialize>(status: StatusCode, value: T) -> Response {
    let mut response = (status, Json(value)).into_response();
    insert_security_headers(&mut response);
    response
}

fn json_error(status: StatusCode, message: &'static str) -> Response {
    json_response(status, serde_json::json!({ "error": message }))
}

async fn create_invite(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(auth) = authenticate_any_room(&state, &headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    if state.pending_invite_expired(&auth.room_id, &auth.device_name, &auth.token_digest) {
        let _ = state.gc_expired_invites();
        return json_error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    // Keep the response header contract even for malformed JSON bodies.
    let request: InviteRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return json_error(StatusCode::BAD_REQUEST, "invalid request body"),
    };
    let device_name = request.device_name.trim().to_string();
    if !valid_device_name(&device_name) {
        return json_error(StatusCode::BAD_REQUEST, "invalid device_name");
    }
    let relay_url = match validate_relay_url(&request.relay_url) {
        Ok(url) => url,
        Err(message) => return json_error(StatusCode::BAD_REQUEST, message),
    };

    // Best-effort sweep so expired unclaimed invites stop consuming the per-room pending cap.
    let _ = state.gc_expired_invites();

    let _write_guard = match state.lock_config_write() {
        Ok(guard) => guard,
        Err(_) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "config write lock unavailable",
            )
        }
    };
    let mut pending = match state.pending_invites_lock() {
        Ok(guard) => guard,
        Err(_) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "pending invite store unavailable",
            )
        }
    };
    let pending_in_room = pending
        .values()
        .filter(|entry| entry.room_id == auth.room_id)
        .count();
    if pending_in_room >= MAX_PENDING_INVITES_PER_ROOM {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many pending invites in this room",
        );
    }

    let mut config = state.config_snapshot();
    let Some(room_index) = config.rooms.iter().position(|room| room.id == auth.room_id) else {
        return json_error(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let room = &mut config.rooms[room_index];
    if room.devices.iter().any(|device| device.name == device_name) {
        return json_error(StatusCode::BAD_REQUEST, "device_name already exists");
    }
    if room.devices.len() >= MAX_DEVICES_PER_ROOM {
        return json_error(StatusCode::BAD_REQUEST, "room is full");
    }

    let token = pair::random_token(32);
    let token_digest = hash_token(&token);
    room.devices.push(DeviceConfig {
        name: device_name.clone(),
        token_sha256: token_digest.clone(),
    });
    room.devices.sort_by(|a, b| a.name.cmp(&b.name));
    if config.validate().is_err() {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to validate updated configuration",
        );
    }
    let devices: Vec<String> = config.rooms[room_index]
        .devices
        .iter()
        .map(|device| device.name.clone())
        .collect();
    let expires_at = state.now_unix_secs().saturating_add(INVITE_TTL_SECS);
    let pairing = PairingFile {
        protocol_version: 2,
        relay_url: relay_url.clone(),
        room_id: auth.room_id.clone(),
        device_name: device_name.clone(),
        role: String::new(),
        token: token.clone(),
        devices: devices.clone(),
    };
    let toml_text = match toml::to_string_pretty(&pairing) {
        Ok(rendered) => rendered,
        Err(_) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to serialize pairing",
            )
        }
    };

    if let Err(_error) = write_config_atomic(state.config_path(), &config) {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to persist configuration",
        );
    }
    // Record the pending invite before publishing the new config so a racing WebSocket
    // registration can always claim/clear it (never leaving a stale pending record behind).
    pending.insert(
        (auth.room_id.clone(), device_name.clone()),
        PendingInvite {
            room_id: auth.room_id.clone(),
            device_name: device_name.clone(),
            token_digest,
            expires_at,
        },
    );
    drop(pending);
    state.replace_config(config);
    drop(_write_guard);

    json_response(
        StatusCode::OK,
        InviteResponse {
            room_id: auth.room_id,
            relay_url,
            device_name,
            devices,
            token,
            toml: toml_text,
            expires_at,
        },
    )
}
