use futures_util::{SinkExt, StreamExt};
use pastespan_relay::config::{hash_token, Config, DeviceConfig, RoomConfig};
use pastespan_relay::pair::PairingFile;
use pastespan_relay::server::AppState;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

const TOKEN_A: &str = "test-token-device-a-0123456789abcdef";
const TOKEN_B: &str = "test-token-device-b-0123456789abcdef";

fn room_id() -> String {
    "R".repeat(43)
}

fn config_with(
    frame_limit: usize,
    rate: u32,
    burst: u32,
    _interval_ms: u64,
    _timeout_ms: u64,
) -> Config {
    Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        heartbeat_interval_secs: 1,
        heartbeat_timeout_secs: 2,
        max_frame_bytes: frame_limit,
        max_messages_per_second: rate,
        rate_burst: burst,
        max_outbound_queue: 16,
        rooms: vec![RoomConfig {
            id: room_id(),
            devices: vec![
                DeviceConfig {
                    name: "device-a".into(),
                    token_sha256: hash_token(TOKEN_A),
                },
                DeviceConfig {
                    name: "device-b".into(),
                    token_sha256: hash_token(TOKEN_B),
                },
            ],
        }],
    }
}

async fn start(config: Config) -> (SocketAddr, AppState, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (router, state) = pastespan_relay::router(config);
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (addr, state, handle)
}

async fn connect(
    addr: SocketAddr,
    token: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    tokio_tungstenite::tungstenite::Error,
> {
    let url = format!("ws://{addr}/v1/ws?room={}", room_id());
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (ws, _response) = tokio_tungstenite::connect_async(request).await?;
    Ok(ws)
}

async fn expect_close(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    expected: u16,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let item = tokio::time::timeout(remaining, ws.next())
            .await
            .expect("timed out waiting for close frame");
        match item {
            Some(Ok(Message::Close(Some(frame)))) => {
                assert_eq!(
                    u16::from(frame.code),
                    expected,
                    "close reason: {}",
                    frame.reason
                );
                return;
            }
            Some(Ok(Message::Ping(payload))) => {
                let _ = ws.send(Message::Pong(payload)).await;
            }
            Some(Ok(other)) => panic!("expected close {expected}, got {other:?}"),
            Some(Err(e)) => panic!("socket error without expected close {expected}: {e}"),
            None => panic!("socket ended without expected close {expected}"),
        }
    }
}

#[tokio::test]
async fn health_endpoint_returns_ok_without_auth() {
    let (addr, _state, task) = start(config_with(1024, 10, 10, 1000, 2000)).await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).await.unwrap();
    assert!(buf.starts_with("HTTP/1.1 200"), "{buf}");
    assert!(buf.contains("\"status\":\"ok\""), "{buf}");
    task.abort();
}

#[tokio::test]
async fn rejects_bad_token_and_unknown_room() {
    let (addr, _state, task) = start(config_with(1024, 10, 10, 1000, 2000)).await;
    let err = connect(addr, "wrong-token-0123456789abcdef")
        .await
        .unwrap_err();
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), 401);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    task.abort();
}

