# Native connection helpers

The native connection helpers run outside the Cordis host and keep their own
local account state. The host calls their worker protocol without passing its
API keys. ChatGPT authorization and Claude Console API authorization are
separate; the Claude helper does not use Claude Pro or Max plan usage.

## Managed desktop login

In the native console, use `/plugins` to manage an optional connection helper.
Install and enable the selected helper before running `/login chatgpt` or
`/login claude`. Select a model only after sign-in succeeds. `/cancel` stops
the pending operation without replacing the active connection. Use
`/model status` to inspect the current model, and `/proxy` for per-purpose
routing settings.

The same management commands are available as `i plugins` and `i login`.
The managed path verifies the installed helper and keeps authorization state
separate from both workspace files and the model configuration.

## Browser pairing

After enabling a trusted native helper, run
`i plugins serve chatgpt --origin https://i.lninl.com` (or choose `claude`).
Use the exact origin of the browser workbench. Open the private pairing link
printed by the helper on the same machine; do not share it. The browser removes
the fragment, opens a new unsaved connection, and contacts only the specified
loopback port when you choose to check or log in. Save explicitly to apply the
new connection. Provider credentials remain with the helper; the browser uses
a separate capability token.

## Standalone helpers

Build the helpers from the workspace:

```sh
cargo build --locked -p i-chatgpt --bins
```

Use the matching helper binary for the following steps. Replace `DATA_DIR` with
the same absolute directory in each command.

```sh
target/debug/i-chatgpt-plugin --data-dir DATA_DIR login
target/debug/i-chatgpt-plugin --data-dir DATA_DIR models
target/debug/i-chatgpt-plugin --data-dir DATA_DIR configure --model MODEL --output connection.json
i --config connection.json "Your task"
```

For Claude Console, replace `i-chatgpt-plugin` with `i-claude-plugin`. Windows
uses the same names with an `.exe` extension. Use each helper's `--help` for
account selection, sign-out and related commands. Keep the data directory local
and private; the generated `connection.json` has a worker binding rather than
token contents. The helper refuses to overwrite an existing configuration.

This completion mode does not expose provider-management operations. Cordis
still validates the complete tool batch and applies the normal approval policy.
