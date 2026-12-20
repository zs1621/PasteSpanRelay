# ClipX Relay

A small, single-instance, zero-storage Rust relay for ClipX. It accepts authenticated WebSocket
connections, enforces two online devices per room, and transparently forwards **binary** frames
between those two devices. It contains no client code, no payload logging, and no private paths.

MIT licensed. See [`LICENSE`](LICENSE).

## Security and privacy properties

- **In-memory only:** rooms hold at most two active connection handles; there is no database, no
  offline queue, and no message replay. Restarting clears everything.
- **High-entropy rooms:** room IDs must be 32–128 `[A-Za-z0-9_-]` characters; `gen-pair`
  generates 256 bits as 43-character base64url.
- **Per-device revocable tokens:** each device has its own random 256-bit token. `relay.toml`
  stores only SHA-256 hex digests. Remove/rotate a digest and send `SIGHUP` (or restart) to revoke
  new connections for that device. Constant-time comparison is used.
- **Binary only:** text WebSocket frames close the connection (`1003`). Frames over
  `max_frame_bytes` (`1009`), rate-limit floods (`1008`), slow consumers (`1013`), duplicate
  device slots (`4009`), full rooms (`4003`), and stale heartbeats (`1001`) are rejected/closed.
- **No payload/token logging:** operational logs never include tokens, auth headers, room IDs,
  payloads, or connection URLs. The bundled Caddy config discards access logs.
- **End-to-end encryption is the client's job:** the relay treats every binary frame as opaque.
  The bundled protocol only requires clients to establish Noise XX over the relay; plaintext
  fallback is forbidden by the client.

The relay does not encrypt, decrypt, inspect, or store payloads; it only forwards opaque binary
frames between the two connected devices in a room. Use HTTPS/WSS in public deployments (Caddy
below); loopback `ws://` is permitted only for local development/tests.

## Quick start: generate a pairing and a relay config

Requirements: Rust 1.99.1 (or the Docker image). From this `relay/` directory:

```sh
cargo build --release
./target/release/clipx-relay gen-pair \
  --ws-url wss://relay.example.com/v1/ws \
  --out-dir ./pairing
```

This writes:

- `pairing/relay.toml` — relay config containing **token hashes only**;
- `pairing/device-a.toml` — pairing config for device A (`protocol_version = 1`, token,
  `role = "initiator"`);
- `pairing/device-b.toml` — pairing config for device B (`protocol_version = 1`, token,
  `role = "responder"`).

Keep the two device files private; copy one to each device. The command refuses to overwrite
existing files unless `--force` is passed.

### Multi-device rooms (v2 routed)

To put more than two devices in one room, pass `--devices` with 2–32 unique names and use the
`/v2/ws` endpoint:

```sh
./target/release/clipx-relay gen-pair \
  --ws-url wss://relay.example.com/v2/ws \
  --devices mac,windows,android \
  --out-dir ./pairing
```

This writes `relay.toml` plus `device-mac.toml`, `device-windows.toml`, and
`device-android.toml`. Each pairing file has `protocol_version = 2`, its own token, and the full
`devices` roster. Every device derives its Noise XX role per peer by comparing device names
(smaller name initiates), runs an independent Noise XX session/pin per peer, and asks the user
to confirm each peer's fingerprint separately. The relay routes each encrypted frame only to
the addressed peer and sends small online/offline presence frames; it remains storage-free and
never reads payloads. Legacy v1 two-device rooms and `/v1/ws` continue to work unchanged.

Validate and run locally:

```sh
./target/release/clipx-relay check-config --config config/relay.example.toml
./target/release/clipx-relay serve --config pairing/relay.toml
curl -fsS http://127.0.0.1:8080/healthz
```

## Public deployment with HTTPS (Docker Compose + Caddy)

1. Point DNS for your hostname at the server; open inbound TCP 80/443 and UDP 443.
2. Copy a generated `relay.toml` to `config/relay.toml` (or edit the example placeholders with
   `gen-pair` output). Do not commit real configs or pairing files.
3. Create `.env` from `.env.example` and set `CLIPX_DOMAIN=relay.example.com`.
4. Run:

