# PasteSpan Relay

**English** | [简体中文](README.zh-CN.md)

A small, single-instance, zero-storage Rust relay for PasteSpan. It accepts authenticated WebSocket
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
./target/release/pastespan-relay gen-pair \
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
./target/release/pastespan-relay gen-pair \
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

Clients supporting protocol v3 append `&caps=3` to their v2 WebSocket URL. Only between
`caps >= 3` connections the relay adds the presence event `V2_PRESENCE_CAPS = 0x04`
(`kind=3`, `sender="relay"`, payload `[0x04] + <device_name>`, always queued before the matching
`ONLINE` event). Legacy clients omit `caps`, keep the 0.2.0 presence behavior, and never receive
`0x04`. The relay version is `0.3.0`.

Validate and run locally:

```sh
./target/release/pastespan-relay check-config --config config/relay.example.toml
./target/release/pastespan-relay serve --config pairing/relay.toml
curl -fsS http://127.0.0.1:8080/healthz
```

## Self-hosted Beta (one-command Docker Compose + Caddy)

The recommended self-hosted Beta path includes a browser admin UI at `/admin`:

```sh
cd relay
./scripts/selfhost-up.sh relay.example.com
```

Prerequisites: a host with Docker Compose v2, DNS for the hostname, and inbound TCP 80/443 +
UDP 443 open. The script writes a random admin token to `.env` (mode 600), builds and starts
relay + Caddy, waits for health, and prints the admin URL/token. Caddy obtains and renews TLS
certificates automatically; only Caddy exposes ports. The relay runs as UID 10001 with a
read-only root filesystem and dropped capabilities.

Open `https://relay.example.com/admin`, enter the admin token, create a room with device names
(for example `mac,windows,android`), and download each `device-<name>.toml` or scan/copy its
`pastespan://pair?data=...` QR/link. Plaintext device tokens are returned once and only SHA-256
digests are written to the bind-mounted volume `relay_config`; admin add/remove device and
regenerate pairing keep their 0.2.0 behavior in 0.3.0 (they rotate the room's tokens and
immediately invalidate old pairing files). Android scans the QR link directly; Windows/macOS
download the TOML into their data directory.

### Self-service device invite (`POST /v2/invite`, protocol v3)

New desktop clients (macOS/Windows) offer **Add device**: they call `POST /v2/invite` with their
own device token (`Authorization: Bearer <device token>`) and body
`{"device_name":"phone-ab12","relay_url":"wss://relay.example.com/v2/ws"}`. The relay adds only
the new device with a fresh random token, persists the config atomically (`0600`) without
rotating existing device tokens or closing existing connections, and returns once:
`{room_id, relay_url, device_name, devices, token, toml, expires_at}` with
`Cache-Control: no-store`. The response header `X-Content-Type-Options: nosniff` is always set.

- Unclaimed invites expire after 10 minutes (`expires_at = now + 600`); a per-room cap of 8
  pending invites returns `429`. Invalid name/duplicate/room full/invalid `relay_url` return
  `400`, missing/unknown token `401`; all errors are `{"error":"..."}` and never echo tokens.
- The new device claims the invite by completing `/v2/ws` registration with its new token; a
  background sweep (about every 10s) removes expired unclaimed devices from the config while
  keeping rooms at two or more devices. Pending records are in-memory only; after a restart an
  unclaimed device already written to the config remains until removed via `/admin` or replaced
  by inviting a new name.
- Existing clients are unaffected and never receive `0x04`, but older clients do not discover
  invited devices (upgrade room devices to a v3-capable build); an old relay ignores `caps` and
  returns 404 for `/v2/invite`. The client QR payload (`pastespan://invite?data=...`) embeds the
  pairing TOML, inviter key, one-time PSK and `expires_at`; the relay never sees the PSK.
  QR pairing verifies the inviter↔new-device pair automatically; other pairs use a 6-digit
  verification code between two v3 peers (legacy 16-hex code with old peers).
- Detailed endpoint/error/compatibility notes: [`docs/PROTOCOL.md`](docs/PROTOCOL.md) and
  [`docs/PAIRING.md`](docs/PAIRING.md).

Step-by-step guide, backup/troubleshooting, and limitations (currently in Chinese): [`docs/SELFHOST.md`](docs/SELFHOST.md).
Three-step client pairing guide and update-compatibility guarantees (currently in Chinese): [`docs/PAIRING.md`](docs/PAIRING.md).

### Cloud and Kubernetes one-command deployment

The deployment templates are language-neutral; the linked deployment guides are currently in Chinese.

- **AWS EC2 (CloudFormation)**: [`deploy/aws/README.md`](deploy/aws/README.md) and
  `deploy/aws/cloudformation-ec2.yaml` create an EC2 instance, security group, SSM role and run
  `deploy/cloud-bootstrap.sh` from User Data.
- **Aliyun ECS (ROS / SSH)**: [`deploy/aliyun/README.md`](deploy/aliyun/README.md) and
  `deploy/aliyun/ros-ecs.yaml` create an ECS instance with the same bootstrap flow; existing ECS
  hosts can run `deploy/cloud-bootstrap.sh` over SSH.
- **Kubernetes (Helm)**: [`deploy/k8s/README.md`](deploy/k8s/README.md) and
  `deploy/k8s/install.sh` deploy the single-replica relay from
  `ghcr.io/zs1621/pastespan-relay` with PVC persistence, Secret admin token and Ingress/TLS.
- **Any Linux VM**: `deploy/cloud-bootstrap.sh` supports Ubuntu/Debian/Amazon Linux/Alibaba Cloud
  Linux and downloads the checksum-verified release image and Compose bundle.

### CLI alternative and manual revocation

Without the admin UI, generate `relay.toml` + pairing files via `gen-pair`, mount your config
read-only, and reload with `SIGHUP` after editing/removing a device token hash:

```sh
docker compose exec relay kill -HUP 1
```

New connections using a revoked token get HTTP 401, and active connections using a removed or
rotated digest close with WebSocket code `4001`. The peer stays online. Real `relay.toml` configs
and pairing files are gitignored; never commit tokens. Note that the default Compose file now uses
the `relay_config` named volume and requires `PASTESPAN_ADMIN_TOKEN`; customize `compose.yaml` if
you prefer a read-only host bind mount.

## Configuration reference

See [`config/relay.example.toml`](config/relay.example.toml) for CLI-generated configs and
[`config/selfhost.toml`](config/selfhost.toml) for the initial empty-room self-hosted volume.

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

- `GET /healthz` → `200` JSON `{"status":"ok","service":"pastespan-relay","version":"0.3.0"}`.
- The Docker image and Compose service include a `curl` health check.

## Tests

```sh
cargo test --all-targets
```

Integration tests use a real in-process axum server and `tokio-tungstenite` clients covering:
health, bad credentials, binary forwarding in both directions, text rejection, duplicate device,
self-host admin auth/room creation/pairing issuance/token rotation/device removal/deletion,
`POST /v2/invite` auth/validation/pending cap/atomic persistence without admin enabled,
pending claim and expiry GC, `caps=3` presence (`0x04 CAPS` before `ONLINE`, legacy clients never
receiving `0x04`), and slot cleanup, no offline storage, oversized frames, rate limiting,
heartbeat cleanup, config generation, and token revocation after reload.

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
