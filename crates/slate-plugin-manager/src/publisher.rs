//! Publisher namespaces and registry index generation.
//!
//! A registry repo is the authored source of truth: one file per plugin under
//! `plugins/<publisher>/<name>.toml`, plus a publisher claim per namespace under
//! `publishers/<publisher>.toml`. `index.toml` is generated from those files so that
//! publishing a version touches exactly one file and submissions never conflict.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use crate::manifest::validate_ident;
use crate::registry::{Registry, RegistryMeta, RegistryPlugin, INDEX_SCHEMA_VERSION};

/// A claim on a publisher namespace.
///
/// Deliberately minimal: it answers "who may publish under this prefix, and who do
/// users contact". It must stay stable, because publishing a new plugin version
/// touches only that plugin's file, never this one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publisher {
    pub name: String,
    #[serde(default)]
    pub display_name: Option<String>,
    /// The GitHub account or org allowed to modify `plugins/<name>/**`.
    ///
    /// This is the load-bearing field: submission CI checks the PR author against it,
    /// which makes a claim proof-of-control rather than a wish.
    pub github_owner: String,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub contact: Option<String>,
    /// First-party badge. CODEOWNERS-guarded so a submitter cannot self-declare.
    #[serde(default)]
    pub official: bool,
    #[serde(default)]
    pub claimed_at: Option<String>,
}

impl Publisher {
    /// Parse a publisher record from TOML.
    pub fn parse(content: &str) -> Result<Self> {
        let publisher: Self =
            toml::from_str(content).context("Failed to parse publisher record")?;
        publisher.validate()?;
        Ok(publisher)
    }

    /// Serialize to TOML.
    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).context("Failed to serialize publisher record")
    }

    /// Name shown in the UI, falling back to the namespace itself.
    pub fn label(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }

    fn validate(&self) -> Result<()> {
        validate_ident("publisher name", &self.name)?;
        if self.github_owner.trim().is_empty() {
            bail!("Publisher {:?} is missing a github_owner", self.name);
        }
        Ok(())
    }
}

/// A registry checkout: publisher claims plus per-plugin files.
#[derive(Debug, Clone, Default)]
pub struct RegistrySource {
    pub meta: Option<RegistryMeta>,
    pub publishers: BTreeMap<String, Publisher>,
    /// Keyed by qualified `<publisher>/<name>` so output ordering is deterministic.
    pub plugins: BTreeMap<String, RegistryPlugin>,
}

impl RegistrySource {
    /// Load a registry checkout from disk.
    pub fn load(root: &Path) -> Result<Self> {
        let mut source = Self::default();

        let registry_path = root.join("registry.toml");
        if registry_path.exists() {
            let content = std::fs::read_to_string(&registry_path)
                .with_context(|| format!("Failed to read {}", registry_path.display()))?;
            let meta: RegistryMeta =
                toml::from_str(&content).context("Failed to parse registry.toml")?;
            validate_ident("registry name", &meta.name)?;
            source.meta = Some(meta);
        }

        let publishers_dir = root.join("publishers");
        if publishers_dir.exists() {
            for entry in read_dir_sorted(&publishers_dir)? {
                if !is_toml_file(&entry) {
                    continue;
                }
                let content = std::fs::read_to_string(&entry)
                    .with_context(|| format!("Failed to read {}", entry.display()))?;
                let publisher = Publisher::parse(&content)
                    .with_context(|| format!("Invalid publisher record {}", entry.display()))?;

                let stem = file_stem(&entry);
                if stem != publisher.name {
                    bail!(
                        "Publisher record {} declares name {:?}, which does not match its filename",
                        entry.display(),
                        publisher.name
                    );
                }
                source.publishers.insert(publisher.name.clone(), publisher);
            }
        }

        let plugins_dir = root.join("plugins");
        if plugins_dir.exists() {
            for publisher_dir in read_dir_sorted(&plugins_dir)? {
                if !publisher_dir.is_dir() {
                    continue;
                }
                let publisher_name = file_stem(&publisher_dir);
                for entry in read_dir_sorted(&publisher_dir)? {
                    if !is_toml_file(&entry) {
                        continue;
                    }
                    let content = std::fs::read_to_string(&entry)
                        .with_context(|| format!("Failed to read {}", entry.display()))?;
                    let plugin = parse_plugin_file(&content)
                        .with_context(|| format!("Invalid plugin entry {}", entry.display()))?;

                    if plugin.publisher != publisher_name {
                        bail!(
                            "Plugin entry {} declares publisher {:?} but lives under 'plugins/{}/'",
                            entry.display(),
                            plugin.publisher,
                            publisher_name
                        );
                    }
                    let stem = file_stem(&entry);
                    if plugin.short_name() != stem {
                        bail!(
                            "Plugin entry {} declares name {:?}, which does not match its filename",
                            entry.display(),
                            plugin.name
                        );
                    }
                    source.plugins.insert(plugin.name.clone(), plugin);
                }
            }
        }

        Ok(source)
    }

