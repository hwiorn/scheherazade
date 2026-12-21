#!/usr/bin/env bash
set -euo pipefail

SCRIPT_PATH="${BASH_SOURCE[0]:-}"
if [ -n "$SCRIPT_PATH" ] && [ -f "$SCRIPT_PATH" ]; then
  ROOT="$(cd "$(dirname "$SCRIPT_PATH")/.." && pwd)"
else
  ROOT=""
fi
BIN="${SCHEHERAZADE_BIN:-$(command -v scheherazade || echo "$HOME/.local/bin/scheherazade")}"
CLIENT="${1:-all}"

detect_target() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os:$arch" in
    Darwin:arm64|Darwin:aarch64) echo "aarch64-apple-darwin" ;;
    Darwin:x86_64)               echo "x86_64-apple-darwin" ;;
    Linux:aarch64|Linux:arm64)   echo "aarch64-unknown-linux-gnu" ;;
    Linux:x86_64)                echo "x86_64-unknown-linux-gnu" ;;
    *)
      echo "Unsupported platform for prebuilt binary: ${os}/${arch}" >&2
      return 1
      ;;
  esac
}

download_release_binary() {
  local target asset repo ver base_url tmp_bin tmp_sums expected actual
  target="$(detect_target)"
  asset="scheherazade-${target}"
  repo="${SCHEHERAZADE_GITHUB_REPO:-hwiorn/scheherazade}"
  ver="${SCHEHERAZADE_VERSION:-latest}"
  if [ "$ver" = "latest" ]; then
    base_url="https://github.com/${repo}/releases/latest/download"
  else
    base_url="https://github.com/${repo}/releases/download/${ver}"
  fi
  tmp_bin="$(mktemp)"
  tmp_sums="$(mktemp)"
  trap 'rm -f "$tmp_bin" "$tmp_sums"' RETURN
  echo "  [bin]   downloading ${base_url}/${asset}..."
  curl -fsSL "${base_url}/${asset}" -o "$tmp_bin"
  if curl -fsSL "${base_url}/SHA256SUMS.txt" -o "$tmp_sums" 2>/dev/null; then
    expected="$(awk -v f="$asset" '$2 == f { print $1 }' "$tmp_sums")"
    if [ -n "$expected" ]; then
      if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "$tmp_bin" | awk '{print $1}')"
      else
        actual="$(shasum -a 256 "$tmp_bin" | awk '{print $1}')"
      fi
      if [ "$expected" != "$actual" ]; then
        echo "  [error] SHA-256 mismatch for ${asset} (expected ${expected}, got ${actual})" >&2
        exit 1
      fi
    fi
  fi
  mkdir -p "$HOME/.local/bin"
  mv "$tmp_bin" "$HOME/.local/bin/scheherazade"
  chmod +x "$HOME/.local/bin/scheherazade"
  BIN="$HOME/.local/bin/scheherazade"
  echo "  [bin]   installed -> $BIN"
}

if [ ! -x "$BIN" ]; then
  if [ -n "$ROOT" ] && [ -x "$ROOT/target/release/scheherazade" ]; then
    mkdir -p "$HOME/.local/bin"
    cp "$ROOT/target/release/scheherazade" "$HOME/.local/bin/scheherazade"
    chmod +x "$HOME/.local/bin/scheherazade"
    BIN="$HOME/.local/bin/scheherazade"
  else
    download_release_binary
  fi
fi

install_skill() {
  local dest="$1"
  local repo="${SCHEHERAZADE_GITHUB_REPO:-hwiorn/scheherazade}"
  mkdir -p "$dest"
  if [ -n "$ROOT" ] && [ -f "$ROOT/skills/scheherazade/SKILL.md" ]; then
    cp "$ROOT/skills/scheherazade/SKILL.md" "$dest/SKILL.md"
  else
    curl -fsSL "https://raw.githubusercontent.com/${repo}/main/skills/scheherazade/SKILL.md" -o "$dest/SKILL.md"
  fi
  echo "  [skill] installed -> $dest/SKILL.md"
}

register_json_mcp() {
  local cfg="$1"
  mkdir -p "$(dirname "$cfg")"
  python3 - "$cfg" "$BIN" <<'PY'
import json, os, sys, tempfile
cfg_path, bin_path = sys.argv[1], sys.argv[2]
if os.path.exists(cfg_path):
    with open(cfg_path, "r", encoding="utf-8") as f:
        try:
            data = json.load(f)
        except Exception as e:
            print(f"  [error] refusing to overwrite malformed JSON in {cfg_path}: {e}", file=sys.stderr)
            sys.exit(1)
    if not isinstance(data, dict):
        print(f"  [error] expected JSON object in {cfg_path}", file=sys.stderr)
        sys.exit(1)
else:
    data = {}
servers = data.setdefault("mcpServers", {})
servers["scheherazade"] = {
    "command": bin_path,
    "args": ["mcp"]
}
fd, tmp_path = tempfile.mkstemp(dir=os.path.dirname(cfg_path), prefix=".sch-mcp-")
try:
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        json.dump(data, f, indent=2)
        f.write("\n")
    os.replace(tmp_path, cfg_path)
except Exception:
    os.unlink(tmp_path)
    raise
print(f"  [mcp]   registered -> {cfg_path}")
PY
}

register_codex_toml() {
  local cfg="$HOME/.codex/config.toml"
  mkdir -p "$(dirname "$cfg")"
  if [ -f "$cfg" ] && grep -q '\[mcp_servers\.scheherazade\]' "$cfg"; then
    echo "  [mcp]   already registered -> $cfg"
    return
  fi
  cat >> "$cfg" <<TOML

[mcp_servers.scheherazade]
command = "${BIN}"
args = ["mcp"]
TOML
  echo "  [mcp]   registered -> $cfg"
}

echo "Installing Scheherazade MCP & AI Skill (binary: $BIN, target: $CLIENT)..."

case "$CLIENT" in
  claude|all)
    register_json_mcp "$HOME/.claude.json"
    install_skill "$HOME/.claude/skills/scheherazade"
    ;;
esac

case "$CLIENT" in
  gemini|agy|all)
    register_json_mcp "$HOME/.gemini/settings.json"
    install_skill "$HOME/.gemini/skills/scheherazade"
    ;;
esac

case "$CLIENT" in
  cursor|all)
    register_json_mcp "$HOME/.cursor/mcp.json"
    ;;
esac

case "$CLIENT" in
  codex|all)
    register_codex_toml
    install_skill "$HOME/.codex/skills/scheherazade"
    ;;
esac

if [ -n "$ROOT" ]; then
  echo "Done! For Emacs integration, add to your init.el:"
  echo "  (add-to-list 'load-path \"$ROOT/elisp\")"
  echo "  (require 'scheherazade)"
  echo "  (scheherazade-setup-mason-path)"
else
  echo "Done! For Emacs integration, install hwiorn/scheherazade via elpaca (see README.md)."
fi
