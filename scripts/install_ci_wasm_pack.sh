#!/bin/sh
set -eu

version=0.15.1
# Pin the release archives as well as the version.
case "${RUNNER_OS:?}:${RUNNER_ARCH:?}" in
    macOS:ARM64) target=aarch64-apple-darwin; sha=bcaf2a418ae39c874b072ea122fec58e11970862cbd8fd4eca2f00a17f76c536 ;;
    macOS:X64) target=x86_64-apple-darwin; sha=9387715ad345a1fe58751d60c80f49d9139957540728bafd0668d005a37cef62 ;;
    Linux:ARM64) target=aarch64-unknown-linux-musl; sha=7004853c7925ae1984033b5f25866ec604bbc921ef956d5e6c5595bc5af6d30c ;;
    Linux:X64) target=x86_64-unknown-linux-musl; sha=410101009739b9d01c7d5affaaad6e9c9a24b4cba6791a4805db8e89b9bf7af2 ;;
    *) printf '%s\n' "No pinned wasm-pack build for $RUNNER_OS/$RUNNER_ARCH" >&2; exit 1 ;;
esac
asset="wasm-pack-v$version-$target"
archive=$(mktemp "${RUNNER_TEMP:?}/wasm-pack.XXXXXX")
trap 'rm -f "$archive"' EXIT
install_root="$RUNNER_TEMP/wasm-pack-install"
bin="$install_root/bin"
if curl --fail --silent --show-error --location --retry 3 --max-time 60 \
    "https://github.com/wasm-bindgen/wasm-pack/releases/download/v$version/$asset.tar.gz" -o "$archive"; then
    printf '%s  %s\n' "$sha" "$archive" | shasum -a 256 -c
    mkdir -p "$bin"
    tar -xOzf "$archive" "$asset/wasm-pack" > "$bin/wasm-pack"
    chmod 755 "$bin/wasm-pack"
else
    printf '%s\n' 'Release download failed; building the locked wasm-pack version from source.' >&2
    cargo install wasm-pack --version "$version" --locked --root "$install_root"
fi
"$bin/wasm-pack" --version
printf '%s\n' "$bin" >> "${GITHUB_PATH:?}"
