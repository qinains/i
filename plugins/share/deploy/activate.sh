#!/usr/bin/env bash
# Run as the unprivileged release owner. stdin contains the reviewed CI archive.
set -euo pipefail
umask 022
cd "${SHARE_ROOT:-/opt/i-share}"
exec 9>.deploy.lock
if [[ $(uname) == Linux ]]; then
  flock -n 9 || { echo "Cannot acquire Share deployment lock" >&2; exit 1; }
fi
[[ -L web && -x web/i-share-relay && -s web/viewer.json ]] || { echo "Bootstrap a Rust release symlink first" >&2; exit 1; }
previous=$(readlink web)
[[ "$previous" =~ ^releases/[A-Za-z0-9_-]+$ && ! -L "$previous" ]] || { echo "Invalid previous release" >&2; exit 1; }
base=${SHARE_BASE:-https://i.lninl.com/s/}
next=$(mktemp -d releases/build-XXXXXXXX)
trap 'rm -rf -- "$next"' EXIT
chmod 755 "$next"
tar -xzf - --no-same-owner -C "$next"
for bin in i-share-check i-share-relay; do
  [[ -f "$next/$bin" && ! -L "$next/$bin" && -x "$next/$bin" ]]
done
"$next/i-share-check" "$next"
"$next/i-share-check" "$previous"
switch() {
  local link=".switch-${next##*/}-$2"
  ln -s "$1" "$link" || return 1
  if [[ $(uname) == Linux ]]; then
    mv -Tf -- "$link" web || return 1
  else
    mv -fh "$link" web || return 1
  fi
  sudo -n systemctl restart i-share-web.service
}
rollback() {
  trap - EXIT HUP TERM INT
  echo "Activation failed; restoring $previous" >&2
  switch "$previous" rollback || exit 2
  # Pre-migration releases have no native probe.
  local probe="$previous/i-share-check"
  [[ -x "$probe" ]] || probe="$next/i-share-check"
  "$probe" "$previous" "$base" || { echo "Rollback health check failed" >&2; exit 2; }
  echo "Rollback verified" >&2
  exit 1
}
trap 'exit 1' HUP TERM INT
trap rollback EXIT
switch "$next" activate
"$next/i-share-check" "$next" "$base"
trap - EXIT
echo "Activated $next; previous: $previous"
