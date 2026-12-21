#!/usr/bin/env bash
# Universal Linux cloud bootstrap for PasteSpan Relay 0.2.0.
# Works as EC2 User Data, Aliyun ECS User Data, or a plain SSH one-command install:
#   sudo PASTESPAN_DOMAIN=relay.example.com PASTESPAN_ADMIN_TOKEN="$(openssl rand -hex 32)" bash cloud-bootstrap.sh
# Optional env: PASTESPAN_RELAY_VERSION (default 0.2.0), PASTESPAN_RELEASE_BASE_URL.
set -euo pipefail

VERSION="${PASTESPAN_RELAY_VERSION:-0.2.0}"
DOMAIN="${PASTESPAN_DOMAIN:-}"
if [[ -z "$DOMAIN" ]]; then
  echo "ERROR: PASTESPAN_DOMAIN is required (for example relay.example.com)." >&2
  exit 2
fi
DOMAIN="${DOMAIN#https://}"
DOMAIN="${DOMAIN#http://}"
DOMAIN="${DOMAIN%%/*}"
if [[ ! "$DOMAIN" =~ ^[A-Za-z0-9.-]+$ ]]; then
  echo "ERROR: invalid PASTESPAN_DOMAIN: $DOMAIN" >&2
  exit 2
fi

if [[ "$(id -u)" != "0" ]]; then
  echo "ERROR: run cloud-bootstrap.sh as root (cloud-init does this automatically; use sudo via SSH)." >&2
  exit 1
fi

umask 077
mkdir -p /opt/pastespan-relay
token_file="/opt/pastespan-relay/admin-token"
TOKEN="${PASTESPAN_ADMIN_TOKEN:-}"
if [[ -z "$TOKEN" ]]; then
  if [[ -s "$token_file" ]]; then
    TOKEN="$(tr -d '\r\n' < "$token_file")"
  else
    if command -v openssl >/dev/null 2>&1; then
      TOKEN="$(openssl rand -hex 32)"
    else
      TOKEN="$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')"
    fi
  fi
fi
if [[ ${#TOKEN} -lt 16 ]]; then
  echo "ERROR: PASTESPAN_ADMIN_TOKEN must be at least 16 characters." >&2
  exit 2
fi
printf '%s\n' "$TOKEN" > "$token_file"
chmod 600 "$token_file"

case "$(uname -m)" in
  x86_64|amd64) ARCH="amd64" ;;
  aarch64|arm64) ARCH="arm64" ;;
  *) echo "ERROR: unsupported CPU architecture: $(uname -m)" >&2; exit 1 ;;
esac

install_docker() {
  if command -v docker >/dev/null 2>&1; then
    return
  fi
  echo "== Installing Docker =="
  if command -v apt-get >/dev/null 2>&1; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y ca-certificates curl
  elif command -v dnf >/dev/null 2>&1; then
    dnf install -y curl ca-certificates
  elif command -v yum >/dev/null 2>&1; then
    yum install -y curl ca-certificates
  else
    echo "ERROR: unsupported package manager; install Docker and Docker Compose v2 manually." >&2
    exit 1
  fi
  if command -v systemctl >/dev/null 2>&1; then
    # Official Docker convenience script supports Ubuntu/Debian/CentOS/RHEL/Amazon Linux.
    curl -fsSL https://get.docker.com -o /tmp/pastespan-get-docker.sh
    sh /tmp/pastespan-get-docker.sh
    rm -f /tmp/pastespan-get-docker.sh
  else
    echo "ERROR: systemd is required for automatic Docker setup." >&2
    exit 1
  fi
}

install_docker

if command -v systemctl >/dev/null 2>&1; then
  systemctl enable --now docker >/dev/null 2>&1 || systemctl enable --now docker
fi

if ! docker compose version >/dev/null 2>&1; then
  echo "== Installing Docker Compose plugin =="
  mkdir -p /usr/local/lib/docker/cli-plugins
  curl -fsSL "https://github.com/docker/compose/releases/latest/download/docker-compose-linux-${ARCH}" \
    -o /usr/local/lib/docker/cli-plugins/docker-compose
  chmod 755 /usr/local/lib/docker/cli-plugins/docker-compose
fi

base="${PASTESPAN_RELEASE_BASE_URL:-https://github.com/zs1621/PasteSpan/releases/download/relay-v${VERSION}}"
image_asset="pastespan-relay-${VERSION}-docker-linux-${ARCH}.tar.gz"
bundle_asset="pastespan-relay-${VERSION}-docker-deploy.tar.gz"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

echo "== Downloading PasteSpan Relay ${VERSION} (${ARCH}) =="
curl -fsSL --retry 3 "$base/$image_asset" -o "$work/$image_asset"
curl -fsSL --retry 3 "$base/$bundle_asset" -o "$work/$bundle_asset"
curl -fsSL --retry 3 "$base/SHA256SUMS.txt" -o "$work/SHA256SUMS.txt"
(
  cd "$work"
  awk -v a="$image_asset" -v b="$bundle_asset" '$2 == a || $2 == b { print }' SHA256SUMS.txt > selected.sums
  test "$(wc -l < selected.sums)" -eq 2
  sha256sum -c selected.sums
)

echo "== Loading relay image =="
docker load -i "$work/$image_asset" >/dev/null

echo "== Extracting deployment bundle =="
mkdir -p "$work/bundle" /opt/pastespan-relay/app
tar -xzf "$work/$bundle_asset" -C "$work/bundle"
bundle_root="$(find "$work/bundle" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
test -n "$bundle_root"
cp -a "$bundle_root/." /opt/pastespan-relay/app/

echo "== Starting PasteSpan Relay =="
cd /opt/pastespan-relay/app
PASTESPAN_ADMIN_TOKEN="$TOKEN" ./scripts/selfhost-up.sh "$DOMAIN" | tee /opt/pastespan-relay/install.log

cat > /opt/pastespan-relay/README.txt <<EOF
PasteSpan Relay ${VERSION} installed by cloud-bootstrap.sh
Admin URL: https://${DOMAIN}/admin
Admin token file: /opt/pastespan-relay/admin-token (mode 600)
Deployment directory: /opt/pastespan-relay/app
Install log: /opt/pastespan-relay/install.log

Next: point DNS for ${DOMAIN} to this server's public IP if not already done.
EOF
cat /opt/pastespan-relay/README.txt
