#!/usr/bin/env bash
# Build the browser viewer into crates/office-web/dist (static files for GitHub Pages).
#
# Requires: rustup target add wasm32-unknown-unknown
#           cargo install wasm-bindgen-cli --version <wasm-bindgen version in Cargo.lock>
# Optional: CJK_FONT=/path/to/font.ttf to serve a Japanese fallback font.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
out="$here/dist"

cargo build --locked --release --target wasm32-unknown-unknown -p office-web --lib \
  --manifest-path "$root/Cargo.toml"
rm -rf "$out"
mkdir -p "$out"
wasm-bindgen --target web --no-typescript --out-dir "$out" \
  "$root/target/wasm32-unknown-unknown/release/office_web.wasm"
if command -v wasm-opt >/dev/null 2>&1; then
  wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int \
    -o "$out/office_web_bg.wasm" "$out/office_web_bg.wasm"
fi
cp "$here/web/index.html" "$out/index.html"
touch "$out/.nojekyll"
if [ -n "${CJK_FONT:-}" ] && [ -f "$CJK_FONT" ]; then
  mkdir -p "$out/fonts"
  cp "$CJK_FONT" "$out/fonts/cjk.ttf"
fi
echo "Built $out"
