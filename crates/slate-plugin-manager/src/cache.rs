//! Fetching and on-disk caching of registry indexes.
//!
//! Registry indexes list every plugin and every version, so a single cached fetch
//! answers search, info, resolution, and update checks. Caching also means the CLI
//! and the in-app UI stay responsive and mostly work offline.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::registry::Registry;

/// How long a cached index is considered fresh.
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(60 * 60 * 6);

/// Fetches registry indexes, caching them under the data directory.
#[derive(Debug, Clone)]
pub struct RegistryCache {
    cache_dir: PathBuf,
    max_age: Duration,
}

impl RegistryCache {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self {
            cache_dir,
            max_age: DEFAULT_MAX_AGE,
        }
    }

    /// Override the staleness threshold.
    pub fn with_max_age(mut self, max_age: Duration) -> Self {
        self.max_age = max_age;
        self
    }

    /// Default cache location (`<data dir>/slate/registries`).
    pub fn default_dir() -> Result<PathBuf> {
        let data_dir = dirs::data_dir().context("Could not determine data directory")?;
        Ok(data_dir.join("slate").join("registries"))
    }

    /// Path of the cached index for a registry.
    pub fn cache_path(&self, name: &str) -> PathBuf {
        self.cache_dir.join(format!("{name}.toml"))
    }

    /// Whether a cached index exists and is still within the staleness threshold.
    pub fn is_fresh(&self, name: &str) -> bool {
        let path = self.cache_path(name);
        let Ok(metadata) = std::fs::metadata(&path) else {
            return false;
        };
        let Ok(modified) = metadata.modified() else {
            return false;
        };
        match SystemTime::now().duration_since(modified) {
            Ok(age) => age <= self.max_age,
            // A modification time in the future is treated as fresh rather than an
            // error, since clock skew shouldn't force a refetch loop.
            Err(_) => true,
        }
    }

    /// Read a cached index without touching the network.
    pub fn load_cached(&self, name: &str) -> Result<Registry> {
        let path = self.cache_path(name);
        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("No cached index for registry '{name}'"))?;
        Registry::parse(&content)
            .with_context(|| format!("Cached index for registry '{name}' is invalid"))
    }

    /// Write an index body to the cache after validating it parses.
    pub fn store(&self, name: &str, content: &str) -> Result<Registry> {
        let registry = Registry::parse(content)
            .with_context(|| format!("Registry '{name}' returned an invalid index"))?;
        std::fs::create_dir_all(&self.cache_dir).with_context(|| {
            format!(
                "Failed to create cache directory {}",
                self.cache_dir.display()
            )
        })?;
        let path = self.cache_path(name);
        std::fs::write(&path, content)
            .with_context(|| format!("Failed to write cache file {}", path.display()))?;
        Ok(registry)
    }

    /// Remove a registry's cached index, if present.
    pub fn invalidate(&self, name: &str) -> Result<()> {
        let path = self.cache_path(name);
        if path.exists() {
            std::fs::remove_file(&path)
                .with_context(|| format!("Failed to remove cache file {}", path.display()))?;
        }
        Ok(())
    }

    /// Get a registry index, using the cache when it is fresh.
    ///
    /// When `refresh` is set the cache is bypassed. If a refetch fails but a stale
    /// cached copy exists, the stale copy is used so transient network problems
    /// don't break browsing.
    pub async fn get(&self, name: &str, url: &str, refresh: bool) -> Result<Registry> {
        if !refresh && self.is_fresh(name) {
            if let Ok(registry) = self.load_cached(name) {
                return Ok(registry);
            }
        }

        match fetch_index(url).await {
            Ok(content) => self.store(name, &content),
            Err(fetch_error) => match self.load_cached(name) {
                Ok(registry) => {
                    tracing::warn!(
                        "Using stale cached index for registry '{name}': {fetch_error:#}"
                    );
                    Ok(registry)
                }
                Err(_) => Err(fetch_error),
            },
        }
    }
}

/// Read a registry index from an HTTP(S) URL, a `file://` URL, or a local path.
///
/// Local sources are supported so private registries and tests work without a
/// server.
pub async fn fetch_index(url: &str) -> Result<String> {
    if let Some(path) = local_path_for(url) {
        return std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read registry index from {}", path.display()));
    }

    let client = reqwest::Client::new();
    let response = client
        .get(url)
        .header("User-Agent", "slate-plugin-manager")
        .send()
        .await
        .with_context(|| format!("Failed to fetch registry index from {url}"))?;

    if !response.status().is_success() {
        bail!(
            "Failed to fetch registry index from {url}: HTTP {}",
            response.status()
        );
    }

    response
        .text()
        .await
        .with_context(|| format!("Failed to read registry index body from {url}"))
}

