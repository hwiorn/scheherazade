#!/usr/bin/env bash
set -euo pipefail

REPO="${SCHEHERAZADE_REPO:-hwiorn/scheherazade}"
INSTALL_DIR="${SCHEHERAZADE_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${1:-latest}"

OS="$(uname -s)"
ARCH="$(uname -m)"

case "${OS}-${ARCH}" in
  Darwin-arm64|Darwin-aarch64) TARGET="aarch64-apple-darwin" ;;
  Darwin-x86_64)               TARGET="x86_64-apple-darwin" ;;
  Linux-x86_64)                TARGET="x86_64-unknown-linux-gnu" ;;
  *)
    echo "Unsupported platform: ${OS}-${ARCH}. Build from source with: cargo install --path crates/sch-cli" >&2
    exit 1
    ;;
esac

if [ "$VERSION" = "latest" ]; then
  TAG="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" | sed -n 's/.*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1)"
else
  TAG="$VERSION"
fi

if [ -z "$TAG" ]; then
  echo "Could not resolve release tag for ${REPO}." >&2
  exit 1
fi

ARCHIVE="scheherazade-${TAG}-${TARGET}.tar.gz"
URL="https://github.com/${REPO}/releases/download/${TAG}/${ARCHIVE}"
SUMS_URL="https://github.com/${REPO}/releases/download/${TAG}/SHA256SUMS.txt"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "Downloading ${URL}..."
curl -fsSL "$URL" -o "$TMP/$ARCHIVE"

if curl -fsSL "$SUMS_URL" -o "$TMP/SHA256SUMS.txt" 2>/dev/null; then
  EXPECTED="$(grep " ${ARCHIVE}\$" "$TMP/SHA256SUMS.txt" | awk '{print $1}')"
  if [ -n "$EXPECTED" ]; then
    if command -v shasum >/dev/null 2>&1; then
      ACTUAL="$(shasum -a 256 "$TMP/$ARCHIVE" | awk '{print $1}')"
    else
      ACTUAL="$(sha256sum "$TMP/$ARCHIVE" | awk '{print $1}')"
    fi
    if [ "$EXPECTED" != "$ACTUAL" ]; then
      echo "SHA-256 verification failed!" >&2
      exit 1
    fi
    echo "SHA-256 verified."
  fi
fi

tar -xzf "$TMP/$ARCHIVE" -C "$TMP"
mkdir -p "$INSTALL_DIR"
cp "$TMP/scheherazade-${TAG}-${TARGET}/scheherazade" "$INSTALL_DIR/scheherazade"
chmod +x "$INSTALL_DIR/scheherazade"

echo "Installed scheherazade ${TAG} to ${INSTALL_DIR}/scheherazade"
echo "Run ./scripts/install-mcp.sh to register MCP + AI skill."