    /// Verify every plugin's publisher namespace has been claimed.
    pub fn validate_publishers(&self) -> Result<()> {
        for plugin in self.plugins.values() {
            if !self.publishers.contains_key(&plugin.publisher) {
                bail!(
                    "Plugin {:?} uses unclaimed publisher namespace {:?}. Add publishers/{}.toml first.",
                    plugin.name,
                    plugin.publisher,
                    plugin.publisher
                );
            }
        }
        Ok(())
    }

    /// Build the aggregate index from the per-plugin files.
    pub fn build_index(&self, generated_at: Option<String>) -> Result<Registry> {
        self.validate_publishers()?;

        let meta = self.meta.clone().map(|meta| RegistryMeta {
            schema_version: INDEX_SCHEMA_VERSION,
            generated_at: generated_at.clone().or(meta.generated_at.clone()),
            ..meta
        });
        let Some(registry) = meta else {
            bail!("Registry checkout is missing registry.toml");
        };

        let index = Registry {
            registry,
            plugins: self.plugins.values().cloned().collect(),
        };
        index.validate()?;
        Ok(index)
    }

    /// Build the index and write it to `index.toml` in the checkout.
    pub fn write_index(&self, root: &Path, generated_at: Option<String>) -> Result<Registry> {
        let index = self.build_index(generated_at)?;
        let content = index.to_toml()?;
        std::fs::write(root.join("index.toml"), content)
            .with_context(|| format!("Failed to write {}", root.join("index.toml").display()))?;
        Ok(index)
    }
}

/// A per-plugin registry file holds exactly one `[[plugin]]` block, in the same
/// schema as the aggregate index, so generation is validate-then-concatenate.
fn parse_plugin_file(content: &str) -> Result<RegistryPlugin> {
    #[derive(Deserialize)]
    struct PluginFile {
        #[serde(default, rename = "plugin")]
        plugins: Vec<RegistryPlugin>,
    }

    let file: PluginFile = toml::from_str(content).context("Failed to parse plugin entry")?;
    match file.plugins.len() {
        1 => {
            let plugin = file.plugins.into_iter().next().expect("length checked");
            plugin.validate()?;
            Ok(plugin)
        }
        0 => bail!("Plugin entry contains no [[plugin]] block"),
        n => bail!("Plugin entry contains {n} [[plugin]] blocks, expected exactly 1"),
    }
}

fn read_dir_sorted(dir: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("Failed to read directory {}", dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .collect();
    entries.sort();
    Ok(entries)
}

fn is_toml_file(path: &Path) -> bool {
    path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("toml")
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn weather_entry() -> &'static str {
        r#"
[[plugin]]
name = "slate/weather"
publisher = "slate"
description = "Weather forecast"
tags = ["weather"]

  [[plugin.version]]
  version = "1.0.0"
  artifact = "https://example.test/w.wasm"
  manifest = "https://example.test/w.slate.toml"
  sha256 = "aaaa"
"#
    }

    fn slate_publisher() -> &'static str {
        r#"
name = "slate"
display_name = "Slate Core Team"
github_owner = "Seanstoppable"
official = true
claimed_at = "2026-08-17"
"#
    }

    fn registry_meta() -> &'static str {
        r#"
