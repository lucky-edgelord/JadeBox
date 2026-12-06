#!/usr/bin/env bash
# Build the browser/CDN package into dist/.
# Requires: rustup target add wasm32-unknown-unknown; cargo install wasm-bindgen-cli --version 0.2.130
# Optional: wasm-opt (binaryen) on PATH shrinks the .wasm further.
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release --target wasm32-unknown-unknown
rm -rf dist && mkdir -p dist
wasm-bindgen --target web --out-dir dist --out-name jadebox_web target/wasm32-unknown-unknown/release/jadebox_web.wasm
if command -v wasm-opt >/dev/null; then
  wasm-opt -Os --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals \
    dist/jadebox_web_bg.wasm -o dist/jadebox_web_bg.wasm
fi
cp js/jadebox.js js/jadebox.d.ts dist/
rm -f dist/.gitignore
ls -la dist
