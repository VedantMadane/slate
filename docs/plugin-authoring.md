# Plugin Authoring Guide

## Overview

Slate plugins can be authored in three ways:

1. **WASM (Rust + Extism PDK)** — The recommended approach for community plugins
2. **Lua scripts** — Quick trusted local widgets, no compilation needed
3. **Native Rust** — For built-in system-level widgets

Use **WASM** for anything you expect other users to install from a release or registry entry.
Use **Lua** for personal automation on machines you already trust — Lua scripts are not sandboxed.

## Creating a WASM Plugin

### Scaffold

```bash
slate create my-plugin
cd my-plugin
```

This creates:
- `Cargo.toml` — Rust library targeting `cdylib`
- `plugin.toml` — Metadata and permissions
- `src/lib.rs` — Plugin entry points

### Required Exports

Your plugin must export these functions:

```rust
#[plugin_fn]
pub fn metadata(_input: String) -> FnResult<String>;

#[plugin_fn]
pub fn refresh(_input: String) -> FnResult<String>;
```

Optional exports:
```rust
#[plugin_fn]
pub fn on_key(input: String) -> FnResult<String>;

#[plugin_fn]
pub fn on_action(input: String) -> FnResult<String>;

#[plugin_fn]
pub fn on_focus(_input: String) -> FnResult<String>;

#[plugin_fn]
pub fn on_blur(_input: String) -> FnResult<String>;
```

### Building

```bash
cargo build --target wasm32-wasip1 --release
```

The `.wasm` file is in `target/wasm32-wasip1/release/`.

> **WASI support:** Plugins are built with WASI Preview 1, giving them access to
> `std::time::SystemTime` (clock) and randomness without any permission declaration.
> Filesystem and environment access are **not** provided by default — those require
> explicit host pre-opens which Slate does not grant.

### Content Types

The `refresh` function returns JSON matching one of these types:

#### Text
```json
{"type": "text", "content": "Hello!", "scrollable": false, "wrap": true}
```

#### Table
```json
{"type": "table", "headers": ["Name", "Value"], "rows": [[{"text": "CPU"}, {"text": "45%"}]], "selectable": false}
```

#### Key-Value
```json
{"type": "key_value", "pairs": [["IP", {"text": "1.2.3.4"}], ["Location", {"text": "US"}]]}
```

#### List
```json
{"type": "list", "items": [{"id": "1", "title": "Item 1", "subtitle": "Details"}], "selectable": true, "actions": [{"id": "open", "label": "Open", "key": "o"}]}
```

### Host Functions

Available to WASM plugins:

| Function | Permission | Description |
|----------|-----------|-------------|
| `http::request` | `network` | Extism HTTP client, limited to hosts declared in `plugin.toml` |
| `exec_command` | `exec` | Run an allowed binary |
| `store_get` / `store_set` | `storage` | Sandboxed key-value store |
| `get_config` | always | Read widget config values from any lifecycle hook |

### Permissions (plugin.toml)

```toml
[permissions]
network = ["api.github.com"]
network_from_config = ["endpoint"] # URL string or array of URL strings
exec = ["docker"]
storage = true
secrets = ["token"] # documents expected secret-backed config values
```

Wildcard network permissions (`network = ["*"]`) are rejected. For user-configured
destinations, declare the relevant URL-valued config fields with `network_from_config`.

## Creating a Lua Plugin

Create a `.lua` file with globals and a `refresh()` function:

```lua
name = "My Widget"
description = "Does something cool"
version = "0.1.0"

function refresh()
    return '{"type":"text","content":"Hello from Lua!"}'
end
```

Reference it in your config:
```toml
[[widget]]
type = "lua:~/.config/slate/scripts/my_widget.lua"
position = { row = 0, col = 0 }
```

Lua scripts can call host helpers like `slate.exec()` and `slate.read_file()` without a permission manifest.
Treat them as trusted local code, not distributable community plugins.

### Making a Lua plugin interactive

