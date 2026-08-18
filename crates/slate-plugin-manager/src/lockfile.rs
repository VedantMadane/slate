//! The lockfile records exactly what is installed.
//!
//! Every entry pins the resolved version, the artifact's sha256, and a hash of the
//! permissions the user approved, so a reinstall is reproducible and a permission
//! change between versions is detectable.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The lockfile schema version this build writes.
pub const LOCKFILE_VERSION: u32 = 2;

/// Tracks installed plugin versions and integrity hashes.
///
/// Located at `~/.config/slate/slate-lock.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lockfile {
    /// Schema version, so an incompatible lockfile is rejected rather than
    /// silently misread.
    #[serde(default)]
    pub version: u32,
    /// Keyed by the plugin's qualified `<registry>/<publisher>/<name>` reference.
    #[serde(default)]
    pub plugins: BTreeMap<String, LockedPlugin>,
}

impl Default for Lockfile {
    fn default() -> Self {
        Self {
            version: LOCKFILE_VERSION,
            plugins: BTreeMap::new(),
        }
    }
}

/// One installed plugin, pinned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedPlugin {
    /// Registry the plugin was resolved from.
    pub registry: String,
    /// Namespaced `<publisher>/<name>` identifier within that registry.
    pub name: String,
    pub version: String,
    /// URL the artifact was downloaded from.
    pub artifact_url: String,
    /// SHA256 of the installed wasm module.
    pub sha256: String,
    /// Hash of the permission set the user approved for this version.
    pub permissions_hash: String,
}

/// Reads only the schema version, so a lockfile from an incompatible schema can be
/// diagnosed instead of failing with a confusing field-level parse error.
#[derive(Deserialize)]
struct SchemaProbe {
    #[serde(default)]
    version: u32,
}

impl Lockfile {
    /// Load the lockfile from the default path.
    pub fn load_default() -> Result<Self> {
        let path = Self::default_path()?;
        Self::load_default_from_path(&path)
    }

    fn load_default_from_path(path: &Path) -> Result<Self> {
        if path.exists() {
            Self::load_from(path)
        } else {
            Ok(Self::default())
        }
    }

    /// Load lockfile from a specific path.
    ///
    /// A lockfile from an older, incompatible schema is rejected with instructions
    /// rather than migrated: the pre-registry format has no registry or permission
    /// information to migrate, so re-resolving is the only correct answer.
    pub fn load_from(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read lockfile: {}", path.display()))?;

        // Read the schema version before the full parse: an old lockfile won't
        // deserialize into the current entry shape, and "missing field" is a much
        // worse message than "delete this and reinstall".
        let version = toml::from_str::<SchemaProbe>(&content)
            .context("Failed to parse lockfile")?
            .version;
        if version != LOCKFILE_VERSION {
            bail!(
                "Lockfile {} uses schema version {} but this build of slate writes version {}.\n\
                 Delete it and re-run `slate install` to regenerate it.",
                path.display(),
                version,
                LOCKFILE_VERSION
            );
        }

        toml::from_str(&content).context("Failed to parse lockfile")
    }

    /// Save lockfile to the default path.
    pub fn save_default(&self) -> Result<()> {
        let path = Self::default_path()?;
        self.save_to(&path)
    }

