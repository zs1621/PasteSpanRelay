use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{header::AUTHORIZATION, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify};
use tokio::time::MissedTickBehavior;

use crate::admin::AdminState;
use crate::config::{constant_time_eq, hash_token, write_config_atomic, Config};

const CLOSE_BINARY_ONLY: u16 = 1003;
const CLOSE_POLICY: u16 = 1008;
const CLOSE_TOO_BIG: u16 = 1009;
const CLOSE_TRY_AGAIN: u16 = 1013;
const CLOSE_GOING_AWAY: u16 = 1001;
const CLOSE_REVOKED: u16 = 4001;
const CLOSE_ROOM_FULL: u16 = 4003;
const CLOSE_DUPLICATE_DEVICE: u16 = 4009;

const V2_MAGIC: &[u8; 4] = b"PSV2";
const V2_VERSION: u8 = 2;
const V2_KIND_HANDSHAKE: u8 = 1;
const V2_KIND_TRANSPORT: u8 = 2;
const V2_KIND_PRESENCE: u8 = 3;
const V2_MAX_DEVICE_NAME_BYTES: usize = 64;
const PRESENCE_ONLINE: u8 = 1;
const PRESENCE_OFFLINE: u8 = 2;
pub(crate) const V2_PRESENCE_CAPS: u8 = 0x04;
const V2_CAPS_V3: u32 = 3;

/// Self-invite (QR add-device) lifetime and per-room concurrent pending cap.
pub const INVITE_TTL_SECS: u64 = 600;
pub const MAX_PENDING_INVITES_PER_ROOM: usize = 8;

