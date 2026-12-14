#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${SCHEHERAZADE_BIN:-$(command -v scheherazade || echo "$HOME/.local/bin/scheherazade")}"
CLIENT="${1:-all}"

if [ ! -x "$BIN" ]; then
  if [ -x "$ROOT/target/release/scheherazade" ]; then
    mkdir -p "$HOME/.local/bin"
    cp "$ROOT/target/release/scheherazade" "$HOME/.local/bin/scheherazade"
    chmod +x "$HOME/.local/bin/scheherazade"
    BIN="$HOME/.local/bin/scheherazade"
  else
    echo "scheherazade binary not found. Build first with: make install-local" >&2
    exit 1
  fi
fi

install_skill() {
  local dest="$1"
  mkdir -p "$dest"
  cp "$ROOT/skills/scheherazade/SKILL.md" "$dest/SKILL.md"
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

echo "Done! For Emacs integration, add to your init.el:"
echo "  (add-to-list 'load-path \"$ROOT/elisp\")"
echo "  (require 'scheherazade)"
echo "  (scheherazade-setup-mason-path)"
