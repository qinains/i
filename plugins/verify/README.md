# Optional UI verification

Generated manifests defer optional tools. The model requests their schemas with
`runtime_status {"optional_tools":true}`; loading grants no permissions.
Use role and name for a scoped screenshot. Compare the before/after accessibility
observations and inspect the current observation after a failed assertion.
For public pages, extracted text suppresses repeated paragraphs. Use `phrase`
to check a quote against distinct hosts and compare content hashes to detect
copies; a match alone does not establish independent corroboration. Use
`raw:true` to inspect the source instead.

From the repository root, with Node and an installed i:

```sh
npm ci --prefix plugins/verify
(cd plugins/verify && npx playwright install chromium)
node plugins/verify/manifest.mjs --search --origin http://127.0.0.1:5173 > verify.json
i --plugins "$PWD/verify.json"
```

Use your own trusted local fixture port. This extends Lean for this invocation only. Omit --search to exclude web tools; omit --origin for search alone. Regenerate after moving the binary or checkout. Web search sources: github (repositories), wikipedia, wikipedia-zh and configured (custom service). Built-in sources accept fresh=true to bypass a short worker cache.

The ephemeral headless browser supports open, observe, click/fill by exact accessible role and name, assert visible text, resize, screenshot and close. A screenshot is a temporary local PNG; remove it after inspection. Use synthetic data only. Origin checks are not an OS sandbox. Page text is untrusted. Check an assertion after actions.

On macOS compile with `swiftc -O plugins/verify/mac.swift -o target/release/i-mac-verify`. The optional generator flags are --mac PATH --pid PID --bundle ID --window TITLE. Only use a dedicated foreground test window with Accessibility consent. Do not enable this on a personal workspace.

Run `npm test --prefix plugins/verify` and, after a release build, `(cd plugins/verify && node --test integration.mjs)`. The latter runs a synthetic model server, browser and rejecting search proxy on loopback.