type ClockFn = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub(crate) struct PendingInvite {
    pub(crate) room_id: String,
    pub(crate) device_name: String,
    pub(crate) token_digest: String,
    pub(crate) expires_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndpointMode {
    V1,
    V2,
}

#[derive(Clone)]
pub struct AppState {
    config: Arc<RwLock<Config>>,
    rooms: Arc<Mutex<HashMap<String, RoomRuntime>>>,
    next_conn_id: Arc<AtomicU64>,
    admin: Option<AdminState>,
    config_path: Arc<PathBuf>,
    write_lock: Arc<Mutex<()>>,
    pending_invites: Arc<Mutex<HashMap<(String, String), PendingInvite>>>,
    clock: Arc<RwLock<ClockFn>>,
}

impl AppState {
    pub fn new(config: Config) -> Self {
        Self::new_with_admin(config, None, PathBuf::from("relay.toml"))
    }

    pub(crate) fn new_with_admin(
        config: Config,
        admin: Option<AdminState>,
        config_path: PathBuf,
    ) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
            rooms: Arc::new(Mutex::new(HashMap::new())),
            next_conn_id: Arc::new(AtomicU64::new(1)),
            admin,
            config_path: Arc::new(config_path),
            write_lock: Arc::new(Mutex::new(())),
            pending_invites: Arc::new(Mutex::new(HashMap::new())),
            clock: Arc::new(RwLock::new(Arc::new(system_now_unix_secs))),
        }
    }

    pub(crate) fn admin_state(&self) -> Option<&AdminState> {
        self.admin.as_ref()
    }

    pub(crate) fn config_path(&self) -> &Path {
        self.config_path.as_path()
    }

    pub(crate) fn lock_config_write(&self) -> Result<std::sync::MutexGuard<'_, ()>, ()> {
        self.write_lock.lock().map_err(|_| ())
    }

    pub(crate) fn pending_invites_lock(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<(String, String), PendingInvite>>, ()> {
        self.pending_invites.lock().map_err(|_| ())
    }

    pub fn now_unix_secs(&self) -> u64 {
        let clock = self.clock.read().expect("clock lock poisoned").clone();
        clock()
    }

    /// Test helper: replace the clock used for invite expiry decisions.
    pub fn set_invite_clock(&self, clock: impl Fn() -> u64 + Send + Sync + 'static) {
        *self.clock.write().expect("clock lock poisoned") = Arc::new(clock);
    }

    pub(crate) fn config_snapshot(&self) -> Config {
        self.config.read().expect("config lock poisoned").clone()
    }

    pub(crate) fn online_devices(&self, room_id: &str) -> Vec<String> {
        let rooms = self.rooms.lock().expect("rooms lock poisoned");
        let mut names: Vec<String> = rooms
            .get(room_id)
            .map(|room| room.active.iter().map(|c| c.device_name.clone()).collect())
            .unwrap_or_default();
        names.sort();
        names.dedup();
        names
    }

    /// Replace the live configuration after validation (used by SIGHUP reload) and close
    /// any active connection whose device credential is no longer present.
    pub fn replace_config(&self, config: Config) {
        *self.config.write().expect("config lock poisoned") = config;
        self.revoke_removed_credentials();
    }

    fn revoke_removed_credentials(&self) {
        let revoked: Vec<Arc<Notify>> = {
            let config = self.config.read().expect("config lock poisoned");
            let mut rooms = self.rooms.lock().expect("rooms lock poisoned");
            let mut revoked = Vec::new();
            for (room_id, runtime) in rooms.iter_mut() {
                match config.find_room(room_id) {
                    Some(room) => {
                        runtime.active.retain(|conn| {
                            let keep = room.devices.iter().any(|d| {
                                d.name == conn.device_name
                                    && constant_time_eq(
                                        d.token_sha256.as_bytes(),
                                        conn.token_digest.as_bytes(),
                                    )
                            });
                            if !keep {
                                revoked.push(conn.kill.clone());
                            }
                            keep
                        });
                    }
                    None => revoked.extend(runtime.active.drain(..).map(|conn| conn.kill)),
                }
            }
            rooms.retain(|_, r| !r.active.is_empty());
            revoked
        };
        for notify in revoked {
            // Each Notify belongs to one connection task; notify_one stores a permit if the
            // task is briefly between select iterations.
            notify.notify_one();
        }
    }

    pub fn room_count(&self) -> usize {
        self.rooms.lock().map(|r| r.len()).unwrap_or(0)
    }

    /// True when the credential matches a pending self-invite that is past its TTL.
    pub(crate) fn pending_invite_expired(
        &self,
        room_id: &str,
        device_name: &str,
        token_digest: &str,
    ) -> bool {
        let now = self.now_unix_secs();
        let pending = self
            .pending_invites
            .lock()
            .expect("pending invites lock poisoned");
        pending
            .get(&(room_id.to_string(), device_name.to_string()))
            .is_some_and(|entry| {
                constant_time_eq(entry.token_digest.as_bytes(), token_digest.as_bytes())
                    && now > entry.expires_at
            })
    }

    fn claim_pending_invite(&self, room_id: &str, device_name: &str, token_digest: &str) {
        let mut pending = self
            .pending_invites
            .lock()
            .expect("pending invites lock poisoned");
        let key = (room_id.to_string(), device_name.to_string());
        if pending.get(&key).is_some_and(|entry| {
            constant_time_eq(entry.token_digest.as_bytes(), token_digest.as_bytes())
        }) {
            pending.remove(&key);
        }
    }

    pub fn pending_invite_count(&self) -> usize {
        self.pending_invites
            .lock()
            .map(|pending| pending.len())
            .unwrap_or(0)
    }

    /// Remove expired, unclaimed self-invited devices from the persisted and live config.
    /// Never removes a device if doing so would leave a room with fewer than two devices.
    pub fn gc_expired_invites(&self) -> usize {
        let now = self.now_unix_secs();
        let expired: Vec<PendingInvite> = {
            let pending = self
                .pending_invites
                .lock()
                .expect("pending invites lock poisoned");
            pending
                .values()
                .filter(|entry| now > entry.expires_at)
                .cloned()
                .collect()
        };
        if expired.is_empty() {
            return 0;
        }
        let Ok(_guard) = self.write_lock.lock() else {
            return 0;
        };
        let mut config = self.config_snapshot();
        let mut removable: Vec<PendingInvite> = Vec::new();
        let mut stale: Vec<PendingInvite> = Vec::new();
        for entry in &expired {
            let Some(room) = config.rooms.iter().find(|r| r.id == entry.room_id) else {
                stale.push(entry.clone());
                continue;
            };
            match room
                .devices
                .iter()
                .find(|device| device.name == entry.device_name)
            {
                Some(device)
                    if constant_time_eq(
                        device.token_sha256.as_bytes(),
                        entry.token_digest.as_bytes(),
                    ) =>
                {
                    if room.devices.len() > 2 {
                        removable.push(entry.clone());
                    }
                    // Otherwise keep the pending entry and device: removing would violate the
                    // >=2 devices invariant for a room.
                }
                _ => stale.push(entry.clone()),
            }
        }
        let mut cleared: Vec<PendingInvite> = stale;
        if !removable.is_empty() {
            for entry in &removable {
                if let Some(room) = config.rooms.iter_mut().find(|r| r.id == entry.room_id) {
                    if let Some(pos) = room.devices.iter().position(|device| {
                        device.name == entry.device_name
                            && constant_time_eq(
                                device.token_sha256.as_bytes(),
                                entry.token_digest.as_bytes(),
                            )
                    }) {
                        if room.devices.len() > 2 {
                            room.devices.remove(pos);
                        }
                    }
                }
            }
            if config.validate().is_ok() && write_config_atomic(self.config_path(), &config).is_ok()
            {
                self.replace_config(config);
                cleared.extend(removable);
            }
        }
        if cleared.is_empty() {
            return 0;
        }
        let mut pending = self
            .pending_invites
            .lock()
            .expect("pending invites lock poisoned");
        let mut removed_count = 0;
        for entry in cleared {
            let key = (entry.room_id, entry.device_name);
            if pending.get(&key).is_some_and(|current| {
                constant_time_eq(
                    current.token_digest.as_bytes(),
                    entry.token_digest.as_bytes(),
                )
            }) {
                pending.remove(&key);
                removed_count += 1;
            }
        }
        removed_count
    }
}

