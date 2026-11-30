# Native connection helpers

The native connection helpers run outside the Cordis host and keep their own
local account state. The host calls their worker protocol without passing its
API keys. ChatGPT authorization and Claude Console API authorization are
separate; the Claude helper does not use Claude Pro or Max plan usage.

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
