#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

echo "==> [1/5] cargo fmt --check"
cargo fmt --all -- --check

echo "==> [2/5] cargo clippy"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> [3/5] cargo test --workspace"
cargo test --workspace

echo "==> [4/5] cargo build --release"
cargo build --release --bin scheherazade

echo "==> [5/5] binary smoke test (index + query + MCP initialize/tools/list)"
BIN="$ROOT/target/release/scheherazade"
TMP_PROJ="$(mktemp -d)"
trap 'rm -rf "$TMP_PROJ"' EXIT
mkdir -p "$TMP_PROJ/src"
cat > "$TMP_PROJ/src/demo.rs" <<'RS'
pub fn greet(name: &str) -> String { format!("hello {name}") }
pub fn main() { let _ = greet("world"); }
RS
cat > "$TMP_PROJ/README.org" <<'ORG'
* Demo
Scheherazade smoke test document.
ORG

"$BIN" --project "$TMP_PROJ" index --json > /dev/null
"$BIN" --project "$TMP_PROJ" query status --json | grep -q '"symbols":'

MCP_OUT="$(printf '%s\n%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
  | "$BIN" --project "$TMP_PROJ" mcp)"

echo "$MCP_OUT" | grep -q '"scheherazade"'
echo "$MCP_OUT" | grep -q '"emacs_ediff_review"'
echo "$MCP_OUT" | grep -q '"mason_ensure"'

echo "==> Local CI PASSED."
