#!/usr/bin/env bash
# Run as the unprivileged release owner. stdin contains the reviewed CI archive.
set -euo pipefail
umask 022
cd "${SHARE_ROOT:-/opt/i-share}"
exec 9>.deploy.lock
if [[ $(uname) == Linux ]]; then flock -n 9; fi
[[ -L web && -f web/relay.mjs ]] || { echo "Bootstrap web as a release symlink first" >&2; exit 1; }
previous=$(readlink web)
[[ "$previous" =~ ^releases/[A-Za-z0-9_-]+$ && ! -L "$previous" ]] || { echo "Invalid previous release" >&2; exit 1; }
base=${SHARE_BASE:-https://i.lninl.com/share/}
next=$(mktemp -d releases/build-XXXXXXXX)
chmod 755 "$next"
tar -xzf - --no-same-owner -C "$next"
for file in relay health guest history input labels projects render replay wire; do
  node --check "$next/$file.mjs"
done
test -s "$next/index.html"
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
