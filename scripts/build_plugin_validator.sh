#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
flags=$(node scripts/wasm_rustflags.mjs)
CARGO_ENCODED_RUSTFLAGS="$flags" wasm-pack build plugins/wasm-package --target web --out-dir "$(pwd)/clients/web/app/plugin-pkg" --out-name validator --profile "${WASM_PROFILE:-min-size}" --no-opt --features web
