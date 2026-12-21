#!/usr/bin/env bash
# Package PasteSpan Relay release artifacts:
#   dist/bin/      raw release binaries (Linux x86_64/aarch64 musl, macOS arm64/x86_64)
#   dist/images/   docker image archives for linux/amd64 and linux/arm64 (with --with-docker)
#   dist/bundles/  deployable tar.gz bundles + compose deployment bundle
#   dist/README.md + SHA256SUMS.txt
# Usage:
#   ./scripts/package-release.sh [--bin-dir DIR] [--with-docker]
# If --bin-dir is omitted, binaries are read from cargo target/ directories.
set -euo pipefail
cd "$(dirname "$0")/.."

BIN_DIR=""
WITH_DOCKER=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --bin-dir)
      [[ $# -ge 2 ]] || { echo "ERROR: --bin-dir requires a value" >&2; exit 2; }
      BIN_DIR="$2"; shift 2 ;;
    --with-docker)
      WITH_DOCKER=1; shift ;;
    *)
      echo "ERROR: unknown argument: $1" >&2; exit 2 ;;
  esac
done

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
if [[ -z "$VERSION" ]]; then
  echo "ERROR: could not determine package version from Cargo.toml" >&2
  exit 1
fi

if [[ -n "$BIN_DIR" ]]; then
  LINUX_X64="$BIN_DIR/pastespan-relay-linux-x86_64-musl"
  LINUX_ARM64="$BIN_DIR/pastespan-relay-linux-aarch64-musl"
  MACOS_ARM64="$BIN_DIR/pastespan-relay-macos-arm64"
  MACOS_X64="$BIN_DIR/pastespan-relay-macos-x86_64"
else
  LINUX_X64="target/x86_64-unknown-linux-musl/release/pastespan-relay"
  LINUX_ARM64="target/aarch64-unknown-linux-musl/release/pastespan-relay"
  MACOS_ARM64="target/release/pastespan-relay"
  MACOS_X64="target/x86_64-apple-darwin/release/pastespan-relay"
fi

for bin in "$LINUX_X64" "$LINUX_ARM64" "$MACOS_ARM64" "$MACOS_X64"; do
  if [[ ! -f "$bin" ]]; then
    echo "ERROR: missing release binary: $bin" >&2
    exit 1
  fi
done

render() {
  sed "s/@VERSION@/$VERSION/g" "$1"
}

hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1"
  else
    shasum -a 256 "$1"
  fi
}

DIST="dist"
rm -rf "$DIST"
mkdir -p "$DIST/images" "$DIST/bin" "$DIST/bundles"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

install -m 755 "$LINUX_X64" "$DIST/bin/pastespan-relay-$VERSION-linux-x86_64-musl"
install -m 755 "$LINUX_ARM64" "$DIST/bin/pastespan-relay-$VERSION-linux-aarch64-musl"
install -m 755 "$MACOS_ARM64" "$DIST/bin/pastespan-relay-$VERSION-macos-arm64"
install -m 755 "$MACOS_X64" "$DIST/bin/pastespan-relay-$VERSION-macos-x86_64"
(
  cd "$DIST/bin"
  for f in pastespan-relay-"$VERSION"-*; do hash_file "$f"; done > SHA256SUMS.txt
)

pack_binary() {
  local platform="$1"
  local dir="$stage/pastespan-relay-$VERSION-$platform"
  mkdir -p "$dir/config" "$dir/deploy" "$dir/docs"
  install -m 755 "$DIST/bin/pastespan-relay-$VERSION-$platform" "$dir/pastespan-relay"
  render deploy/BINARY_README.md > "$dir/README.md"
  install -m 644 LICENSE "$dir/LICENSE"
  install -m 644 config/selfhost.toml config/relay.example.toml "$dir/config/"
  install -m 644 deploy/pastespan-relay.service deploy/Caddyfile "$dir/deploy/"
  install -m 755 deploy/install-binary.sh "$dir/deploy/install-binary.sh"
  install -m 644 docs/SELFHOST.md docs/PAIRING.md docs/PROTOCOL.md "$dir/docs/"
  if [[ "$platform" == linux-* ]]; then
    install -m 755 deploy/install-binary.sh "$dir/install.sh"
  fi
  tar -czf "$DIST/bundles/pastespan-relay-$VERSION-$platform.tar.gz" -C "$stage" "pastespan-relay-$VERSION-$platform"
  rm -rf "$dir"
}

