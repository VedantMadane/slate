//! Downloading, verifying, and installing plugin artifacts.
//!
//! The install sequence is deliberately ordered so that nothing is downloaded or
//! executed before the user has seen what a plugin asks for: fetch the (small)
//! manifest, show the permission prompt, and only then fetch and verify the module.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

use crate::cache::local_path_for;
use crate::lockfile::LockedPlugin;
use crate::manifest::{sha256_hex, PublishedManifest};
use crate::perms::PermissionSet;
use crate::resolver::Resolved;

/// Where an installed plugin's files live on disk.
#[derive(Debug, Clone)]
pub struct InstalledPlugin {
    /// Qualified `<registry>/<publisher>/<name>` reference.
    pub reference: String,
    pub registry: String,
    /// Namespaced `<publisher>/<name>` identifier.
    pub name: String,
    pub version: String,
    pub artifact_url: String,
    pub sha256: String,
    pub permissions_hash: String,
    /// Path of the installed wasm module.
    pub path: PathBuf,
    /// Path of the installed manifest.
    pub manifest_path: PathBuf,
}

impl InstalledPlugin {
    /// The lockfile entry describing this installation.
    pub fn to_locked(&self) -> LockedPlugin {
        LockedPlugin {
            registry: self.registry.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            artifact_url: self.artifact_url.clone(),
            sha256: self.sha256.clone(),
            permissions_hash: self.permissions_hash.clone(),
        }
    }
}

/// Installs plugins into a plugins directory.
pub struct PluginInstaller {
    plugins_dir: PathBuf,
}

impl PluginInstaller {
    pub fn new(plugins_dir: PathBuf) -> Self {
        Self { plugins_dir }
    }

    /// Default plugins directory (`<data dir>/slate/plugins`).
    pub fn default_dir() -> Result<PathBuf> {
        let data_dir = dirs::data_dir().context("Could not determine data directory")?;
        Ok(data_dir.join("slate").join("plugins"))
    }

    /// Directory holding one plugin's files.
    pub fn plugin_dir(&self, publisher: &str, name: &str) -> PathBuf {
        self.plugins_dir.join(publisher).join(name)
    }

    /// Fetch and validate the published manifest for a resolved version.
    ///
    /// This is the first network call of an install: it is cheap, and it is what the
    /// permission prompt is rendered from.
    pub async fn fetch_manifest(&self, resolved: &Resolved) -> Result<PublishedManifest> {
        let body = fetch_bytes(&resolved.version.manifest)
            .await
            .with_context(|| {
                format!(
                    "Failed to fetch manifest for {} v{}",
                    resolved.plugin.name, resolved.version.version
                )
            })?;
        let text = String::from_utf8(body).context("Plugin manifest was not valid UTF-8")?;
        let manifest = PublishedManifest::parse(&text)?;

        verify_manifest_matches_registry(&manifest, resolved)?;
        Ok(manifest)
    }

    /// Download, verify, and write a plugin's files.
    ///
    /// Call only after the user has approved the manifest's permissions.
    pub async fn install(
        &self,
        resolved: &Resolved,
        manifest: &PublishedManifest,
    ) -> Result<InstalledPlugin> {
        let bytes = fetch_bytes(&resolved.version.artifact)
            .await
            .with_context(|| {
                format!(
                    "Failed to download {} v{}",
                    resolved.plugin.name, resolved.version.version
                )
            })?;

        manifest.verify_bytes(&bytes)?;
        self.write_files(resolved, manifest, &bytes)
    }

