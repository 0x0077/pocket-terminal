#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
if ! command -v wasm-bindgen >/dev/null 2>&1; then
    echo 'Install the build tool first: cargo install wasm-bindgen-cli --version 0.2.130 --locked' >&2
    exit 1
fi
cargo build --release --target wasm32-unknown-unknown -p pocket-web
wasm-bindgen target/wasm32-unknown-unknown/release/pocket_web.wasm --target web --no-typescript --out-dir web/pkg --out-name pocket_web
cargo build --release -p pocket-terminal
echo 'Built: target/release/pocket-terminal'
