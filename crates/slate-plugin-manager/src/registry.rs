//! Registry index parsing and search.
//!
//! A registry is a static file host (typically a git repo) serving `index.toml`: the
//! full catalog of plugins and every version each has published. Listing versions
//! inline means update checks are a single cached fetch per registry rather than an
//! API call per plugin.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::manifest::validate_ident;
use crate::perms::PermissionSet;
use slate_plugin_sdk::Permissions;

/// The index schema version this build understands.
pub const INDEX_SCHEMA_VERSION: u32 = 1;

/// Registry metadata, mirrored from the registry's `registry.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryMeta {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub generated_at: Option<String>,
}

fn default_schema_version() -> u32 {
    INDEX_SCHEMA_VERSION
}

/// A parsed registry index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    pub registry: RegistryMeta,
    #[serde(default, rename = "plugin")]
    pub plugins: Vec<RegistryPlugin>,
}

/// One plugin in a registry, with all of its published versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryPlugin {
    /// Namespaced identifier: `<publisher>/<name>`.
    pub name: String,
    pub publisher: String,
    pub description: String,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, rename = "version")]
    pub versions: Vec<RegistryVersion>,
}

/// One published version of a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryVersion {
    pub version: String,
    /// URL of the wasm module.
    pub artifact: String,
    /// URL of the published manifest describing the module.
    pub manifest: String,
    pub sha256: String,
    #[serde(default = "default_slate_api")]
    pub slate_api: u32,
    /// Supported operating systems. Empty means "any".
    #[serde(default)]
    pub os: Vec<String>,
    /// Mirrored from the manifest so `info`/`search` can show permissions without a
    /// network fetch. The manifest remains authoritative at install time.
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub yanked: bool,
    #[serde(default)]
    pub yank_reason: Option<String>,
}

fn default_slate_api() -> u32 {
    crate::manifest::SLATE_API_VERSION
}

impl RegistryVersion {
    /// Whether this version declares support for the given OS.
    pub fn supports_os(&self, os: &str) -> bool {
        self.os.is_empty() || self.os.iter().any(|o| o == os)
    }

    /// Whether this build's host ABI can run the version.
    pub fn is_compatible_api(&self) -> bool {
        self.slate_api <= crate::manifest::SLATE_API_VERSION
    }

    /// Whether the version is installable on this host right now.
    pub fn is_installable(&self, os: &str) -> bool {
        !self.yanked && self.supports_os(os) && self.is_compatible_api()
    }

    /// Canonical permission set for display and diffing.
    pub fn permission_set(&self) -> PermissionSet {
        PermissionSet::from_declared(&self.permissions)
    }
}

impl RegistryPlugin {
    /// Short name without the publisher prefix.
    pub fn short_name(&self) -> &str {
        self.name
            .split_once('/')
            .map(|(_, name)| name)
            .unwrap_or(&self.name)
    }

    /// Look up an exact version, yanked or not.
    pub fn version(&self, version: &str) -> Option<&RegistryVersion> {
        self.versions.iter().find(|v| v.version == version)
    }

    /// The newest version installable on this host.
    ///
    /// Versions are stored newest-first, so this is the first installable entry.
    /// Yanked, OS-incompatible, and future-ABI versions are skipped.
    pub fn latest_installable(&self, os: &str) -> Option<&RegistryVersion> {
        self.versions.iter().find(|v| v.is_installable(os))
    }

    fn matches(&self, query: &str) -> bool {
        let query = query.to_lowercase();
        self.name.to_lowercase().contains(&query)
            || self.publisher.to_lowercase().contains(&query)
            || self.description.to_lowercase().contains(&query)
            || self.tags.iter().any(|t| t.to_lowercase().contains(&query))
    }