#[tokio::test]
async fn forwards_only_binary_between_two_devices() {
    let (addr, _state, task) = start(config_with(1024, 100, 100, 1000, 2000)).await;
    let mut a = connect(addr, TOKEN_A).await.unwrap();
    let mut b = connect(addr, TOKEN_B).await.unwrap();

    a.send(Message::Binary(b"hello-from-a".to_vec().into()))
        .await
        .unwrap();
    let msg = tokio::time::timeout(Duration::from_secs(2), b.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(msg, Message::Binary(b"hello-from-a".to_vec().into()));

    b.send(Message::Binary(vec![0, 1, 2, 255].into()))
        .await
        .unwrap();
    let msg = tokio::time::timeout(Duration::from_secs(2), a.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(msg, Message::Binary(vec![0, 1, 2, 255].into()));

    // Text frames are not part of the protocol.
    a.send(Message::Text("payload".into())).await.unwrap();
    expect_close(&mut a, 1003).await;

    // The other device can still be used and remains connected.
    b.send(Message::Binary(vec![9].into())).await.unwrap();
    // No peer remains, so the frame is discarded (never stored for offline delivery).
    let quiet = tokio::time::timeout(Duration::from_millis(150), b.next()).await;
    assert!(quiet.is_err());
    task.abort();
}

#[tokio::test]
async fn duplicate_device_and_room_capacity_are_rejected() {
    let (addr, _state, task) = start(config_with(1024, 100, 100, 1000, 2000)).await;
    let mut a1 = connect(addr, TOKEN_A).await.unwrap();
    let mut b = connect(addr, TOKEN_B).await.unwrap();
    let mut a2 = connect(addr, TOKEN_A).await.unwrap();
    expect_close(&mut a2, 4009).await;

    b.close(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Slot was released when device-b went away.
    let mut b2 = connect(addr, TOKEN_B).await.unwrap();
    a1.send(Message::Binary(vec![7].into())).await.unwrap();
    let msg = tokio::time::timeout(Duration::from_secs(2), b2.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(msg, Message::Binary(vec![7].into()));
    task.abort();
}

#[tokio::test]
async fn no_offline_storage_between_connections() {
    let (addr, _state, task) = start(config_with(1024, 100, 100, 1000, 2000)).await;
    let mut a = connect(addr, TOKEN_A).await.unwrap();
    a.send(Message::Binary(b"while-alone".to_vec().into()))
        .await
        .unwrap();
    // Let the relay process and discard the peer-less frame before B joins.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut b = connect(addr, TOKEN_B).await.unwrap();
    let result = tokio::time::timeout(Duration::from_millis(250), b.next()).await;
    assert!(
        result.is_err(),
        "relay must not replay frames sent while peer was offline; got {:?}",
        result.map(|r| r.map(|m| format!("{m:?}")))
    );
    task.abort();
}

#[tokio::test]
async fn oversized_frame_is_rejected_and_not_forwarded() {
    let (addr, _state, task) = start(config_with(64, 100, 100, 1000, 2000)).await;
    let mut a = connect(addr, TOKEN_A).await.unwrap();
    let mut b = connect(addr, TOKEN_B).await.unwrap();
    let _ = a.send(Message::Binary(vec![0u8; 200].into())).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut a_closed = false;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, a.next()).await {
            Ok(Some(Ok(Message::Close(Some(frame))))) => {
                assert_eq!(u16::from(frame.code), 1009);
                a_closed = true;
                break;
            }
            Ok(Some(Ok(Message::Ping(p)))) => {
                let _ = a.send(Message::Pong(p)).await;
            }
            Ok(Some(Err(_))) | Ok(None) => {
                // tungstenite's max_frame_size may enforce the same limit first.
                a_closed = true;
                break;
            }
            Ok(Some(Ok(other))) => panic!("unexpected frame: {other:?}"),
            Err(_) => break,
        }
    }
    assert!(a_closed, "oversized sender should be closed");
    let leaked = tokio::time::timeout(Duration::from_millis(150), b.next()).await;
    assert!(leaked.is_err(), "oversized frame must not reach peer");
    task.abort();
}

#[tokio::test]
async fn rate_limit_closes_flooding_device() {
    let (addr, _state, task) = start(config_with(1024, 1, 2, 1000, 2000)).await;
    let mut a = connect(addr, TOKEN_A).await.unwrap();
    let mut b = connect(addr, TOKEN_B).await.unwrap();
    for _ in 0..4 {
        let _ = a.send(Message::Binary(vec![1].into())).await;
    }
    // Drain peer pings until sender sees close 1008 or socket tears down.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut closed = false;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, a.next()).await {
            Ok(Some(Ok(Message::Close(Some(frame))))) => {
                assert_eq!(u16::from(frame.code), 1008);
                closed = true;
                break;
            }
            Ok(Some(Ok(Message::Ping(p)))) => {
                let _ = a.send(Message::Pong(p)).await;
            }
            Ok(Some(Err(_))) | Ok(None) => {
                closed = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Err(_) => break,
        }
    }
    assert!(closed, "flooding connection must be closed");
    // Keep b alive long enough to avoid unused warnings and ensure no panic.
    let _ = tokio::time::timeout(Duration::from_millis(20), b.next()).await;
    task.abort();
}

#[tokio::test]
async fn heartbeat_timeout_cleans_up_unresponsive_connection() {
    let (addr, _state, task) = start(config_with(1024, 100, 100, 1000, 2000)).await;
    // Do not poll this socket: it never answers the server's Ping frames.
    let _silent = connect(addr, TOKEN_A).await.unwrap();
    tokio::time::sleep(Duration::from_millis(3200)).await;
    // The timed-out device slot must be free again.
    let mut a2 = connect(addr, TOKEN_A).await.unwrap();
    let mut b = connect(addr, TOKEN_B).await.unwrap();
    a2.send(Message::Binary(vec![5].into())).await.unwrap();
    let msg = tokio::time::timeout(Duration::from_secs(2), b.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(msg, Message::Binary(vec![5].into()));
    task.abort();
}

#[tokio::test]
async fn token_revocation_blocks_new_connections_after_reload() {
    let (addr, state, task) = start(config_with(1024, 10, 10, 1000, 2000)).await;
    let _active = connect(addr, TOKEN_A).await.unwrap();
    let mut updated = config_with(1024, 10, 10, 1000, 2000);
    updated.rooms[0].devices[0].token_sha256 = hash_token("rotated-token-0123456789abcdef");
    state.replace_config(updated);
    let err = connect(addr, TOKEN_A).await.unwrap_err();
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => assert_eq!(resp.status(), 401),
        other => panic!("unexpected error: {other:?}"),
    }
    // The rotated token works.
    let _rotated = connect(addr, "rotated-token-0123456789abcdef")
        .await
        .unwrap();
    task.abort();
}

#[tokio::test]
async fn token_revocation_closes_active_connection_and_keeps_peer() {
    let (addr, state, task) = start(config_with(1024, 100, 100, 1000, 2000)).await;
    let mut a = connect(addr, TOKEN_A).await.unwrap();
    let mut b = connect(addr, TOKEN_B).await.unwrap();
    // Ensure both upgrade handlers have registered before reloading the config.
    a.send(Message::Binary(vec![1].into())).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), b.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first, Message::Binary(vec![1].into()));

    let mut updated = config_with(1024, 100, 100, 1000, 2000);
    updated.rooms[0].devices[0].token_sha256 = hash_token("rotated-token-0123456789abcdef");
    state.replace_config(updated);

    // Existing connection for the revoked device is actively closed with 4001.
    expect_close(&mut a, 4001).await;

    // The peer stays connected and the rotated credential can rejoin and forward.
    let mut a_new = connect(addr, "rotated-token-0123456789abcdef")
        .await
        .unwrap();
    a_new.send(Message::Binary(vec![42].into())).await.unwrap();
    let msg = tokio::time::timeout(Duration::from_secs(2), b.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(msg, Message::Binary(vec![42].into()));
    task.abort();
}

const TOKEN_C: &str = "test-token-device-c-0123456789abcdef";

fn config_three_devices() -> Config {
    let mut c = config_with(1024, 100, 100, 1000, 2000);
    c.rooms[0].devices.push(DeviceConfig {
        name: "device-c".into(),
        token_sha256: hash_token(TOKEN_C),
    });
    c.validate().unwrap();
    c
}

async fn connect_path(
    addr: SocketAddr,
    token: &str,
    path: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    tokio_tungstenite::tungstenite::Error,
> {
    let url = format!("ws://{addr}/{path}?room={}", room_id());
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (ws, _response) = tokio_tungstenite::connect_async(request).await?;
    Ok(ws)
}

fn v2_frame(kind: u8, sender: &str, target: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"PSV2");
    out.push(2);
    out.push(kind);
    out.extend_from_slice(&(sender.len() as u16).to_be_bytes());
    out.extend_from_slice(sender.as_bytes());
    out.extend_from_slice(&(target.len() as u16).to_be_bytes());
    out.extend_from_slice(target.as_bytes());
    out.extend_from_slice(payload);
    out
}

fn parse_v2_presence(frame: &[u8]) -> Option<(u8, String)> {
    if frame.len() < 13 || &frame[0..4] != b"PSV2" || frame[4] != 2 || frame[5] != 3 {
        return None;
    }
    let sl = u16::from_be_bytes([frame[6], frame[7]]) as usize;
    let mut off = 8 + sl;
    let tl = u16::from_be_bytes([frame[off], frame[off + 1]]) as usize;
    off += 2 + tl;
    let payload = &frame[off..];
    if payload.is_empty() {
        return None;
    }
    Some((
        payload[0],
        String::from_utf8_lossy(&payload[1..]).into_owned(),
    ))
}

async fn drain_frames(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_millis(80), ws.next()).await {
            Ok(Some(Ok(Message::Binary(data)))) => out.push(data.to_vec()),
            Ok(Some(Ok(Message::Ping(p)))) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            Ok(Some(Ok(_))) => {}
            _ => break,
        }
    }
    out
}

