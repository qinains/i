#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export SHARE_ROOT
SHARE_ROOT=$(mktemp -d)
cleanup() {
  if [[ -n ${manager:-} ]]; then
    kill "$manager" 2>/dev/null || true
    wait "$manager" || true
  fi
  rm -rf "$SHARE_ROOT"
}
trap cleanup EXIT
mkdir -p "$SHARE_ROOT/releases/base"
cp relay.mjs "$SHARE_ROOT/releases/base/"
ln -s releases/base "$SHARE_ROOT/web"
# An interrupted legacy activation must not block a new release or rollback.
ln -s releases/base "$SHARE_ROOT/.switch-$"
# Keep one parent for the relays so that every restart waits for the old
# process to exit and no child inherits the activator's deployment lock.
manage() {
  cd "$SHARE_ROOT"
  local script="$1" port=0 relay=
  stop() {
    if [[ -n "$relay" ]]; then
      kill "$relay" 2>/dev/null || true
      wait "$relay" 2>/dev/null || true
      relay=
    fi
  }
  trap 'stop; exit 0' TERM
  while true; do
    PORT="$port" node "$script" > url.next &
    relay=$!
    for n in {1..100}; do
      if [[ -s url.next ]]; then break; fi
      sleep 0.05
    done
    [[ -s url.next ]] || { stop; return 1; }
    port=$(cut -d: -f3 url.next)
    echo "$relay" >> started
    mv url.next url
    while [[ ! -f restart ]]; do sleep 0.05; done
    stop
    rm restart
    script=web/relay.mjs
  done
}
manage "$PWD/relay.mjs" &
manager=$!
for n in {1..100}; do
  if [[ -s "$SHARE_ROOT/url" ]]; then break; fi
  sleep 0.05
done
[[ -s "$SHARE_ROOT/url" ]]
export SHARE_BASE="$(cat "$SHARE_ROOT/url")/share/"
sudo() {
  [[ "$*" == "-n systemctl restart i-share-web.service" ]] || return 1
  readlink web >> restarts
  [[ "${FAIL_RESTART:-}" != all ]] || return 1
  [[ "${FAIL_RESTART:-}" != new || "$(readlink web)" == "$first" ]] || return 1
  rm url
  touch restart
  for n in {1..150}; do
    if [[ -s url ]]; then
      [[ "$(cat url)/share/" == "$SHARE_BASE" ]] || return 1
      if [[ -f web/mismatch ]]; then
        # Verify the candidate is serving distinct bytes before simulating
        # a stale in-memory asset relative to the staged viewer.
        curl -fsS "$SHARE_BASE" | cmp - web/index.html || return 1
        cp web/mismatch web/index.html || return 1
      fi
      return 0
    fi
    sleep 0.05
  done
  return 1
}
export -f sudo
archive() {
  tar -czf - index.html {guest,history,input,labels,projects,relay,render,replay,wire}.mjs node_modules/ws -C deploy health.mjs
}
archive | bash deploy/activate.sh
first=$(readlink "$SHARE_ROOT/web")
[[ "$first" != releases/base ]]
[[ "$(readlink "$SHARE_ROOT/.switch-$")" == releases/base ]]
export first
# Change only the staged viewer; the old release must pass the same probe.
mkdir "$SHARE_ROOT/bad"
printf 'candidate viewer' > "$SHARE_ROOT/bad/index.html"
cp index.html "$SHARE_ROOT/bad/mismatch"
bad_archive() {
  tar -czf - {guest,history,input,labels,projects,relay,render,replay,wire}.mjs node_modules/ws -C "$PWD/deploy" health.mjs -C "$SHARE_ROOT/bad" index.html mismatch
}
code=0
bad_archive | bash deploy/activate.sh 2>"$SHARE_ROOT/error" || code=$?
[[ "$code" == 1 ]]
grep -q "Unexpected deployed asset: index.html" "$SHARE_ROOT/error"
grep -q "Rollback verified" "$SHARE_ROOT/error"
grep -q "Activation failed; restoring" "$SHARE_ROOT/error"
[[ "$(readlink "$SHARE_ROOT/web")" == "$first" ]]
[[ $(wc -l < "$SHARE_ROOT/restarts") -eq 3 ]]
[[ $(wc -l < "$SHARE_ROOT/started") -eq 4 ]]
node "$SHARE_ROOT/web/health.mjs" "$SHARE_BASE"
code=0
archive | FAIL_RESTART=new bash deploy/activate.sh 2>"$SHARE_ROOT/error" || code=$?
[[ "$code" == 1 && "$(readlink "$SHARE_ROOT/web")" == "$first" ]]
grep -q "Rollback verified" "$SHARE_ROOT/error"
code=0
archive | FAIL_RESTART=all bash deploy/activate.sh 2>"$SHARE_ROOT/error" || code=$?
[[ "$code" == 2 && "$(readlink "$SHARE_ROOT/web")" == "$first" ]]
echo "Share activation, probe mismatch, failed restart and failed rollback passed"
