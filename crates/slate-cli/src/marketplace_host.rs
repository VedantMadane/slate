//! Wiring the marketplace overlay to real installs.
//!
//! The overlay itself is pure state; this module performs the IO it asks for and
//! feeds results back, including writing the config file when a plugin is placed
//! on the dashboard.

use anyhow::{bail, Context, Result};
use std::collections::HashMap;

use slate_core::config_writer;
use slate_core::marketplace::{
    InstallState, Marketplace, MarketplaceEntry, MarketplaceRequest, RegistryRow,
};
use slate_core::SlateConfig;
use slate_plugin_manager::cache::RegistryCache;
use slate_plugin_manager::install::PluginInstaller;
use slate_plugin_manager::lockfile::Lockfile;
use slate_plugin_manager::prompt;
use slate_plugin_manager::registry::Registry;
use slate_plugin_manager::resolver::{self, PluginRef, VersionReq};

use crate::ops;

/// Everything the marketplace needs to perform real work.
pub struct MarketplaceHost {
    pub config: SlateConfig,
    pub installer: PluginInstaller,
    pub cache: RegistryCache,
    pub lockfile: Lockfile,
    pub registries: HashMap<String, Registry>,
    pub registry_errors: Vec<(String, String)>,
    /// Where the config file lives, so placements can be persisted.
    pub config_path: std::path::PathBuf,
}

impl MarketplaceHost {
    pub fn new(config: SlateConfig, config_path: std::path::PathBuf) -> Result<Self> {
        Ok(Self {
            config,
            installer: PluginInstaller::new(PluginInstaller::default_dir()?),
            cache: RegistryCache::new(RegistryCache::default_dir()?),
            lockfile: Lockfile::load_default()?,
            registries: HashMap::new(),
            registry_errors: Vec::new(),
            config_path,
        })
    }

    /// Reload every configured registry index.
    pub async fn refresh(&mut self, force: bool) {
        let (registries, errors) = ops::load_registries(&self.config, &self.cache, force).await;
        self.registries = registries;
        self.registry_errors = errors;
    }

    /// Rows for the registry management view.
    pub fn registry_rows(&self) -> Vec<RegistryRow> {
        self.config
            .effective_registries()
            .into_iter()
            .map(|entry| {
                let error = self
                    .registry_errors
                    .iter()
                    .find(|(name, _)| *name == entry.name)
                    .map(|(_, message)| message.clone());
                RegistryRow {
                    plugin_count: self.registries.get(&entry.name).map(|r| r.plugins.len()),
                    error,
                    name: entry.name,
                    url: entry.url,
                }
            })
            .collect()
    }

    /// Build the plugin list shown in the overlay.
    pub fn entries(&self) -> Vec<MarketplaceEntry> {
        let os = resolver::current_os();
        let configured: Vec<String> = self
            .config
            .widget
            .iter()
            .map(|w| w.widget_type.clone())
            .collect();

        let mut names: Vec<&String> = self.registries.keys().collect();
        names.sort();

        let mut entries = Vec::new();
        for registry_name in names {
            let registry = &self.registries[registry_name];
            for plugin in &registry.plugins {
                let reference = format!("plugin:{registry_name}/{}", plugin.name);
                let latest = plugin.latest_installable(os);
                let installed = self.lockfile.get(&reference).map(|l| l.version.clone());

                let state = match (&installed, &latest) {
                    (Some(installed), Some(latest)) if *installed != latest.version => {
                        InstallState::UpdateAvailable {
                            installed: installed.clone(),
                            latest: latest.version.clone(),
                        }
                    }
                    (Some(installed), _) => InstallState::Installed {
                        version: installed.clone(),
                    },
                    (None, _) => InstallState::NotInstalled,
                };

                entries.push(MarketplaceEntry {
                    permission_lines: latest
                        .map(|v| prompt::describe(&v.permission_set()))
                        .unwrap_or_default(),
                    latest_version: latest.map(|v| v.version.clone()),
                    in_config: configured.contains(&reference),
                    reference,
                    registry: registry_name.clone(),
                    name: plugin.name.clone(),
                    description: plugin.description.clone(),
                    tags: plugin.tags.clone(),
                    state,
                });
            }
        }
        entries
    }

    /// Push the current view of the world into the overlay.
    pub fn sync(&self, market: &mut Marketplace) {
        market.set_entries(self.entries());
        market.set_registries(self.registry_rows());
    }

