#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo build --locked --release --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir pkg "${CARGO_TARGET_DIR:-../target}/wasm32-unknown-unknown/release/pricelab_wasm.wasm"
