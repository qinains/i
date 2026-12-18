#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
names=$(node -e 'const files=require("./viewer.json");
  if (!Array.isArray(files) || new Set(files).size!==files.length ||
      !["index.html","guest.mjs","connect-rooms.mjs"].every(f=>files.includes(f)) ||
      files.some(f=>typeof f!=="string" || /[\r\n]/.test(f))) process.exit(1);
  console.log(files.join("\n"))')
files=()
while IFS= read -r name; do
  [[ "$name" == index.html || "$name" =~ ^[a-z][a-z0-9-]*\.mjs$ ]] || exit 1
  [[ -f "$name" && ! -L "$name" && -s "$name" ]]
  [[ "$name" == index.html ]] || node --check "$name"
  files+=("$name")
done <<< "$names"
if [[ ${1:-} == --viewer ]]; then
  exec tar --format=ustar -czf - "${files[@]}"
fi
cargo build --release --locked --manifest-path relay/Cargo.toml --target-dir relay/target
relay/target/release/i-share-check .
tar -czf - viewer.json "${files[@]}" -C relay/target/release i-share-relay i-share-check
