#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
node scripts/build_cordis.mjs
wasm-pack build --target web --out-dir clients/web/app/pkg --out-name i --profile "${WASM_PROFILE:-min-size}" --no-opt --no-default-features --features wasm "$@"
for bridge in clients/web/app/pkg/snippets/*/app/platform.js; do
    cp clients/web/app/sse.js "$(dirname "$bridge")/sse.js"
done
sh scripts/build_plugin_validator.sh
sh scripts/build_wasm_plugin.sh plugins/wasm-prompts clients/web/app/plugin-pkg
node scripts/build_pwa.mjs