```sh
docker compose up -d --build
docker compose ps
curl -fsS https://relay.example.com/healthz
```

Caddy obtains and renews TLS certificates automatically. The relay container is not published
directly; only Caddy exposes ports. The container runs as UID 10001 with a read-only root
filesystem and dropped capabilities.

### Revoking a device token

Edit `config/relay.toml`: remove the device's `token_sha256` / rotate it to a new digest (or
replace the room). Reload without downtime:

```sh
docker compose exec relay kill -HUP 1
# or: docker compose restart relay
```

New connections using the revoked token are rejected with HTTP 401, and active connections
using a removed/rotated digest are closed with WebSocket close code `4001`; the peer stays
online and can reconnect after receiving a new pairing file.

## Configuration reference

See [`config/relay.example.toml`](config/relay.example.toml).

| Field | Default | Meaning |
| --- | --- | --- |
| `listen` | `0.0.0.0:8080` | Bind address inside the container/host |
| `heartbeat_interval_secs` | `15` | Server Ping interval |
| `heartbeat_timeout_secs` | `45` | Idle timeout; must exceed the interval |
| `max_frame_bytes` | `65536` | Maximum accepted binary frame |
| `max_messages_per_second` | `40` | Sustained per-connection rate |
| `rate_burst` | `80` | Token-bucket burst |
| `max_outbound_queue` | `64` | Per-connection queued frames |
| `rooms[].id` | required | High-entropy room ID |
| `rooms[].devices` | 2–32 | Device name + `token_sha256` |

## CI/CD

`.github/workflows/deploy.yml` builds and tests the relay and deploys the static Linux binary over
SSH when the repository deployment secrets are configured. Production hostnames, network details,
deployment paths, and the local runbook are intentionally kept out of the repository in a local,
gitignored `CICD.md`; no secrets or pairing files are committed.

## Protocol and health checks

See [`docs/PROTOCOL.md`](docs/PROTOCOL.md) (v1 legacy and v2 routed multi-device framing, pairing files, presence and close codes).

- `GET /healthz` → `200` JSON `{"status":"ok","service":"clipx-relay","version":"0.1.0"}`.
- The Docker image and Compose service include a `curl` health check.

## Tests

```sh
cargo test --all-targets
```

Integration tests use a real in-process axum server and `tokio-tungstenite` clients covering:
health, bad credentials, binary forwarding in both directions, text rejection, duplicate device
and slot cleanup, no offline storage, oversized frames, rate limiting, heartbeat cleanup, config
generation, and token revocation after reload.

If `cargo` is unavailable locally, run `./scripts/validate.sh`; it reports that the Rust toolchain
is missing and exits non-zero rather than claiming validation passed. The included CI workflow
runs tests and a locked release build.


## Upgrade, rollback, and troubleshooting

Upgrade (single instance; brief reconnect while the relay container is replaced):

```sh
git pull  # or deploy the new release directory
docker compose build relay
docker compose up -d
curl -fsS https://relay.example.com/healthz
```

Rollback to the previous release directory/image tag, then:

```sh
docker compose up -d
curl -fsS https://relay.example.com/healthz
```

Config changes (including token revocation) do not require rebuilding the image:

```sh
docker compose exec relay kill -HUP 1
docker compose logs --tail=50 relay
```

Troubleshooting checklist:

- `docker compose ps` shows `relay` healthy and `caddy` running; check `docker compose logs caddy`
  for certificate/DNS errors (ports 80/443 must be reachable from the public internet).
- `curl -v https://relay.example.com/healthz` should return 200 JSON and a valid certificate.
- HTTP 401 on `/v1/ws` means the room id or per-device bearer token is wrong/revoked; verify the
  pairing file matches the current `relay.toml` hashes.
- WebSocket close `4003` means a third device attempted to join a two-device room; close `4009`
  means the same device credential connected twice; close `4001` means its token was revoked.
- `ws://` URLs are rejected by the client for non-loopback hosts; always use `wss://` behind
  Caddy. Logs intentionally omit room ids, tokens, and payloads, so correlate by time and error
  codes rather than URLs.