    /// Install or update one plugin.
    ///
    /// `approved` is the permission summary the user was actually shown. The plan
    /// is re-checked against it so the TUI can never install a capability set that
    /// differs from the one on the confirmation screen.
    pub async fn install(&mut self, reference: &str, approved: &[String]) -> Result<String> {
        let plugin_ref = PluginRef::parse(reference)?;
        let registry = self
            .registries
            .get(&plugin_ref.registry)
            .with_context(|| format!("Registry '{}' is not loaded", plugin_ref.registry))?;

        let plan = ops::plan_install(
            &plugin_ref,
            &VersionReq::Latest,
            registry,
            &self.installer,
            &self.lockfile,
        )
        .await?;

        let actual = prompt::describe(&plan.permissions);
        if plan.needs_confirmation() && actual != approved {
            bail!(
                "Permissions changed since they were shown; install cancelled. Reopen to review."
            );
        }

        let installed = ops::apply_install(&plan, &self.installer, &mut self.lockfile).await?;
        self.lockfile.save_default()?;
        Ok(installed.version)
    }

    /// Uninstall a plugin, and take it off the dashboard if it was placed.
    pub fn remove(&mut self, reference: &str) -> Result<()> {
        let plugin_ref = PluginRef::parse(reference)?;
        self.installer
            .remove(&plugin_ref.publisher, &plugin_ref.name)?;
        self.lockfile.unlock(reference);
        self.lockfile.save_default()?;

        // Leaving a widget pointing at an uninstalled plugin would turn into an
        // error tile on the next launch, so remove the config entry too.
        if self.config_contains(reference) {
            self.remove_from_dashboard(reference)?;
        }
        Ok(())
    }

    fn config_contains(&self, reference: &str) -> bool {
        self.config
            .widget
            .iter()
            .any(|w| w.widget_type == reference)
    }

    /// Add a plugin to the dashboard config at the first free grid position.
    pub fn add_to_dashboard(&mut self, reference: &str) -> Result<()> {
        let mut doc = config_writer::load_document(&self.config_path)?;
        let position = config_writer::find_free_position(
            &doc,
            self.config.layout.rows,
            self.config.layout.cols,
        );

        // A position in a new row means the grid was full; grow it so the widget
        // is actually visible rather than silently clipped.
        if position.row >= self.config.layout.rows {
            config_writer::set_layout_rows(&mut doc, position.row.saturating_add(1));
        }

        config_writer::add_widget(&mut doc, reference, position, None)?;
        config_writer::save_document(&self.config_path, &doc)?;
        self.reload_config()
    }

    /// Remove a plugin's widget from the dashboard config.
    pub fn remove_from_dashboard(&mut self, reference: &str) -> Result<()> {
        let mut doc = config_writer::load_document(&self.config_path)?;
        if config_writer::remove_widget(&mut doc, reference)? {
            config_writer::save_document(&self.config_path, &doc)?;
            self.reload_config()?;
        }
        Ok(())
    }

    fn reload_config(&mut self) -> Result<()> {
        self.config = SlateConfig::load_from(&self.config_path)?;
        Ok(())
    }
}

/// Perform one marketplace request, updating the overlay with the outcome.
pub async fn handle_request(
    host: &mut MarketplaceHost,
    market: &mut Marketplace,
    request: MarketplaceRequest,
) {
    match request {
        MarketplaceRequest::RefreshRegistries => {
            host.refresh(true).await;
            host.sync(market);
        }
        MarketplaceRequest::Install { reference } | MarketplaceRequest::Update { reference } => {
            // The permission lines the user just approved on the confirm screen.
            let approved = market
                .visible()
                .into_iter()
                .find(|e| e.reference == reference)
                .map(|e| e.permission_lines.clone())
                .unwrap_or_default();

            market.set_state(&reference, InstallState::Working);
            match host.install(&reference, &approved).await {
                Ok(version) => {
                    market.set_state(&reference, InstallState::Installed { version });
                    market.status = Some(format!("Installed {reference}"));
                }
                Err(e) => {
                    market.set_state(
                        &reference,
                        InstallState::Failed {
                            message: short_error(&e),
                        },
                    );
                }
            }
        }
        MarketplaceRequest::Remove { reference } => match host.remove(&reference) {
            Ok(()) => {
                market.set_state(&reference, InstallState::NotInstalled);
                market.set_in_config(&reference, false);
                market.status = Some(format!("Removed {reference}"));
            }
            Err(e) => market.status = Some(short_error(&e)),
        },
        MarketplaceRequest::AddToDashboard { reference } => {
            match host.add_to_dashboard(&reference) {
                Ok(()) => {
                    market.set_in_config(&reference, true);
                    market.status =
                        Some("Added to the dashboard. Restart slate to see it.".to_string());
                }
                Err(e) => market.status = Some(short_error(&e)),
            }
        }
        MarketplaceRequest::RemoveFromDashboard { reference } => {
            match host.remove_from_dashboard(&reference) {
                Ok(()) => {
                    market.set_in_config(&reference, false);
                    market.status = Some("Removed from the dashboard.".to_string());
                }
                Err(e) => market.status = Some(short_error(&e)),
            }
        }
    }
}

