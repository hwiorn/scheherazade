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
  Linux-aarch64|Linux-arm64)   TARGET="aarch64-unknown-linux-gnu" ;;
  Linux-x86_64)                TARGET="x86_64-unknown-linux-gnu" ;;
  *)
    echo "Unsupported platform: ${OS}-${ARCH}. Build from source with: cargo install --path crates/sch-cli" >&2
    exit 1
    ;;
esac

ASSET="scheherazade-${TARGET}"
if [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
  BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
fi
URL="${BASE_URL}/${ASSET}"
SUMS_URL="${BASE_URL}/SHA256SUMS.txt"

mkdir -p "$INSTALL_DIR"
TMP="$(mktemp -d "$INSTALL_DIR/.scheherazade.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

echo "Downloading ${URL}..."
curl -fsSL "$URL" -o "$TMP/$ASSET"

if ! curl -fsSL "$SUMS_URL" -o "$TMP/SHA256SUMS.txt"; then
  echo "Cannot download SHA-256 checksums for $ASSET" >&2
  exit 1
fi
if ! expected="$(awk -v f="$ASSET" '
  { sub(/\r$/, ""); sub(/^\*/, "", $2) }
  $2 == f {
    if (++count != 1 || NF != 2 || length($1) != 64 || $1 !~ /^[a-fA-F0-9]+$/) exit 1
    print tolower($1)
  }
  END { if (count != 1) exit 1 }
' "$TMP/SHA256SUMS.txt")"; then
  echo "Missing or invalid SHA-256 for $ASSET" >&2
  exit 1
fi
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum < "$TMP/$ASSET" | awk '{print $1}')"
else
  actual="$(shasum -a 256 < "$TMP/$ASSET" | awk '{print $1}')"
fi
if [ "$expected" != "$actual" ]; then
  echo "SHA-256 mismatch for $ASSET" >&2
  exit 1
fi
chmod 755 "$TMP/$ASSET"
mv -f "$TMP/$ASSET" "$INSTALL_DIR/scheherazade"
echo "SHA-256 verified."

echo "Installed scheherazade (${VERSION}) to ${INSTALL_DIR}/scheherazade"
echo "Run ./scripts/install-mcp.sh (or pipe install-mcp.sh to bash) to register MCP + AI skill."