    /// Check invariants for a single plugin entry.
    pub fn validate(&self) -> Result<()> {
        validate_ident("publisher", &self.publisher)?;

        let Some((publisher, short_name)) = self.name.split_once('/') else {
            bail!(
                "Plugin name {:?} must be namespaced as '<publisher>/<name>'",
                self.name
            );
        };
        validate_ident("name", short_name)?;

        if publisher != self.publisher {
            bail!(
                "Plugin {:?} declares publisher {:?}, which does not match its namespaced name",
                self.name,
                self.publisher
            );
        }

        let mut seen: Vec<&str> = Vec::new();
        for version in &self.versions {
            if version.version.trim().is_empty() {
                bail!(
                    "Plugin {:?} has a version with an empty version string",
                    self.name
                );
            }
            if seen.contains(&version.version.as_str()) {
                bail!(
                    "Plugin {:?} lists version {:?} more than once",
                    self.name,
                    version.version
                );
            }
            seen.push(&version.version);
        }
        Ok(())
    }
}

impl Registry {
    /// Parse an index, rejecting schema versions this build can't read.
    pub fn parse(content: &str) -> Result<Self> {
        let registry: Self = toml::from_str(content).context("Failed to parse registry index")?;
        registry.validate()?;
        Ok(registry)
    }

    /// Serialize the index to TOML.
    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).context("Failed to serialize registry index")
    }

    /// Check invariants that serde alone can't express.
    pub fn validate(&self) -> Result<()> {
        if self.registry.schema_version > INDEX_SCHEMA_VERSION {
            bail!(
                "Registry '{}' uses index schema version {} which is newer than supported version {}. Upgrade slate.",
                self.registry.name,
                self.registry.schema_version,
                INDEX_SCHEMA_VERSION
            );
        }
        validate_ident("registry name", &self.registry.name)?;

        for plugin in &self.plugins {
            plugin.validate()?;
        }
        Ok(())
    }

    /// Find a plugin by its namespaced `<publisher>/<name>` identifier.
    pub fn plugin(&self, qualified_name: &str) -> Option<&RegistryPlugin> {
        self.plugins.iter().find(|p| p.name == qualified_name)
    }

    /// Plugins matching a free-text query across name, publisher, description, tags.
    pub fn search(&self, query: &str) -> Vec<&RegistryPlugin> {
        self.plugins.iter().filter(|p| p.matches(query)).collect()
    }

    /// Every plugin whose short name matches, regardless of publisher.
    ///
    /// Used to turn an unqualified name into an actionable "did you mean" error.
    pub fn plugins_named(&self, short_name: &str) -> Vec<&RegistryPlugin> {
        self.plugins
            .iter()
            .filter(|p| p.short_name() == short_name)
            .collect()
    }
}

