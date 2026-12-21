#!/usr/bin/env bash
# One-command self-hosted PasteSpan Relay bootstrap.
# Usage: ./scripts/selfhost-up.sh relay.example.com
# Or set PASTESPAN_DOMAIN and optional PASTESPAN_ADMIN_TOKEN in the environment.
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v docker >/dev/null 2>&1; then
  echo "ERROR: docker is required for the self-hosted Beta." >&2
  exit 2
fi
if ! docker compose version >/dev/null 2>&1; then
  echo "ERROR: Docker Compose v2 ('docker compose') is required." >&2
  exit 2
fi

file_domain=""
file_token=""
if [[ -f .env ]]; then
  file_domain=$(sed -n 's/^PASTESPAN_DOMAIN=//p' .env | tail -n 1 | tr -d "'\"" | tr -d '\r')
  file_token=$(sed -n 's/^PASTESPAN_ADMIN_TOKEN=//p' .env | tail -n 1 | tr -d "'\"" | tr -d '\r')
fi

domain="${1:-${PASTESPAN_DOMAIN:-$file_domain}}"
token="${PASTESPAN_ADMIN_TOKEN:-$file_token}"
if [[ -z "$domain" ]]; then
  echo "Usage: ./scripts/selfhost-up.sh <public-hostname>" >&2
  echo "Example: ./scripts/selfhost-up.sh relay.example.com" >&2
  exit 2
fi
domain="${domain#https://}"
domain="${domain#http://}"
domain="${domain%%/*}"
if [[ ! "$domain" =~ ^[A-Za-z0-9.-]+$ ]]; then
  echo "ERROR: invalid hostname: $domain" >&2
  exit 2
fi

if [[ -z "$token" ]]; then
  if command -v openssl >/dev/null 2>&1; then
    token=$(openssl rand -hex 32)
  else
    token=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
  fi
fi
# Strip accidental surrounding whitespace and reject guessably short values.
token="${token#"${token%%[![:space:]]*}"}"
token="${token%"${token##*[![:space:]]}"}"
if [[ ${#token} -lt 16 ]]; then
  echo "ERROR: PASTESPAN_ADMIN_TOKEN must be at least 16 characters." >&2
  exit 2
fi

umask 077
cat > .env <<EOF
PASTESPAN_DOMAIN=$domain
PASTESPAN_ADMIN_TOKEN=$token
EOF
chmod 600 .env

echo "== Building and starting PasteSpan Relay =="
up_args=(up -d)
if grep -Eq '^[[:space:]]*build:' compose.yaml; then
  up_args+=(--build)
fi
docker compose "${up_args[@]}"

echo "== Waiting for relay health =="
ok=0
for _ in $(seq 1 45); do
  if docker compose exec -T relay /usr/local/bin/pastespan-relay health --addr 127.0.0.1:8080 >/dev/null 2>&1; then
    ok=1
    break
  fi
  sleep 1
done
if [[ "$ok" != 1 ]]; then
  echo "ERROR: relay did not become healthy; recent logs:" >&2
  docker compose logs --tail=60 relay >&2 || true
  exit 1
fi

cat <<EOF
PasteSpan Relay is running.

Admin UI:    https://$domain/admin
Health:      https://$domain/healthz
Admin token: $token
(The domain and token are stored in .env with mode 600.)

Open the Admin UI, enter the token, create a room, and download/scan each device's pairing
configuration. Keep pairing files and tokens private; the admin UI shows them only once.
EOF