Lua plugins get the same `on_key`/`on_action`/`on_focus`/`on_blur` hooks as WASM and builtin
plugins — just define them as top-level functions and the host calls them automatically:

```lua
local count = 0

function refresh()
    return slate.text("Count: " .. count .. "\n[space] increment")
end

-- key is the Rust `KeyCode` debug string, e.g. "Char(' ')", "Esc", "Enter".
-- Reserved navigation keys (h/j/k/l, arrows, tab, enter, r, q) never reach on_key.
function on_key(key, _action)
    if key == "Char(' ')" then
        count = count + 1
    end
end
```

The `Lua` interpreter backing a widget stays alive for the widget's whole lifetime, so local
state set in `on_key` persists and shows up the next time `refresh()` runs — no extra
plumbing required. Note that this state is in-memory only and is lost when Slate restarts; for
state that must survive restarts, use a WASM plugin with the `storage` permission (see
`plugins/pomodoro`).

## Publishing to a Registry

Once your plugin is working, you can share it through any Slate registry. The process is:

1. **Build** the WASM module.
2. **Package** — `slate package` derives the published manifest from `plugin.toml` and the built
   module.
3. **Upload** the two output files to a web-accessible location.
4. **Publish** — `slate publish` adds the new version to a registry checkout.
5. **Open a PR** to the registry.

### Step 1 — Build

```bash
cargo build --target wasm32-wasip1 --release
```

### Step 2 — Package

```bash
# From your plugin directory:
slate package --publisher <your-namespace>
```

This produces two files in `dist/`:

- `<name>-<version>.wasm` — the WASM module (copied verbatim from the build output)
- `<name>-<version>.slate.toml` — the published manifest (derived from `plugin.toml` plus the
  module's SHA256)

The `--publisher` flag is the registry namespace you have claimed. It becomes the `publisher`
field in the published manifest and determines where the plugin file lands in the registry
checkout (`plugins/<publisher>/<name>.toml`).

### Step 3 — Upload artifacts

Upload both files from `dist/` to any stable HTTP(S) location (GitHub Releases, S3, a static
file server). Note the base URL — you will pass it to `slate publish`.

### Step 4 — Add to a registry checkout

Clone or fork the registry, then run `slate publish` from your plugin directory:

```bash
slate publish --registry ./registry --base-url https://cdn.example.com/plugins
```

This writes (or updates) `registry/plugins/<publisher>/<name>.toml` and inserts the new version
block at the top — newer versions are listed first so the resolver finds the latest one quickly.

Regenerate `index.toml`:

```bash
slate registry build ./registry
```

### Step 5 — Open a PR

Commit the plugin file and the updated `index.toml`, then open a pull request. The registry's CI
validates the file format and checks that `index.toml` is up to date.

### `plugin.toml` fields used during packaging

`slate package` reads the following fields from `plugin.toml`:

| Field | Required | Published as |
|-------|----------|-------------|
| `[plugin] name` | yes | `name` in manifest; determines filename |
| `[plugin] description` | yes | `description` in manifest and registry entry |
| `[plugin] version` | yes | `version` in manifest |
| `[plugin] author` | no | `authors` list in manifest (single value) |
| `[plugin] homepage` | no | `homepage` in manifest |
| `[plugin] license` | no | `license` in manifest |
| `[plugin] os` | no | `os` list; empty means "any OS" |
| `[plugin] tags` | no | Copied to registry entry (must be alphabetical) |
| `[permissions] ...` | no | Shown to users before install; enforced at runtime |

### `slate_api` — plugin ABI compatibility

The published manifest includes a `slate_api` field that records which host ABI version the
plugin was built against. The current value is `1`. Slate will refuse to install a plugin
whose `slate_api` is higher than the version it understands, so users always see a clear
"upgrade slate" message rather than a crash.

You do not set `slate_api` manually — `slate package` fills it in from the current build's
constant (`SLATE_API_VERSION = 1`).
