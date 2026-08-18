# Migrating to the Registry

Slate previously allowed installing plugins directly from a GitHub repository by setting
`type = "github.com/owner/repo"` in `slate.toml`. **This syntax is no longer supported.**

If your config still uses it, Slate will refuse to start and print a clear error:

```
Direct plugin sources are no longer supported: "github.com/owner/repo".
Plugins must be installed from a registry, which pins a checksum and declares permissions.
Use type = "plugin:<registry>/<publisher>/<name>" instead.
```

## Why the change?

The old GitHub-source model had three problems that the registry fixes:

1. **No integrity checking.** There was no way to verify that the file downloaded today was the
   same one you tested yesterday — a compromised GitHub release would install silently.

2. **No permission review.** You could not see what a plugin was going to do before running it.
   The registry requires every published version to declare its permissions, which are shown to
   you before any code is downloaded or executed.

3. **No real versioning.** "Install from `github.com/owner/repo`" resolved to whatever the latest
   release was at install time. The registry adds explicit version pinning and a lockfile, so
   `slate install --locked` reproduces the same bytes on any machine.

## Before and after

**Before (broken — remove this):**

```toml
[[widget]]
type = "github.com/slate-community/slate-hackernews"
position = { row = 1, col = 0 }
```

**After (working):**

```toml
[[widget]]
type = "plugin:official/slate/hackernews"
position = { row = 1, col = 0 }
```

## How to find the new reference

### Option 1 — Search from the command line

```bash
slate search hackernews
```

The output lists each matching plugin with its fully qualified reference:
`plugin:<registry>/<publisher>/<name>`. Copy and paste it into your config.

### Option 2 — Browse the in-app marketplace

Press **`p`** while the dashboard is running. Use `/` to filter by name, then press `a` to
add the selected plugin to your `slate.toml` automatically.

### Option 3 — Check the official registry README

See [`registry/README.md`](../registry/README.md) for the list of plugins in the official
registry, or browse the plugin files under `registry/plugins/`.

## Migration checklist

1. Search your `slate.toml` for any `type =` line that starts with `github.com/` or `https://`.
2. Run `slate search <name>` for each such plugin to find its registry reference.
3. Replace the old `type =` value with `plugin:<registry>/<publisher>/<name>`.
4. Run `slate install` to download and verify the new versions. You will be shown the plugin's
   declared permissions and asked to approve them.
5. Run `slate check` to confirm there are no remaining configuration errors.

## What about WASM plugins installed from local paths?

Local WASM plugins (`type = "wasm:/path/to/plugin.wasm"`) are unaffected. Only the `github.com/`
and `https://` direct-source forms were removed.

Lua scripts (`type = "lua:..."`) are also unaffected.
