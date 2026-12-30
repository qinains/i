#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
node scripts/build_cordis.mjs
flags=$(node scripts/wasm_rustflags.mjs)
CARGO_ENCODED_RUSTFLAGS="$flags" wasm-pack build --target web --out-dir clients/web/app/pkg --out-name i --profile "${WASM_PROFILE:-min-size}" --no-opt --no-default-features --features wasm "$@"
sh scripts/build_plugin_validator.sh
sh scripts/build_wasm_plugin.sh plugins/wasm-prompts clients/web/app/plugin-pkg
node scripts/build_pwa.mjs
