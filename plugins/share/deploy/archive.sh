#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
names=$(node -e 'console.log(require("./viewer.json").join("\n"))')
files=()
while IFS= read -r name; do
  [[ "$name" == index.html || "$name" =~ ^[a-z][a-z0-9-]*\.mjs$ ]] || exit 1
  files+=("$name")
done <<< "$names"
tar -czf - viewer.json "${files[@]}" relay.mjs node_modules/ws -C deploy health.mjs
