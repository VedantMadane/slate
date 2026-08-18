//! Plugin management operations shared by the CLI and the in-app marketplace.
//!
//! Both surfaces drive the same functions here, so there is one code path to test
//! and no way for the two interfaces to disagree about what an install does.

use anyhow::{bail, Context, Result};
use std::collections::HashMap;

use slate_core::config::{RegistryEntry, SlateConfig};
use slate_plugin_manager::cache::RegistryCache;
use slate_plugin_manager::install::{InstalledPlugin, PluginInstaller};
use slate_plugin_manager::lockfile::Lockfile;
use slate_plugin_manager::manifest::PublishedManifest;
use slate_plugin_manager::perms::PermissionSet;
use slate_plugin_manager::registry::Registry;
use slate_plugin_manager::resolver::{self, PluginRef, Resolved, VersionReq};

/// A plugin argument as typed on the command line: a qualified reference with an
/// optional `@version` suffix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginArg {
    pub plugin_ref: PluginRef,
    pub version: VersionReq,
}

impl PluginArg {
    /// Parse `[plugin:]<registry>/<publisher>/<name>[@<version>]`.
    ///
    /// The `plugin:` prefix is accepted so users can paste the exact reference
    /// that `slate search` and the config file use.
    pub fn parse(value: &str) -> Result<Self> {
        let (reference, version) = match value.split_once('@') {
            Some((reference, version)) => (reference, Some(version)),
            None => (value, None),
        };
        let reference = reference.strip_prefix("plugin:").unwrap_or(reference);
        Ok(Self {
            plugin_ref: PluginRef::parse_qualified(reference)?,
            version: VersionReq::parse(version)?,
        })
    }
}

/// Load every configured registry index, reporting per-registry failures rather
/// than aborting: one unreachable private registry shouldn't break the official one.
pub async fn load_registries(
    config: &SlateConfig,
    cache: &RegistryCache,
    refresh: bool,
) -> (HashMap<String, Registry>, Vec<(String, String)>) {
    let mut loaded = HashMap::new();
    let mut problems = Vec::new();

    for entry in config.effective_registries() {
        match cache.get(&entry.name, &entry.url, refresh).await {
            Ok(registry) => {
                loaded.insert(entry.name, registry);
            }
            Err(e) => problems.push((entry.name, format!("{e:#}"))),
        }
    }
    (loaded, problems)
}

/// Load exactly one configured registry.
pub async fn load_registry(
    config: &SlateConfig,
    cache: &RegistryCache,
    name: &str,
    refresh: bool,
) -> Result<Registry> {
    let entry = find_registry(config, name)?;
    cache.get(&entry.name, &entry.url, refresh).await
}

fn find_registry(config: &SlateConfig, name: &str) -> Result<RegistryEntry> {
    config.registry(name).with_context(|| {
        let names = config
            .effective_registries()
            .into_iter()
            .map(|r| r.name)
            .collect::<Vec<_>>()
            .join(", ");
        format!("Registry '{name}' is not configured. Configured registries: {names}")
    })
}

/// What an install would do, computed before anything is downloaded.
///
/// Holding the manifest and permission decision separately from the download is
/// what lets both surfaces prompt the user before any code is fetched.
pub struct InstallPlan {
    pub resolved: Resolved,
    pub manifest: PublishedManifest,
    pub permissions: PermissionSet,
    /// Permissions already approved for an installed version, when updating.
    pub previous_permissions: Option<PermissionSet>,
}

impl InstallPlan {
    /// Whether this plugin is already installed at the planned version with the
    /// same permissions, making the install a no-op.
    pub fn is_noop(&self, lockfile: &Lockfile) -> bool {
        lockfile.get(&self.reference()).is_some_and(|locked| {
            locked.version == self.manifest.version
                && locked.permissions_hash == self.permissions.hash()
        })
    }

    /// The qualified reference this plan installs.
    pub fn reference(&self) -> String {
        self.resolved.plugin_ref.to_config_string()
    }

    /// Whether the user must confirm before this install proceeds.
    ///
    /// A first install always asks. An update asks only when the new version wants
    /// capabilities the approved one did not: dropping access is strictly safer.
    pub fn needs_confirmation(&self) -> bool {
        match &self.previous_permissions {
            None => !self.permissions.is_empty(),
            Some(previous) => self.permissions.diff(previous).has_additions(),
        }
    }
}