#[derive(Default)]
struct RoomRuntime {
    active: Vec<ActiveConnection>,
}

struct ActiveConnection {
    conn_id: u64,
    device_name: String,
    token_digest: String,
    mode: EndpointMode,
    caps: u32,
    tx: mpsc::Sender<Vec<u8>>,
    kill: Arc<Notify>,
}

pub(crate) struct Auth {
    pub(crate) room_id: String,
    pub(crate) device_name: String,
    pub(crate) token_digest: String,
}

#[derive(Debug, Deserialize)]
struct WsQuery {
    room: String,
    #[serde(default)]
    caps: Option<String>,
}

impl WsQuery {
    fn caps_version(&self) -> u32 {
        parse_caps(self.caps.as_deref())
    }
}

fn parse_caps(raw: Option<&str>) -> u32 {
    raw.and_then(|value| value.parse::<u64>().ok())
        .map(|value| value.min(u32::MAX as u64) as u32)
        .unwrap_or(0)
}

pub fn router(config: Config) -> (Router, AppState) {
    router_with_admin(config, None, PathBuf::from("relay.toml"))
}

/// Build the router with an optional authenticated self-host admin API/UI.
pub fn router_with_admin(
    config: Config,
    admin: Option<AdminState>,
    config_path: PathBuf,
) -> (Router, AppState) {
    let state = AppState::new_with_admin(config, admin, config_path);
    let router = Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/ws", get(ws_handler_v1))
        .route("/v2/ws", get(ws_handler_v2))
        .merge(crate::invite::routes())
        .merge(crate::admin::routes())
        .fallback(not_found)
        .with_state(state.clone());
    (router, state)
}

pub async fn serve(listener: tokio::net::TcpListener, config: Config) -> std::io::Result<()> {
    let (router, _state) = router(config);
    axum::serve(listener, router).await
}

pub async fn serve_with_state(
    listener: tokio::net::TcpListener,
    config: Config,
    handle: impl FnOnce(AppState),
) -> std::io::Result<()> {
    let (router, state) = router(config);
    handle(state);
    axum::serve(listener, router).await
}

async fn healthz() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "service": "pastespan-relay",
        "version": env!("CARGO_PKG_VERSION")
    }))
}

async fn not_found() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, "not found")
}

async fn ws_handler_v1(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    ws_handler(state, headers, query, ws, EndpointMode::V1).await
}

async fn ws_handler_v2(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    ws_handler(state, headers, query, ws, EndpointMode::V2).await
}

