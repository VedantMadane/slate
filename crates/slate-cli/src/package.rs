//! Building and publishing plugin packages.
//!
//! `package` turns a plugin source directory into the two files a registry serves;
//! `publish` adds those files to a registry checkout as a new version.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

use slate_plugin_manager::manifest::{sha256_hex, PublishedManifest, SLATE_API_VERSION};
use slate_plugin_manager::publisher::RegistrySource;
use slate_plugin_sdk::Permissions;

/// The authored `plugin.toml` in a plugin's source directory.
#[derive(Debug, Clone, Deserialize)]
pub struct PluginToml {
    pub plugin: PluginTomlMeta,
    #[serde(default)]
    pub permissions: Permissions,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PluginTomlMeta {
    pub name: String,
    pub description: String,
    pub version: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub os: Vec<String>,
}

impl PluginToml {
    pub fn parse(content: &str) -> Result<Self> {
        toml::from_str(content).context("Failed to parse plugin.toml")
    }

    pub fn load(plugin_dir: &Path) -> Result<Self> {
        let path = plugin_dir.join("plugin.toml");
        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read {}", path.display()))?;
        Self::parse(&content)
    }
}

/// Derive the published manifest from an authored `plugin.toml` plus the built
/// module's hash.
pub fn build_manifest(
    plugin: &PluginToml,
    publisher: &str,
    wasm: &[u8],
) -> Result<PublishedManifest> {
    let manifest = PublishedManifest {
        schema_version: 1,
        publisher: publisher.to_string(),
        name: plugin.plugin.name.clone(),
        version: plugin.plugin.version.clone(),
        description: plugin.plugin.description.clone(),
        authors: plugin.plugin.author.clone().into_iter().collect(),
        license: plugin.plugin.license.clone(),
        homepage: plugin.plugin.homepage.clone(),
        slate_api: SLATE_API_VERSION,
        os: plugin.plugin.os.clone(),
        sha256: sha256_hex(wasm),
        permissions: plugin.permissions.clone(),
    };
    manifest.validate()?;
    Ok(manifest)
}

/// Names of the two files a published version consists of.
pub fn artifact_names(name: &str, version: &str) -> (String, String) {
    (
        format!("{name}-{version}.wasm"),
        format!("{name}-{version}.slate.toml"),
    )
}

/// A built package on disk.
#[derive(Debug, Clone)]
pub struct Package {
    pub wasm_path: PathBuf,
    pub manifest_path: PathBuf,
}

/// Write the package pair into `dist/`.
pub fn write_package(out_dir: &Path, manifest: &PublishedManifest, wasm: &[u8]) -> Result<Package> {
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("Failed to create {}", out_dir.display()))?;

    let (wasm_name, manifest_name) = artifact_names(&manifest.name, &manifest.version);
    let wasm_path = out_dir.join(wasm_name);
    let manifest_path = out_dir.join(manifest_name);

    std::fs::write(&wasm_path, wasm)
        .with_context(|| format!("Failed to write {}", wasm_path.display()))?;
    std::fs::write(&manifest_path, manifest.to_toml()?)
        .with_context(|| format!("Failed to write {}", manifest_path.display()))?;

    Ok(Package {
        wasm_path,
        manifest_path,
    })
}

/// Locate the built wasm module for a plugin directory.
///
/// The crate name often differs from the plugin name (e.g. crate `slate-clock`
/// provides plugin `clock`), so the crate name from Cargo.toml is tried first.
pub fn built_wasm_path(plugin_dir: &Path, name: &str) -> Result<PathBuf> {
    let release = plugin_dir.join("target/wasm32-wasip1/release");

    let mut candidates = Vec::new();
    if let Some(crate_name) = crate_name(plugin_dir) {
        candidates.push(release.join(format!("{}.wasm", crate_name.replace('-', "_"))));
    }
    candidates.push(release.join(format!("{}.wasm", name.replace('-', "_"))));
    candidates.push(release.join(format!("{name}.wasm")));

    for candidate in &candidates {
        if candidate.exists() {
            return Ok(candidate.clone());
        }
    }
    bail!(
        "No built module found for '{name}'. Run:\n  \
         cargo build --manifest-path {} --target wasm32-wasip1 --release",
        plugin_dir.join("Cargo.toml").display()
    )
}

/// The `[package] name` from a plugin's Cargo.toml.
fn crate_name(plugin_dir: &Path) -> Option<String> {
    let content = std::fs::read_to_string(plugin_dir.join("Cargo.toml")).ok()?;
    let value: toml::Value = toml::from_str(&content).ok()?;
    value
        .get("package")?
        .get("name")?
        .as_str()
        .map(|s| s.to_string())
}