/// Resolve a plugin and fetch its manifest, without downloading the module.
pub async fn plan_install(
    plugin_ref: &PluginRef,
    version: &VersionReq,
    registry: &Registry,
    installer: &PluginInstaller,
    lockfile: &Lockfile,
) -> Result<InstallPlan> {
    let resolved = resolver::resolve(plugin_ref, registry, version, resolver::current_os())?;
    let manifest = installer.fetch_manifest(&resolved).await?;
    let permissions = manifest.permission_set();

    let previous_permissions = lockfile.get(&plugin_ref.to_config_string()).and_then(|_| {
        installer
            .installed_permissions(&plugin_ref.publisher, &plugin_ref.name)
            .ok()
    });

    Ok(InstallPlan {
        resolved,
        manifest,
        permissions,
        previous_permissions,
    })
}

/// Download and install a planned plugin, updating the lockfile.
pub async fn apply_install(
    plan: &InstallPlan,
    installer: &PluginInstaller,
    lockfile: &mut Lockfile,
) -> Result<InstalledPlugin> {
    let installed = installer.install(&plan.resolved, &plan.manifest).await?;
    lockfile.lock(&installed.reference, installed.to_locked());
    Ok(installed)
}

/// Reinstall everything the lockfile pins, without re-resolving.
pub async fn install_locked(
    lockfile: &Lockfile,
    installer: &PluginInstaller,
) -> Result<Vec<InstalledPlugin>> {
    let mut installed = Vec::new();
    for (reference, locked) in &lockfile.plugins {
        let manifest = installer
            .installed_manifest(publisher_of(&locked.name)?, name_of(&locked.name)?)
            .with_context(|| {
                format!("'{reference}' is locked but not installed; run `slate install` first")
            })?;
        installed.push(
            installer
                .install_locked(reference, locked, &manifest)
                .await?,
        );
    }
    Ok(installed)
}

/// Every registry-sourced plugin declared in the config.
pub fn declared_plugins(config: &SlateConfig) -> Result<Vec<PluginRef>> {
    let mut refs = Vec::new();
    for entry in &config.widget {
        if !is_registry_source(&entry.widget_type) {
            continue;
        }
        refs.push(PluginRef::parse(&entry.widget_type)?);
    }
    Ok(refs)
}

/// Whether a widget type refers to a registry-sourced plugin.
pub fn is_registry_source(widget_type: &str) -> bool {
    widget_type.starts_with("plugin:")
}

/// Remove an installed plugin and unlock it.
pub fn remove_plugin(
    reference: &str,
    installer: &PluginInstaller,
    lockfile: &mut Lockfile,
) -> Result<()> {
    let (publisher, name) = match PluginRef::parse_qualified(reference.strip_prefix("plugin:").unwrap_or(reference)) {
        Ok(plugin_ref) => (plugin_ref.publisher, plugin_ref.name),
        // Also accept a bare <publisher>/<name>, since that is what `list` prints.
        Err(_) => match reference.split_once('/') {
            Some((publisher, name)) if !publisher.is_empty() && !name.is_empty() => {
                (publisher.to_string(), name.to_string())
            }
            _ => bail!(
                "Plugin reference {reference:?} must be '<registry>/<publisher>/<name>' or '<publisher>/<name>'"
            ),
        },
    };

    installer.remove(&publisher, &name)?;

    let qualified = format!("{publisher}/{name}");
    let to_unlock: Vec<String> = lockfile
        .plugins
        .iter()
        .filter(|(key, locked)| locked.name == qualified || key.as_str() == reference)
        .map(|(key, _)| key.clone())
        .collect();

    if to_unlock.is_empty() {
        bail!("Plugin '{reference}' is not installed");
    }
    for key in to_unlock {
        lockfile.unlock(&key);
    }
    Ok(())
}

fn publisher_of(qualified: &str) -> Result<&str> {
    qualified
        .split_once('/')
        .map(|(publisher, _)| publisher)
        .with_context(|| format!("Plugin identifier {qualified:?} is not '<publisher>/<name>'"))
}

fn name_of(qualified: &str) -> Result<&str> {
    qualified
        .split_once('/')
        .map(|(_, name)| name)
        .with_context(|| format!("Plugin identifier {qualified:?} is not '<publisher>/<name>'"))
}