async fn ws_handler(
    state: AppState,
    headers: HeaderMap,
    query: WsQuery,
    ws: WebSocketUpgrade,
    mode: EndpointMode,
) -> Response {
    let auth = match authenticate(&state, &headers, &query.room) {
        Some(auth) => auth,
        None => return (StatusCode::UNAUTHORIZED, "unauthorized").into_response(),
    };
    if state.pending_invite_expired(&auth.room_id, &auth.device_name, &auth.token_digest) {
        let _ = state.gc_expired_invites();
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let caps = if mode == EndpointMode::V2 {
        query.caps_version()
    } else {
        0
    };
    let max_frame_bytes = state
        .config
        .read()
        .expect("config lock poisoned")
        .max_frame_bytes;
    ws.max_message_size(max_frame_bytes)
        .max_frame_size(max_frame_bytes)
        .on_upgrade(move |socket| handle_socket(socket, state, auth, caps, mode))
}

fn authenticate(state: &AppState, headers: &HeaderMap, room_id: &str) -> Option<Auth> {
    if !crate::config::valid_room_id(room_id) {
        return None;
    }
    let header = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let token = header.strip_prefix("Bearer ")?;
    if token.len() < 16 || token.len() > 256 {
        return None;
    }
    let digest = hash_token(token);
    let config = state.config.read().ok()?;
    let room = config.find_room(room_id)?;
    let device_name = room
        .devices
        .iter()
        .find(|d| constant_time_eq(d.token_sha256.as_bytes(), digest.as_bytes()))
        .map(|device| device.name.clone())?;
    Some(Auth {
        room_id: room.id.clone(),
        device_name,
        token_digest: digest,
    })
}

/// Authenticate a device token across every configured room (used by `POST /v2/invite`).
pub(crate) fn authenticate_any_room(state: &AppState, headers: &HeaderMap) -> Option<Auth> {
    let header = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let token = header.strip_prefix("Bearer ")?;
    if token.len() < 16 || token.len() > 256 {
        return None;
    }
    let digest = hash_token(token);
    let config = state.config.read().ok()?;
    for room in &config.rooms {
        if let Some(device) = room
            .devices
            .iter()
            .find(|d| constant_time_eq(d.token_sha256.as_bytes(), digest.as_bytes()))
        {
            return Some(Auth {
                room_id: room.id.clone(),
                device_name: device.name.clone(),
                token_digest: digest,
            });
        }
    }
    None
}

async fn handle_socket(
    socket: WebSocket,
    state: AppState,
    auth: Auth,
    caps: u32,
    mode: EndpointMode,
) {
    let (limits, max_outbound) = {
        let cfg = state.config.read().expect("config lock poisoned");
        (
            Limits {
                max_frame_bytes: cfg.max_frame_bytes,
                max_messages_per_second: cfg.max_messages_per_second,
                rate_burst: cfg.rate_burst,
                heartbeat_interval: Duration::from_secs(cfg.heartbeat_interval_secs),
                heartbeat_timeout: Duration::from_secs(cfg.heartbeat_timeout_secs),
            },
            cfg.max_outbound_queue,
        )
    };

    let (mut sink, mut stream) = socket.split();
    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(max_outbound);
    let kill = Arc::new(Notify::new());
    // Keep a sender alive in this task so removing the room entry during credential revocation
    // does not make `rx.recv()` resolve to `None` before the kill notification sends close 4001.
    let _tx_keepalive = tx.clone();

    if let Err(close) = register_connection(&state, &auth, conn_id, tx, kill.clone(), caps, mode) {
        let _ = send_close(&mut sink, close.0, close.1).await;
        return;
    }

    let mut last_seen = Instant::now();
    let mut bucket = TokenBucket::new(limits.max_messages_per_second, limits.rate_burst);
    let mut heartbeat = tokio::time::interval(limits.heartbeat_interval);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    heartbeat.tick().await;

    let mut close: Option<(u16, &'static str)> = None;
    loop {
        tokio::select! {
            biased;
            incoming = stream.next() => {
                let Some(incoming) = incoming else { break; };
                let Ok(message) = incoming else { break; };
                match message {
                    Message::Binary(bytes) => {
                        if bytes.len() > limits.max_frame_bytes {
                            close = Some((CLOSE_TOO_BIG, "frame too large"));
                            break;
                        }
                        if !bucket.allow(Instant::now()) {
                            close = Some((CLOSE_POLICY, "rate limit exceeded"));
                            break;
                        }
                        last_seen = Instant::now();
                        match mode {
                            EndpointMode::V1 => {
                                if let Some(peer_tx) = peer_sender(&state, &auth.room_id, conn_id) {
                                    if peer_tx.try_send(bytes.to_vec()).is_err() {
                                        close = Some((CLOSE_TRY_AGAIN, "peer queue full"));
                                        break;
                                    }
                                }
                            }
                            EndpointMode::V2 => match route_v2_frame(&state, &auth, conn_id, &bytes) {
                                Ok(()) => {}
                                Err(V2RouteError::Invalid) => {
                                    close = Some((CLOSE_POLICY, "invalid v2 frame"));
                                    break;
                                }
                                Err(V2RouteError::QueueFull) => {
                                    close = Some((CLOSE_TRY_AGAIN, "peer queue full"));
                                    break;
                                }
                            },
                        }
                    }
                    Message::Text(_) => {
                        close = Some((CLOSE_BINARY_ONLY, "binary frames only"));
                        break;
                    }
                    Message::Ping(payload) => {
                        last_seen = Instant::now();
                        if sink.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Message::Pong(_) => {
                        last_seen = Instant::now();
                    }
                    Message::Close(_) => break,
                }
            }
            outbound = rx.recv() => {
                match outbound {
                    Some(bytes) => {
                        if sink.send(Message::Binary(bytes.into())).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            _ = heartbeat.tick() => {
                if last_seen.elapsed() >= limits.heartbeat_timeout {
                    close = Some((CLOSE_GOING_AWAY, "heartbeat timeout"));
                    break;
                }
                if sink.send(Message::Ping(Vec::<u8>::new().into())).await.is_err() {
                    break;
                }
            }
            _ = kill.notified() => {
                close = Some((CLOSE_REVOKED, "credential revoked"));
                break;
            }
        }
    }

    unregister_connection(&state, &auth.room_id, conn_id);
    if let Some((code, reason)) = close {
        let _ = send_close(&mut sink, code, reason).await;
    }
}

fn register_connection(
    state: &AppState,
    auth: &Auth,
    conn_id: u64,
    tx: mpsc::Sender<Vec<u8>>,
    kill: Arc<Notify>,
    caps: u32,
    mode: EndpointMode,
) -> Result<(), (u16, &'static str)> {
    if state.pending_invite_expired(&auth.room_id, &auth.device_name, &auth.token_digest) {
        return Err((CLOSE_POLICY, "invite expired"));
    }
    let configured = state
        .config
        .read()
        .map(|cfg| {
            cfg.find_room(&auth.room_id).is_some_and(|room| {
                let device_ok = room.devices.iter().any(|device| {
                    device.name == auth.device_name
                        && constant_time_eq(
                            device.token_sha256.as_bytes(),
                            auth.token_digest.as_bytes(),
                        )
                });
                let mode_ok = match mode {
                    EndpointMode::V1 => room.devices.len() == 2,
                    EndpointMode::V2 => room.devices.len() >= 2,
                };
                device_ok && mode_ok
            })
        })
        .unwrap_or(false);
    if !configured {
        return Err((
            CLOSE_POLICY,
            "device credential or endpoint mode not configured",
        ));
    }
    {
        let mut rooms = state.rooms.lock().expect("rooms lock poisoned");
        let room = rooms.entry(auth.room_id.clone()).or_default();
        if room.active.iter().any(|c| c.mode != mode) {
            return Err((CLOSE_POLICY, "room is already using another endpoint mode"));
        }
        if room
            .active
            .iter()
            .any(|c| c.device_name == auth.device_name)
        {
            return Err((CLOSE_DUPLICATE_DEVICE, "device already connected"));
        }
        if room.active.len() >= crate::config::MAX_DEVICES_PER_ROOM {
            return Err((CLOSE_ROOM_FULL, "room full"));
        }
        let new_tx = tx.clone();
        room.active.push(ActiveConnection {
            conn_id,
            device_name: auth.device_name.clone(),
            token_digest: auth.token_digest.clone(),
            mode,
            caps,
            tx,
            kill,
        });
        if mode == EndpointMode::V2 {
            let new_is_v3 = caps >= V2_CAPS_V3;
            for other in room.active.iter().filter(|c| c.conn_id != conn_id) {
                if other.mode != EndpointMode::V2 {
                    continue;
                }
                if new_is_v3 && other.caps >= V2_CAPS_V3 {
                    // Capability advertisement must be queued before the peer's ONLINE event.
                    let _ = other.tx.try_send(build_presence(
                        &other.device_name,
                        V2_PRESENCE_CAPS,
                        &auth.device_name,
                    ));
                    let _ = new_tx.try_send(build_presence(
                        &auth.device_name,
                        V2_PRESENCE_CAPS,
                        &other.device_name,
                    ));
                }
                let _ = other.tx.try_send(build_presence(
                    &other.device_name,
                    PRESENCE_ONLINE,
                    &auth.device_name,
                ));
                let _ = new_tx.try_send(build_presence(
                    &auth.device_name,
                    PRESENCE_ONLINE,
                    &other.device_name,
                ));
            }
        }
    }
    // A successful WebSocket registration claims a pending self-invite: the device becomes a
    // regular long-lived room member and is no longer expired by the background sweep.
    state.claim_pending_invite(&auth.room_id, &auth.device_name, &auth.token_digest);
    Ok(())
}

fn unregister_connection(state: &AppState, room_id: &str, conn_id: u64) {
    let mut rooms = state.rooms.lock().expect("rooms lock poisoned");
    let mut remove_room = false;
    if let Some(room) = rooms.get_mut(room_id) {
        let removed = room
            .active
            .iter()
            .find(|c| c.conn_id == conn_id)
            .map(|c| (c.device_name.clone(), c.mode));
        room.active.retain(|c| c.conn_id != conn_id);
        if let Some((name, EndpointMode::V2)) = removed {
            for other in &room.active {
                if other.mode == EndpointMode::V2 {
                    let _ = other.tx.try_send(build_presence(
                        &other.device_name,
                        PRESENCE_OFFLINE,
                        &name,
                    ));
                }
            }
        }
        if room.active.is_empty() {
            remove_room = true;
        }
    }
    if remove_room {
        rooms.remove(room_id);
    }
}

fn peer_sender(state: &AppState, room_id: &str, conn_id: u64) -> Option<mpsc::Sender<Vec<u8>>> {
    let rooms = state.rooms.lock().ok()?;
    let room = rooms.get(room_id)?;
    room.active
        .iter()
        .find(|c| c.conn_id != conn_id)
        .map(|c| c.tx.clone())
}

struct V2Frame<'a> {
    kind: u8,
    sender: &'a str,
    target: &'a str,
    payload: &'a [u8],
}

fn parse_v2_frame(frame: &[u8]) -> Result<V2Frame<'_>, &'static str> {
    if frame.len() < 13 || &frame[0..4] != V2_MAGIC {
        return Err("bad v2 magic");
    }
    if frame[4] != V2_VERSION {
        return Err("bad v2 version");
    }
    let kind = frame[5];
    if !(V2_KIND_HANDSHAKE..=V2_KIND_PRESENCE).contains(&kind) {
        return Err("bad v2 frame kind");
    }
    let mut off = 6;
    let sender_len = u16::from_be_bytes([frame[off], frame[off + 1]]) as usize;
    off += 2;
    if sender_len == 0 || sender_len > V2_MAX_DEVICE_NAME_BYTES || off + sender_len > frame.len() {
        return Err("bad v2 sender length");
    }
    let sender =
        std::str::from_utf8(&frame[off..off + sender_len]).map_err(|_| "bad sender utf8")?;
    off += sender_len;
    if off + 2 > frame.len() {
        return Err("truncated v2 target length");
    }
    let target_len = u16::from_be_bytes([frame[off], frame[off + 1]]) as usize;
    off += 2;
    if target_len == 0 || target_len > V2_MAX_DEVICE_NAME_BYTES || off + target_len > frame.len() {
        return Err("bad v2 target length");
    }
    let target =
        std::str::from_utf8(&frame[off..off + target_len]).map_err(|_| "bad target utf8")?;
    off += target_len;
    let payload = &frame[off..];
    if payload.is_empty() {
        return Err("empty v2 payload");
    }
    Ok(V2Frame {
        kind,
        sender,
        target,
        payload,
    })
}

fn encode_v2_frame(kind: u8, sender: &str, target: &str, payload: &[u8]) -> Vec<u8> {
    let s = sender.as_bytes();
    let t = target.as_bytes();
    let mut out = Vec::with_capacity(10 + s.len() + t.len() + payload.len());
    out.extend_from_slice(V2_MAGIC);
    out.push(V2_VERSION);
    out.push(kind);
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s);
    out.extend_from_slice(&(t.len() as u16).to_be_bytes());
    out.extend_from_slice(t);
    out.extend_from_slice(payload);
    out
}

fn build_presence(target: &str, event: u8, device: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(1 + device.len());
    payload.push(event);
    payload.extend_from_slice(device.as_bytes());
    encode_v2_frame(V2_KIND_PRESENCE, "relay", target, &payload)
}

enum V2RouteError {
    Invalid,
    QueueFull,
}

fn route_v2_frame(
    state: &AppState,
    auth: &Auth,
    conn_id: u64,
    bytes: &[u8],
) -> Result<(), V2RouteError> {
    let frame = parse_v2_frame(bytes).map_err(|_| V2RouteError::Invalid)?;
    if frame.payload.is_empty() {
        return Err(V2RouteError::Invalid);
    }
    if frame.kind != V2_KIND_HANDSHAKE && frame.kind != V2_KIND_TRANSPORT {
        return Err(V2RouteError::Invalid);
    }
    if frame.sender != auth.device_name || frame.target == auth.device_name {
        return Err(V2RouteError::Invalid);
    }
    let target_exists = state
        .config
        .read()
        .ok()
        .and_then(|cfg| {
            cfg.find_room(&auth.room_id)
                .map(|room| room.devices.iter().any(|d| d.name == frame.target))
        })
        .unwrap_or(false);
    if !target_exists {
        return Err(V2RouteError::Invalid);
    }
    let rooms = state.rooms.lock().map_err(|_| V2RouteError::Invalid)?;
    let Some(room) = rooms.get(&auth.room_id) else {
        return Ok(());
    };
    let Some(target) = room.active.iter().find(|c| {
        c.conn_id != conn_id && c.mode == EndpointMode::V2 && c.device_name == frame.target
    }) else {
        return Ok(());
    };
    target
        .tx
        .try_send(bytes.to_vec())
        .map_err(|_| V2RouteError::QueueFull)
}

async fn send_close(
    sink: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    code: u16,
    reason: &'static str,
) -> Result<(), axum::Error> {
    sink.send(Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    })))
    .await
}

#[derive(Debug, Clone, Copy)]
struct Limits {
    max_frame_bytes: usize,
    max_messages_per_second: u32,
    rate_burst: u32,
    heartbeat_interval: Duration,
    heartbeat_timeout: Duration,
}

struct TokenBucket {
    rate_per_sec: f64,
    capacity: f64,
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    fn new(rate_per_sec: u32, burst: u32) -> Self {
        Self {
            rate_per_sec: rate_per_sec as f64,
            capacity: burst as f64,
            tokens: burst as f64,
            last: Instant::now(),
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.rate_per_sec).min(self.capacity);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn caps_query_parsing_defaults_invalid_to_zero() {
        assert_eq!(parse_caps(None), 0);
        assert_eq!(parse_caps(Some("3")), 3);
        assert_eq!(parse_caps(Some("5")), 5);
        assert_eq!(parse_caps(Some("0")), 0);
        assert_eq!(parse_caps(Some("2")), 2);
        assert_eq!(parse_caps(Some("abc")), 0);
        assert_eq!(parse_caps(Some("")), 0);
        assert_eq!(parse_caps(Some("-1")), 0);
        assert_eq!(parse_caps(Some("3.0")), 0);
    }

    #[test]
    fn token_bucket_refills_and_caps() {
        let mut b = TokenBucket::new(10, 2);
        let t0 = Instant::now();
        assert!(b.allow(t0));
        assert!(b.allow(t0));
        assert!(!b.allow(t0));
        assert!(b.allow(t0 + Duration::from_millis(120)));
        assert!(!b.allow(t0 + Duration::from_millis(120)));
        assert!(b.allow(t0 + Duration::from_secs(10)));
        assert!(b.allow(t0 + Duration::from_secs(10)));
        assert!(!b.allow(t0 + Duration::from_secs(10)));
    }

    #[test]
    fn registration_enforces_unique_slots_and_supports_v2_rooms() {
        let config = Config {
            rooms: vec![crate::config::RoomConfig {
                id: "r".repeat(43),
                devices: vec![
                    crate::config::DeviceConfig {
                        name: "a".into(),
                        token_sha256: "0".repeat(64),
                    },
                    crate::config::DeviceConfig {
                        name: "b".into(),
                        token_sha256: "1".repeat(64),
                    },
                ],
            }],
            ..Config::default()
        };
        let state = AppState::new(config);
        let room_id = "r".repeat(43);
        let (tx1, _rx1) = mpsc::channel(4);
        let (tx2, _rx2) = mpsc::channel(4);
        let (tx3, _rx3) = mpsc::channel(4);
        let auth0 = Auth {
            room_id: room_id.clone(),
            device_name: "a".into(),
            token_digest: "0".repeat(64),
        };
        let auth1 = Auth {
            room_id: room_id.clone(),
            device_name: "b".into(),
            token_digest: "1".repeat(64),
        };
        let bad = Auth {
            room_id: "x".repeat(43),
            device_name: "a".into(),
            token_digest: "0".repeat(64),
        };
        register_connection(
            &state,
            &auth0,
            1,
            tx1,
            Arc::new(Notify::new()),
            0,
            EndpointMode::V1,
        )
        .unwrap();
        assert!(register_connection(
            &state,
            &auth0,
            2,
            tx2.clone(),
            Arc::new(Notify::new()),
            0,
            EndpointMode::V1
        )
        .is_err());
        register_connection(
            &state,
            &auth1,
            3,
            tx2,
            Arc::new(Notify::new()),
            0,
            EndpointMode::V1,
        )
        .unwrap();
        assert!(register_connection(
            &state,
            &bad,
            4,
            tx3.clone(),
            Arc::new(Notify::new()),
            0,
            EndpointMode::V1
        )
        .is_err());
        // Mixing v1 and v2 connections in one room is rejected.
        assert!(register_connection(
            &state,
            &auth0,
            5,
            tx3,
            Arc::new(Notify::new()),
            0,
            EndpointMode::V2
        )
        .is_err());
        unregister_connection(&state, &room_id, 1);
        assert_eq!(state.room_count(), 1);
        unregister_connection(&state, &room_id, 3);
        assert_eq!(state.room_count(), 0);

        // Three v2 devices can register simultaneously in the same room.
        let expanded = Config {
            rooms: vec![crate::config::RoomConfig {
                id: room_id.clone(),
                devices: vec![
                    crate::config::DeviceConfig {
                        name: "a".into(),
                        token_sha256: "0".repeat(64),
                    },
                    crate::config::DeviceConfig {
                        name: "b".into(),
                        token_sha256: "1".repeat(64),
                    },
                    crate::config::DeviceConfig {
                        name: "c".into(),
                        token_sha256: "2".repeat(64),
                    },
                ],
            }],
            ..Config::default()
        };
        expanded.validate().unwrap();
        let state3 = AppState::new(expanded);
        let (ta, _ra) = mpsc::channel(8);
        let (tb, _rb) = mpsc::channel(8);
        let (tc, _rc) = mpsc::channel(8);
        for (idx, (name, tx)) in [("a", ta), ("b", tb), ("c", tc)].into_iter().enumerate() {
            let auth = Auth {
                room_id: room_id.clone(),
                device_name: name.into(),
                token_digest: format!("{idx}").repeat(64),
            };
            register_connection(
                &state3,
                &auth,
                10 + idx as u64,
                tx,
                Arc::new(Notify::new()),
                0,
                EndpointMode::V2,
            )
            .unwrap();
        }
        let _ = thread::yield_now();
    }

    #[test]
    fn v2_frame_codec_roundtrip_and_rejects_malformed() {
        let frame = encode_v2_frame(1, "a", "b", b"payload");
        let parsed = parse_v2_frame(&frame).unwrap();
        assert_eq!(parsed.kind, 1);
        assert_eq!(parsed.sender, "a");
        assert_eq!(parsed.target, "b");
        assert_eq!(parsed.payload, b"payload");
        assert!(parse_v2_frame(b"bad").is_err());
        let mut bad_version = frame.clone();
        bad_version[4] = 3;
        assert!(parse_v2_frame(&bad_version).is_err());
        let mut bad_kind = frame.clone();
        bad_kind[5] = 9;
        assert!(parse_v2_frame(&bad_kind).is_err());
        let presence = build_presence("a", PRESENCE_ONLINE, "b");
        let parsed = parse_v2_frame(&presence).unwrap();
        assert_eq!(parsed.kind, V2_KIND_PRESENCE);
        assert_eq!(parsed.sender, "relay");
        assert_eq!(parsed.target, "a");
        assert_eq!(parsed.payload, &[PRESENCE_ONLINE, b'b']);
    }
}
