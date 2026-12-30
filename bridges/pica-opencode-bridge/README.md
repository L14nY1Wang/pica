# `pica-opencode-bridge`

Standalone optional `pica-plugin` bridge adapting the `@opencode-ai/plugin` **Provider `auth` subset** (`auth.methods` + `auth.loader(getAuth, provider) -> { apiKey, baseURL, fetch }`) for `pica` over JSON-RPC 2.0 NDJSON stdio (`http.fetch` / `http.chunk`).

- **Zero dependencies**: Pure Node.js 20+ ESM using only built-in `node:*` modules (`node_modules` and `npm install` are never used).
- **Explicit local paths only**: Rejects remote URLs (`http:`, `https:`), package specifiers (`npm:`), `file:` URLs, and `..` relative traversal.
- **Isolated `0700` / `0600` credential store**: Stores `opencode-auth.json` keyed by `auth.provider` with `0700` directory and atomic `0600` file permissions. Never reads or writes `~/.config/opencode/`.

## Usage with `pica`

```sh
# 1. Ensure executable bit (already set in git)
chmod +x bridges/pica-opencode-bridge/bin/pica-opencode-bridge.mjs

# 2. Register with pica (computes & pins SHA-256 of the bin/pica-opencode-bridge.mjs launcher)
pica plugin add opencode-myprovider \
  "$(pwd)/bridges/pica-opencode-bridge/bin/pica-opencode-bridge.mjs" \
  --arg --plugin --arg /abs/path/to/local-opencode-plugin.mjs \
  --providers myprovider \
  --enable

# 3. Probe manifest & auth status
pica plugin probe opencode-myprovider

# 4. Authenticate (API key or OAuth code/auto)
# Note: passing --api-key automatically selects the first `type: "api"` method if --method-index is omitted.
pica plugin login opencode-myprovider --api-key "<KEY>"
# or two-step OAuth code flow (interactive TTY, or split across two CLI calls while `pica serve` is running):
pica plugin login opencode-myprovider
pica plugin login opencode-myprovider --code "<AUTH_CODE>"
```

## CLI Options

| Flag | Description |
| :--- | :--- |
| `--plugin <path>` | Explicit local path to the OpenCode plugin `.mjs`/`.js` file (required unless set in `bridge.json`). |
| `--id <plugin_id>` | Plugin ID override (defaults to `PICA_PLUGIN_ID` or `pica-opencode-bridge`). |
| `--provider <id>` | Fallback provider ID if `auth.provider` is omitted by the plugin. |
| `--state-dir <path>` | Explicit directory for `opencode-auth.json` (overrides `$PICA_HOME`, `$XDG_CONFIG_HOME`, `~/.config`). |
| `--config <path>` | Optional JSON config file providing `{ plugin, id, provider, stateDir }`. |

## State Directory Precedence

1. `--state-dir <path>`
2. `$PICA_HOME/plugins/<plugin_id>`
3. `$XDG_CONFIG_HOME/pica-plugins/<plugin_id>`
4. `~/.config/pica-plugins/<plugin_id>`

## SHA-256 Verification Boundary

Registering `bin/pica-opencode-bridge.mjs` with `pica plugin add` pins the SHA-256 hash of that **launcher script** (and any companion files listed in a `SHA256SUMS` manifest inside `bin/`). Because the launcher imports `../src/*.mjs` and dynamically `import()`s the `--plugin <path>` target file at runtime, a `bin/`-only hash does **not** verify `../src/*.mjs` or the dynamically imported `--plugin` target file (or its local imports). Verify `bridges/pica-opencode-bridge/src/*.mjs` and your `--plugin` target separately (e.g., store them in a read-only directory with external checksum verification, or bundle them into a single pinned executable).

## Compatibility Boundary

- **Supported**: OpenCode v1 `@opencode-ai/plugin` Provider auth subset (`auth.provider`, `auth.methods` `api` and `oauth` `code`/`auto`, `auth.loader(getAuth, provider)` returning `{ apiKey?, baseURL?, fetch? }`, and `provider.models` population for `models.list`).
- **Unsupported (ignored or rejected)**: OpenCode TUI hooks (`tui`), custom tools (`tool`), editor event hooks (`event`), OpenCode v2 `Plugin.define(...)` plugins, Bun-only extensionless relative ESM imports (bundle or include `.js` extensions for Node.js), and automatic `npm install`.

## Running Tests

```sh
cd bridges/pica-opencode-bridge && node --test 'test/*.test.mjs'
```
