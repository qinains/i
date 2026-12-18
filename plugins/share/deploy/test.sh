#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export SHARE_ROOT
cargo build --release --locked --manifest-path relay/Cargo.toml --target-dir relay/target
SHARE_ROOT=$(mktemp -d)
cleanup() {
  if [[ -n ${manager:-} ]]; then
    kill "$manager" 2>/dev/null || true
    wait "$manager" || true
  fi
  rm -rf "$SHARE_ROOT"
}
trap cleanup EXIT
# The Connect-backed production site must never ship host or relay code.
mkdir "$SHARE_ROOT/viewer"
bash deploy/archive.sh --viewer | tar -xzf - -C "$SHARE_ROOT/viewer"
node -e 'const fs=require("node:fs"),assert=require("node:assert/strict");
  const dir=process.env.SHARE_ROOT+"/viewer/";
  const names=require("./viewer.json");
  assert.deepEqual(fs.readdirSync(dir).sort(),names.sort());
  for (const name of names) assert.deepEqual(fs.readFileSync(dir+name),fs.readFileSync(name));'
printf '2097152\n' > "$SHARE_ROOT/nr_open"
bash deploy/render-unit.sh "$SHARE_ROOT/nr_open" | grep -Fx 'LimitNOFILE=2097152:2097152'
printf '1024\n' > "$SHARE_ROOT/nr_open"
if bash deploy/render-unit.sh "$SHARE_ROOT/nr_open" 2>/dev/null; then exit 1; fi
mkdir -p "$SHARE_ROOT/releases/base"
bash deploy/archive.sh > "$SHARE_ROOT/package.tgz"
tar -xzf "$SHARE_ROOT/package.tgz" -C "$SHARE_ROOT/releases/base"
[[ ! -e "$SHARE_ROOT/releases/base/node_modules" && ! -e "$SHARE_ROOT/releases/base/relay.mjs" ]]
node() { echo "Unexpected deployment dependency on Node" >&2; return 127; }
export -f node
ln -s releases/base "$SHARE_ROOT/web"
# An interrupted legacy activation must not block a new release or rollback.
ln -s releases/base "$SHARE_ROOT/.switch-$"
# Keep one parent for the relays so that every restart waits for the old
# process to exit and no child inherits the activator's deployment lock.
manage() {
  cd "$SHARE_ROOT"
  local port=0 relay=
  stop() {
    if [[ -n "$relay" ]]; then
      kill "$relay" 2>/dev/null || true
      wait "$relay" 2>/dev/null || true
      relay=
    fi
  }
  trap 'stop; exit 0' TERM
  while true; do
    (cd -P web && PORT="$port" exec ./i-share-relay) > url.next &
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
  done
}
manage &
manager=$!
for n in {1..100}; do
  if [[ -s "$SHARE_ROOT/url" ]]; then break; fi
  sleep 0.05
done
[[ -s "$SHARE_ROOT/url" ]]
export SHARE_BASE="$(cat "$SHARE_ROOT/url")/s/"
sudo() {
  [[ "$*" == "-n systemctl restart i-share-web.service" ]] || return 1
  readlink web >> restarts
  [[ "${FAIL_RESTART:-}" != all ]] || return 1
  [[ "${FAIL_RESTART:-}" != new || "$(readlink web)" == "$first" ]] || return 1
  rm url
  touch restart
  for n in {1..150}; do
    if [[ -s url ]]; then
      [[ "$(cat url)/s/" == "$SHARE_BASE" ]] || return 1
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
  cat "$SHARE_ROOT/package.tgz"
}
archive | bash deploy/activate.sh
first=$(readlink "$SHARE_ROOT/web")
[[ "$first" != releases/base ]]
[[ "$(readlink "$SHARE_ROOT/.switch-$")" == releases/base ]]
export first
# Simulate the first rollback to a Rust relay with only a legacy Node probe.
rm "$SHARE_ROOT/web/i-share-check"
if [[ $(uname) == Linux ]]; then
  # A second deployment must fail before staging, even with a valid archive.
  archive > "$SHARE_ROOT/candidate.tar.gz"
  before=$(ls "$SHARE_ROOT/releases")
  code=0
  flock -n "$SHARE_ROOT/.deploy.lock" bash deploy/activate.sh \
    < "$SHARE_ROOT/candidate.tar.gz" 2>"$SHARE_ROOT/error" || code=$?
  [[ "$code" == 1 && "$(readlink "$SHARE_ROOT/web")" == "$first" ]]
  grep -q 'Cannot acquire Share deployment lock' "$SHARE_ROOT/error"
  [[ "$(ls "$SHARE_ROOT/releases")" == "$before" ]]
  [[ $(wc -l < "$SHARE_ROOT/restarts") -eq 1 ]]
fi
mkdir "$SHARE_ROOT/bad"
archive | tar -xzf - -C "$SHARE_ROOT/bad"
bad_archive() {
  tar -czf - -C "$SHARE_ROOT/bad" .
}
# An incomplete upload must not touch the live pointer or leave a staged tree.
mv "$SHARE_ROOT/bad/history.mjs" "$SHARE_ROOT/history.mjs"
before=$(ls "$SHARE_ROOT/releases")
code=0
bad_archive | bash deploy/activate.sh 2>"$SHARE_ROOT/error" || code=$?
[[ "$code" == 1 && "$(readlink "$SHARE_ROOT/web")" == "$first" ]]
[[ $(wc -l < "$SHARE_ROOT/restarts") -eq 1 ]]
[[ "$(ls "$SHARE_ROOT/releases")" == "$before" ]]
mv "$SHARE_ROOT/history.mjs" "$SHARE_ROOT/bad/history.mjs"
# Change only the staged viewer; the old release must pass the same probe.
printf 'candidate viewer' > "$SHARE_ROOT/bad/index.html"
cp index.html "$SHARE_ROOT/bad/mismatch"
code=0
bad_archive | bash deploy/activate.sh 2>"$SHARE_ROOT/error" || code=$?
[[ "$code" == 1 ]]
grep -q "Unexpected deployed asset: index.html" "$SHARE_ROOT/error"
grep -q "Rollback verified" "$SHARE_ROOT/error"
grep -q "Activation failed; restoring" "$SHARE_ROOT/error"
[[ "$(readlink "$SHARE_ROOT/web")" == "$first" ]]
[[ $(wc -l < "$SHARE_ROOT/restarts") -eq 3 ]]
[[ $(wc -l < "$SHARE_ROOT/started") -eq 4 ]]
cp "$SHARE_ROOT/bad/i-share-check" "$SHARE_ROOT/web/"
"$SHARE_ROOT/web/i-share-check" "$SHARE_ROOT/web" "$SHARE_BASE"
code=0
archive | FAIL_RESTART=new bash deploy/activate.sh 2>"$SHARE_ROOT/error" || code=$?
[[ "$code" == 1 && "$(readlink "$SHARE_ROOT/web")" == "$first" ]]
grep -q "Rollback verified" "$SHARE_ROOT/error"
code=0
archive | FAIL_RESTART=all bash deploy/activate.sh 2>"$SHARE_ROOT/error" || code=$?
[[ "$code" == 2 && "$(readlink "$SHARE_ROOT/web")" == "$first" ]]
echo "Share activation, probe mismatch, failed restart and failed rollback passed"