name = "official"
description = "Official registry"
"#
    }

    fn fixture() -> TempDir {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        write(&root.join("registry.toml"), registry_meta());
        write(&root.join("publishers/slate.toml"), slate_publisher());
        write(&root.join("plugins/slate/weather.toml"), weather_entry());
        dir
    }

    #[test]
    fn loads_a_registry_checkout() {
        let dir = fixture();
        let source = RegistrySource::load(dir.path()).unwrap();

        assert_eq!(source.meta.as_ref().unwrap().name, "official");
        assert_eq!(source.publishers.len(), 1);
        assert_eq!(source.plugins.len(), 1);
        assert!(source.plugins.contains_key("slate/weather"));
    }

    #[test]
    fn builds_an_index_from_plugin_files() {
        let dir = fixture();
        let source = RegistrySource::load(dir.path()).unwrap();
        let index = source
            .build_index(Some("2026-08-17T00:00:00Z".to_string()))
            .unwrap();

        assert_eq!(index.registry.name, "official");
        assert_eq!(
            index.registry.generated_at.as_deref(),
            Some("2026-08-17T00:00:00Z")
        );
        assert_eq!(index.plugins.len(), 1);
        assert_eq!(index.plugins[0].name, "slate/weather");
    }

    #[test]
    fn write_index_emits_parseable_toml() {
        let dir = fixture();
        let source = RegistrySource::load(dir.path()).unwrap();
        source.write_index(dir.path(), None).unwrap();

        let content = std::fs::read_to_string(dir.path().join("index.toml")).unwrap();
        let parsed = Registry::parse(&content).unwrap();
        assert_eq!(parsed.plugins.len(), 1);
        assert_eq!(parsed.plugins[0].versions[0].version, "1.0.0");
    }

    #[test]
    fn index_plugins_are_sorted_by_qualified_name() {
        let dir = fixture();
        write(
            &dir.path().join("publishers/ada.toml"),
            "name = \"ada\"\ngithub_owner = \"ada\"\n",
        );
        write(
            &dir.path().join("plugins/ada/istats.toml"),
            r#"
[[plugin]]
name = "ada/istats"
publisher = "ada"
description = "istats"
"#,
        );

        let source = RegistrySource::load(dir.path()).unwrap();
        let index = source.build_index(None).unwrap();
        assert_eq!(index.plugins[0].name, "ada/istats");
        assert_eq!(index.plugins[1].name, "slate/weather");
    }

    #[test]
    fn rejects_unclaimed_publisher_namespace() {
        let dir = fixture();
        write(
            &dir.path().join("plugins/ada/istats.toml"),
            r#"
[[plugin]]
name = "ada/istats"
publisher = "ada"
description = "istats"
"#,
        );

        let source = RegistrySource::load(dir.path()).unwrap();
        let err = source.validate_publishers().unwrap_err();
        assert!(err.to_string().contains("unclaimed publisher namespace"));
        assert!(source.build_index(None).is_err());
    }

    #[test]
    fn rejects_publisher_name_not_matching_filename() {
        let dir = fixture();
        write(
            &dir.path().join("publishers/other.toml"),
            "name = \"slate\"\ngithub_owner = \"x\"\n",
        );

        let err = RegistrySource::load(dir.path()).unwrap_err();
        assert!(err.to_string().contains("does not match its filename"));
    }

    #[test]
    fn rejects_plugin_in_wrong_publisher_directory() {
        let dir = fixture();
        write(
            &dir.path().join("plugins/ada/weather.toml"),
            weather_entry(),
        );

        let err = RegistrySource::load(dir.path()).unwrap_err();
        assert!(err.to_string().contains("lives under 'plugins/ada/'"));
    }

    #[test]
    fn rejects_plugin_name_not_matching_filename() {
        let dir = fixture();
        write(
            &dir.path().join("plugins/slate/other.toml"),
            weather_entry(),
        );

        let err = RegistrySource::load(dir.path()).unwrap_err();
        assert!(err.to_string().contains("does not match its filename"));
    }

    #[test]
    fn rejects_plugin_file_with_multiple_blocks() {
        let dir = fixture();
        let doubled = format!("{}{}", weather_entry(), weather_entry());
        write(&dir.path().join("plugins/slate/weather.toml"), &doubled);

        let err = RegistrySource::load(dir.path()).unwrap_err();
        assert!(format!("{err:#}").contains("expected exactly 1"));
    }

    #[test]
    fn rejects_plugin_file_with_no_blocks() {
        let dir = fixture();
        write(
            &dir.path().join("plugins/slate/weather.toml"),
            "# nothing\n",
        );

        let err = RegistrySource::load(dir.path()).unwrap_err();
        assert!(format!("{err:#}").contains("no [[plugin]] block"));
    }

    #[test]
    fn rejects_duplicate_versions_in_a_plugin_file() {
        let dir = fixture();
        write(
            &dir.path().join("plugins/slate/weather.toml"),
            r#"
[[plugin]]
name = "slate/weather"
publisher = "slate"
description = "Weather"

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
        );

        let err = RegistrySource::load(dir.path()).unwrap_err();
        assert!(format!("{err:#}").contains("more than once"));
    }

    #[test]
    fn build_index_requires_registry_metadata() {
        let dir = TempDir::new().unwrap();
        write(&dir.path().join("publishers/slate.toml"), slate_publisher());
        let source = RegistrySource::load(dir.path()).unwrap();

        let err = source.build_index(None).unwrap_err();
        assert!(err.to_string().contains("missing registry.toml"));
    }

    #[test]
    fn build_index_preserves_existing_generated_at_when_none_given() {
        let dir = fixture();
        write(
            &dir.path().join("registry.toml"),
            "name = \"official\"\ngenerated_at = \"2020-01-01T00:00:00Z\"\n",
        );

        let source = RegistrySource::load(dir.path()).unwrap();
        let index = source.build_index(None).unwrap();
        assert_eq!(
            index.registry.generated_at.as_deref(),
            Some("2020-01-01T00:00:00Z")
        );
    }

    #[test]
    fn load_ignores_non_toml_files() {
        let dir = fixture();
        write(&dir.path().join("plugins/slate/README.md"), "notes");
        write(&dir.path().join("publishers/README.md"), "notes");

        let source = RegistrySource::load(dir.path()).unwrap();
        assert_eq!(source.plugins.len(), 1);
        assert_eq!(source.publishers.len(), 1);
    }

    #[test]
    fn load_handles_empty_checkout() {
        let dir = TempDir::new().unwrap();
        let source = RegistrySource::load(dir.path()).unwrap();

        assert!(source.meta.is_none());
        assert!(source.publishers.is_empty());
        assert!(source.plugins.is_empty());
        assert!(source.validate_publishers().is_ok());
    }

    #[test]
    fn rejects_invalid_registry_metadata_name() {
        let dir = fixture();
        write(&dir.path().join("registry.toml"), "name = \"Official\"\n");

        let err = RegistrySource::load(dir.path()).unwrap_err();
        assert!(err.to_string().contains("Invalid registry name"));
    }

    #[test]
    fn publisher_round_trips_and_validates() {
        let publisher = Publisher::parse(slate_publisher()).unwrap();
        assert_eq!(publisher.name, "slate");
        assert_eq!(publisher.github_owner, "Seanstoppable");
        assert!(publisher.official);
        assert_eq!(publisher.label(), "Slate Core Team");

        let encoded = publisher.to_toml().unwrap();
        assert_eq!(Publisher::parse(&encoded).unwrap(), publisher);
    }

    #[test]
    fn publisher_label_falls_back_to_name() {
        let publisher = Publisher::parse("name = \"ada\"\ngithub_owner = \"ada\"\n").unwrap();
        assert_eq!(publisher.label(), "ada");
        assert!(!publisher.official);
    }

    #[test]
    fn publisher_requires_github_owner() {
        let err = Publisher::parse("name = \"ada\"\ngithub_owner = \"  \"\n").unwrap_err();
        assert!(err.to_string().contains("missing a github_owner"));
    }

    #[test]
    fn publisher_rejects_invalid_name() {
        let err =
            Publisher::parse("name = \"Ada Lovelace\"\ngithub_owner = \"ada\"\n").unwrap_err();
        assert!(err.to_string().contains("Invalid publisher name"));
    }

    #[test]
    fn publisher_rejects_malformed_toml() {
        let err = Publisher::parse("= = =").unwrap_err();
        assert!(err.to_string().contains("Failed to parse publisher record"));
    }
}