#[cfg(test)]
pub(crate) fn sample_index() -> String {
    r#"
[registry]
name = "official"
description = "Official Slate plugin registry"
schema_version = 1
generated_at = "2026-08-17T00:00:00Z"

[[plugin]]
name = "slate/weather"
publisher = "slate"
description = "Current conditions and forecast"
homepage = "https://example.test/weather"
license = "MIT"
authors = ["ada@example.com"]
tags = ["forecast", "weather"]

  [[plugin.version]]
  version = "1.2.0"
  artifact = "https://example.test/weather-1.2.0.wasm"
  manifest = "https://example.test/weather-1.2.0.slate.toml"
  sha256 = "aaaa"
  slate_api = 1
  os = ["linux", "macos", "windows"]
  permissions = { network = ["api.openweathermap.org"], secrets = ["api_key"] }
  yanked = false

  [[plugin.version]]
  version = "1.1.0"
  artifact = "https://example.test/weather-1.1.0.wasm"
  manifest = "https://example.test/weather-1.1.0.slate.toml"
  sha256 = "bbbb"
  os = ["linux", "macos", "windows"]
  yanked = true
  yank_reason = "Leaked the API key"

[[plugin]]
name = "ada/istats"
publisher = "ada"
description = "Mac temperature and fan speeds"
tags = ["hardware", "sensors"]

  [[plugin.version]]
  version = "2.0.0"
  artifact = "https://example.test/istats-2.0.0.wasm"
  manifest = "https://example.test/istats-2.0.0.slate.toml"
  sha256 = "cccc"
  os = ["macos"]
  permissions = { exec = ["istats"] }

[[plugin]]
name = "ada/future"
publisher = "ada"
description = "Built against a newer host"

  [[plugin.version]]
  version = "9.0.0"
  artifact = "https://example.test/future-9.0.0.wasm"
  manifest = "https://example.test/future-9.0.0.slate.toml"
  sha256 = "dddd"
  slate_api = 99
"#
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> Registry {
        Registry::parse(&sample_index()).unwrap()
    }

    #[test]
    fn parses_multi_plugin_index() {
        let registry = registry();
        assert_eq!(registry.registry.name, "official");
        assert_eq!(registry.registry.schema_version, 1);
        assert_eq!(registry.plugins.len(), 3);
        assert_eq!(registry.plugins[0].name, "slate/weather");
        assert_eq!(registry.plugins[0].versions.len(), 2);
    }

    #[test]
    fn parses_registry_metadata_fields() {
        let registry = registry();
        assert_eq!(
            registry.registry.description.as_deref(),
            Some("Official Slate plugin registry")
        );
        assert_eq!(
            registry.registry.generated_at.as_deref(),
            Some("2026-08-17T00:00:00Z")
        );
    }

    #[test]
    fn plugin_lookup_uses_qualified_name() {
        let registry = registry();
        assert!(registry.plugin("slate/weather").is_some());
        assert!(registry.plugin("ada/weather").is_none());
        assert!(registry.plugin("weather").is_none());
    }

    #[test]
    fn short_name_strips_publisher_prefix() {
        let registry = registry();
        assert_eq!(
            registry.plugin("slate/weather").unwrap().short_name(),
            "weather"
        );
    }

    #[test]
    fn short_name_handles_unnamespaced_value() {
        let plugin = RegistryPlugin {
            name: "weather".to_string(),
            publisher: "slate".to_string(),
            description: String::new(),
            homepage: None,
            license: None,
            authors: Vec::new(),
            tags: Vec::new(),
            versions: Vec::new(),
        };
        assert_eq!(plugin.short_name(), "weather");
    }

    #[test]
    fn plugins_named_finds_across_publishers() {
        let registry = registry();
        let matches = registry.plugins_named("istats");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "ada/istats");
        assert!(registry.plugins_named("nonexistent").is_empty());
    }

    #[test]
    fn version_lookup_finds_exact_match_including_yanked() {
        let plugin = registry().plugin("slate/weather").unwrap().clone();
        assert_eq!(plugin.version("1.2.0").unwrap().sha256, "aaaa");
        assert!(plugin.version("1.1.0").unwrap().yanked);
        assert!(plugin.version("3.0.0").is_none());
    }

    #[test]
    fn latest_installable_skips_yanked_versions() {
        let plugin = registry().plugin("slate/weather").unwrap().clone();
        let latest = plugin.latest_installable("linux").unwrap();
        assert_eq!(latest.version, "1.2.0");
    }

    #[test]
    fn latest_installable_filters_by_os() {
        let plugin = registry().plugin("ada/istats").unwrap().clone();
        assert!(plugin.latest_installable("macos").is_some());
        assert!(plugin.latest_installable("linux").is_none());
    }

    #[test]
    fn latest_installable_skips_future_api_versions() {
        let plugin = registry().plugin("ada/future").unwrap().clone();
        assert!(plugin.latest_installable("linux").is_none());
    }

    #[test]
    fn version_defaults_apply() {
        let plugin = registry().plugin("ada/istats").unwrap().clone();
        let version = plugin.version("2.0.0").unwrap();
        assert_eq!(version.slate_api, crate::manifest::SLATE_API_VERSION);
        assert!(!version.yanked);
        assert!(version.yank_reason.is_none());
    }

    #[test]
    fn version_permissions_are_exposed_as_a_set() {
        let plugin = registry().plugin("ada/istats").unwrap().clone();
        let set = plugin.version("2.0.0").unwrap().permission_set();
        assert_eq!(set.exec, vec!["istats"]);
    }

    #[test]
    fn supports_os_treats_empty_list_as_any() {
        let plugin = registry().plugin("ada/future").unwrap().clone();
        assert!(plugin.version("9.0.0").unwrap().supports_os("plan9"));
    }

    #[test]
    fn yank_reason_is_preserved() {
        let plugin = registry().plugin("slate/weather").unwrap().clone();
        assert_eq!(
            plugin.version("1.1.0").unwrap().yank_reason.as_deref(),
            Some("Leaked the API key")
        );
    }

    #[test]
    fn search_matches_name_publisher_description_and_tags() {
        let registry = registry();
        assert_eq!(registry.search("weather").len(), 1);
        assert_eq!(registry.search("ada").len(), 2);
        assert_eq!(registry.search("forecast").len(), 1);
        assert_eq!(registry.search("sensors").len(), 1);
        assert!(registry.search("kubernetes").is_empty());
    }

    #[test]
    fn search_is_case_insensitive() {
        let registry = registry();
        assert_eq!(registry.search("WEATHER").len(), 1);
    }

    #[test]
    fn round_trips_through_toml() {
        let original = registry();
        let encoded = original.to_toml().unwrap();
        let decoded = Registry::parse(&encoded).unwrap();
        assert_eq!(original, decoded);
    }

    #[test]
    fn rejects_newer_index_schema() {
        let err = Registry::parse(
            r#"
            [registry]
            name = "official"
            schema_version = 99
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("newer than supported"));
    }

    #[test]
    fn rejects_invalid_registry_name() {
        let err = Registry::parse(
            r#"
            [registry]
            name = "Official Registry"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("Invalid registry name"));
    }

    #[test]
    fn rejects_unnamespaced_plugin_name() {
        let err = Registry::parse(
            r#"
            [registry]
            name = "official"

            [[plugin]]
            name = "weather"
            publisher = "slate"
            description = "d"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("must be namespaced"));
    }

    #[test]
    fn rejects_publisher_mismatch() {
        let err = Registry::parse(
            r#"
            [registry]
            name = "official"

            [[plugin]]
            name = "ada/weather"
            publisher = "slate"
            description = "d"
            "#,
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("does not match its namespaced name"));
    }

    #[test]
    fn rejects_duplicate_versions() {
        let err = Registry::parse(
            r#"
            [registry]
            name = "official"

            [[plugin]]
            name = "slate/weather"
            publisher = "slate"
            description = "d"

              [[plugin.version]]
              version = "1.0.0"
              artifact = "a"
              manifest = "m"
              sha256 = "s"

              [[plugin.version]]
              version = "1.0.0"
              artifact = "a"
              manifest = "m"
              sha256 = "s"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("more than once"));
    }

    #[test]
    fn rejects_empty_version_string() {
        let err = Registry::parse(
            r#"
            [registry]
            name = "official"

            [[plugin]]
            name = "slate/weather"
            publisher = "slate"
            description = "d"

              [[plugin.version]]
              version = "  "
              artifact = "a"
              manifest = "m"
              sha256 = "s"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("empty version string"));
    }

    #[test]
    fn rejects_invalid_publisher_ident() {
        let err = Registry::parse(
            r#"
            [registry]
            name = "official"

            [[plugin]]
            name = "Ada/weather"
            publisher = "Ada"
            description = "d"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("Invalid publisher"));
    }

    #[test]
    fn rejects_malformed_toml() {
        let err = Registry::parse("= = =").unwrap_err();
        assert!(err.to_string().contains("Failed to parse registry index"));
    }

    #[test]
    fn empty_registry_is_valid() {
        let registry = Registry::parse(
            r#"
            [registry]
            name = "empty"
            "#,
        )
        .unwrap();
        assert!(registry.plugins.is_empty());
        assert_eq!(registry.registry.schema_version, INDEX_SCHEMA_VERSION);
        assert!(registry.search("anything").is_empty());
    }
}
