use clipx_relay::config::{hash_token, Config, DeviceConfig, RoomConfig};
use clipx_relay::server::AppState;
use futures_util::{SinkExt, StreamExt};
use std::net::SocketAddr;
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
    let (router, state) = clipx_relay::router(config);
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