    /// Reinstall a locked plugin, verifying against the lockfile rather than
    /// re-resolving. Used by `--locked` so a lockfile install can never drift.
    pub async fn install_locked(
        &self,
        reference: &str,
        locked: &LockedPlugin,
        manifest: &PublishedManifest,
    ) -> Result<InstalledPlugin> {
        if manifest.version != locked.version {
            bail!(
                "Locked plugin '{reference}' expects version {} but its manifest declares {}",
                locked.version,
                manifest.version
            );
        }
        if manifest.permission_set().hash() != locked.permissions_hash {
            bail!(
                "Permissions for locked plugin '{reference}' v{} have changed since it was locked.\n\
                 Run `slate update {reference}` to review the new permissions.",
                locked.version
            );
        }

        let bytes = fetch_bytes(&locked.artifact_url)
            .await
            .with_context(|| format!("Failed to download locked plugin '{reference}'"))?;

        let actual = sha256_hex(&bytes);
        if actual != locked.sha256.to_lowercase() {
            bail!(
                "Integrity check failed for locked plugin '{reference}' v{}: expected sha256 {}, got {actual}",
                locked.version,
                locked.sha256
            );
        }

        let (publisher, name) = split_qualified(&locked.name)?;
        let dest_dir = self.plugin_dir(publisher, name);
        write_plugin_files(&dest_dir, name, manifest, &bytes)?;

        Ok(InstalledPlugin {
            reference: reference.to_string(),
            registry: locked.registry.clone(),
            name: locked.name.clone(),
            version: locked.version.clone(),
            artifact_url: locked.artifact_url.clone(),
            sha256: actual,
            permissions_hash: locked.permissions_hash.clone(),
            path: dest_dir.join(format!("{name}.wasm")),
            manifest_path: dest_dir.join(format!("{name}.slate.toml")),
        })
    }

    fn write_files(
        &self,
        resolved: &Resolved,
        manifest: &PublishedManifest,
        bytes: &[u8],
    ) -> Result<InstalledPlugin> {
        let publisher = &resolved.plugin_ref.publisher;
        let name = &resolved.plugin_ref.name;
        let dest_dir = self.plugin_dir(publisher, name);
        write_plugin_files(&dest_dir, name, manifest, bytes)?;

        Ok(InstalledPlugin {
            reference: resolved.plugin_ref.to_config_string(),
            registry: resolved.plugin_ref.registry.clone(),
            name: resolved.plugin.name.clone(),
            version: manifest.version.clone(),
            artifact_url: resolved.version.artifact.clone(),
            sha256: manifest.sha256.to_lowercase(),
            permissions_hash: manifest.permission_set().hash(),
            path: dest_dir.join(format!("{name}.wasm")),
            manifest_path: dest_dir.join(format!("{name}.slate.toml")),
        })
    }

    /// Remove an installed plugin's files.
    pub fn remove(&self, publisher: &str, name: &str) -> Result<()> {
        let plugin_dir = self.plugin_dir(publisher, name);
        if plugin_dir.exists() {
            std::fs::remove_dir_all(&plugin_dir)?;
        }
        Ok(())
    }

    /// Qualified `<publisher>/<name>` identifiers of installed plugins.
    pub fn list_installed(&self) -> Result<Vec<String>> {
        let mut plugins = Vec::new();
        if !self.plugins_dir.exists() {
            return Ok(plugins);
        }
        for publisher_entry in std::fs::read_dir(&self.plugins_dir)? {
            let publisher_entry = publisher_entry?;
            if !publisher_entry.file_type()?.is_dir() {
                continue;
            }
            let Some(publisher) = publisher_entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            for plugin_entry in std::fs::read_dir(publisher_entry.path())? {
                let plugin_entry = plugin_entry?;
                if !plugin_entry.file_type()?.is_dir() {
                    continue;
                }
                if let Some(name) = plugin_entry.file_name().to_str() {
                    plugins.push(format!("{publisher}/{name}"));
                }
            }
        }
        plugins.sort();
        Ok(plugins)
    }

    /// Read the manifest of an already-installed plugin.
    ///
    /// Installed plugins are self-describing, so `list`, `check`, and permission
    /// drift detection all work offline.
    pub fn installed_manifest(&self, publisher: &str, name: &str) -> Result<PublishedManifest> {
        let path = self
            .plugin_dir(publisher, name)
            .join(format!("{name}.slate.toml"));
        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read installed manifest {}", path.display()))?;
        PublishedManifest::parse(&content)
    }

