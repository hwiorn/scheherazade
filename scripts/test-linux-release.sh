#!/usr/bin/env bash
# Run on the minimum Linux runtime, without a compiler, editor, or network.
set -euo pipefail

binary="${1:?expected a release binary}"
version="${2:?expected a version tag}"
test "$("$binary" --version)" = "scheherazade ${version#v}"

fixture="$(mktemp -d)"
trap 'rm -rf "$fixture"' EXIT
export HOME="$fixture"
echo 'pub fn release_smoke() {}' > "$fixture/lib.rs"
"$binary" --project "$fixture" index --json > "$fixture/result.json"
grep -Eq '"symbols":[[:space:]]*1([,}[:space:]]|$)' "$fixture/result.json"
echo "Verified Scheherazade $version on $(uname -m) with $(getconf GNU_LIBC_VERSION)"