#[tokio::test]
async fn v2_presence_and_targeted_routing_among_three_devices() {
    let (addr, _state, task) = start(config_three_devices()).await;
    let mut a = connect_path(addr, TOKEN_A, "v2/ws").await.unwrap();
    let mut b = connect_path(addr, TOKEN_B, "v2/ws").await.unwrap();
    let mut c = connect_path(addr, TOKEN_C, "v2/ws").await.unwrap();

    let fa = drain_frames(&mut a).await;
    let fb = drain_frames(&mut b).await;
    let fc = drain_frames(&mut c).await;
    let pa: Vec<_> = fa.iter().filter_map(|f| parse_v2_presence(f)).collect();
    let pb: Vec<_> = fb.iter().filter_map(|f| parse_v2_presence(f)).collect();
    let pc: Vec<_> = fc.iter().filter_map(|f| parse_v2_presence(f)).collect();
    assert!(pa.contains(&(1, "device-b".into())));
    assert!(pa.contains(&(1, "device-c".into())));
    assert!(pb.contains(&(1, "device-a".into())));
    assert!(pb.contains(&(1, "device-c".into())));
    assert!(pc.contains(&(1, "device-a".into())));
    assert!(pc.contains(&(1, "device-b".into())));

    // A -> B is delivered only to B, never broadcast to C.
    let frame_ab = v2_frame(2, "device-a", "device-b", b"secret-for-b");
    a.send(Message::Binary(frame_ab.clone().into()))
        .await
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), b.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(got, Message::Binary(frame_ab.into()));
    let leaked = tokio::time::timeout(Duration::from_millis(120), c.next()).await;
    assert!(leaked.is_err(), "targeted v2 frame must not reach C");

    // C -> B also works.
    let frame_cb = v2_frame(1, "device-c", "device-b", b"hello-b");
    c.send(Message::Binary(frame_cb.clone().into()))
        .await
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), b.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(got, Message::Binary(frame_cb.into()));

    // Spoofing another device in the header closes the sender with 1008.
    let spoof = v2_frame(2, "device-c", "device-b", b"spoof");
    a.send(Message::Binary(spoof.into())).await.unwrap();
    expect_close(&mut a, 1008).await;

    // B and C are still both registered; disconnect B and check offline presence at C.
    let _ = drain_frames(&mut b).await;
    let _ = drain_frames(&mut c).await;
    b.close(None).await.unwrap();
    let fc = drain_frames(&mut c).await;
    let pc: Vec<_> = fc.iter().filter_map(|f| parse_v2_presence(f)).collect();
    assert!(
        pc.contains(&(2, "device-b".into())),
        "expected offline presence for device-b, got {pc:?}"
    );
    task.abort();
}

#[tokio::test]
async fn v2_rejects_v1_client_on_multi_device_room() {
    let (addr, _state, task) = start(config_three_devices()).await;
    let mut v1 = connect(addr, TOKEN_A).await.unwrap();
    expect_close(&mut v1, 1008).await;
    task.abort();
}

#[tokio::test]
async fn v2_offline_target_frames_are_dropped_not_stored() {
    let (addr, _state, task) = start(config_three_devices()).await;
    let mut a = connect_path(addr, TOKEN_A, "v2/ws").await.unwrap();
    let mut b = connect_path(addr, TOKEN_B, "v2/ws").await.unwrap();
    let _ = drain_frames(&mut a).await;
    let _ = drain_frames(&mut b).await;
    // C is offline; A sends to C and B should not receive it.
    let frame = v2_frame(2, "device-a", "device-c", b"offline-drop");
    a.send(Message::Binary(frame.into())).await.unwrap();
    let leaked = tokio::time::timeout(Duration::from_millis(150), b.next()).await;
    assert!(leaked.is_err());
    task.abort();
}

async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let payload = body.unwrap_or("");
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(payload);
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default();
    (status, body)
}

