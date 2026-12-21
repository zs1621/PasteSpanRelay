# PasteSpan Relay Protocol (v1 and v2)

This document describes the relay-facing transport. It is transport-only: the relay never
interprets, decrypts, logs, or stores application payloads.

## Endpoint

```
GET /v1/ws?room=<room_id>
Authorization: Bearer <device_access_token>
Upgrade: websocket
```

- `room_id` is a generated 256-bit value encoded as 43 base64url characters. It must match a
  configured room.
- Each device in a room has its own random 256-bit access token. The relay configuration stores
  only `token_sha256` (lowercase hex). Tokens are compared in constant time against the computed
  digest.
- An unknown room, malformed token, or wrong token receives `401 Unauthorized` before upgrade.
- Rooms may configure 2–32 devices (validated by `relay.toml`). The v1 endpoint (`/v1/ws`) is the
  legacy raw forwarding protocol and only accepts rooms with exactly two devices; the v2 endpoint
  (`/v2/ws`) supports routed multi-device rooms. A room cannot mix v1 and v2 clients.
- A second connection for the same device is closed with WebSocket close code `4009`; a room
  exceeding the 32-device limit closes with `4003`.
- No offline storage exists. Binary frames addressed to an offline device (v2) or received while
  the peer is disconnected (v1) are dropped.
- Reload the configuration with `SIGHUP` (or restart the process) after editing `relay.toml`
  to revoke/replace a device token. Removing/rotating a device digest or room rejects new logins
  with HTTP 401 **and** actively closes active connections whose credential was removed with
  close code `4001`. The peer connection stays online and can be rejoined by the newly
  provisioned credential.

## Frames — v1 (legacy 2-device rooms)

Only WebSocket **binary** frames are accepted. Text frames cause immediate close with code
`1003`.

- `max_frame_bytes` (default 64 KiB): a larger binary frame closes the sender with `1009` and is
  not forwarded.
- Token-bucket rate limit (`max_messages_per_second`, `rate_burst`): exceeding it closes the
  sender with `1008`.
- Server heartbeat: a WebSocket Ping is sent every `heartbeat_interval_secs`; any binary frame,
  Ping, or Pong refreshes liveness. A connection silent for `heartbeat_timeout_secs` is closed
  with `1001` and its room slot is released.
- A valid binary frame from one device is forwarded unchanged to the other currently connected
  device in the same room. There is no acknowledgement, transformation, append, replay, or
  persistence.
- Per-connection outbound queue capacity is `max_outbound_queue`. If it overflows, the sender's
  connection is closed with `1013` rather than growing memory without bound.

Close codes used by the relay:

| Code | Meaning |
| --- | --- |
| `1001` | Heartbeat timeout / going away |
| `1003` | Non-binary frame received |
| `4001` | Credential removed/rotated by configuration reload |
| `1008` | Rate limit exceeded / malformed or spoofed v2 frame |
| `1009` | Frame larger than `max_frame_bytes` |
| `1013` | Peer queue overflow / try again |
| `4003` | Room at maximum configured devices |
| `4009` | Same device is already connected |

## Frames — v2 (routed multi-device rooms)

Connect to `/v2/ws?room=<room_id>` with `Authorization: Bearer <device_token>` as above. A room
may have 2–32 configured devices. Each binary frame sent by a client is:

```
magic    4 bytes   "PSV2"
version  1 byte    0x02
kind     1 byte    1 = Noise handshake, 2 = Noise transport payload
sender   u16 BE length (1..64) + UTF-8 device name
target   u16 BE length (1..64) + UTF-8 device name
payload  remaining bytes (1..max_frame_bytes minus header)
```

- The relay validates `magic/version/kind`, requires `sender` to equal the authenticated device
  name, requires `target` to be a different configured device in the same room, and forwards the
  frame unchanged only to the active connection for `target`.
- Frames for an offline target are dropped (still no offline storage or replay). Queue overflow
  closes the sender with `1013`; malformed/spoofed frames close the sender with `1008`.
- `kind = 3` is reserved for relay-generated presence control frames `sender = "relay"`:
  payload is one byte (`1` = online, `2` = offline) followed by the UTF-8 device name. When a v2
  device joins or leaves, the relay notifies the other active devices in the room and sends the
  new device the current online roster. Clients use presence to reset/re-handshake with a peer;
  presence frames are not forwarded from clients.
- The relay still never inspects or logs payloads; only routing metadata is parsed in memory.

## Pairing files

`gen-pair` without `--devices` generates the legacy v1 two-device room:

```toml
protocol_version = 1
relay_url = "wss://relay.example.com/v1/ws"
room_id = "..."
device_name = "device-a"
role = "initiator"   # responder for device-b
token = "..."
```

`gen-pair --devices mac,windows,android --ws-url wss://relay.example.com/v2/ws` generates a v2
room and one pairing file per device:

```toml
protocol_version = 2
relay_url = "wss://relay.example.com/v2/ws"
room_id = "..."
device_name = "mac"
token = "..."
devices = ["android", "mac", "windows"]   # complete roster, includes this device
```

The relay configuration stores one `token_sha256` per device; each pairing file contains only its
own plaintext token and the shared device roster.

The self-hosted admin UI can also present a pairing link/QR payload:

```text
pastespan://pair?data=<base64url-without-padding of the UTF-8 pairing TOML>
```

The `data` value is standard base64url (no padding), e.g. 253 bytes of TOML becomes 338 characters.
Clients that handle the link decode it to the same pairing TOML and validate it identically; the
link embeds a plaintext device token and must be treated as secret. Android registers a
`pastespan://pair` VIEW intent and also accepts the link pasted into its import dialog.

Noise roles are deterministic: for each pair
of devices, the lexicographically smaller ASCII device name is the Noise XX initiator and the
larger name is the responder. Every device performs a separate Noise XX handshake with every
other device (pairwise sessions), shows/pins each peer's fingerprint separately, and sends its
clipboard envelope encrypted separately to every trusted peer. Device names are restricted to
1–64 characters of `[A-Za-z0-9_.-]`; the name `relay` is reserved.

## Application payloads

Pairing files carry `protocol_version = 1` (legacy two-device) or `protocol_version = 2`
(routed multi-device); clients must reject unknown protocol versions. The encrypted envelope
inside binary frames is defined by the PasteSpan client, not this open relay.
Clients establish a Noise XX handshake with `Noise_XX_25519_ChaChaPoly_BLAKE2s` over the relayed
binary frames, make a human comparison of each peer's handshake digest, pin the peer's static
public key (DPAPI/Keychain/Android Keystore protected), and thereafter encrypt each clipboard
envelope with that peer's Noise transport keys. In v2 rooms, each peer pair has an independent
handshake/session and pin; a peer with a changed key is blocked individually without dropping
other peers' sessions. The relay cannot read clipboard content, message IDs, or handshake data.

## Health check

`GET /healthz` returns `200 OK` with JSON:

```json
{"status":"ok","service":"pastespan-relay","version":"0.2.0"}
```

It exposes no room, token, connection, or payload information.

## Logging

The relay logs only operational events such as listening address, configuration reload
accept/reject (path only), and process startup. It never logs request URLs/query strings,
Authorization headers, tokens, room ids, payloads, or close-reason data. Caddy access logging is
disabled in the supplied `Caddyfile`.
