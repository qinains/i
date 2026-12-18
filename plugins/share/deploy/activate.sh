#!/usr/bin/env bash
# Run as the unprivileged release owner. stdin contains the reviewed CI archive.
set -euo pipefail
umask 022
cd "${SHARE_ROOT:-/opt/i-share}"
exec 9>.deploy.lock
if [[ $(uname) == Linux ]]; then
  flock -n 9 || { echo "Cannot acquire Share deployment lock" >&2; exit 1; }
fi
[[ -L web && -f web/relay.mjs ]] || { echo "Bootstrap web as a release symlink first" >&2; exit 1; }
previous=$(readlink web)
[[ "$previous" =~ ^releases/[A-Za-z0-9_-]+$ && ! -L "$previous" ]] || { echo "Invalid previous release" >&2; exit 1; }
base=${SHARE_BASE:-https://i.lninl.com/s/}
next=$(mktemp -d releases/build-XXXXXXXX)
trap 'rm -rf -- "$next"' EXIT
chmod 755 "$next"
tar -xzf - --no-same-owner -C "$next"
(
  cd "$next"
  test -s index.html
  test -s node_modules/ws/package.json
  names=$(node -e 'const files=require("./viewer.json");
    if (!Array.isArray(files) || !files.includes("index.html") || !files.includes("guest.mjs")) process.exit(1);
    console.log(files.join("\n"))')
  while IFS= read -r name; do
    [[ "$name" != index.html ]] || continue
    [[ "$name" =~ ^[a-z][a-z0-9-]*\.mjs$ ]]
    test -s "$name"
  done <<< "$names"
  test -s health.mjs
  test -s relay.mjs
  test -x i-share-relay
  test -s i-share-relay
  for file in *.mjs; do node --check "$file"; done
)
switch() {
  local link=".switch-${next##*/}-$2"
  ln -s "$1" "$link" || return 1
  node -e 'require("node:fs").renameSync(process.argv[1], "web")' "$link" || return 1
  sudo -n systemctl restart i-share-web.service
}
rollback() {
  trap - EXIT HUP TERM INT
  echo "Activation failed; restoring $previous" >&2
  switch "$previous" rollback || exit 2
  if [[ ! -f "$previous/health.mjs" ]]; then
    echo "Previous release has no health probe; verify manually" >&2
    exit 2
  fi
  node "$previous/health.mjs" "$base" || { echo "Rollback health check failed" >&2; exit 2; }
  echo "Rollback verified" >&2
  exit 1
}
trap 'exit 1' HUP TERM INT
trap rollback EXIT
switch "$next" activate
node "$next/health.mjs" "$base"
trap - EXIT
echo "Activated $next; previous: $previous"