/// A one-line error suitable for a status bar.
fn short_error(error: &anyhow::Error) -> String {
    error
        .to_string()
        .lines()
        .next()
        .unwrap_or("unknown error")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use slate_plugin_manager::lockfile::LockedPlugin;
    use slate_plugin_manager::update as update_check;
    use tempfile::TempDir;

    const INDEX: &str = r#"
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
  permissions = { network = ["api.openweathermap.org"] }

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
"#;

    /// A host wired to a temp dir, with the sample index preloaded.
    fn test_host(config_toml: &str) -> (MarketplaceHost, TempDir) {
        let dir = TempDir::new().unwrap();
        let config_path = dir.path().join("slate.toml");
        std::fs::write(&config_path, config_toml).unwrap();

        let host = MarketplaceHost {
            config: SlateConfig::load_from(&config_path).unwrap(),
            installer: PluginInstaller::new(dir.path().join("plugins")),
            cache: RegistryCache::new(dir.path().join("cache")),
            lockfile: Lockfile::default(),
            registries: HashMap::from([("official".to_string(), Registry::parse(INDEX).unwrap())]),
            registry_errors: Vec::new(),
            config_path,
        };
        (host, dir)
    }

    fn locked(version: &str) -> LockedPlugin {
        LockedPlugin {
            registry: "official".to_string(),
            name: "slate/weather".to_string(),
            version: version.to_string(),
            artifact_url: "https://example.test/w.wasm".to_string(),
            sha256: "aaaa".to_string(),
            permissions_hash: "hash".to_string(),
        }
    }

    #[test]
    fn entries_report_uninstalled_plugins() {
        let (host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        let entries = host.entries();

        assert_eq!(entries.len(), 2);
        let weather = entries
            .iter()
            .find(|e| e.name == "slate/weather")
            .expect("weather listed");
        assert_eq!(weather.reference, "plugin:official/slate/weather");
        assert_eq!(weather.state, InstallState::NotInstalled);
        assert!(!weather.in_config);
        assert!(weather
            .permission_lines
            .iter()
            .any(|l| l.contains("api.openweathermap.org")));
    }

    #[test]
    fn entries_report_installed_and_outdated_plugins() {
        let (mut host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        host.lockfile
            .lock("plugin:official/slate/weather", locked("1.2.0"));
        let installed = host
            .entries()
            .into_iter()
            .find(|e| e.name == "slate/weather")
            .unwrap();
        assert_eq!(
            installed.state,
            InstallState::Installed {
                version: "1.2.0".to_string()
            }
        );

        host.lockfile
            .lock("plugin:official/slate/weather", locked("1.0.0"));
        let outdated = host
            .entries()
            .into_iter()
            .find(|e| e.name == "slate/weather")
            .unwrap();
        assert_eq!(
            outdated.state,
            InstallState::UpdateAvailable {
                installed: "1.0.0".to_string(),
                latest: "1.2.0".to_string()
            }
        );
    }

    #[test]
    fn entries_flag_plugins_already_on_the_dashboard() {
        let (host, _dir) = test_host(
            "[layout]\nrows = 2\ncols = 2\n\n[[widget]]\ntype = \"plugin:official/slate/weather\"\nposition = { row = 0, col = 0 }\n",
        );
        let weather = host
            .entries()
            .into_iter()
            .find(|e| e.name == "slate/weather")
            .unwrap();
        assert!(weather.in_config);
    }

    #[test]
    fn entries_have_no_version_when_the_os_is_unsupported() {
        let (host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        let istats = host
            .entries()
            .into_iter()
            .find(|e| e.name == "ada/istats")
            .unwrap();

        if resolver::current_os() == "macos" {
            assert_eq!(istats.latest_version.as_deref(), Some("2.0.0"));
        } else {
            assert!(istats.latest_version.is_none());
        }
    }

    #[test]
    fn registry_rows_report_counts_and_errors() {
        let (mut host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        let rows = host.registry_rows();
        let official = rows.iter().find(|r| r.name == "official").unwrap();
        assert_eq!(official.plugin_count, Some(2));
        assert!(official.error.is_none());

        host.registries.clear();
        host.registry_errors
            .push(("official".to_string(), "unreachable".to_string()));
        let rows = host.registry_rows();
        let official = rows.iter().find(|r| r.name == "official").unwrap();
        assert_eq!(official.error.as_deref(), Some("unreachable"));
        assert!(official.plugin_count.is_none());
    }

    #[test]
    fn adding_to_the_dashboard_writes_the_config_and_reloads() {
        let (mut host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        host.add_to_dashboard("plugin:official/slate/weather")
            .unwrap();

        let written = std::fs::read_to_string(&host.config_path).unwrap();
        assert!(written.contains("plugin:official/slate/weather"));
        assert_eq!(host.config.widget.len(), 1);
    }

    #[test]
    fn adding_preserves_comments_in_the_config() {
        let (mut host, _dir) =
            test_host("# my dashboard\n[layout]\nrows = 2\ncols = 2\n# keep this comment\n");
        host.add_to_dashboard("plugin:official/slate/weather")
            .unwrap();

        let written = std::fs::read_to_string(&host.config_path).unwrap();
        assert!(written.contains("# my dashboard"));
        assert!(written.contains("# keep this comment"));
    }

    #[test]
    fn adding_places_widgets_in_distinct_positions() {
        let (mut host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        host.add_to_dashboard("plugin:official/slate/weather")
            .unwrap();
        host.add_to_dashboard("plugin:official/ada/istats").unwrap();

        assert_eq!(host.config.widget.len(), 2);
        let first = &host.config.widget[0].position;
        let second = &host.config.widget[1].position;
        assert!(
            first.row != second.row || first.col != second.col,
            "widgets must not overlap: {first:?} vs {second:?}"
        );
    }

    #[test]
    fn adding_to_a_full_grid_grows_the_layout() {
        let (mut host, _dir) = test_host(
            "[layout]\nrows = 1\ncols = 1\n\n[[widget]]\ntype = \"builtin:clock\"\nposition = { row = 0, col = 0 }\n",
        );
        host.add_to_dashboard("plugin:official/slate/weather")
            .unwrap();

        // The new widget must be inside the grid, not clipped off the bottom.
        assert!(host.config.layout.rows >= 2);
        let added = host
            .config
            .widget
            .iter()
            .find(|w| w.widget_type == "plugin:official/slate/weather")
            .unwrap();
        assert!(added.position.row < host.config.layout.rows);
    }

    #[test]
    fn removing_from_the_dashboard_updates_the_config() {
        let (mut host, _dir) = test_host(
            "[layout]\nrows = 2\ncols = 2\n\n[[widget]]\ntype = \"plugin:official/slate/weather\"\nposition = { row = 0, col = 0 }\n",
        );
        host.remove_from_dashboard("plugin:official/slate/weather")
            .unwrap();

        assert!(host.config.widget.is_empty());
        let written = std::fs::read_to_string(&host.config_path).unwrap();
        assert!(!written.contains("plugin:official/slate/weather"));
    }

    #[test]
    fn removing_a_widget_that_is_not_configured_is_a_noop() {
        let (mut host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        host.remove_from_dashboard("plugin:official/slate/weather")
            .unwrap();
        assert!(host.config.widget.is_empty());
    }

    #[test]
    fn uninstalling_also_removes_the_widget_from_the_dashboard() {
        let (mut host, _dir) = test_host(
            "[layout]\nrows = 2\ncols = 2\n\n[[widget]]\ntype = \"plugin:official/slate/weather\"\nposition = { row = 0, col = 0 }\n",
        );
        host.lockfile
            .lock("plugin:official/slate/weather", locked("1.2.0"));

        // An installed-but-unreferenced widget would render as an error tile.
        host.remove("plugin:official/slate/weather").unwrap();

        assert!(host.config.widget.is_empty());
        assert!(host.lockfile.get("plugin:official/slate/weather").is_none());
    }

    #[test]
    fn outdated_reports_plugins_with_newer_versions() {
        let (mut host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        host.lockfile
            .lock("plugin:official/slate/weather", locked("1.0.0"));

        let report =
            update_check::check_outdated(&host.lockfile, &host.registries, resolver::current_os());
        assert_eq!(report.updates.len(), 1);
        assert_eq!(report.updates[0].latest_version, "1.2.0");
    }

    #[tokio::test]
    async fn add_to_dashboard_request_marks_the_entry_as_placed() {
        let (mut host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        let mut market = Marketplace::new();
        host.sync(&mut market);

        handle_request(
            &mut host,
            &mut market,
            MarketplaceRequest::AddToDashboard {
                reference: "plugin:official/slate/weather".to_string(),
            },
        )
        .await;

        let entry = market
            .visible()
            .into_iter()
            .find(|e| e.name == "slate/weather")
            .unwrap();
        assert!(entry.in_config);
        assert!(market.status.is_some());
    }

    #[tokio::test]
    async fn remove_from_dashboard_request_clears_the_flag() {
        let (mut host, _dir) = test_host(
            "[layout]\nrows = 2\ncols = 2\n\n[[widget]]\ntype = \"plugin:official/slate/weather\"\nposition = { row = 0, col = 0 }\n",
        );
        let mut market = Marketplace::new();
        host.sync(&mut market);

        handle_request(
            &mut host,
            &mut market,
            MarketplaceRequest::RemoveFromDashboard {
                reference: "plugin:official/slate/weather".to_string(),
            },
        )
        .await;

        let entry = market
            .visible()
            .into_iter()
            .find(|e| e.name == "slate/weather")
            .unwrap();
        assert!(!entry.in_config);
    }

    #[tokio::test]
    async fn a_failed_install_is_surfaced_on_the_entry() {
        let (mut host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        let mut market = Marketplace::new();
        host.sync(&mut market);

        // The artifact URL is unreachable, so this must fail rather than hang or panic.
        handle_request(
            &mut host,
            &mut market,
            MarketplaceRequest::Install {
                reference: "plugin:official/slate/weather".to_string(),
            },
        )
        .await;

        let entry = market
            .visible()
            .into_iter()
            .find(|e| e.name == "slate/weather")
            .unwrap();
        assert!(matches!(entry.state, InstallState::Failed { .. }));
    }

    #[tokio::test]
    async fn installing_an_unknown_registry_fails_cleanly() {
        let (mut host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        let mut market = Marketplace::new();
        host.sync(&mut market);

        let error = host
            .install("plugin:private/slate/weather", &[])
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("is not loaded"));
    }

    #[test]
    fn a_consent_mismatch_is_detected_before_installing() {
        // The confirm screen renders `prompt::describe` of the planned permissions,
        // so the same comparison the installer makes must reject a changed set.
        let permissions = slate_plugin_manager::PermissionSet {
            network: vec!["api.openweathermap.org".to_string()],
            ..Default::default()
        };
        let shown = prompt::describe(&permissions);

        let mut escalated = permissions.clone();
        escalated.exec = vec!["sh".to_string()];
        let actual = prompt::describe(&escalated);

        assert_ne!(
            actual, shown,
            "escalated permissions must not compare equal"
        );
        assert_eq!(prompt::describe(&permissions), shown);
    }

    #[tokio::test]
    async fn removing_an_uninstalled_plugin_reports_a_status() {
        let (mut host, _dir) = test_host("[layout]\nrows = 2\ncols = 2\n");
        let mut market = Marketplace::new();
        host.sync(&mut market);

        handle_request(
            &mut host,
            &mut market,
            MarketplaceRequest::Remove {
                reference: "plugin:official/slate/weather".to_string(),
            },
        )
        .await;
        assert!(market.status.is_some());
    }

    #[test]
    fn short_error_takes_only_the_first_line() {
        let error = anyhow::anyhow!("first line\nsecond line");
        assert_eq!(short_error(&error), "first line");
    }
}