    /// Permission set currently installed for a plugin.
    pub fn installed_permissions(&self, publisher: &str, name: &str) -> Result<PermissionSet> {
        Ok(self.installed_manifest(publisher, name)?.permission_set())
    }
}

fn write_plugin_files(
    dest_dir: &Path,
    name: &str,
    manifest: &PublishedManifest,
    bytes: &[u8],
) -> Result<()> {
    std::fs::create_dir_all(dest_dir)
        .with_context(|| format!("Failed to create {}", dest_dir.display()))?;

    let wasm_path = dest_dir.join(format!("{name}.wasm"));
    std::fs::write(&wasm_path, bytes)
        .with_context(|| format!("Failed to write {}", wasm_path.display()))?;

    let manifest_path = dest_dir.join(format!("{name}.slate.toml"));
    std::fs::write(&manifest_path, manifest.to_toml()?)
        .with_context(|| format!("Failed to write {}", manifest_path.display()))?;
    Ok(())
}

/// The registry index mirrors manifest fields so the UI can render without a fetch.
/// If the two disagree, something is wrong upstream and the install must not proceed.
fn verify_manifest_matches_registry(
    manifest: &PublishedManifest,
    resolved: &Resolved,
) -> Result<()> {
    if manifest.qualified_name() != resolved.plugin.name {
        bail!(
            "Manifest declares plugin '{}' but registry entry is '{}'",
            manifest.qualified_name(),
            resolved.plugin.name
        );
    }
    if manifest.version != resolved.version.version {
        bail!(
            "Manifest declares version {} but registry entry is {}",
            manifest.version,
            resolved.version.version
        );
    }
    if manifest.sha256.to_lowercase() != resolved.version.sha256.to_lowercase() {
        bail!(
            "Manifest sha256 {} does not match the registry's {} for {} v{}",
            manifest.sha256,
            resolved.version.sha256,
            manifest.qualified_name(),
            manifest.version
        );
    }
    // Permissions are what the user is asked to consent to, and the index copy is
    // what UIs render before the manifest is even fetched. If the manifest could
    // declare more than the index advertises, a compromised manifest host could
    // widen a plugin's capabilities after the user had already approved a narrower
    // set, so a mismatch is fatal rather than merely a warning.
    if manifest.permission_set().hash() != resolved.version.permission_set().hash() {
        bail!(
            "Manifest permissions for {} v{} do not match the registry entry.\n\
             The registry advertises different permissions than the plugin's manifest \
             declares, so the install has been stopped.",
            manifest.qualified_name(),
            manifest.version
        );
    }
    Ok(())
}

fn split_qualified(qualified: &str) -> Result<(&str, &str)> {
    qualified
        .split_once('/')
        .with_context(|| format!("Plugin identifier {qualified:?} is not '<publisher>/<name>'"))
}

