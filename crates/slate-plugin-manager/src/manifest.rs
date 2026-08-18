//! The published plugin manifest (`<name>-<version>.slate.toml`).
//!
//! A published plugin release is two loose files: the wasm module and this manifest.
//! Keeping them separate lets the client fetch the (small) manifest and show the
//! user a permission prompt *before* downloading or executing any code.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use slate_plugin_sdk::Permissions;

use crate::perms::PermissionSet;

/// The manifest schema version this build writes and understands.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// The host plugin ABI version this build can run.
pub const SLATE_API_VERSION: u32 = 1;

/// A published plugin manifest, distributed alongside the wasm module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedManifest {
    /// Manifest schema version, so old clients can reject formats they can't read.
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Publisher namespace that owns this plugin.
    pub publisher: String,
    /// Short plugin name, unique within the publisher's namespace.
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    /// Host ABI version this plugin was built against.
    #[serde(default = "default_slate_api")]
    pub slate_api: u32,
    /// Operating systems this plugin supports. Empty means "any".
    #[serde(default)]
    pub os: Vec<String>,
    /// SHA256 of the wasm module this manifest describes.
    pub sha256: String,
    #[serde(default)]
    pub permissions: Permissions,
}

fn default_schema_version() -> u32 {
    MANIFEST_SCHEMA_VERSION
}

fn default_slate_api() -> u32 {
    SLATE_API_VERSION
}

impl PublishedManifest {
    /// Parse a manifest from TOML, rejecting schemas this build can't understand.
    pub fn parse(content: &str) -> Result<Self> {
        let manifest: Self =
            toml::from_str(content).context("Failed to parse published plugin manifest")?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Serialize to TOML for publishing.
    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).context("Failed to serialize published plugin manifest")
    }

    /// The fully qualified `<publisher>/<name>` identifier.
    pub fn qualified_name(&self) -> String {
        format!("{}/{}", self.publisher, self.name)
    }

    /// Canonical permission set for hashing and diffing.
    pub fn permission_set(&self) -> PermissionSet {
        PermissionSet::from_declared(&self.permissions)
    }

    /// Whether this plugin declares support for the given OS.
    pub fn supports_os(&self, os: &str) -> bool {
        self.os.is_empty() || self.os.iter().any(|o| o == os)
    }

    /// Whether this build's host ABI can run the plugin.
    pub fn is_compatible_api(&self) -> bool {
        self.slate_api <= SLATE_API_VERSION
    }

    /// Check structural invariants that serde alone can't express.
    pub fn validate(&self) -> Result<()> {
        if self.schema_version > MANIFEST_SCHEMA_VERSION {
            bail!(
                "Plugin manifest schema version {} is newer than supported version {}. Upgrade slate.",
                self.schema_version,
                MANIFEST_SCHEMA_VERSION
            );
        }
        validate_ident("publisher", &self.publisher)?;
        validate_ident("name", &self.name)?;
        if self.version.trim().is_empty() {
            bail!("Plugin manifest is missing a version");
        }
        if !is_valid_sha256(&self.sha256) {
            bail!(
                "Plugin manifest has an invalid sha256: {:?} (expected 64 hex characters)",
                self.sha256
            );
        }
        Ok(())
    }

    /// Verify that downloaded bytes match the manifest's declared hash.
    pub fn verify_bytes(&self, bytes: &[u8]) -> Result<()> {
        let actual = sha256_hex(bytes);
        if actual != self.sha256.to_lowercase() {
            bail!(
                "Integrity check failed for {} v{}: expected sha256 {}, got {}",
                self.qualified_name(),
                self.version,
                self.sha256,
                actual
            );
        }
        Ok(())
    }
}

/// Hex-encoded SHA256 of a byte slice.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn is_valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

