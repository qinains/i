#!/usr/bin/env bash
# Forced SSH command for the static production viewer. No service restart.
set -euo pipefail
umask 022
export LC_ALL=C
cd /opt/i-share-prod/site
exec 9>.lock
flock -n 9
previous=$(readlink current)
[[ "$previous" =~ ^releases/[A-Za-z0-9_-]+$ && -s current/index.html ]]
next=$(mktemp -d releases/build-XXXXXXXX)
archive=$(mktemp)
trap 'rm -f -- "$archive"; rm -rf -- "$next"' EXIT
# Reject old self-hosted bundles, paths, links and non-regular entries.
ulimit -f 8192
cat > "$archive"
tar -tvzf "$archive" | awk 'substr($0,1,1)!="-" {exit 1}'
names=$(tar -tzf "$archive" --quoting-style=escape)
while IFS= read -r name; do
  [[ "$name" == index.html || "$name" =~ ^[a-z][a-z0-9-]*\.mjs$ ]]
done <<< "$names"
tar -xzf "$archive" --no-same-owner --no-same-permissions -C "$next"
rm -f "$archive"
for name in index.html guest.mjs connect-rooms.mjs; do test -s "$next/$name"; done
chmod 755 "$next"
chmod 644 "$next"/*
switch() {
  local link=".switch-${next##*/}-$2"
  ln -s "$1" "$link" && mv -Tf "$link" current
}
check() {
  local file name
  for file in "$1"/*; do
    name=${file##*/}
    [[ "$name" != index.html ]] || name=''
    curl -fsS --max-time 10 "https://i.lninl.com/s/$name" | cmp -s - "$file" || {
      echo "Viewer mismatch: $file" >&2
      return 1
    }
  done
}
rollback() {
  trap - EXIT INT TERM HUP
  switch "$previous" rollback && check "$previous" || exit 2
  echo "Rollback verified" >&2
  exit 1
}
trap 'exit 1' INT TERM HUP
trap rollback EXIT
switch "$next" activate
check "$next"
trap - EXIT
echo "Viewer verified: $next; previous: $previous"