/// Add a built package to a registry checkout as a new version.
///
/// Edits only `plugins/<publisher>/<name>.toml`, so concurrent submissions for
/// different plugins never conflict.
pub fn add_version_to_registry(
    registry_root: &Path,
    manifest: &PublishedManifest,
    base_url: &str,
    tags: &[String],
) -> Result<PathBuf> {
    let source = RegistrySource::load(registry_root)?;
    if !source.publishers.contains_key(&manifest.publisher) {
        bail!(
            "Publisher namespace '{}' is not claimed in this registry. Add publishers/{}.toml first.",
            manifest.publisher,
            manifest.publisher
        );
    }

    let entry_path = registry_root
        .join("plugins")
        .join(&manifest.publisher)
        .join(format!("{}.toml", manifest.name));

    let qualified = manifest.qualified_name();
    let existing = source.plugins.get(&qualified);
    if let Some(existing) = existing {
        if existing.version(&manifest.version).is_some() {
            bail!(
                "Version {} of '{qualified}' is already published. Versions are immutable.",
                manifest.version
            );
        }
    }

    let (wasm_name, manifest_name) = artifact_names(&manifest.name, &manifest.version);
    let base = base_url.trim_end_matches('/');
    let version_block = format!(
        "\n  [[plugin.version]]\n  \
         version = \"{}\"\n  \
         artifact = \"{base}/{wasm_name}\"\n  \
         manifest = \"{base}/{manifest_name}\"\n  \
         sha256 = \"{}\"\n  \
         slate_api = {}\n  \
         os = [{}]\n{}",
        manifest.version,
        manifest.sha256,
        manifest.slate_api,
        manifest
            .os
            .iter()
            .map(|o| format!("\"{o}\""))
            .collect::<Vec<_>>()
            .join(", "),
        permissions_block(&manifest.permissions),
    );

    let content = match existing {
        // Newest first: the resolver takes the first installable entry.
        Some(_) => insert_version_first(&std::fs::read_to_string(&entry_path)?, &version_block)?,
        None => format!(
            "[[plugin]]\n\
             name = \"{qualified}\"\n\
             publisher = \"{}\"\n\
             description = \"{}\"\n{}{}{}\
             {version_block}",
            manifest.publisher,
            manifest.description,
            manifest
                .homepage
                .as_ref()
                .map(|h| format!("homepage = \"{h}\"\n"))
                .unwrap_or_default(),
            manifest
                .license
                .as_ref()
                .map(|l| format!("license = \"{l}\"\n"))
                .unwrap_or_default(),
            if tags.is_empty() {
                String::new()
            } else {
                let mut sorted = tags.to_vec();
                sorted.sort_by_key(|t| t.to_lowercase());
                format!(
                    "tags = [{}]\n",
                    sorted
                        .iter()
                        .map(|t| format!("\"{t}\""))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
        ),
    };

    if let Some(parent) = entry_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&entry_path, content)
        .with_context(|| format!("Failed to write {}", entry_path.display()))?;
    Ok(entry_path)
}

/// Insert a new version block ahead of any existing ones.
fn insert_version_first(existing: &str, version_block: &str) -> Result<String> {
    match existing.find("\n  [[plugin.version]]") {
        Some(index) => {
            let (head, tail) = existing.split_at(index);
            Ok(format!("{head}{version_block}{tail}"))
        }
        None => Ok(format!("{}{version_block}", existing.trim_end())),
    }
}

fn permissions_block(permissions: &Permissions) -> String {
    let mut parts = Vec::new();
    push_list(&mut parts, "network", &permissions.network);
    push_list(
        &mut parts,
        "network_from_config",
        &permissions.network_from_config,
    );
    push_list(&mut parts, "exec", &permissions.exec);
    push_list(&mut parts, "system", &permissions.system);
    push_list(&mut parts, "filesystem_read", &permissions.filesystem_read);
    push_list(&mut parts, "secrets", &permissions.secrets);
    if permissions.storage {
        parts.push("storage = true".to_string());
    }
    if permissions.raw_network {
        parts.push("raw_network = true".to_string());
    }

    if parts.is_empty() {
        String::new()
    } else {
        format!("  permissions = {{ {} }}\n", parts.join(", "))
    }
}

fn push_list(parts: &mut Vec<String>, key: &str, values: &[String]) {
    if values.is_empty() {
        return;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by_key(|v| v.to_lowercase());
    parts.push(format!(
        "{key} = [{}]",
        sorted
            .iter()
            .map(|v| format!("\"{v}\""))
            .collect::<Vec<_>>()
            .join(", ")
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const WASM: &[u8] = b"\0asm\x01\0\0\0";

    fn plugin_toml() -> PluginToml {
        PluginToml::parse(
            r#"
[plugin]
name = "weather"
description = "Weather forecast"
version = "1.2.0"
author = "Ada"
homepage = "https://example.test/weather"
license = "MIT"
tags = ["weather", "forecast"]
os = ["linux", "macos", "windows"]

[permissions]
network = ["api.openweathermap.org"]
secrets = ["api_key"]
storage = true
"#,
        )
        .unwrap()
    }

    #[test]
    fn parses_an_authored_plugin_toml() {
        let plugin = plugin_toml();
        assert_eq!(plugin.plugin.name, "weather");
        assert_eq!(plugin.plugin.version, "1.2.0");
        assert_eq!(plugin.permissions.network, vec!["api.openweathermap.org"]);
        assert!(plugin.permissions.storage);
    }

    #[test]
    fn parse_rejects_malformed_plugin_toml() {
        assert!(PluginToml::parse("= = =").is_err());
    }

    #[test]
    fn load_reads_plugin_toml_from_a_directory() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("plugin.toml"),
            "[plugin]\nname = \"clock\"\ndescription = \"d\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();

        let plugin = PluginToml::load(dir.path()).unwrap();
        assert_eq!(plugin.plugin.name, "clock");
    }

    #[test]
    fn load_errors_when_plugin_toml_is_missing() {
        let dir = TempDir::new().unwrap();
        let err = PluginToml::load(dir.path()).unwrap_err();
        assert!(err.to_string().contains("Failed to read"));
    }

    #[test]
    fn builds_a_manifest_from_plugin_toml() {
        let manifest = build_manifest(&plugin_toml(), "slate", WASM).unwrap();

        assert_eq!(manifest.qualified_name(), "slate/weather");
        assert_eq!(manifest.version, "1.2.0");
        assert_eq!(manifest.sha256, sha256_hex(WASM));
        assert_eq!(manifest.authors, vec!["Ada"]);
        assert_eq!(manifest.license.as_deref(), Some("MIT"));
        assert_eq!(manifest.slate_api, SLATE_API_VERSION);
        assert_eq!(manifest.permissions.secrets, vec!["api_key"]);
    }

    #[test]
    fn build_manifest_rejects_an_invalid_publisher() {
        let err = build_manifest(&plugin_toml(), "Bad Publisher", WASM).unwrap_err();
        assert!(err.to_string().contains("Invalid publisher"));
    }

    #[test]
    fn build_manifest_rejects_an_invalid_plugin_name() {
        let mut plugin = plugin_toml();
        plugin.plugin.name = "Weather!".to_string();
        let err = build_manifest(&plugin, "slate", WASM).unwrap_err();
        assert!(err.to_string().contains("Invalid name"));
    }

    #[test]
    fn artifact_names_are_version_qualified() {
        let (wasm, manifest) = artifact_names("weather", "1.2.0");
        assert_eq!(wasm, "weather-1.2.0.wasm");
        assert_eq!(manifest, "weather-1.2.0.slate.toml");
    }

    #[test]
    fn write_package_emits_both_files() {
        let dir = TempDir::new().unwrap();
        let manifest = build_manifest(&plugin_toml(), "slate", WASM).unwrap();

        let package = write_package(&dir.path().join("dist"), &manifest, WASM).unwrap();

        assert!(package.wasm_path.exists());
        assert!(package.manifest_path.exists());
        assert_eq!(std::fs::read(&package.wasm_path).unwrap(), WASM);

        let written =
            PublishedManifest::parse(&std::fs::read_to_string(&package.manifest_path).unwrap())
                .unwrap();
        assert_eq!(written, manifest);
    }

    #[test]
    fn built_wasm_path_prefers_the_crate_name_over_the_plugin_name() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"slate-clock\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let release = dir.path().join("target/wasm32-wasip1/release");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(release.join("slate_clock.wasm"), WASM).unwrap();

        let found = built_wasm_path(dir.path(), "clock").unwrap();
        assert!(found.ends_with("slate_clock.wasm"));
    }

    #[test]
    fn built_wasm_path_finds_underscored_and_dashed_names() {
        let dir = TempDir::new().unwrap();
        let release = dir.path().join("target/wasm32-wasip1/release");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(release.join("my_plugin.wasm"), WASM).unwrap();

        let found = built_wasm_path(dir.path(), "my-plugin").unwrap();
        assert!(found.ends_with("my_plugin.wasm"));
    }

    #[test]
    fn built_wasm_path_errors_with_a_build_hint() {
        let dir = TempDir::new().unwrap();
        let err = built_wasm_path(dir.path(), "weather").unwrap_err();
        assert!(err.to_string().contains("wasm32-wasip1"));
    }

    fn registry_fixture() -> TempDir {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("registry.toml"), "name = \"official\"\n").unwrap();
        std::fs::create_dir_all(dir.path().join("publishers")).unwrap();
        std::fs::write(
            dir.path().join("publishers/slate.toml"),
            "name = \"slate\"\ngithub_owner = \"Seanstoppable\"\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn adds_a_first_version_to_a_registry() {
        let dir = registry_fixture();
        let manifest = build_manifest(&plugin_toml(), "slate", WASM).unwrap();

        let path = add_version_to_registry(
            dir.path(),
            &manifest,
            "https://example.test/dl/",
            &plugin_toml().plugin.tags,
        )
        .unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("name = \"slate/weather\""));
        assert!(content.contains("version = \"1.2.0\""));
        assert!(content.contains("artifact = \"https://example.test/dl/weather-1.2.0.wasm\""));
        assert!(content.contains("manifest = \"https://example.test/dl/weather-1.2.0.slate.toml\""));
        assert!(content.contains("api.openweathermap.org"));
        assert!(content.contains("storage = true"));
        // Tags are stored alphabetically per repo convention.
        assert!(content.contains("tags = [\"forecast\", \"weather\"]"));

        // The generated file must load back through the registry source loader.
        let source = RegistrySource::load(dir.path()).unwrap();
        assert!(source.plugins.contains_key("slate/weather"));
    }

    #[test]
    fn adds_a_newer_version_ahead_of_existing_ones() {
        let dir = registry_fixture();
        let first = build_manifest(&plugin_toml(), "slate", WASM).unwrap();
        add_version_to_registry(dir.path(), &first, "https://example.test/dl", &[]).unwrap();

        let mut newer = plugin_toml();
        newer.plugin.version = "1.3.0".to_string();
        let second = build_manifest(&newer, "slate", b"newer").unwrap();
        let path =
            add_version_to_registry(dir.path(), &second, "https://example.test/dl", &[]).unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        let newer_index = content.find("1.3.0").unwrap();
        let older_index = content.find("1.2.0").unwrap();
        assert!(newer_index < older_index, "newest version must come first");

        let source = RegistrySource::load(dir.path()).unwrap();
        let plugin = &source.plugins["slate/weather"];
        assert_eq!(plugin.versions.len(), 2);
        assert_eq!(plugin.versions[0].version, "1.3.0");
        assert_eq!(plugin.latest_installable("linux").unwrap().version, "1.3.0");
    }

    #[test]
    fn refuses_to_republish_an_existing_version() {
        let dir = registry_fixture();
        let manifest = build_manifest(&plugin_toml(), "slate", WASM).unwrap();
        add_version_to_registry(dir.path(), &manifest, "https://example.test/dl", &[]).unwrap();

        let err = add_version_to_registry(dir.path(), &manifest, "https://example.test/dl", &[])
            .unwrap_err();
        assert!(err.to_string().contains("already published"));
    }

    #[test]
    fn refuses_an_unclaimed_publisher_namespace() {
        let dir = registry_fixture();
        let manifest = build_manifest(&plugin_toml(), "ada", WASM).unwrap();

        let err = add_version_to_registry(dir.path(), &manifest, "https://example.test/dl", &[])
            .unwrap_err();
        assert!(err.to_string().contains("is not claimed"));
    }

    #[test]
    fn permissions_block_is_empty_for_a_plugin_with_none() {
        assert_eq!(permissions_block(&Permissions::default()), "");
    }

    #[test]
    fn permissions_block_sorts_entries_alphabetically() {
        let permissions = Permissions {
            network: vec!["zulu.example".to_string(), "alpha.example".to_string()],
            ..Default::default()
        };
        let block = permissions_block(&permissions);
        let alpha = block.find("alpha").unwrap();
        let zulu = block.find("zulu").unwrap();
        assert!(alpha < zulu);
    }

    #[test]
    fn permissions_block_covers_every_kind() {
        let permissions = Permissions {
            network: vec!["n".to_string()],
            network_from_config: vec!["c".to_string()],
            exec: vec!["e".to_string()],
            system: vec!["s".to_string()],
            filesystem_read: vec!["f".to_string()],
            secrets: vec!["k".to_string()],
            storage: true,
            raw_network: true,
        };
        let block = permissions_block(&permissions);
        for key in [
            "network",
            "network_from_config",
            "exec",
            "system",
            "filesystem_read",
            "secrets",
            "storage = true",
            "raw_network = true",
        ] {
            assert!(block.contains(key), "missing {key}");
        }
    }

    #[test]
    fn base_url_trailing_slash_is_normalized() {
        let dir = registry_fixture();
        let manifest = build_manifest(&plugin_toml(), "slate", WASM).unwrap();
        let path =
            add_version_to_registry(dir.path(), &manifest, "https://example.test/dl///", &[])
                .unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("https://example.test/dl/weather-1.2.0.wasm"));
    }

    #[test]
    fn insert_version_first_appends_when_no_versions_exist() {
        let result =
            insert_version_first("[[plugin]]\nname = \"a/b\"\n", "\n  [[plugin.version]]\n")
                .unwrap();
        assert!(result.ends_with("[[plugin.version]]\n"));
    }
}
