# Slate Plugin Registry

This directory is the source of truth for the **official** Slate plugin registry.

## Directory layout

```
registry/
├── registry.toml           # Registry metadata (name, description)
├── publishers/
│   └── <publisher>.toml    # One file per claimed publisher namespace
├── plugins/
│   └── <publisher>/
│       └── <name>.toml     # One file per plugin (exactly one [[plugin]] block)
└── index.toml              # Generated — do not edit by hand
```

`index.toml` is regenerated from the source files by running:

```sh
cargo run -p slate-cli -- registry build registry
```

The CI workflow runs this command on every PR that touches `registry/**` and fails if the committed `index.toml` is not up to date.

## Submitting a plugin

1. **Fork** this repository.
2. Add (or update) `registry/plugins/<publisher>/<name>.toml` with a single `[[plugin]]` block. The `name` field must be `<publisher>/<name>` and the `publisher` field must match the directory name.
3. Open a pull request. CI will validate the plugin file and regenerate `index.toml` automatically — commit the updated `index.toml` before opening the PR, or the check will fail.

### Plugin file format

```toml
[[plugin]]
name = "acme/my-widget"
publisher = "acme"
description = "A short description visible in search results."
homepage = "https://github.com/acme/my-widget"
license = "MIT"
authors = ["you@example.com"]
tags = ["tag-a", "tag-b"]   # alphabetical

  [[plugin.version]]
  version = "1.0.0"
  artifact = "https://github.com/acme/my-widget/releases/download/v1.0.0/my-widget-1.0.0.wasm"
  manifest = "https://github.com/acme/my-widget/releases/download/v1.0.0/my-widget-1.0.0.slate.toml"
  sha256 = "<64-char lowercase hex>"
  os = ["linux", "macos", "windows"]   # omit for "any OS"
```

All list values (tags, os, permissions lists) must be **alphabetical (case-insensitive)**.

## Claiming a publisher namespace

Before you can add plugins under a namespace, a `registry/publishers/<namespace>.toml` file must exist for it. The `github_owner` field is the GitHub account or organisation that controls the namespace — CI verifies PR authorship against it.

To claim a namespace, open a PR that adds `registry/publishers/<your-namespace>.toml`:

```toml
name = "acme"
github_owner = "acme-org"
homepage = "https://acme.example"
```

The `name` must match the filename (without `.toml`) and must consist of lowercase letters, digits, `-`, and `_` only.

## Version immutability and yanking

**Versions are immutable.** Once a version block is committed, its `artifact`, `manifest`, and `sha256` fields must never change.

To retract a broken release, add `yanked = true` (and optionally `yank_reason`) to the version block — **do not delete it**:

```toml
  [[plugin.version]]
  version = "1.0.0"
  # ...
  yanked = true
  yank_reason = "Critical bug in network handling."
```

Yanked versions are hidden from `slate search` and `slate install` but remain in the index so that users who have them installed can see they are yanked.