pack_binary linux-x86_64-musl
pack_binary linux-aarch64-musl
pack_binary macos-arm64
pack_binary macos-x86_64

docker_dir="$stage/pastespan-relay-$VERSION-docker-deploy"
mkdir -p "$docker_dir/config" "$docker_dir/scripts" "$docker_dir/docs"
render deploy/compose-image.yaml > "$docker_dir/compose.yaml"
install -m 644 Caddyfile "$docker_dir/Caddyfile"
install -m 644 .env.example "$docker_dir/.env.example"
install -m 644 config/selfhost.toml "$docker_dir/config/selfhost.toml"
install -m 755 scripts/selfhost-up.sh "$docker_dir/scripts/selfhost-up.sh"
install -m 644 docs/SELFHOST.md docs/PAIRING.md docs/PROTOCOL.md "$docker_dir/docs/"
render deploy/DOCKER_README.md > "$docker_dir/README.md"
install -m 644 LICENSE "$docker_dir/LICENSE"
tar -czf "$DIST/bundles/pastespan-relay-$VERSION-docker-deploy.tar.gz" -C "$stage" "pastespan-relay-$VERSION-docker-deploy"
rm -rf "$docker_dir"

if [[ "$WITH_DOCKER" == 1 ]]; then
  if ! command -v docker >/dev/null 2>&1 || ! docker buildx version >/dev/null 2>&1; then
    echo "ERROR: --with-docker requires docker and docker buildx" >&2
    exit 1
  fi
  ctx="$stage/image-context"
  mkdir -p "$ctx/bin" "$ctx/etc/pastespan"
  install -m 755 "$LINUX_X64" "$ctx/bin/pastespan-relay-amd64"
  install -m 755 "$LINUX_ARM64" "$ctx/bin/pastespan-relay-arm64"
  install -m 600 config/selfhost.toml "$ctx/etc/pastespan/relay.toml"
  chmod 700 "$ctx/etc/pastespan"
  install -m 644 Dockerfile.dist "$ctx/Dockerfile"
  for arch in amd64 arm64; do
    raw="$stage/pastespan-relay-$VERSION-docker-linux-$arch.tar"
    docker buildx build \
      --platform "linux/$arch" \
      --build-arg "VERSION=$VERSION" \
      --tag "pastespan-relay:$VERSION" \
      --provenance=false --sbom=false \
      --output "type=docker,dest=$raw" \
      "$ctx"
    gzip -9 -c "$raw" > "$DIST/images/pastespan-relay-$VERSION-docker-linux-$arch.tar.gz"
    rm -f "$raw"
  done
fi

render deploy/ARTIFACTS_README.md > "$DIST/README.md"
(
  cd "$DIST"
  find images bin bundles -type f | sort | while read -r f; do hash_file "$f"; done > SHA256SUMS.txt
)
# Flat, release-ready attachment directory (GitHub Release asset names cannot contain slashes).
mkdir -p "$DIST/release"
cp "$DIST/bin/pastespan-relay-$VERSION-"* "$DIST/bundles/"* "$DIST/release/"
if compgen -G "$DIST/images/*" >/dev/null; then
  cp "$DIST/images/"* "$DIST/release/"
fi
(
  cd "$DIST/release"
  for f in *; do hash_file "$f"; done > "$stage/release-sums.txt"
)
mv "$stage/release-sums.txt" "$DIST/release/SHA256SUMS.txt"

echo "Packaged PasteSpan Relay $VERSION artifacts in $PWD/$DIST"
find "$DIST" -maxdepth 3 -type f | sort
