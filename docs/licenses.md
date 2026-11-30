# Licenses and third-party notices

The repository's first-party code is MIT licensed. Dependencies and vendored
components retain their own licenses. Native packages ship the project license
and third-party notices; the browser app includes both in its static manifest.
The website also serves the [complete notice file](/third-party-licenses.txt).

`THIRD_PARTY_LICENSES.txt` is a conservative inventory of dependencies locked
for the root workspace and independent tools under `tools/`. It includes
test and target dependencies, not just crates linked into a particular binary.
The vendored globset fork, Cordis sources and JavaScript components retain their
upstream license files and notices.

After changing dependencies, fetch the locks, regenerate and check the notices:

```sh
cargo fetch --locked
for manifest in tools/*/Cargo.toml; do
    cargo fetch --locked --manifest-path "$manifest"
done
cargo run --locked --manifest-path tools/repo-tool/Cargo.toml -- licenses
cargo run --locked --manifest-path tools/repo-tool/Cargo.toml -- licenses --check
```

Some crates omit upstream license files. The supplement index under
`vendor/licenses/` records their provenance and SHA-256 digests. The default
generator works offline with the locked crates in the Cargo cache. Explicit
`--fetch-missing` is a maintainer operation that retrieves license blobs only
from reviewed repositories at the revision recorded by the crate.