/// Interpret a registry URL as a local filesystem path, if it is one.
pub fn local_path_for(url: &str) -> Option<PathBuf> {
    if let Some(rest) = url.strip_prefix("file://") {
        // file:///c:/x on Windows and file:///srv/x on Unix both leave a leading
        // slash that has to go for Windows-style absolute paths.
        let trimmed = rest.strip_prefix('/').unwrap_or(rest);
        if cfg!(windows) && is_windows_absolute(trimmed) {
            return Some(PathBuf::from(trimmed));
        }
        return Some(PathBuf::from(rest));
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return None;
    }
    let path = Path::new(url);
    if path.is_absolute() || url.starts_with('.') {
        return Some(path.to_path_buf());
    }
    None
}

fn is_windows_absolute(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::sample_index;
    use std::time::Duration;
    use tempfile::TempDir;

    fn cache(dir: &TempDir) -> RegistryCache {
        RegistryCache::new(dir.path().join("registries"))
    }

    #[test]
    fn store_then_load_round_trips_an_index() {
        let dir = TempDir::new().unwrap();
        let cache = cache(&dir);

        let stored = cache.store("official", &sample_index()).unwrap();
        assert_eq!(stored.plugins.len(), 3);

        let loaded = cache.load_cached("official").unwrap();
        assert_eq!(loaded, stored);
    }

    #[test]
    fn store_rejects_an_invalid_index() {
        let dir = TempDir::new().unwrap();
        let cache = cache(&dir);

        let err = cache.store("official", "= = =").unwrap_err();
        assert!(format!("{err:#}").contains("invalid index"));
        assert!(!cache.cache_path("official").exists());
    }

    #[test]
    fn load_cached_errors_when_absent() {
        let dir = TempDir::new().unwrap();
        let err = cache(&dir).load_cached("missing").unwrap_err();
        assert!(err.to_string().contains("No cached index"));
    }

    #[test]
    fn load_cached_errors_when_file_is_corrupt() {
        let dir = TempDir::new().unwrap();
        let cache = cache(&dir);
        std::fs::create_dir_all(cache.cache_path("x").parent().unwrap()).unwrap();
        std::fs::write(cache.cache_path("x"), "= = =").unwrap();

        let err = cache.load_cached("x").unwrap_err();
        assert!(err.to_string().contains("is invalid"));
    }

    #[test]
    fn is_fresh_is_false_without_a_cache_file() {
        let dir = TempDir::new().unwrap();
        assert!(!cache(&dir).is_fresh("official"));
    }

    #[test]
    fn is_fresh_is_true_right_after_storing() {
        let dir = TempDir::new().unwrap();
        let cache = cache(&dir);
        cache.store("official", &sample_index()).unwrap();
        assert!(cache.is_fresh("official"));
    }

    #[test]
    fn is_fresh_is_false_once_max_age_elapses() {
        let dir = TempDir::new().unwrap();
        let cache = cache(&dir).with_max_age(Duration::from_secs(0));
        cache.store("official", &sample_index()).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert!(!cache.is_fresh("official"));
    }

    #[test]
    fn invalidate_removes_the_cache_file_and_is_idempotent() {
        let dir = TempDir::new().unwrap();
        let cache = cache(&dir);
        cache.store("official", &sample_index()).unwrap();

        cache.invalidate("official").unwrap();
        assert!(!cache.cache_path("official").exists());
        assert!(cache.invalidate("official").is_ok());
    }

    #[test]
    fn cache_path_is_named_after_the_registry() {
        let dir = TempDir::new().unwrap();
        let path = cache(&dir).cache_path("work");
        assert!(path.ends_with("work.toml"));
    }

    #[test]
    fn default_dir_is_under_the_data_directory() {
        let dir = RegistryCache::default_dir().unwrap();
        assert!(dir.ends_with(Path::new("slate").join("registries")));
    }

    #[test]
    fn local_path_for_detects_file_urls_and_paths() {
        assert!(local_path_for("https://example.test/index.toml").is_none());
        assert!(local_path_for("http://example.test/index.toml").is_none());
        assert!(local_path_for("./registry/index.toml").is_some());
        assert!(local_path_for("plain-relative.toml").is_none());

        if cfg!(windows) {
            assert_eq!(
                local_path_for("file:///C:/registry/index.toml").unwrap(),
                PathBuf::from("C:/registry/index.toml")
            );
            assert!(local_path_for("C:\\registry\\index.toml").is_some());
        } else {
            assert_eq!(
                local_path_for("file:///srv/registry/index.toml").unwrap(),
                PathBuf::from("/srv/registry/index.toml")
            );
            assert!(local_path_for("/srv/registry/index.toml").is_some());
        }
    }

    #[test]
    fn is_windows_absolute_detects_drive_prefixes() {
        assert!(is_windows_absolute("C:/x"));
        assert!(!is_windows_absolute("/srv/x"));
        assert!(!is_windows_absolute("x"));
    }

    #[tokio::test]
    async fn fetch_index_reads_a_local_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("index.toml");
        std::fs::write(&path, sample_index()).unwrap();

        let content = fetch_index(path.to_str().unwrap()).await.unwrap();
        assert!(content.contains("slate/weather"));
    }

    #[tokio::test]
    async fn fetch_index_errors_on_missing_local_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nope.toml");

        let err = fetch_index(path.to_str().unwrap()).await.unwrap_err();
        assert!(err.to_string().contains("Failed to read registry index"));
    }

    #[tokio::test]
    async fn get_fetches_and_caches_from_a_local_source() {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("index.toml");
        std::fs::write(&source, sample_index()).unwrap();
        let cache = cache(&dir);

        let registry = cache
            .get("official", source.to_str().unwrap(), false)
            .await
            .unwrap();
        assert_eq!(registry.plugins.len(), 3);
        assert!(cache.cache_path("official").exists());
    }

    #[tokio::test]
    async fn get_serves_from_cache_when_fresh() {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("index.toml");
        std::fs::write(&source, sample_index()).unwrap();
        let cache = cache(&dir);

        cache
            .get("official", source.to_str().unwrap(), false)
            .await
            .unwrap();
        // Remove the upstream source: a fresh cache must not need it.
        std::fs::remove_file(&source).unwrap();

        let registry = cache
            .get("official", source.to_str().unwrap(), false)
            .await
            .unwrap();
        assert_eq!(registry.plugins.len(), 3);
    }

    #[tokio::test]
    async fn get_falls_back_to_stale_cache_when_refetch_fails() {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("index.toml");
        std::fs::write(&source, sample_index()).unwrap();
        let cache = cache(&dir).with_max_age(Duration::from_secs(0));

        cache
            .get("official", source.to_str().unwrap(), false)
            .await
            .unwrap();
        std::fs::remove_file(&source).unwrap();
        std::thread::sleep(Duration::from_millis(20));

        let registry = cache
            .get("official", source.to_str().unwrap(), false)
            .await
            .unwrap();
        assert_eq!(registry.plugins.len(), 3);
    }

    #[tokio::test]
    async fn get_refresh_bypasses_a_fresh_cache() {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("index.toml");
        std::fs::write(&source, sample_index()).unwrap();
        let cache = cache(&dir);

        cache
            .get("official", source.to_str().unwrap(), false)
            .await
            .unwrap();

        let updated = sample_index().replace("Current conditions and forecast", "Updated text");
        std::fs::write(&source, updated).unwrap();

        let registry = cache
            .get("official", source.to_str().unwrap(), true)
            .await
            .unwrap();
        assert_eq!(registry.plugins[0].description, "Updated text");
    }

    #[tokio::test]
    async fn get_errors_when_fetch_fails_and_no_cache_exists() {
        let dir = TempDir::new().unwrap();
        let cache = cache(&dir);
        let missing = dir.path().join("missing.toml");

        let err = cache
            .get("official", missing.to_str().unwrap(), false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Failed to read registry index"));
    }

    #[tokio::test]
    async fn fetch_index_reports_http_error_status() {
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
                    b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await;
        });

        let err = fetch_index(&format!("http://{addr}/index.toml"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("404"));
    }

    #[tokio::test]
    async fn fetch_index_reads_an_http_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body = sample_index();
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-type: text/plain\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );

        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf).await;
            let _ = stream.write_all(response.as_bytes()).await;
        });

        let content = fetch_index(&format!("http://{addr}/index.toml"))
            .await
            .unwrap();
        assert!(content.contains("slate/weather"));
    }
}