/// Publisher and plugin names are used in file paths and config strings, so they are
/// restricted to an unambiguous character set.
pub fn validate_ident(field: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        bail!("Plugin manifest is missing a {field}");
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        bail!("Invalid {field} {value:?}: only lowercase letters, digits, '-' and '_' are allowed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_toml() -> String {
        format!(
            r#"
            schema_version = 1
            publisher = "slate"
            name = "weather"
            version = "1.2.0"
            description = "Weather forecast widget"
            authors = ["ada@example.com"]
            license = "MIT"
            homepage = "https://example.test/weather"
            slate_api = 1
            os = ["linux", "macos", "windows"]
            sha256 = "{}"

            [permissions]
            network = ["api.openweathermap.org"]
            secrets = ["api_key"]
            "#,
            "a".repeat(64)
        )
    }

    fn manifest() -> PublishedManifest {
        PublishedManifest::parse(&manifest_toml()).unwrap()
    }

    #[test]
    fn parses_a_complete_manifest() {
        let manifest = manifest();
        assert_eq!(manifest.publisher, "slate");
        assert_eq!(manifest.name, "weather");
        assert_eq!(manifest.version, "1.2.0");
        assert_eq!(manifest.license.as_deref(), Some("MIT"));
        assert_eq!(manifest.permissions.network, vec!["api.openweathermap.org"]);
    }

    #[test]
    fn qualified_name_joins_publisher_and_name() {
        assert_eq!(manifest().qualified_name(), "slate/weather");
    }

    #[test]
    fn permission_set_is_canonical() {
        let set = manifest().permission_set();
        assert_eq!(set.network, vec!["api.openweathermap.org"]);
        assert_eq!(set.secrets, vec!["api_key"]);
        assert!(!set.hash().is_empty());
    }

    #[test]
    fn defaults_apply_to_minimal_manifest() {
        let manifest = PublishedManifest::parse(&format!(
            r#"
            publisher = "slate"
            name = "clock"
            version = "0.1.0"
            description = "A clock"
            sha256 = "{}"
            "#,
            "b".repeat(64)
        ))
        .unwrap();

        assert_eq!(manifest.schema_version, MANIFEST_SCHEMA_VERSION);
        assert_eq!(manifest.slate_api, SLATE_API_VERSION);
        assert!(manifest.os.is_empty());
        assert!(manifest.authors.is_empty());
        assert!(manifest.permission_set().is_empty());
    }

    #[test]
    fn round_trips_through_toml() {
        let original = manifest();
        let encoded = original.to_toml().unwrap();
        let decoded = PublishedManifest::parse(&encoded).unwrap();
        assert_eq!(original, decoded);
    }

    #[test]
    fn rejects_newer_schema_version() {
        let err = PublishedManifest::parse(&format!(
            r#"
            schema_version = 99
            publisher = "slate"
            name = "clock"
            version = "0.1.0"
            description = "A clock"
            sha256 = "{}"
            "#,
            "c".repeat(64)
        ))
        .unwrap_err();
        assert!(err.to_string().contains("newer than supported"));
    }

    #[test]
    fn rejects_invalid_sha256() {
        let err = PublishedManifest::parse(
            r#"
            publisher = "slate"
            name = "clock"
            version = "0.1.0"
            description = "A clock"
            sha256 = "not-a-hash"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("invalid sha256"));
    }

    #[test]
    fn rejects_empty_version() {
        let err = PublishedManifest::parse(&format!(
            r#"
            publisher = "slate"
            name = "clock"
            version = "   "
            description = "A clock"
            sha256 = "{}"
            "#,
            "d".repeat(64)
        ))
        .unwrap_err();
        assert!(err.to_string().contains("missing a version"));
    }

    #[test]
    fn rejects_malformed_toml() {
        let err = PublishedManifest::parse("this is not toml = = =").unwrap_err();
        assert!(err.to_string().contains("Failed to parse"));
    }

    #[test]
    fn rejects_invalid_publisher_characters() {
        let err = PublishedManifest::parse(&format!(
            r#"
            publisher = "Slate Team"
            name = "clock"
            version = "0.1.0"
            description = "A clock"
            sha256 = "{}"
            "#,
            "e".repeat(64)
        ))
        .unwrap_err();
        assert!(err.to_string().contains("Invalid publisher"));
    }

    #[test]
    fn rejects_invalid_name_characters() {
        let err = PublishedManifest::parse(&format!(
            r#"
            publisher = "slate"
            name = "Clock!"
            version = "0.1.0"
            description = "A clock"
            sha256 = "{}"
            "#,
            "f".repeat(64)
        ))
        .unwrap_err();
        assert!(err.to_string().contains("Invalid name"));
    }

    #[test]
    fn validate_ident_rejects_empty_value() {
        let err = validate_ident("publisher", "").unwrap_err();
        assert!(err.to_string().contains("missing a publisher"));
    }

    #[test]
    fn validate_ident_accepts_digits_dashes_and_underscores() {
        assert!(validate_ident("name", "my-plugin_2").is_ok());
    }

    #[test]
    fn supports_os_treats_empty_list_as_any() {
        let mut manifest = manifest();
        manifest.os = Vec::new();
        assert!(manifest.supports_os("linux"));
        assert!(manifest.supports_os("plan9"));
    }

    #[test]
    fn supports_os_filters_by_declared_list() {
        let mut manifest = manifest();
        manifest.os = vec!["macos".to_string()];
        assert!(manifest.supports_os("macos"));
        assert!(!manifest.supports_os("linux"));
    }

    #[test]
    fn is_compatible_api_rejects_future_abi() {
        let mut manifest = manifest();
        assert!(manifest.is_compatible_api());
        manifest.slate_api = SLATE_API_VERSION + 1;
        assert!(!manifest.is_compatible_api());
    }

    #[test]
    fn verify_bytes_accepts_matching_content() {
        let bytes = b"hello wasm";
        let mut manifest = manifest();
        manifest.sha256 = sha256_hex(bytes);
        assert!(manifest.verify_bytes(bytes).is_ok());
    }

    #[test]
    fn verify_bytes_is_case_insensitive() {
        let bytes = b"hello wasm";
        let mut manifest = manifest();
        manifest.sha256 = sha256_hex(bytes).to_uppercase();
        assert!(manifest.verify_bytes(bytes).is_ok());
    }

    #[test]
    fn verify_bytes_rejects_tampered_content() {
        let mut manifest = manifest();
        manifest.sha256 = sha256_hex(b"original");
        let err = manifest.verify_bytes(b"tampered").unwrap_err();
        assert!(err.to_string().contains("Integrity check failed"));
    }

    #[test]
    fn sha256_hex_is_stable_and_64_chars() {
        let hash = sha256_hex(b"slate");
        assert_eq!(hash.len(), 64);
        assert_eq!(hash, sha256_hex(b"slate"));
        assert_ne!(hash, sha256_hex(b"slate2"));
    }
}