/// A search hit across all configured registries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub registry: String,
    /// Namespaced `<publisher>/<name>`.
    pub name: String,
    pub description: String,
    pub latest_version: Option<String>,
    pub installed_version: Option<String>,
}

impl SearchHit {
    /// The config string a user would paste to use this plugin.
    pub fn reference(&self) -> String {
        format!("plugin:{}/{}", self.registry, self.name)
    }
}

/// Search every loaded registry, annotating hits with install state.
pub fn search(
    registries: &HashMap<String, Registry>,
    lockfile: &Lockfile,
    query: &str,
    os: &str,
) -> Vec<SearchHit> {
    let mut names: Vec<&String> = registries.keys().collect();
    names.sort();

    let mut hits = Vec::new();
    for registry_name in names {
        let registry = &registries[registry_name];
        for plugin in registry.search(query) {
            let reference = format!("plugin:{registry_name}/{}", plugin.name);
            hits.push(SearchHit {
                registry: registry_name.clone(),
                name: plugin.name.clone(),
                description: plugin.description.clone(),
                latest_version: plugin.latest_installable(os).map(|v| v.version.clone()),
                installed_version: lockfile.get(&reference).map(|l| l.version.clone()),
            });
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use slate_plugin_manager::lockfile::LockedPlugin;
    use slate_plugin_manager::registry::Registry;
    use tempfile::TempDir;

    fn sample_registry() -> Registry {
        Registry::parse(
            r#"
[registry]
name = "official"

[[plugin]]
name = "slate/weather"
publisher = "slate"
description = "Weather forecast"
tags = ["weather"]

  [[plugin.version]]
  version = "1.2.0"
  artifact = "https://example.test/w.wasm"
  manifest = "https://example.test/w.slate.toml"
  sha256 = "aaaa"

[[plugin]]
name = "ada/istats"
publisher = "ada"
description = "Mac sensors"

  [[plugin.version]]
  version = "2.0.0"
  artifact = "https://example.test/i.wasm"
  manifest = "https://example.test/i.slate.toml"
  sha256 = "cccc"
  os = ["macos"]
"#,
        )
        .unwrap()
    }

    fn registries() -> HashMap<String, Registry> {
        let mut map = HashMap::new();
        map.insert("official".to_string(), sample_registry());
        map
    }

    fn locked(name: &str, version: &str) -> LockedPlugin {
        LockedPlugin {
            registry: "official".to_string(),
            name: name.to_string(),
            version: version.to_string(),
            artifact_url: "https://example.test/w.wasm".to_string(),
            sha256: "aaaa".to_string(),
            permissions_hash: PermissionSet::default().hash(),
        }
    }

    /// A registry plus installer whose artifact/manifest URLs are local files, so
    /// the full plan → install path can be exercised without a network.
    fn install_fixture() -> (TempDir, Registry, PluginInstaller) {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        let wasm = b"\0asm\x01\0\0\0";
        let wasm_path = root.join("weather.wasm");
        std::fs::write(&wasm_path, wasm).unwrap();
        let sha = slate_plugin_manager::manifest::sha256_hex(wasm);

        let permissions = slate_plugin_sdk::Permissions {
            network: vec!["api.openweathermap.org".to_string()],
            ..Default::default()
        };

        let manifest = slate_plugin_manager::manifest::PublishedManifest {
            schema_version: 1,
            publisher: "slate".to_string(),
            name: "weather".to_string(),
            version: "1.2.0".to_string(),
            description: "Weather".to_string(),
            authors: vec![],
            license: None,
            homepage: None,
            slate_api: 1,
            os: vec![],
            sha256: sha.clone(),
            permissions,
        };
        let manifest_path = root.join("weather.slate.toml");
        std::fs::write(&manifest_path, manifest.to_toml().unwrap()).unwrap();

        let index = format!(
            r#"
[registry]
name = "official"

[[plugin]]
name = "slate/weather"
publisher = "slate"
description = "Weather"

  [[plugin.version]]
  version = "1.2.0"
  artifact = "{}"
  manifest = "{}"
  sha256 = "{sha}"
  permissions = {{ network = ["api.openweathermap.org"] }}
"#,
            wasm_path.display().to_string().replace('\\', "/"),
            manifest_path.display().to_string().replace('\\', "/"),
        );

        let registry = Registry::parse(&index).unwrap();
        let installer = PluginInstaller::new(root.join("plugins"));
        (dir, registry, installer)
    }

    #[tokio::test]
    async fn plan_install_reports_a_first_install_as_needing_confirmation() {
        let (_dir, registry, installer) = install_fixture();
        let plugin_ref = PluginRef::parse("plugin:official/slate/weather").unwrap();
        let lockfile = Lockfile::default();

        let plan = plan_install(
            &plugin_ref,
            &VersionReq::Latest,
            &registry,
            &installer,
            &lockfile,
        )
        .await
        .unwrap();

        assert_eq!(plan.manifest.version, "1.2.0");
        assert_eq!(plan.reference(), "plugin:official/slate/weather");
        assert!(plan.previous_permissions.is_none());
        assert!(
            plan.needs_confirmation(),
            "a first install requesting network access must be confirmed"
        );
        assert!(!plan.is_noop(&lockfile));
    }

    #[tokio::test]
    async fn apply_install_writes_files_and_locks_the_version() {
        let (_dir, registry, installer) = install_fixture();
        let plugin_ref = PluginRef::parse("plugin:official/slate/weather").unwrap();
        let mut lockfile = Lockfile::default();

        let plan = plan_install(
            &plugin_ref,
            &VersionReq::Latest,
            &registry,
            &installer,
            &lockfile,
        )
        .await
        .unwrap();
        let installed = apply_install(&plan, &installer, &mut lockfile)
            .await
            .unwrap();

        assert_eq!(installed.version, "1.2.0");
        assert!(installed.path.exists(), "wasm must be written");
        assert!(installed.manifest_path.exists(), "manifest must be written");
        assert_eq!(
            lockfile
                .get("plugin:official/slate/weather")
                .map(|l| l.version.clone()),
            Some("1.2.0".to_string())
        );
    }

    #[tokio::test]
    async fn reinstalling_the_same_version_is_a_noop_needing_no_confirmation() {
        let (_dir, registry, installer) = install_fixture();
        let plugin_ref = PluginRef::parse("plugin:official/slate/weather").unwrap();
        let mut lockfile = Lockfile::default();

        let plan = plan_install(
            &plugin_ref,
            &VersionReq::Latest,
            &registry,
            &installer,
            &lockfile,
        )
        .await
        .unwrap();
        apply_install(&plan, &installer, &mut lockfile)
            .await
            .unwrap();

        // Planning again now sees the installed manifest as previously approved.
        let replan = plan_install(
            &plugin_ref,
            &VersionReq::Latest,
            &registry,
            &installer,
            &lockfile,
        )
        .await
        .unwrap();

        assert!(replan.previous_permissions.is_some());
        assert!(
            !replan.needs_confirmation(),
            "unchanged permissions must not re-prompt"
        );
        assert!(replan.is_noop(&lockfile));
    }

    #[tokio::test]
    async fn install_locked_reinstalls_from_the_lockfile() {
        let (_dir, registry, installer) = install_fixture();
        let plugin_ref = PluginRef::parse("plugin:official/slate/weather").unwrap();
        let mut lockfile = Lockfile::default();

        let plan = plan_install(
            &plugin_ref,
            &VersionReq::Latest,
            &registry,
            &installer,
            &lockfile,
        )
        .await
        .unwrap();
        apply_install(&plan, &installer, &mut lockfile)
            .await
            .unwrap();

        let reinstalled = install_locked(&lockfile, &installer).await.unwrap();
        assert_eq!(reinstalled.len(), 1);
        assert_eq!(reinstalled[0].version, "1.2.0");
    }

    #[tokio::test]
    async fn install_locked_errors_when_the_plugin_is_not_installed() {
        let dir = TempDir::new().unwrap();
        let installer = PluginInstaller::new(dir.path().to_path_buf());
        let mut lockfile = Lockfile::default();
        lockfile.lock(
            "plugin:official/slate/weather",
            locked("slate/weather", "1.2.0"),
        );

        let error = install_locked(&lockfile, &installer).await.unwrap_err();
        assert!(format!("{error:#}").contains("not installed"));
    }

    #[test]
    fn plugin_arg_parses_reference_without_version() {
        let arg = PluginArg::parse("official/slate/weather").unwrap();
        assert_eq!(arg.plugin_ref.registry, "official");
        assert_eq!(arg.plugin_ref.publisher, "slate");
        assert_eq!(arg.plugin_ref.name, "weather");
        assert_eq!(arg.version, VersionReq::Latest);
    }

    #[test]
    fn plugin_arg_parses_pinned_version() {
        let arg = PluginArg::parse("official/slate/weather@1.2.0").unwrap();
        assert_eq!(arg.version, VersionReq::Exact("1.2.0".to_string()));
    }

    #[test]
    fn plugin_arg_accepts_the_plugin_prefix_printed_by_search() {
        // `slate search` prints `plugin:<registry>/<publisher>/<name>`, so pasting
        // that straight into `slate install` must work.
        let arg = PluginArg::parse("plugin:official/slate/weather").unwrap();
        assert_eq!(arg.plugin_ref.registry, "official");
        assert_eq!(arg.plugin_ref.name, "weather");

        let pinned = PluginArg::parse("plugin:official/slate/weather@1.2.0").unwrap();
        assert_eq!(pinned.version, VersionReq::Exact("1.2.0".to_string()));
    }

    #[test]
    fn remove_plugin_accepts_the_plugin_prefix() {
        let dir = TempDir::new().unwrap();
        let installer = PluginInstaller::new(dir.path().to_path_buf());
        let mut lockfile = Lockfile::default();
        lockfile.lock(
            "plugin:official/slate/weather",
            locked("slate/weather", "1.2.0"),
        );

        remove_plugin("plugin:official/slate/weather", &installer, &mut lockfile).unwrap();
        assert!(lockfile.plugins.is_empty());
    }

    #[test]
    fn plugin_arg_rejects_unqualified_name() {
        let err = PluginArg::parse("weather").unwrap_err();
        assert!(err.to_string().contains("must be fully qualified"));
    }

    #[test]
    fn plugin_arg_rejects_range_version() {
        let err = PluginArg::parse("official/slate/weather@^1.0").unwrap_err();
        assert!(err.to_string().contains("only supports exact versions"));
    }

    #[test]
    fn is_registry_source_only_matches_plugin_scheme() {
        assert!(is_registry_source("plugin:official/slate/weather"));
        assert!(!is_registry_source("builtin:clock"));
        assert!(!is_registry_source("lua:~/x.lua"));
        assert!(!is_registry_source("wasm:./x.wasm"));
    }

    #[test]
    fn declared_plugins_collects_registry_sources_only() {
        let config = SlateConfig::parse(
            r#"
[[widget]]
type = "builtin:resource_usage"
position = { row = 0, col = 0 }

[[widget]]
type = "plugin:official/slate/weather"
position = { row = 0, col = 1 }

[[widget]]
type = "lua:~/script.lua"
position = { row = 1, col = 0 }
"#,
        )
        .unwrap();

        let refs = declared_plugins(&config).unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].name, "weather");
    }

    #[test]
    fn declared_plugins_rejects_an_underqualified_reference() {
        let config = SlateConfig::parse(
            r#"
[[widget]]
type = "plugin:weather"
position = { row = 0, col = 0 }
"#,
        )
        .unwrap();

        let err = declared_plugins(&config).unwrap_err();
        assert!(err.to_string().contains("must be fully qualified"));
    }

    #[test]
    fn search_annotates_hits_with_install_state() {
        let mut lockfile = Lockfile::default();
        lockfile.lock(
            "plugin:official/slate/weather",
            locked("slate/weather", "1.2.0"),
        );

        let hits = search(&registries(), &lockfile, "weather", "linux");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "slate/weather");
        assert_eq!(hits[0].latest_version.as_deref(), Some("1.2.0"));
        assert_eq!(hits[0].installed_version.as_deref(), Some("1.2.0"));
        assert_eq!(hits[0].reference(), "plugin:official/slate/weather");
    }

    #[test]
    fn search_reports_uninstalled_plugins() {
        let hits = search(&registries(), &Lockfile::default(), "weather", "linux");
        assert!(hits[0].installed_version.is_none());
    }

    #[test]
    fn search_reports_no_latest_when_os_is_unsupported() {
        let hits = search(&registries(), &Lockfile::default(), "istats", "linux");
        assert_eq!(hits.len(), 1);
        assert!(hits[0].latest_version.is_none());
    }

    #[test]
    fn search_returns_nothing_for_an_unmatched_query() {
        assert!(search(&registries(), &Lockfile::default(), "kubernetes", "linux").is_empty());
    }

    #[test]
    fn find_registry_errors_with_configured_names() {
        let config = SlateConfig::parse("").unwrap();
        let err = find_registry(&config, "private").unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("is not configured"));
        assert!(message.contains("official"));
    }

    #[test]
    fn find_registry_finds_the_builtin_official_registry() {
        let config = SlateConfig::parse("").unwrap();
        assert_eq!(find_registry(&config, "official").unwrap().name, "official");
    }

    #[test]
    fn remove_plugin_accepts_a_qualified_reference() {
        let dir = TempDir::new().unwrap();
        let installer = PluginInstaller::new(dir.path().to_path_buf());
        let mut lockfile = Lockfile::default();
        lockfile.lock(
            "plugin:official/slate/weather",
            locked("slate/weather", "1.2.0"),
        );

        remove_plugin("official/slate/weather", &installer, &mut lockfile).unwrap();
        assert!(lockfile.plugins.is_empty());
    }

    #[test]
    fn remove_plugin_accepts_a_publisher_qualified_name() {
        let dir = TempDir::new().unwrap();
        let installer = PluginInstaller::new(dir.path().to_path_buf());
        let mut lockfile = Lockfile::default();
        lockfile.lock(
            "plugin:official/slate/weather",
            locked("slate/weather", "1.2.0"),
        );

        remove_plugin("slate/weather", &installer, &mut lockfile).unwrap();
        assert!(lockfile.plugins.is_empty());
    }

    #[test]
    fn remove_plugin_errors_when_not_installed() {
        let dir = TempDir::new().unwrap();
        let installer = PluginInstaller::new(dir.path().to_path_buf());
        let mut lockfile = Lockfile::default();

        let err = remove_plugin("slate/weather", &installer, &mut lockfile).unwrap_err();
        assert!(err.to_string().contains("is not installed"));
    }

    #[test]
    fn remove_plugin_rejects_a_bare_name() {
        let dir = TempDir::new().unwrap();
        let installer = PluginInstaller::new(dir.path().to_path_buf());
        let mut lockfile = Lockfile::default();

        let err = remove_plugin("weather", &installer, &mut lockfile).unwrap_err();
        assert!(err.to_string().contains("must be"));
    }

    #[test]
    fn publisher_and_name_split_qualified_identifiers() {
        assert_eq!(publisher_of("slate/weather").unwrap(), "slate");
        assert_eq!(name_of("slate/weather").unwrap(), "weather");
        assert!(publisher_of("weather").is_err());
        assert!(name_of("weather").is_err());
    }

    #[tokio::test]
    async fn load_registries_reports_unreachable_registries() {
        let dir = TempDir::new().unwrap();
        let cache = RegistryCache::new(dir.path().join("cache"));
        let config = SlateConfig::parse(&format!(
            r#"
[[registry]]
name = "official"
url = "{}"

[[registry]]
name = "broken"
url = "{}"
"#,
            write_index(&dir, "official.toml"),
            dir.path()
                .join("missing.toml")
                .display()
                .to_string()
                .replace('\\', "/"),
        ))
        .unwrap();

        let (loaded, problems) = load_registries(&config, &cache, false).await;
        assert_eq!(loaded.len(), 1);
        assert!(loaded.contains_key("official"));
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].0, "broken");
    }

    #[tokio::test]
    async fn load_registry_fetches_a_named_registry() {
        let dir = TempDir::new().unwrap();
        let cache = RegistryCache::new(dir.path().join("cache"));
        let config = SlateConfig::parse(&format!(
            r#"
[[registry]]
name = "official"
url = "{}"
"#,
            write_index(&dir, "official.toml")
        ))
        .unwrap();

        let registry = load_registry(&config, &cache, "official", false)
            .await
            .unwrap();
        assert_eq!(registry.plugins.len(), 2);
    }

    #[tokio::test]
    async fn load_registry_errors_for_unknown_name() {
        let dir = TempDir::new().unwrap();
        let cache = RegistryCache::new(dir.path().join("cache"));
        let config = SlateConfig::parse("").unwrap();

        let err = load_registry(&config, &cache, "nope", false)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("is not configured"));
    }

    fn write_index(dir: &TempDir, filename: &str) -> String {
        let path = dir.path().join(filename);
        std::fs::write(&path, sample_registry().to_toml().unwrap()).unwrap();
        path.display().to_string().replace('\\', "/")
    }
}