    /// Save lockfile to a specific path.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = toml::to_string_pretty(self)?;
        std::fs::write(path, content)?;
        Ok(())
    }

    /// Lock a plugin entry, keyed by its qualified reference.
    pub fn lock(&mut self, reference: &str, plugin: LockedPlugin) {
        self.plugins.insert(reference.to_string(), plugin);
    }

    /// Remove a plugin from the lockfile.
    pub fn unlock(&mut self, reference: &str) {
        self.plugins.remove(reference);
    }

    /// Look up a locked plugin by its qualified reference.
    pub fn get(&self, reference: &str) -> Option<&LockedPlugin> {
        self.plugins.get(reference)
    }

    /// Default lockfile path.
    pub fn default_path() -> Result<PathBuf> {
        let config_dir = dirs::config_dir().context("Could not determine config directory")?;
        Ok(config_dir.join("slate").join("slate-lock.toml"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn locked() -> LockedPlugin {
        LockedPlugin {
            registry: "official".to_string(),
            name: "slate/github".to_string(),
            version: "1.2.3".to_string(),
            artifact_url: "https://example.test/github-1.2.3.wasm".to_string(),
            sha256: "deadbeef".to_string(),
            permissions_hash: "abc123".to_string(),
        }
    }

    #[test]
    fn default_lockfile_uses_current_schema_version() {
        let lockfile = Lockfile::default();
        assert_eq!(lockfile.version, LOCKFILE_VERSION);
        assert!(lockfile.plugins.is_empty());
    }

    #[test]
    fn lockfile_serializes_and_deserializes() {
        let mut lockfile = Lockfile::default();
        lockfile.lock("official/slate/github", locked());

        let serialized = toml::to_string(&lockfile).unwrap();
        let deserialized: Lockfile = toml::from_str(&serialized).unwrap();

        let plugin = deserialized.get("official/slate/github").unwrap();
        assert_eq!(plugin, &locked());
    }

    #[test]
    fn lock_and_unlock_manage_entries() {
        let mut lockfile = Lockfile::default();
        lockfile.lock("official/slate/github", locked());
        assert!(lockfile.get("official/slate/github").is_some());

        lockfile.unlock("official/slate/github");
        assert!(lockfile.get("official/slate/github").is_none());
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("slate-lock.toml");
        let mut lockfile = Lockfile::default();
        lockfile.lock("official/slate/github", locked());

        lockfile.save_to(&path).unwrap();
        let loaded = Lockfile::load_from(&path).unwrap();

        assert_eq!(loaded.version, LOCKFILE_VERSION);
        assert_eq!(loaded.get("official/slate/github").unwrap(), &locked());
    }

    #[test]
    fn rejects_legacy_lockfile_without_migrating() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("slate-lock.toml");
        std::fs::write(
            &path,
            r#"
[plugins.slate-github]
source = "github.com/slate-community/slate-github"
version = "1.2.3"
sha256 = "deadbeef"
"#,
        )
        .unwrap();

        let err = Lockfile::load_from(&path).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("schema version 0"));
        assert!(message.contains("slate install"));
    }

    #[test]
    fn rejects_newer_lockfile_schema() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("slate-lock.toml");
        std::fs::write(&path, "version = 99\n").unwrap();

        let err = Lockfile::load_from(&path).unwrap_err();
        assert!(err.to_string().contains("schema version 99"));
    }

    #[test]
    fn load_from_invalid_content_errors() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("invalid-lock.toml");
        std::fs::write(&path, "not = [valid").unwrap();

        let err = Lockfile::load_from(&path).unwrap_err();
        assert!(err.to_string().contains("Failed to parse lockfile"));
    }

    #[test]
    fn load_from_missing_file_errors() {
        let dir = tempdir().unwrap();
        let err = Lockfile::load_from(&dir.path().join("nope.toml")).unwrap_err();
        assert!(err.to_string().contains("Failed to read lockfile"));
    }

    #[test]
    fn save_to_creates_parent_directories() {
        let dir = tempdir().unwrap();
        let path = dir
            .path()
            .join("nested")
            .join("plugins")
            .join("slate-lock.toml");

        Lockfile::default().save_to(&path).unwrap();
        assert!(path.exists());
    }

    #[test]
    fn load_default_from_path_returns_default_when_file_is_missing() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("missing").join("slate-lock.toml");

        let loaded = Lockfile::load_default_from_path(&path).unwrap();

        assert_eq!(loaded.version, LOCKFILE_VERSION);
        assert!(loaded.plugins.is_empty());
    }

    #[test]
    fn load_default_from_path_reads_existing_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("slate-lock.toml");
        let mut lockfile = Lockfile::default();
        lockfile.lock("official/slate/github", locked());
        lockfile.save_to(&path).unwrap();

        let loaded = Lockfile::load_default_from_path(&path).unwrap();
        assert_eq!(loaded.plugins.len(), 1);
    }

    #[test]
    fn default_path_is_under_the_config_directory() {
        let path = Lockfile::default_path().unwrap();
        assert!(path.ends_with(Path::new("slate").join("slate-lock.toml")));
    }

    #[test]
    fn entries_are_serialized_in_deterministic_order() {
        let mut lockfile = Lockfile::default();
        lockfile.lock("official/zulu/z", locked());
        lockfile.lock("official/alpha/a", locked());

        let serialized = toml::to_string(&lockfile).unwrap();
        let alpha = serialized.find("alpha").unwrap();
        let zulu = serialized.find("zulu").unwrap();
        assert!(alpha < zulu);
    }
}
