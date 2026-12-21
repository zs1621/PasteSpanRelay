#!/usr/bin/env bash
# Install a prebuilt Linux PasteSpan Relay binary as a systemd service.
# Run from an extracted binary release directory as root:
#   sudo ./install.sh
set -euo pipefail
root_dir=$(cd "$(dirname "$0")" && pwd)

if [[ "$(id -u)" != "0" ]]; then
  echo "ERROR: run this installer as root (sudo ./install.sh)." >&2
  exit 1
fi
if [[ ! -x "$root_dir/pastespan-relay" ]]; then
  echo "ERROR: pastespan-relay binary not found next to install.sh." >&2
  exit 1
fi
if ! command -v systemctl >/dev/null 2>&1; then
  echo "ERROR: systemd is required for this installer; otherwise run pastespan-relay serve manually." >&2
  exit 1
fi

if ! id -u pastespan >/dev/null 2>&1; then
  useradd --system --home-dir /nonexistent --shell /usr/sbin/nologin pastespan
fi

install -d -m 755 /opt/pastespan-relay
install -m 755 "$root_dir/pastespan-relay" /opt/pastespan-relay/pastespan-relay
install -d -m 700 -o pastespan -g pastespan /etc/pastespan-relay

if [[ ! -f /etc/pastespan-relay/relay.toml ]]; then
  install -m 600 -o pastespan -g pastespan "$root_dir/config/selfhost.toml" /etc/pastespan-relay/relay.toml
fi

generated_token=""
if [[ ! -f /etc/pastespan-relay/pastespan-relay.env ]]; then
  if command -v openssl >/dev/null 2>&1; then
    token=$(openssl rand -hex 32)
  else
    token=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
  fi
  umask 077
  printf 'PASTESPAN_ADMIN_TOKEN=%s\n' "$token" > /etc/pastespan-relay/pastespan-relay.env
  chmod 600 /etc/pastespan-relay/pastespan-relay.env
  generated_token="$token"
fi

install -m 644 "$root_dir/deploy/pastespan-relay.service" /etc/systemd/system/pastespan-relay.service
systemctl daemon-reload
systemctl enable --now pastespan-relay

ok=0
for _ in $(seq 1 30); do
  if /opt/pastespan-relay/pastespan-relay health --addr 127.0.0.1:8080 >/dev/null 2>&1; then
    ok=1
    break
  fi
  sleep 0.5
done
if [[ "$ok" != 1 ]]; then
  echo "ERROR: service did not become healthy; recent logs:" >&2
  journalctl -u pastespan-relay -n 60 --no-pager >&2 || true
  exit 1
fi

cat <<EOF
PasteSpan Relay installed.

Binary:      /opt/pastespan-relay/pastespan-relay
Config:      /etc/pastespan-relay/relay.toml
Env file:    /etc/pastespan-relay/pastespan-relay.env
Service:     pastespan-relay
Health:      http://127.0.0.1:8080/healthz
EOF
if [[ -n "$generated_token" ]]; then
  echo "Admin token: $generated_token"
  echo "(shown once; also stored in /etc/pastespan-relay/pastespan-relay.env)"
fi
cat <<'EOF'

Next steps:
1. Put Caddy (or another TLS reverse proxy) in front of 127.0.0.1:8080.
   A ready Caddyfile is in ./deploy/Caddyfile; set PASTESPAN_DOMAIN and run Caddy.
2. Open https://<your-domain>/admin, enter the admin token, create a room.
3. Download/scan each device's pairing configuration.
EOF