/// Fetch bytes from an HTTP(S) URL, a `file://` URL, or a local path.
async fn fetch_bytes(url: &str) -> Result<Vec<u8>> {
    if let Some(path) = local_path_for(url) {
        return std::fs::read(&path).with_context(|| format!("Failed to read {}", path.display()));
    }

    let client = reqwest::Client::new();
    let response = client
        .get(url)
        .header("User-Agent", "slate-plugin-manager")
        .send()
        .await
        .with_context(|| format!("Failed to fetch {url}"))?;

    if !response.status().is_success() {
        bail!("Failed to fetch {url}: HTTP {}", response.status());
    }

    Ok(response
        .bytes()
        .await
        .with_context(|| format!("Failed to read body from {url}"))?
        .to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Registry, RegistryVersion};
    use crate::resolver::{resolve, PluginRef, VersionReq};
    use tempfile::TempDir;

    const WASM: &[u8] = b"\0asm\x01\0\0\0";

    struct Fixture {
        dir: TempDir,
        installer: PluginInstaller,
        resolved: Resolved,
        manifest: PublishedManifest,
    }

    fn fixture() -> Fixture {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        let wasm_path = root.join("weather.wasm");
        std::fs::write(&wasm_path, WASM).unwrap();
        let sha = sha256_hex(WASM);

        let manifest = PublishedManifest {
            schema_version: 1,
            publisher: "slate".to_string(),
            name: "weather".to_string(),
            version: "1.2.0".to_string(),
            description: "Weather".to_string(),
            authors: vec![],
            license: Some("MIT".to_string()),
            homepage: None,
            slate_api: 1,
            os: vec![],
            sha256: sha.clone(),
            permissions: Default::default(),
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
"#,
            wasm_path.display().to_string().replace('\\', "/"),
            manifest_path.display().to_string().replace('\\', "/"),
        );

        let registry = Registry::parse(&index).unwrap();
        let plugin_ref = PluginRef::parse("plugin:official/slate/weather").unwrap();
        let resolved = resolve(&plugin_ref, &registry, &VersionReq::Latest, "linux").unwrap();
        let installer = PluginInstaller::new(root.join("plugins"));

        Fixture {
            dir,
            installer,
            resolved,
            manifest,
        }
    }

    #[tokio::test]
    async fn fetch_manifest_returns_the_published_manifest() {
        let f = fixture();
        let manifest = f.installer.fetch_manifest(&f.resolved).await.unwrap();
        assert_eq!(manifest.qualified_name(), "slate/weather");
        assert_eq!(manifest.version, "1.2.0");
    }

    #[tokio::test]
    async fn fetch_manifest_rejects_permissions_that_exceed_the_registry_entry() {
        // A compromised manifest host could otherwise serve matching name/version/
        // sha256 but wider permissions than the index advertised and the user saw.
        let f = fixture();
        let mut manifest = f.manifest.clone();
        manifest.permissions.exec = vec!["sh".to_string()];
        std::fs::write(
            f.dir.path().join("weather.slate.toml"),
            manifest.to_toml().unwrap(),
        )
        .unwrap();

        let error = f.installer.fetch_manifest(&f.resolved).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("permissions"),
            "expected a permissions mismatch, got: {error:#}"
        );
    }

    #[tokio::test]
    async fn fetch_manifest_rejects_name_mismatch() {
        let f = fixture();
        let mut manifest = f.manifest.clone();
        manifest.name = "other".to_string();
        std::fs::write(
            f.dir.path().join("weather.slate.toml"),
            manifest.to_toml().unwrap(),
        )
        .unwrap();

        let err = f.installer.fetch_manifest(&f.resolved).await.unwrap_err();
        assert!(err.to_string().contains("but registry entry is"));
    }

    #[tokio::test]
    async fn fetch_manifest_rejects_version_mismatch() {
        let f = fixture();
        let mut manifest = f.manifest.clone();
        manifest.version = "9.9.9".to_string();
        std::fs::write(
            f.dir.path().join("weather.slate.toml"),
            manifest.to_toml().unwrap(),
        )
        .unwrap();

        let err = f.installer.fetch_manifest(&f.resolved).await.unwrap_err();
        assert!(err.to_string().contains("Manifest declares version"));
    }

    #[tokio::test]
    async fn fetch_manifest_rejects_sha_mismatch_with_registry() {
        let f = fixture();
        let mut manifest = f.manifest.clone();
        manifest.sha256 = sha256_hex(b"different");
        std::fs::write(
            f.dir.path().join("weather.slate.toml"),
            manifest.to_toml().unwrap(),
        )
        .unwrap();

        let err = f.installer.fetch_manifest(&f.resolved).await.unwrap_err();
        assert!(err.to_string().contains("does not match the registry's"));
    }

    #[tokio::test]
    async fn fetch_manifest_errors_when_missing() {
        let f = fixture();
        std::fs::remove_file(f.dir.path().join("weather.slate.toml")).unwrap();

        let err = f.installer.fetch_manifest(&f.resolved).await.unwrap_err();
        assert!(format!("{err:#}").contains("Failed to fetch manifest"));
    }

    #[tokio::test]
    async fn fetch_manifest_rejects_non_utf8_body() {
        let f = fixture();
        std::fs::write(f.dir.path().join("weather.slate.toml"), [0xff, 0xfe]).unwrap();

        let err = f.installer.fetch_manifest(&f.resolved).await.unwrap_err();
        assert!(err.to_string().contains("not valid UTF-8"));
    }

    #[tokio::test]
    async fn install_writes_wasm_and_manifest() {
        let f = fixture();
        let installed = f.installer.install(&f.resolved, &f.manifest).await.unwrap();

        assert!(installed.path.exists());
        assert!(installed.manifest_path.exists());
        assert_eq!(std::fs::read(&installed.path).unwrap(), WASM);
        assert_eq!(installed.reference, "plugin:official/slate/weather");
        assert_eq!(installed.name, "slate/weather");
        assert_eq!(installed.version, "1.2.0");
    }

    #[tokio::test]
    async fn install_produces_a_lockfile_entry() {
        let f = fixture();
        let installed = f.installer.install(&f.resolved, &f.manifest).await.unwrap();
        let locked = installed.to_locked();

        assert_eq!(locked.registry, "official");
        assert_eq!(locked.name, "slate/weather");
        assert_eq!(locked.version, "1.2.0");
        assert_eq!(locked.sha256, sha256_hex(WASM));
        assert_eq!(locked.permissions_hash, f.manifest.permission_set().hash());
    }

    #[tokio::test]
    async fn install_rejects_tampered_artifact() {
        let f = fixture();
        std::fs::write(f.dir.path().join("weather.wasm"), b"tampered").unwrap();

        let err = f
            .installer
            .install(&f.resolved, &f.manifest)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Integrity check failed"));
    }

    #[tokio::test]
    async fn install_errors_when_artifact_is_missing() {
        let f = fixture();
        std::fs::remove_file(f.dir.path().join("weather.wasm")).unwrap();

        let err = f
            .installer
            .install(&f.resolved, &f.manifest)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("Failed to download"));
    }

    #[tokio::test]
    async fn installed_manifest_and_permissions_are_readable_offline() {
        let f = fixture();
        f.installer.install(&f.resolved, &f.manifest).await.unwrap();

        let manifest = f.installer.installed_manifest("slate", "weather").unwrap();
        assert_eq!(manifest.version, "1.2.0");

        let perms = f
            .installer
            .installed_permissions("slate", "weather")
            .unwrap();
        assert!(perms.is_empty());
    }

    #[test]
    fn installed_manifest_errors_when_absent() {
        let dir = TempDir::new().unwrap();
        let installer = PluginInstaller::new(dir.path().to_path_buf());

        let err = installer
            .installed_manifest("slate", "weather")
            .unwrap_err();
        assert!(err
            .to_string()
            .contains("Failed to read installed manifest"));
    }

    #[tokio::test]
    async fn list_installed_reports_qualified_names() {
        let f = fixture();
        f.installer.install(&f.resolved, &f.manifest).await.unwrap();

        assert_eq!(
            f.installer.list_installed().unwrap(),
            vec!["slate/weather".to_string()]
        );
    }

    #[test]
    fn list_installed_is_empty_without_a_plugins_dir() {
        let dir = TempDir::new().unwrap();
        let installer = PluginInstaller::new(dir.path().join("missing"));
        assert!(installer.list_installed().unwrap().is_empty());
    }

    #[test]
    fn list_installed_ignores_stray_files() {
        let dir = TempDir::new().unwrap();
        let plugins = dir.path().join("plugins");
        std::fs::create_dir_all(plugins.join("slate")).unwrap();
        std::fs::write(plugins.join("stray.txt"), "x").unwrap();
        std::fs::write(plugins.join("slate").join("note.txt"), "x").unwrap();

        let installer = PluginInstaller::new(plugins);
        assert!(installer.list_installed().unwrap().is_empty());
    }

    #[tokio::test]
    async fn remove_deletes_plugin_files_and_is_idempotent() {
        let f = fixture();
        f.installer.install(&f.resolved, &f.manifest).await.unwrap();

        f.installer.remove("slate", "weather").unwrap();
        assert!(f.installer.list_installed().unwrap().is_empty());
        assert!(f.installer.remove("slate", "weather").is_ok());
    }

    #[tokio::test]
    async fn install_locked_verifies_hash_and_writes_files() {
        let f = fixture();
        let installed = f.installer.install(&f.resolved, &f.manifest).await.unwrap();
        let locked = installed.to_locked();
        f.installer.remove("slate", "weather").unwrap();

        let reinstalled = f
            .installer
            .install_locked("official/slate/weather", &locked, &f.manifest)
            .await
            .unwrap();
        assert!(reinstalled.path.exists());
        assert_eq!(reinstalled.sha256, locked.sha256);
    }

    #[tokio::test]
    async fn install_locked_rejects_version_drift() {
        let f = fixture();
        let mut locked = f
            .installer
            .install(&f.resolved, &f.manifest)
            .await
            .unwrap()
            .to_locked();
        locked.version = "9.9.9".to_string();

        let err = f
            .installer
            .install_locked("official/slate/weather", &locked, &f.manifest)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("expects version"));
    }

    #[tokio::test]
    async fn install_locked_rejects_permission_drift() {
        let f = fixture();
        let mut locked = f
            .installer
            .install(&f.resolved, &f.manifest)
            .await
            .unwrap()
            .to_locked();
        locked.permissions_hash = "stale".to_string();

        let err = f
            .installer
            .install_locked("official/slate/weather", &locked, &f.manifest)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("have changed since it was locked"));
    }

    #[tokio::test]
    async fn install_locked_rejects_artifact_hash_mismatch() {
        let f = fixture();
        let mut locked = f
            .installer
            .install(&f.resolved, &f.manifest)
            .await
            .unwrap()
            .to_locked();
        locked.sha256 = sha256_hex(b"other");

        let err = f
            .installer
            .install_locked("official/slate/weather", &locked, &f.manifest)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Integrity check failed"));
    }

    #[tokio::test]
    async fn install_locked_rejects_unqualified_name() {
        let f = fixture();
        let mut locked = f
            .installer
            .install(&f.resolved, &f.manifest)
            .await
            .unwrap()
            .to_locked();
        locked.name = "weather".to_string();

        let err = f
            .installer
            .install_locked("official/slate/weather", &locked, &f.manifest)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("is not '<publisher>/<name>'"));
    }

    #[test]
    fn plugin_dir_nests_by_publisher() {
        let installer = PluginInstaller::new(PathBuf::from("/plugins"));
        let dir = installer.plugin_dir("slate", "weather");
        assert!(dir.ends_with(Path::new("slate").join("weather")));
    }

    #[test]
    fn default_dir_is_under_the_data_directory() {
        let dir = PluginInstaller::default_dir().unwrap();
        assert!(dir.ends_with(Path::new("slate").join("plugins")));
    }

    #[test]
    fn split_qualified_requires_a_slash() {
        assert_eq!(
            split_qualified("slate/weather").unwrap(),
            ("slate", "weather")
        );
        assert!(split_qualified("weather").is_err());
    }

    #[tokio::test]
    async fn fetch_bytes_reports_http_error_status() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 500 Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await;
        });

        let err = fetch_bytes(&format!("http://{addr}/x.wasm"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("500"));
    }

    #[tokio::test]
    async fn fetch_bytes_reads_an_http_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 3\r\nconnection: close\r\n\r\nabc")
                .await;
        });

        let bytes = fetch_bytes(&format!("http://{addr}/x.wasm")).await.unwrap();
        assert_eq!(bytes, b"abc");
    }

    #[test]
    fn registry_version_permissions_are_mirrored_for_display() {
        let version = RegistryVersion {
            version: "1.0.0".to_string(),
            artifact: "a".to_string(),
            manifest: "m".to_string(),
            sha256: "s".to_string(),
            slate_api: 1,
            os: vec![],
            permissions: Default::default(),
            yanked: false,
            yank_reason: None,
        };
        assert!(version.permission_set().is_empty());
    }
}