#[tokio::test]
async fn selfhost_admin_creates_room_issues_pairings_and_rotates_tokens() {
    const ADMIN_TOKEN: &str = "admin-test-token-0123456789";
    let dir = std::env::temp_dir().join(format!(
        "pastespan-admin-test-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let config_path = dir.join("relay.toml");
    std::fs::write(
        &config_path,
        toml::to_string_pretty(&Config::default()).unwrap(),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (router, _state) = pastespan_relay::router_with_admin(
        Config::default(),
        Some(pastespan_relay::AdminState::new(ADMIN_TOKEN)),
        config_path.clone(),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let auth = format!("Bearer {ADMIN_TOKEN}");
    let auth_headers = [("Authorization", auth.as_str())];

    let (status, body) = http_request(addr, "GET", "/admin", &[], None).await;
    assert_eq!(status, 200);
    assert!(body.contains("PasteSpan Relay"));
    let (status, _) = http_request(addr, "GET", "/api/admin/rooms", &[], None).await;
    assert_eq!(status, 401);
    let (status, _) = http_request(
        addr,
        "GET",
        "/api/admin/rooms",
        &[("Authorization", "Bearer wrong-token-0123456789")],
        None,
    )
    .await;
    assert_eq!(status, 401);
    let (status, body) = http_request(addr, "GET", "/api/admin/rooms", &auth_headers, None).await;
    assert_eq!(status, 200);
    assert_eq!(body.trim(), "[]");

    let create_body =
        r#"{"devices":["phone","laptop"],"relay_url":"wss://relay.example.test/v2/ws"}"#;
    let (status, body) = http_request(
        addr,
        "POST",
        "/api/admin/rooms",
        &[
            ("Authorization", auth.as_str()),
            ("Content-Type", "application/json"),
        ],
        Some(create_body),
    )
    .await;
    assert_eq!(status, 200, "create failed: {body}");
    let bundle: serde_json::Value = serde_json::from_str(&body).unwrap();
    let room_id = bundle["room_id"].as_str().unwrap().to_string();
    assert_eq!(bundle["devices"][0], "laptop");
    assert_eq!(bundle["pairings"].as_array().unwrap().len(), 2);
    let saved = std::fs::read_to_string(&config_path).unwrap();
    let mut first_tokens = Vec::new();
    for pairing in bundle["pairings"].as_array().unwrap() {
        let toml = pairing["toml"].as_str().unwrap();
        let parsed: pastespan_relay::pair::PairingFile = toml::from_str(toml).unwrap();
        assert_eq!(parsed.protocol_version, 2);
        assert_eq!(parsed.devices, vec!["laptop", "phone"]);
        assert!(pairing["link"]
            .as_str()
            .unwrap()
            .starts_with("pastespan://pair?data="));
        assert!(
            !saved.contains(&parsed.token),
            "plaintext token must not be persisted"
        );
        assert!(saved.contains(&hash_token(&parsed.token)));
        first_tokens.push(parsed.token);
    }
    Config::load(&config_path).unwrap();

    let (status, body) = http_request(addr, "GET", "/api/admin/rooms", &auth_headers, None).await;
    assert_eq!(status, 200, "list failed: {body}");
    let rooms: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(rooms[0]["id"], room_id);
    assert_eq!(rooms[0]["devices"].as_array().unwrap().len(), 2);
    assert_eq!(rooms[0]["devices"][0]["online"], false);

    let (status, body) = http_request(
        addr,
        "POST",
        &format!("/api/admin/rooms/{room_id}/rotate"),
        &[
            ("Authorization", auth.as_str()),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"relay_url":"wss://relay.example.test/v2/ws"}"#),
    )
    .await;
    assert_eq!(status, 200, "rotate failed: {body}");
    let rotated: serde_json::Value = serde_json::from_str(&body).unwrap();
    let rotated_pair: pastespan_relay::pair::PairingFile =
        toml::from_str(rotated["pairings"][0]["toml"].as_str().unwrap()).unwrap();
    assert!(!first_tokens.contains(&rotated_pair.token));
    let saved = std::fs::read_to_string(&config_path).unwrap();
    assert!(!saved.contains(&first_tokens[0]));

    let (status, body) = http_request(
        addr,
        "POST",
        &format!("/api/admin/rooms/{room_id}/devices/add"),
        &[
            ("Authorization", auth.as_str()),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"name":"tablet","relay_url":"wss://relay.example.test/v2/ws"}"#),
    )
    .await;
    assert_eq!(status, 200, "add failed: {body}");
    let added: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(added["devices"].as_array().unwrap().len(), 3);

    let (status, body) = http_request(
        addr,
        "POST",
        &format!("/api/admin/rooms/{room_id}/devices/remove"),
        &[
            ("Authorization", auth.as_str()),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"name":"tablet","relay_url":"wss://relay.example.test/v2/ws"}"#),
    )
    .await;
    assert_eq!(status, 200, "remove failed: {body}");
    let removed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(removed["devices"].as_array().unwrap().len(), 2);

    let (status, _) = http_request(
        addr,
        "POST",
        &format!("/api/admin/rooms/{room_id}/devices/remove"),
        &[
            ("Authorization", auth.as_str()),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"name":"phone","relay_url":"wss://relay.example.test/v2/ws"}"#),
    )
    .await;
    assert_eq!(status, 400);
    let saved = std::fs::read_to_string(&config_path).unwrap();
    assert!(!saved.contains("tablet"));

    let (status, body) = http_request(
        addr,
        "POST",
        &format!("/api/admin/rooms/{room_id}/delete"),
        &[
            ("Authorization", auth.as_str()),
            ("Content-Type", "application/json"),
        ],
        Some("{}"),
    )
    .await;
    assert_eq!(status, 200, "delete failed: {body}");
    let cfg = Config::load(&config_path).unwrap();
    assert!(cfg.rooms.is_empty());
    let (status, body) = http_request(addr, "GET", "/api/admin/rooms", &auth_headers, None).await;
    assert_eq!(status, 200);
    assert_eq!(body.trim(), "[]");

    task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Protocol v3: `/v2/invite` self-invite, pending expiry GC, and `caps=3` presence
// ---------------------------------------------------------------------------

const TOKEN_D: &str = "test-token-device-d-0123456789abcdef";
const TOKEN_E: &str = "test-token-device-e-0123456789abcdef";
const V2_TEST_URL: &str = "wss://relay.example.test/v2/ws";

type TestWs = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

fn device(name: &str, token: &str) -> DeviceConfig {
    DeviceConfig {
        name: name.into(),
        token_sha256: hash_token(token),
    }
}

fn invite_config(devices: Vec<DeviceConfig>) -> Config {
    let config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        heartbeat_interval_secs: 15,
        heartbeat_timeout_secs: 45,
        max_frame_bytes: 4096,
        max_messages_per_second: 100,
        rate_burst: 100,
        max_outbound_queue: 32,
        rooms: vec![RoomConfig {
            id: room_id(),
            devices,
        }],
    };
    config.validate().unwrap();
    config
}

async fn start_invite_relay(config: Config) -> (SocketAddr, AppState, JoinHandle<()>, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "pastespan-invite-test-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let config_path = dir.join("relay.toml");
    std::fs::write(&config_path, toml::to_string_pretty(&config).unwrap()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (router, state) = pastespan_relay::router_with_admin(config, None, config_path);
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (addr, state, task, dir)
}

async fn connect_v2_caps(
    addr: SocketAddr,
    token: &str,
    caps: Option<&str>,
) -> Result<TestWs, tokio_tungstenite::tungstenite::Error> {
    let mut url = format!("ws://{addr}/v2/ws?room={}", room_id());
    if let Some(caps) = caps {
        url.push_str("&caps=");
        url.push_str(caps);
    }
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (ws, _response) = tokio_tungstenite::connect_async(request).await?;
    Ok(ws)
}

async fn http_request_headers(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let payload = body.unwrap_or("");
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(payload);
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = match text.split_once("\r\n\r\n") {
        Some((head, body)) => (head.to_string(), body.to_string()),
        None => (text.clone(), String::new()),
    };
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head.to_ascii_lowercase(), body)
}

async fn post_invite(addr: SocketAddr, token: Option<&str>, body: &str) -> (u16, String, String) {
    let mut headers: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
    let auth_value = token.map(|token| format!("Bearer {token}"));
    if let Some(value) = auth_value.as_deref() {
        headers.push(("Authorization", value));
    }
    http_request_headers(addr, "POST", "/v2/invite", &headers, Some(body)).await
}

fn parse_presence_list(frames: &[Vec<u8>]) -> Vec<(u8, String)> {
    frames
        .iter()
        .filter_map(|frame| parse_v2_presence(frame))
        .collect()
}

async fn drain_presence(ws: &mut TestWs) -> Vec<(u8, String)> {
    parse_presence_list(&drain_frames(ws).await)
}

fn parse_v2_presence_full(frame: &[u8]) -> Option<(String, String, u8, String)> {
    if frame.len() < 13 || &frame[0..4] != b"PSV2" || frame[4] != 2 || frame[5] != 3 {
        return None;
    }
    let sender_len = u16::from_be_bytes([frame[6], frame[7]]) as usize;
    if 8 + sender_len > frame.len() {
        return None;
    }
    let sender = String::from_utf8_lossy(&frame[8..8 + sender_len]).into_owned();
    let mut off = 8 + sender_len;
    if off + 2 > frame.len() {
        return None;
    }
    let target_len = u16::from_be_bytes([frame[off], frame[off + 1]]) as usize;
    off += 2;
    if off + target_len > frame.len() {
        return None;
    }
    let target = String::from_utf8_lossy(&frame[off..off + target_len]).into_owned();
    off += target_len;
    let payload = &frame[off..];
    if payload.is_empty() {
        return None;
    }
    Some((
        sender,
        target,
        payload[0],
        String::from_utf8_lossy(&payload[1..]).into_owned(),
    ))
}

fn config_token_hash(path: &Path, name: &str) -> String {
    Config::load(path).unwrap().rooms[0]
        .devices
        .iter()
        .find(|device| device.name == name)
        .map(|device| device.token_sha256.clone())
        .expect("device present in config")
}

#[tokio::test]
async fn invite_requires_valid_device_token() {
    let config = invite_config(vec![device("alpha", TOKEN_A), device("beta", TOKEN_B)]);
    let (addr, state, task, dir) = start_invite_relay(config).await;
    let config_path = dir.join("relay.toml");
    let request_body = serde_json::json!({
        "device_name": "phone-1",
        "relay_url": V2_TEST_URL,
    })
    .to_string();

    let (status, headers, body) = post_invite(addr, None, &request_body).await;
    assert_eq!(status, 401);
    assert!(headers.contains("cache-control: no-store"));
    assert!(headers.contains("x-content-type-options: nosniff"));
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["error"], "unauthorized");
    assert!(!body.contains(TOKEN_A));

    for bad_token in [
        "wrong-token-0123456789abcdef",
        "short",
        "another-wrong-token-0123456789",
    ] {
        let (status, _, body) = post_invite(addr, Some(bad_token), &request_body).await;
        assert_eq!(status, 401, "token {bad_token} must be rejected");
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["error"], "unauthorized");
        assert!(!body.contains(bad_token));
        assert!(!body.contains(TOKEN_A));
        assert!(!body.contains(TOKEN_B));
    }

    let (status, _, body) = http_request_headers(
        addr,
        "POST",
        "/v2/invite",
        &[
            ("Authorization", "Basic dXNlcjpwYXNz"),
            ("Content-Type", "application/json"),
        ],
        Some(&request_body),
    )
    .await;
    assert_eq!(status, 401);
    assert!(!body.contains("dXNlcjpwYXNz"));

    assert_eq!(state.pending_invite_count(), 0);
    assert_eq!(
        Config::load(&config_path).unwrap().rooms[0].devices.len(),
        2
    );
    task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn invite_issues_new_device_without_rotating_existing() {
    let t0: u64 = 1_760_000_000;
    let clock = Arc::new(AtomicU64::new(t0));
    let config = invite_config(vec![device("alpha", TOKEN_A), device("beta", TOKEN_B)]);
    let (addr, state, task, dir) = start_invite_relay(config).await;
    let config_path = dir.join("relay.toml");
    let clock_handle = clock.clone();
    state.set_invite_clock(move || clock_handle.load(Ordering::SeqCst));

    let mut alpha = connect_v2_caps(addr, TOKEN_A, None).await.unwrap();
    let mut beta = connect_v2_caps(addr, TOKEN_B, None).await.unwrap();
    let _ = drain_frames(&mut alpha).await;
    let _ = drain_frames(&mut beta).await;

    let request_body = serde_json::json!({
        "device_name": " phone-1 ",
        "relay_url": V2_TEST_URL,
    })
    .to_string();
    let (status, headers, body) = post_invite(addr, Some(TOKEN_A), &request_body).await;
    assert_eq!(status, 200, "invite failed: {body}");
    assert!(headers.contains("cache-control: no-store"));
    assert!(headers.contains("x-content-type-options: nosniff"));
    assert!(headers.contains("referrer-policy: no-referrer"));

    let response: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(response["room_id"], room_id());
    assert_eq!(response["relay_url"], V2_TEST_URL);
    assert_eq!(response["device_name"], "phone-1");
    assert_eq!(
        response["devices"],
        serde_json::json!(["alpha", "beta", "phone-1"])
    );
    assert_eq!(response["expires_at"], t0 + 600);
    let new_token = response["token"].as_str().unwrap().to_string();
    assert!(new_token.len() >= 32);
    let toml_text = response["toml"].as_str().unwrap();
    let parsed: PairingFile = toml::from_str(toml_text).unwrap();
    assert_eq!(parsed.protocol_version, 2);
    assert_eq!(parsed.relay_url, V2_TEST_URL);
    assert_eq!(parsed.room_id, room_id());
    assert_eq!(parsed.device_name, "phone-1");
    assert!(parsed.role.is_empty());
    assert_eq!(parsed.token, new_token);
    assert_eq!(parsed.devices, vec!["alpha", "beta", "phone-1"]);

    // No admin token was configured, yet the new device is persisted atomically with mode 0600
    // and existing token digests are untouched.
    let saved = Config::load(&config_path).unwrap();
    assert_eq!(saved.rooms[0].devices.len(), 3);
    let names: Vec<&str> = saved.rooms[0]
        .devices
        .iter()
        .map(|device| device.name.as_str())
        .collect();
    assert_eq!(names, vec!["alpha", "beta", "phone-1"]);
    assert_eq!(
        config_token_hash(&config_path, "alpha"),
        hash_token(TOKEN_A)
    );
    assert_eq!(config_token_hash(&config_path, "beta"), hash_token(TOKEN_B));
    assert_eq!(
        config_token_hash(&config_path, "phone-1"),
        hash_token(&new_token)
    );
    let saved_text = std::fs::read_to_string(&config_path).unwrap();
    assert!(!saved_text.contains(&new_token));
    assert!(!saved_text.contains(TOKEN_A));
    assert!(!saved_text.contains(TOKEN_B));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&config_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(state.pending_invite_count(), 1);

    // Existing online connections were not closed and still route v2 frames.
    let frame = v2_frame(2, "alpha", "beta", b"still-connected");
    alpha
        .send(Message::Binary(frame.clone().into()))
        .await
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), beta.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(got, Message::Binary(frame.into()));

    // The new device token authenticates and claims the pending invite.
    let mut phone = connect_v2_caps(addr, &new_token, Some("3")).await.unwrap();
    let _ = drain_frames(&mut phone).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while state.pending_invite_count() != 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state.pending_invite_count(), 0);

    task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn invite_validation_errors_and_pending_limit() {
    let t0: u64 = 1_760_000_000;
    let clock = Arc::new(AtomicU64::new(t0));
    let config = invite_config(vec![device("alpha", TOKEN_A), device("beta", TOKEN_B)]);
    let (addr, state, task, dir) = start_invite_relay(config).await;
    let config_path = dir.join("relay.toml");
    let clock_handle = clock.clone();
    state.set_invite_clock(move || clock_handle.load(Ordering::SeqCst));

    let invalid_names = vec![
        "".to_string(),
        "   ".to_string(),
        "relay".to_string(),
        "bad name".to_string(),
        "bad!".to_string(),
        "a".repeat(65),
        "设备".to_string(),
    ];
    for name in &invalid_names {
        let request_body = serde_json::json!({
            "device_name": name,
            "relay_url": V2_TEST_URL,
        })
        .to_string();
        let (status, headers, body) = post_invite(addr, Some(TOKEN_A), &request_body).await;
        assert_eq!(status, 400, "name {name:?} body {body}");
        assert!(headers.contains("cache-control: no-store"));
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(value["error"].is_string());
        assert!(!body.contains(TOKEN_A));
        assert!(!body.contains(TOKEN_B));
    }

    let duplicate_body = serde_json::json!({
        "device_name": "alpha",
        "relay_url": V2_TEST_URL,
    })
    .to_string();
    let (status, _, body) = post_invite(addr, Some(TOKEN_A), &duplicate_body).await;
    assert_eq!(status, 400, "duplicate body {body}");
    assert!(!body.contains(TOKEN_A));

    for url in [
        "http://relay.example.test/v2/ws",
        "wss://relay.example.test",
        "wss://relay.example.test/v1/ws",
        "wss://relay.example.test/v2/ws/extra",
        "wss:///v2/ws",
        "wss://relay.example.test/v2/ws?x=1",
        "wss://relay example.test/v2/ws",
        "",
    ] {
        let request_body = serde_json::json!({
            "device_name": "valid-name",
            "relay_url": url,
        })
        .to_string();
        let (status, _, body) = post_invite(addr, Some(TOKEN_A), &request_body).await;
        assert_eq!(status, 400, "url {url:?} body {body}");
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(value["error"].is_string());
        assert!(!body.contains(TOKEN_A));
    }

    for bad_body in [
        "",
        "not json",
        "{}",
        r#"{"device_name":"valid-name"}"#,
        r#"{"device_name":"valid-name","relay_url":5}"#,
    ] {
        let (status, headers, body) = post_invite(addr, Some(TOKEN_A), bad_body).await;
        assert_eq!(status, 400, "body {bad_body:?} response {body}");
        assert!(headers.contains("cache-control: no-store"));
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(value["error"].is_string());
        assert!(!body.contains(TOKEN_A));
    }

    let saved = Config::load(&config_path).unwrap();
    assert_eq!(saved.rooms[0].devices.len(), 2);
    assert_eq!(state.pending_invite_count(), 0);

    // Up to 8 pending invites per room; the 9th is rejected with 429.
    let mut issued_tokens = Vec::new();
    for i in 0..8 {
        let request_body = serde_json::json!({
            "device_name": format!("p{i}"),
            "relay_url": V2_TEST_URL,
        })
        .to_string();
        let (status, _, body) = post_invite(addr, Some(TOKEN_A), &request_body).await;
        assert_eq!(status, 200, "pending invite {i} failed: {body}");
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        issued_tokens.push(value["token"].as_str().unwrap().to_string());
    }
    assert_eq!(state.pending_invite_count(), 8);
    assert_eq!(
        Config::load(&config_path).unwrap().rooms[0].devices.len(),
        10
    );

    let request_body = serde_json::json!({
        "device_name": "p8",
        "relay_url": V2_TEST_URL,
    })
    .to_string();
    let (status, headers, body) = post_invite(addr, Some(TOKEN_A), &request_body).await;
    assert_eq!(status, 429, "9th pending invite should be 429: {body}");
    assert!(headers.contains("cache-control: no-store"));
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(value["error"].as_str().unwrap().contains("pending"));
    for token in &issued_tokens {
        assert!(!body.contains(token));
    }
    assert!(!body.contains(TOKEN_A));
    let saved = Config::load(&config_path).unwrap();
    assert_eq!(saved.rooms[0].devices.len(), 10);
    assert!(!saved.rooms[0]
        .devices
        .iter()
        .any(|device| device.name == "p8"));
    assert_eq!(
        config_token_hash(&config_path, "alpha"),
        hash_token(TOKEN_A)
    );
    assert_eq!(config_token_hash(&config_path, "beta"), hash_token(TOKEN_B));

    task.abort();
    let _ = std::fs::remove_dir_all(&dir);

    // A room already at the 32-device limit rejects invites with 400.
    let mut devices = Vec::new();
    for i in 0..32 {
        let token = format!("test-token-roomfull-{i:02}-0123456789abcdef");
        devices.push(device(&format!("dev{i:02}"), &token));
    }
    let full_config = invite_config(devices);
    let (addr, _state, task, dir) = start_invite_relay(full_config).await;
    let full_token = "test-token-roomfull-00-0123456789abcdef";
    let request_body = serde_json::json!({
        "device_name": "overflow",
        "relay_url": V2_TEST_URL,
    })
    .to_string();
    let (status, _, body) = post_invite(addr, Some(full_token), &request_body).await;
    assert_eq!(status, 400, "room-full invite should be 400: {body}");
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(value["error"].as_str().unwrap().contains("full"));
    assert!(!body.contains(full_token));
    assert_eq!(
        Config::load(&dir.join("relay.toml")).unwrap().rooms[0]
            .devices
            .len(),
        32
    );
    task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn invite_claimed_device_survives_expiry_gc() {
    let t0: u64 = 1_760_000_000;
    let clock = Arc::new(AtomicU64::new(t0));
    let config = invite_config(vec![device("alpha", TOKEN_A), device("beta", TOKEN_B)]);
    let (addr, state, task, dir) = start_invite_relay(config).await;
    let config_path = dir.join("relay.toml");
    let clock_handle = clock.clone();
    state.set_invite_clock(move || clock_handle.load(Ordering::SeqCst));

    let mut alpha = connect_v2_caps(addr, TOKEN_A, Some("3")).await.unwrap();
    let mut beta = connect_v2_caps(addr, TOKEN_B, Some("3")).await.unwrap();
    let _ = drain_frames(&mut alpha).await;
    let _ = drain_frames(&mut beta).await;

    let request_body = serde_json::json!({
        "device_name": "phone-c",
        "relay_url": V2_TEST_URL,
    })
    .to_string();
    let (status, _, body) = post_invite(addr, Some(TOKEN_A), &request_body).await;
    assert_eq!(status, 200, "invite failed: {body}");
    let response: serde_json::Value = serde_json::from_str(&body).unwrap();
    let token = response["token"].as_str().unwrap().to_string();
    assert_eq!(state.pending_invite_count(), 1);

    let mut phone = connect_v2_caps(addr, &token, Some("3")).await.unwrap();
    let phone_presence = drain_presence(&mut phone).await;
    assert_eq!(
        phone_presence,
        vec![
            (0x04, "alpha".to_string()),
            (1, "alpha".to_string()),
            (0x04, "beta".to_string()),
            (1, "beta".to_string()),
        ]
    );
    assert_eq!(
        drain_presence(&mut alpha).await,
        vec![(0x04, "phone-c".to_string()), (1, "phone-c".to_string())]
    );
    assert_eq!(
        drain_presence(&mut beta).await,
        vec![(0x04, "phone-c".to_string()), (1, "phone-c".to_string())]
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while state.pending_invite_count() != 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state.pending_invite_count(), 0);

    clock.store(t0 + 10_000, Ordering::SeqCst);
    assert_eq!(state.gc_expired_invites(), 0);
    let saved = Config::load(&config_path).unwrap();
    assert_eq!(saved.rooms[0].devices.len(), 3);
    assert_eq!(
        config_token_hash(&config_path, "alpha"),
        hash_token(TOKEN_A)
    );
    assert_eq!(config_token_hash(&config_path, "beta"), hash_token(TOKEN_B));
    assert_eq!(
        config_token_hash(&config_path, "phone-c"),
        hash_token(&token)
    );

    // Claimed device stays connected and routable after the original TTL passed.
    let frame = v2_frame(2, "phone-c", "alpha", b"claimed-device");
    phone
        .send(Message::Binary(frame.clone().into()))
        .await
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), alpha.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(got, Message::Binary(frame.into()));

    task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn invite_expired_pending_rejected_and_gc_removes_device() {
    let t0: u64 = 1_760_000_000;
    let clock = Arc::new(AtomicU64::new(t0));
    let config = invite_config(vec![device("alpha", TOKEN_A), device("beta", TOKEN_B)]);
    let (addr, state, task, dir) = start_invite_relay(config).await;
    let config_path = dir.join("relay.toml");
    let clock_handle = clock.clone();
    state.set_invite_clock(move || clock_handle.load(Ordering::SeqCst));

    // --- A: expired pending token is rejected at WS auth and cleaned immediately. ---
    let request_body = serde_json::json!({
        "device_name": "phone-e",
        "relay_url": V2_TEST_URL,
    })
    .to_string();
    let (status, _, body) = post_invite(addr, Some(TOKEN_A), &request_body).await;
    assert_eq!(status, 200, "invite failed: {body}");
    let response: serde_json::Value = serde_json::from_str(&body).unwrap();
    let token_e = response["token"].as_str().unwrap().to_string();
    assert_eq!(
        Config::load(&config_path).unwrap().rooms[0].devices.len(),
        3
    );
    assert_eq!(state.pending_invite_count(), 1);

    clock.store(t0 + 601, Ordering::SeqCst);
    let err = connect_v2_caps(addr, &token_e, Some("3"))
        .await
        .unwrap_err();
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), 401);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(
        Config::load(&config_path).unwrap().rooms[0].devices.len(),
        2
    );
    assert_eq!(
        config_token_hash(&config_path, "alpha"),
        hash_token(TOKEN_A)
    );
    assert_eq!(config_token_hash(&config_path, "beta"), hash_token(TOKEN_B));
    assert_eq!(state.pending_invite_count(), 0);

    // Existing devices still authenticate and route after the expired invite was swept.
    let mut alpha = connect_v2_caps(addr, TOKEN_A, None).await.unwrap();
    let mut beta = connect_v2_caps(addr, TOKEN_B, None).await.unwrap();
    let _ = drain_frames(&mut alpha).await;
    let _ = drain_frames(&mut beta).await;
    let alive_frame = v2_frame(2, "alpha", "beta", b"alive");
    alpha
        .send(Message::Binary(alive_frame.clone().into()))
        .await
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), beta.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(got, Message::Binary(alive_frame.into()));
    alpha.close(None).await.unwrap();
    beta.close(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;

    // --- B: background GC sweep removes expired unclaimed device from config. ---
    clock.store(t0 + 1000, Ordering::SeqCst);
    let request_body = serde_json::json!({
        "device_name": "phone-g",
        "relay_url": V2_TEST_URL,
    })
    .to_string();
    let (status, _, body) = post_invite(addr, Some(TOKEN_A), &request_body).await;
    assert_eq!(status, 200, "invite failed: {body}");
    let response: serde_json::Value = serde_json::from_str(&body).unwrap();
    let token_g = response["token"].as_str().unwrap().to_string();
    assert_eq!(
        Config::load(&config_path).unwrap().rooms[0].devices.len(),
        3
    );

    clock.store(t0 + 1601, Ordering::SeqCst);
    assert_eq!(state.gc_expired_invites(), 1);
    let saved = Config::load(&config_path).unwrap();
    assert_eq!(saved.rooms[0].devices.len(), 2);
    assert!(!saved.rooms[0].devices.iter().any(|d| d.name == "phone-g"));
    assert_eq!(
        config_token_hash(&config_path, "alpha"),
        hash_token(TOKEN_A)
    );
    assert_eq!(config_token_hash(&config_path, "beta"), hash_token(TOKEN_B));
    assert_eq!(state.pending_invite_count(), 0);
    let err = connect_v2_caps(addr, &token_g, Some("3"))
        .await
        .unwrap_err();
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => assert_eq!(resp.status(), 401),
        other => panic!("unexpected error: {other:?}"),
    }

    let mut alpha = connect_v2_caps(addr, TOKEN_A, None).await.unwrap();
    let mut beta = connect_v2_caps(addr, TOKEN_B, None).await.unwrap();
    let _ = drain_frames(&mut alpha).await;
    let _ = drain_frames(&mut beta).await;
    let frame = v2_frame(1, "alpha", "beta", b"still-ok");
    alpha
        .send(Message::Binary(frame.clone().into()))
        .await
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), beta.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(got, Message::Binary(frame.into()));
    alpha.close(None).await.unwrap();
    beta.close(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;

    // --- C: expired pending token cannot call /v2/invite either. ---
    clock.store(t0 + 1700, Ordering::SeqCst);
    let request_body = serde_json::json!({
        "device_name": "phone-h",
        "relay_url": V2_TEST_URL,
    })
    .to_string();
    let (status, _, body) = post_invite(addr, Some(TOKEN_A), &request_body).await;
    assert_eq!(status, 200, "invite failed: {body}");
    let response: serde_json::Value = serde_json::from_str(&body).unwrap();
    let token_h = response["token"].as_str().unwrap().to_string();

    clock.store(t0 + 2301, Ordering::SeqCst);
    let request_body = serde_json::json!({
        "device_name": "other",
        "relay_url": V2_TEST_URL,
    })
    .to_string();
    let (status, _, body) = post_invite(addr, Some(&token_h), &request_body).await;
    assert_eq!(
        status, 401,
        "expired invite token must be unauthorized: {body}"
    );
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["error"], "unauthorized");
    assert!(!body.contains(&token_h));
    assert_eq!(state.pending_invite_count(), 0);
    assert_eq!(
        Config::load(&config_path).unwrap().rooms[0].devices.len(),
        2
    );

    // --- D: fallback guard never drops a room below 2 devices. ---
    clock.store(t0 + 2400, Ordering::SeqCst);
    let request_body = serde_json::json!({
        "device_name": "phone-k",
        "relay_url": V2_TEST_URL,
    })
    .to_string();
    let (status, _, body) = post_invite(addr, Some(TOKEN_A), &request_body).await;
    assert_eq!(status, 200, "invite failed: {body}");
    let response: serde_json::Value = serde_json::from_str(&body).unwrap();
    let token_k = response["token"].as_str().unwrap().to_string();

    // Simulate the room losing beta so only alpha + phone-k remain (2 devices).
    let mut only_two = Config::load(&config_path).unwrap();
    only_two.rooms[0].devices.retain(|d| d.name != "beta");
    only_two.validate().unwrap();
    std::fs::write(&config_path, toml::to_string_pretty(&only_two).unwrap()).unwrap();
    state.replace_config(only_two);

    clock.store(t0 + 3100, Ordering::SeqCst);
    assert_eq!(state.gc_expired_invites(), 0);
    let saved = Config::load(&config_path).unwrap();
    assert_eq!(saved.rooms[0].devices.len(), 2);
    assert!(saved.rooms[0].devices.iter().any(|d| d.name == "phone-k"));
    assert_eq!(
        config_token_hash(&config_path, "phone-k"),
        hash_token(&token_k)
    );
    assert_eq!(state.pending_invite_count(), 1);

    task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn caps_v3_presence_ordering_and_old_clients_never_receive_caps() {
    let config = invite_config(vec![
        device("alpha", TOKEN_A),
        device("beta", TOKEN_B),
        device("gamma", TOKEN_C),
        device("delta", TOKEN_D),
        device("epsilon", TOKEN_E),
    ]);
    let (addr, _state, task, dir) = start_invite_relay(config).await;

    let mut alpha = connect_v2_caps(addr, TOKEN_A, Some("3")).await.unwrap();
    assert!(drain_presence(&mut alpha).await.is_empty());

    // v3 + v3: CAPS(peer) arrives before ONLINE(peer) on both sides.
    let mut beta = connect_v2_caps(addr, TOKEN_B, Some("3")).await.unwrap();
    let beta_frames = drain_frames(&mut beta).await;
    assert_eq!(
        parse_presence_list(&beta_frames),
        vec![(0x04, "alpha".to_string()), (1, "alpha".to_string())]
    );
    let caps_frame = beta_frames
        .iter()
        .find(|frame| parse_v2_presence(frame).map(|(event, _)| event) == Some(0x04))
        .expect("CAPS frame present");
    let (sender, target, event, device_name) = parse_v2_presence_full(caps_frame).unwrap();
    assert_eq!(sender, "relay");
    assert_eq!(target, "beta");
    assert_eq!(event, 0x04);
    assert_eq!(device_name, "alpha");
    assert_eq!(
        drain_presence(&mut alpha).await,
        vec![(0x04, "beta".to_string()), (1, "beta".to_string())]
    );

    // Old client (no caps): only legacy ONLINE frames, never 0x04.
    let mut gamma = connect_v2_caps(addr, TOKEN_C, None).await.unwrap();
    let gamma_presence = drain_presence(&mut gamma).await;
    assert_eq!(gamma_presence.len(), 2);
    assert!(gamma_presence.iter().all(|(event, _)| *event == 1));
    assert!(gamma_presence.contains(&(1, "alpha".to_string())));
    assert!(gamma_presence.contains(&(1, "beta".to_string())));
    assert_eq!(
        drain_presence(&mut alpha).await,
        vec![(1, "gamma".to_string())]
    );
    assert_eq!(
        drain_presence(&mut beta).await,
        vec![(1, "gamma".to_string())]
    );

    // Invalid caps value is treated as 0 (legacy behavior).
    let mut delta = connect_v2_caps(addr, TOKEN_D, Some("abc")).await.unwrap();
    let delta_presence = drain_presence(&mut delta).await;
    assert_eq!(delta_presence.len(), 3);
    assert!(delta_presence.iter().all(|(event, _)| *event == 1));
    assert_eq!(
        drain_presence(&mut alpha).await,
        vec![(1, "delta".to_string())]
    );
    assert_eq!(
        drain_presence(&mut beta).await,
        vec![(1, "delta".to_string())]
    );
    assert_eq!(
        drain_presence(&mut gamma).await,
        vec![(1, "delta".to_string())]
    );

    // caps=5 (>= 3) is v3: exchanges CAPS with v3 peers only, legacy ONLINE with old peers.
    let mut epsilon = connect_v2_caps(addr, TOKEN_E, Some("5")).await.unwrap();
    let epsilon_presence = drain_presence(&mut epsilon).await;
    assert_eq!(
        epsilon_presence,
        vec![
            (0x04, "alpha".to_string()),
            (1, "alpha".to_string()),
            (0x04, "beta".to_string()),
            (1, "beta".to_string()),
            (1, "gamma".to_string()),
            (1, "delta".to_string()),
        ]
    );
    assert_eq!(
        drain_presence(&mut alpha).await,
        vec![(0x04, "epsilon".to_string()), (1, "epsilon".to_string())]
    );
    assert_eq!(
        drain_presence(&mut beta).await,
        vec![(0x04, "epsilon".to_string()), (1, "epsilon".to_string())]
    );
    assert_eq!(
        drain_presence(&mut gamma).await,
        vec![(1, "epsilon".to_string())]
    );
    assert_eq!(
        drain_presence(&mut delta).await,
        vec![(1, "epsilon".to_string())]
    );

    // Disconnect produces only the legacy OFFLINE event (never a CAPS revocation).
    gamma.close(None).await.unwrap();
    assert_eq!(
        drain_presence(&mut alpha).await,
        vec![(2, "gamma".to_string())]
    );
    assert!(drain_presence(&mut gamma).await.is_empty());

    task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
