# Plugin Registry

Slate's plugin system uses a registry model: plugins are discovered, versioned, and installed from
registry indexes. This replaces the old "install directly from a GitHub repo" approach and adds
checksum integrity, explicit permission review, and real version pinning.

## Concepts

### Registries

A registry is a static file server (a git repo, an S3 bucket, anything that serves HTTP) that hosts
a single `index.toml` file. That file contains metadata for every plugin the registry knows about
— name, description, versions, checksums, OS support, and declared permissions. Because everything
is in one file, checking for updates requires only one HTTP request per registry rather than a
network call per installed plugin.

The **official registry** is always available without any configuration:

```
https://raw.githubusercontent.com/Seanstoppable/slate/main/registry/index.toml
```

Its short name is `official`. You do not need to add it to your config.

Additional registries can be added with `slate registry add` or in `slate.toml` (see
[Configuring registries](#configuring-registries)).

### Publishers

Every plugin belongs to a *publisher namespace* — a short, lowercase identifier that groups
plugins by author or organization. Before publishing a plugin, the publisher must claim that
namespace in the registry by opening a PR that adds a `publishers/<namespace>.toml` file. This
file records the GitHub account or organization allowed to modify plugins under that namespace.
CI enforces this: PR authorship is checked against `github_owner`.

Publisher namespace rules: only lowercase letters (`a-z`), digits, hyphens (`-`), and underscores
(`_`) are allowed. No spaces, no uppercase.

### Plugins

A plugin is identified by three components:

```
plugin:<registry>/<publisher>/<name>
```

For example: `plugin:official/slate/weather`

- `registry` — which registry index to look the plugin up in (`official`, or a name you configured)
- `publisher` — the namespace that owns the plugin
- `name` — the plugin's own short identifier

Both qualifiers are **always required** when writing a `type =` in `slate.toml` or passing a
plugin argument to a CLI command. This is intentional: a fully-qualified reference can never be
silently resolved to the wrong plugin if you add a second registry later.

In config files the full `plugin:` prefix is required:

```toml
[[widget]]
type = "plugin:official/slate/weather"
position = { row = 0, col = 1 }
api_key = "${OPENWEATHER_API_KEY}"
```

For CLI commands, omit the `plugin:` prefix and write `<registry>/<publisher>/<name>`:

```bash
slate install official/slate/weather
slate info official/slate/weather
slate update official/slate/weather
```

### Versions

Versions are plain strings (e.g. `1.2.0`). Range syntax (`^1.2`, `~1.2.3`, `>=1.0`, `*`) is
explicitly rejected — what your config says is exactly what gets installed. To pin an exact
version, add `@<version>` to the install argument or use a `version =` setting:

```bash
slate install official/slate/weather@1.2.0
```

```toml
[[widget]]
type = "plugin:official/slate/weather"
version = "1.2.0"
position = { row = 0, col = 1 }
```

When no version is specified, Slate installs the **latest installable** version: the newest
published version that is not yanked, supports the current OS, and is compatible with this build's
plugin API.

**Versions are immutable.** Once a version is published to a registry, its artifact, manifest, and
checksum are fixed and cannot change. A broken release is retracted by *yanking* — adding
`yanked = true` to the version block — not by deletion or replacement.

#### Yanked versions

A yanked version is skipped during `Latest` resolution. However, if you have explicitly pinned a
yanked version in your config (e.g. `version = "1.1.0"` and that version is yanked), Slate will
resolve and install it while printing a warning. If every published version of a plugin has been
yanked and no version is pinned, installation fails with a clear error.

### The lockfile

After every install or update, Slate writes `slate-lock.toml` (next to `slate.toml` in your config
directory). The lockfile records, for each installed plugin:

- The registry it came from
- The `<publisher>/<name>` identifier
- The resolved version
- The URL the artifact was downloaded from
- The SHA256 of the installed WASM module
- A hash of the permissions the user approved

```
~/.config/slate/slate-lock.toml        # Linux / macOS
%APPDATA%\slate\slate-lock.toml        # Windows
```

The lockfile is the source of truth for *what is actually installed*. It lets `slate install
--locked` reproduce an installation exactly without re-resolving against the registry.

## Using Plugins

### Finding plugins

Search across all configured registries (name, publisher, description, and tags):

```bash
slate search weather
slate search "hacker news"
slate search ada
```

### Getting plugin details

Show all published versions, permissions, and metadata for a plugin:

```bash
slate info official/slate/weather
```

### Installing plugins

Install all plugins declared in `slate.toml`:

```bash
slate install
```

Install or re-install a specific plugin:

```bash
slate install official/slate/weather
slate install official/slate/weather@1.2.0   # exact version
```

Skip the permission confirmation prompt (useful in scripts or CI):

```bash
slate install --yes
slate install official/slate/weather --yes
```

Reproduce exactly what the lockfile pins, without re-resolving:

```bash
slate install --locked
```

### Listing installed plugins

```bash
slate list
```

### Updating plugins

Update all installed plugins to their latest publishable versions:

```bash
slate update
```

Update a single plugin:

```bash
slate update official/slate/weather
```

Skip the permission prompt on update:

```bash
slate update --yes
```

### Checking for outdated plugins

Show which installed plugins have a newer version available, without installing anything:

```bash
slate outdated
```

### Removing a plugin

```bash
slate remove official/slate/weather
# or just the publisher/name portion when the registry is unambiguous:
slate remove slate/weather
```

### In-app marketplace

Press **`p`** while the dashboard is running to open the marketplace overlay.

| Key | Action |
|-----|--------|
| `↑` / `↓` | Move selection |
| `Enter` or `i` | Install (uninstalled plugin) / Add to dashboard (installed plugin) |
| `a` | Toggle "on dashboard" — add or remove the selected plugin from `slate.toml` |
| `x` | Uninstall the selected plugin |
| `/` | Enter search mode — type to filter the list |
| `Enter` / `Esc` | Accept / exit search mode |
| `g` | Switch to registry management view |
| `r` | Refresh registry indexes |
| `Esc` | Close the overlay |

**Confirmation screen** (shown before every install or update):

| Key | Action |
|-----|--------|
| `y` or `Enter` | Approve and proceed |
| `n` or `Esc` | Cancel |

**Registry management view** (`g` from Browse):

| Key | Action |
|-----|--------|
| `↑` / `↓` | Move selection |
| `r` | Refresh registry indexes |
| `Esc` or `g` | Return to Browse |

## Configuring Registries

### The `[[registry]]` config block

```toml
# ~/.config/slate/slate.toml

[[registry]]
name = "work"
url  = "https://registry.example.internal/index.toml"

[[registry]]
name = "local"
url  = "file:///home/you/my-registry/index.toml"
```

`name` is the short identifier used as the first component of `plugin:<name>/...` references.
`url` points to the registry's `index.toml`. It can be an HTTP(S) URL or a local file path.

The `official` registry is always present. You can override its URL by declaring a `[[registry]]`
block with `name = "official"` — useful if you want to mirror it internally.

Multiple registries can be configured. A plugin reference is always tied to a specific registry by
name, so adding new registries cannot silently change what an existing config resolves to.

### Registry CLI commands

List all configured registries:

```bash
slate registry list
```

Add a registry (also updates `slate.toml`):

```bash
slate registry add work https://registry.example.internal/index.toml
```

Remove a registry:

```bash
slate registry remove work
```

Regenerate `index.toml` from a registry checkout on disk (registry maintainers only):

```bash
slate registry build ./path/to/registry
# or from inside the checkout:
slate registry build
```

## Security Model

### WASM sandboxing

Every community plugin runs inside an [Extism](https://extism.org/) WASM sandbox. The sandbox
is *architectural*: a plugin cannot make a network request, run a command, or read a file without
the host explicitly providing that capability. A plugin that declares no permissions gets no
capabilities, regardless of what its code attempts.

### Declared permissions

Each published version carries a `[permissions]` section that lists every capability it needs.
The manifest — a small TOML file downloaded separately from the WASM module — is fetched and
shown to the user **before** any code is downloaded or executed.

The permission kinds are:

| Kind | What it grants |
|------|----------------|
| `network` | HTTP requests to the listed hostnames |
| `network_from_config` | HTTP to a host read from the widget's config at runtime |
| `exec` | Run the listed binary names |
| `filesystem_read` | Read files under the listed paths |
| `raw_network` | ICMP / ping |
| `secrets` | Documents config keys expected to be backed by environment variables (does not grant additional access; used for display and `slate check`) |
| `storage` | Sandboxed key-value persistence via `store_get` / `store_set` |
| `system` | System-information host functions |

Wildcard network permissions (`network = ["*"]`) are rejected.

**Install prompt example:**

```
slate/weather v1.2.0 requests the following permissions:
  Network access: api.openweathermap.org
  Secrets: api_key
Approve? [y/N]
```

### Permission re-prompting on update

When a plugin is updated, Slate compares the new version's permission set to the previously
approved one (stored as a hash in the lockfile). A prompt is shown **only when the new version
requests something it did not request before** — new network hosts, new exec targets, enabling
storage or raw_network. If permissions stayed the same or were reduced, no prompt is shown. Use
`--yes` to skip the prompt.

### Checksum pinning

The `index.toml` for every version includes a `sha256` field (64 lowercase hex characters) for
the WASM module. At install time, Slate fetches the per-version `.slate.toml` manifest and
verifies that the downloaded bytes match its `sha256` before writing the file to disk. If the
bytes do not match, the install fails with a clear error and nothing is written.

This means:

- A compromised CDN that serves a different binary will be rejected.
- Re-installing from the lockfile (`--locked`) uses the pinned checksum, not a fresh resolution.

### The `--locked` flag

`slate install --locked` tells the installer to reproduce exactly what the lockfile says: it does
not fetch registry indexes, does not re-resolve versions, and rejects any plugin whose lockfile
entry is missing. This is the right flag to use in CI or on production machines where you want
to guarantee no version drift.

## Publishing a Plugin

### Step 1 — Build and package

From your plugin's source directory (after building the WASM module):

```bash
cargo build --target wasm32-wasip1 --release
slate package --publisher <your-namespace>
```

`slate package` reads `plugin.toml`, computes the SHA256 of the built `.wasm` file, and writes
two files to `dist/`:

- `<name>-<version>.wasm` — the module to upload
- `<name>-<version>.slate.toml` — the published manifest

### Step 2 — Upload artifacts

Upload both files to a web-accessible location (GitHub Releases, S3, any static host). Note the
base URL — you will need it in the next step.

### Step 3 — Add the version to a registry checkout

Clone (or fork) the registry repository, then:

```bash
slate publish --registry ./registry --base-url https://cdn.example.com/plugins
```

Or for a plugin in a non-current directory:

```bash
slate publish my-plugin/ --registry ./registry --base-url https://cdn.example.com/plugins
```

This adds (or updates) `registry/plugins/<publisher>/<name>.toml` with the new version block.
It does **not** touch any other plugin file, so concurrent submissions for different plugins
never conflict.

### Step 4 — Regenerate `index.toml` and open a PR

```bash
slate registry build ./registry
```

Commit both the updated plugin file and the regenerated `index.toml`, then open a pull request.
The registry's CI will verify the plugin file format and that `index.toml` is up to date.

### Registry checkout layout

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

See [`registry/README.md`](../registry/README.md) for the file formats and instructions for
claiming a publisher namespace in the official registry.

## Hosting Your Own Registry

A registry is just static files. Minimum requirements:

1. A `registry.toml` with a `name` (lowercase letters, digits, `-`, `_` only) and optional
   `description`.
2. A `publishers/<namespace>.toml` for each publisher namespace.
3. A `plugins/<publisher>/<name>.toml` for each plugin.
4. An `index.toml` generated by `slate registry build`.

Serve `index.toml` at any stable HTTP(S) URL and tell your users to add:

```bash
slate registry add myorg https://registry.myorg.example/index.toml
```

or add it to their `slate.toml`:

```toml
[[registry]]
name = "myorg"
url  = "https://registry.myorg.example/index.toml"
```

Plugins from your registry are then referenced as `plugin:myorg/<publisher>/<name>`.

There is no authentication layer — registry access is as public or private as whatever hosts
`index.toml`. For internal use, a private S3 bucket or a private git repo with CI-generated
`index.toml` works fine.
