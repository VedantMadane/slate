//! The in-app plugin marketplace overlay.
//!
//! This module holds only state and pure transitions; fetching indexes and running
//! installs happens in the binary, which feeds results in. That keeps the browsing
//! experience fully testable and lets the UI stay responsive while work is pending.

/// What the marketplace overlay is currently showing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarketplaceView {
    /// Browsing and searching plugins.
    Browse,
    /// Reviewing the permissions of a selected plugin before installing.
    Confirm,
    /// Managing configured registries.
    Registries,
}

/// Install state of a plugin as shown in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallState {
    NotInstalled,
    Installed {
        version: String,
    },
    UpdateAvailable {
        installed: String,
        latest: String,
    },
    /// An install or update is running.
    Working,
    Failed {
        message: String,
    },
}

impl InstallState {
    /// Short label shown at the end of a list row.
    pub fn label(&self) -> String {
        match self {
            Self::NotInstalled => String::new(),
            Self::Installed { version } => format!("installed {version}"),
            Self::UpdateAvailable { installed, latest } => {
                format!("{installed} → {latest} available")
            }
            Self::Working => "working…".to_string(),
            Self::Failed { message } => format!("failed: {message}"),
        }
    }
}

/// One plugin as displayed in the marketplace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketplaceEntry {
    /// Config string, e.g. `plugin:official/slate/weather`.
    pub reference: String,
    pub registry: String,
    /// Namespaced `<publisher>/<name>`.
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub latest_version: Option<String>,
    /// Permission lines to show on the confirmation screen.
    pub permission_lines: Vec<String>,
    pub state: InstallState,
    /// Whether this plugin is already placed on the dashboard.
    pub in_config: bool,
}

/// A registry as displayed in the registry management view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryRow {
    pub name: String,
    pub url: String,
    pub plugin_count: Option<usize>,
    /// Set when the registry could not be loaded.
    pub error: Option<String>,
}

/// An action the UI wants the host binary to perform.
///
/// Returning intent rather than doing the work keeps this module free of IO and
/// makes every key binding assertable in a unit test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarketplaceRequest {
    Install {
        reference: String,
    },
    Update {
        reference: String,
    },
    Remove {
        reference: String,
    },
    /// Add the plugin to the dashboard config at a free grid position.
    AddToDashboard {
        reference: String,
    },
    RemoveFromDashboard {
        reference: String,
    },
    RefreshRegistries,
}

/// State of the marketplace overlay.
#[derive(Debug, Clone)]
pub struct Marketplace {
    pub view: MarketplaceView,
    entries: Vec<MarketplaceEntry>,
    pub registries: Vec<RegistryRow>,
    /// Current search filter.
    pub query: String,
    /// Whether keystrokes are being appended to the query.
    pub searching: bool,
    selected: usize,
    registry_selected: usize,
    /// Transient message shown at the bottom of the overlay.
    pub status: Option<String>,
    /// True while the initial index fetch is in flight.
    pub loading: bool,
}

impl Default for Marketplace {
    fn default() -> Self {
        Self::new()
    }
}

impl Marketplace {
    pub fn new() -> Self {
        Self {
            view: MarketplaceView::Browse,
            entries: Vec::new(),
            registries: Vec::new(),
            query: String::new(),
            searching: false,
            selected: 0,
            registry_selected: 0,
            status: None,
            loading: true,
        }
    }

    /// Replace the plugin list, keeping the selection on the same plugin when
    /// possible so a background refresh doesn't move the cursor under the user.
    pub fn set_entries(&mut self, entries: Vec<MarketplaceEntry>) {
        let previous = self.selected_reference();
        self.entries = entries;
        self.loading = false;
        self.selected = previous
            .and_then(|reference| {
                self.visible_indices()
                    .iter()
                    .position(|&i| self.entries[i].reference == reference)
            })
            .unwrap_or(0);
        self.clamp_selection();
    }

    pub fn set_registries(&mut self, registries: Vec<RegistryRow>) {
        self.registries = registries;
        self.registry_selected = self
            .registry_selected
            .min(self.registries.len().saturating_sub(1));
    }

    /// Update one plugin's install state in place.
    pub fn set_state(&mut self, reference: &str, state: InstallState) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.reference == reference) {
            entry.state = state;
        }
    }

    /// Mark a plugin as present on (or absent from) the dashboard.
    pub fn set_in_config(&mut self, reference: &str, in_config: bool) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.reference == reference) {
            entry.in_config = in_config;
        }
    }

    /// Indices of entries matching the current query, in display order.
    pub fn visible_indices(&self) -> Vec<usize> {
        if self.query.is_empty() {
            return (0..self.entries.len()).collect();
        }
        let needle = self.query.to_lowercase();
        (0..self.entries.len())
            .filter(|&i| {
                let entry = &self.entries[i];
                entry.name.to_lowercase().contains(&needle)
                    || entry.description.to_lowercase().contains(&needle)
                    || entry
                        .tags
                        .iter()
                        .any(|t| t.to_lowercase().contains(&needle))
            })
            .collect()
    }

    /// Entries matching the current query.
    pub fn visible(&self) -> Vec<&MarketplaceEntry> {
        self.visible_indices()
            .into_iter()
            .map(|i| &self.entries[i])
            .collect()
    }

    /// Index of the highlighted row among visible entries.
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn selected_entry(&self) -> Option<&MarketplaceEntry> {
        self.visible_indices()
            .get(self.selected)
            .map(|&i| &self.entries[i])
    }

    pub fn selected_reference(&self) -> Option<String> {
        self.selected_entry().map(|e| e.reference.clone())
    }

    pub fn selected_registry(&self) -> Option<&RegistryRow> {
        self.registries.get(self.registry_selected)
    }

    pub fn registry_selected_index(&self) -> usize {
        self.registry_selected
    }

    fn clamp_selection(&mut self) {
        let count = self.visible_indices().len();
        if count == 0 {
            self.selected = 0;
        } else if self.selected >= count {
            self.selected = count - 1;
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let count = self.visible_indices().len();
        if count == 0 {
            return;
        }
        let current = self.selected as isize;
        // Wrapping keeps long lists navigable with a single key.
        let next = (current + delta).rem_euclid(count as isize);
        self.selected = next as usize;
    }

    fn move_registry_selection(&mut self, delta: isize) {
        if self.registries.is_empty() {
            return;
        }
        let count = self.registries.len() as isize;
        let next = (self.registry_selected as isize + delta).rem_euclid(count);
        self.registry_selected = next as usize;
    }

    /// Handle a key press, returning a request for the host to carry out.
    ///
    /// Returns `None` when the key was consumed internally (navigation, typing).
    pub fn handle_key(&mut self, key: MarketplaceKey) -> Option<MarketplaceRequest> {
        self.status = None;

        if self.searching {
            match key {
                MarketplaceKey::Char(ch) => {
                    self.query.push(ch);
                    self.selected = 0;
                    return None;
                }
                MarketplaceKey::Backspace => {
                    self.query.pop();
                    self.selected = 0;
                    return None;
                }
                MarketplaceKey::Enter | MarketplaceKey::Escape => {
                    self.searching = false;
                    return None;
                }
                _ => return None,
            }
        }

        match self.view {
            MarketplaceView::Confirm => self.handle_confirm_key(key),
            MarketplaceView::Registries => self.handle_registries_key(key),
            MarketplaceView::Browse => self.handle_browse_key(key),
        }
    }

    fn handle_browse_key(&mut self, key: MarketplaceKey) -> Option<MarketplaceRequest> {
        match key {
            MarketplaceKey::Down => {
                self.move_selection(1);
                None
            }
            MarketplaceKey::Up => {
                self.move_selection(-1);
                None
            }
            MarketplaceKey::Char('/') => {
                self.searching = true;
                None
            }
            MarketplaceKey::Char('r') => Some(MarketplaceRequest::RefreshRegistries),
            MarketplaceKey::Char('g') => {
                self.view = MarketplaceView::Registries;
                None
            }
            MarketplaceKey::Enter | MarketplaceKey::Char('i') => {
                let entry = self.selected_entry()?;
                match &entry.state {
                    // Installing is the one action that can grant new capabilities,
                    // so it always routes through the confirmation screen.
                    InstallState::NotInstalled | InstallState::Failed { .. } => {
                        self.view = MarketplaceView::Confirm;
                        None
                    }
                    InstallState::UpdateAvailable { .. } => {
                        self.view = MarketplaceView::Confirm;
                        None
                    }
                    InstallState::Installed { .. } => {
                        let reference = entry.reference.clone();
                        if entry.in_config {
                            self.status = Some("Already on the dashboard".to_string());
                            None
                        } else {
                            Some(MarketplaceRequest::AddToDashboard { reference })
                        }
                    }
                    InstallState::Working => None,
                }
            }
            MarketplaceKey::Char('a') => {
                let entry = self.selected_entry()?;
                if !matches!(entry.state, InstallState::Installed { .. }) {
                    self.status = Some("Install the plugin first".to_string());
                    return None;
                }
                let reference = entry.reference.clone();
                Some(if entry.in_config {
                    MarketplaceRequest::RemoveFromDashboard { reference }
                } else {
                    MarketplaceRequest::AddToDashboard { reference }
                })
            }
            MarketplaceKey::Char('x') => {
                let entry = self.selected_entry()?;
                if matches!(entry.state, InstallState::NotInstalled) {
                    self.status = Some("Not installed".to_string());
                    return None;
                }
                Some(MarketplaceRequest::Remove {
                    reference: entry.reference.clone(),
                })
            }
            _ => None,
        }
    }

    fn handle_confirm_key(&mut self, key: MarketplaceKey) -> Option<MarketplaceRequest> {
        match key {
            MarketplaceKey::Char('y') | MarketplaceKey::Enter => {
                let entry = self.selected_entry()?;
                let reference = entry.reference.clone();
                let request = match entry.state {
                    InstallState::UpdateAvailable { .. } => {
                        MarketplaceRequest::Update { reference }
                    }
                    _ => MarketplaceRequest::Install { reference },
                };
                self.view = MarketplaceView::Browse;
                Some(request)
            }
            MarketplaceKey::Char('n') | MarketplaceKey::Escape => {
                self.view = MarketplaceView::Browse;
                None
            }
            _ => None,
        }
    }

    fn handle_registries_key(&mut self, key: MarketplaceKey) -> Option<MarketplaceRequest> {
        match key {
            MarketplaceKey::Down => {
                self.move_registry_selection(1);
                None
            }
            MarketplaceKey::Up => {
                self.move_registry_selection(-1);
                None
            }
            MarketplaceKey::Char('r') => Some(MarketplaceRequest::RefreshRegistries),
            MarketplaceKey::Escape | MarketplaceKey::Char('g') => {
                self.view = MarketplaceView::Browse;
                None
            }
            _ => None,
        }
    }

    /// Whether Escape should close the whole overlay rather than back out a level.
    pub fn escape_closes_overlay(&self) -> bool {
        !self.searching && self.view == MarketplaceView::Browse
    }

    /// Key hints for the current view.
    pub fn hints(&self) -> &'static str {
        if self.searching {
            return "type to filter  Enter accept  Esc done";
        }
        match self.view {
            MarketplaceView::Browse => {
                "↑↓ move  Enter install/add  a add/remove  x uninstall  / search  g registries  r refresh  Esc close"
            }
            MarketplaceView::Confirm => "y approve  n cancel",
            MarketplaceView::Registries => "↑↓ move  r refresh  Esc back",
        }
    }
}

/// Keys the marketplace understands, decoupled from crossterm for testability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarketplaceKey {
    Up,
    Down,
    Enter,
    Escape,
    Backspace,
    Char(char),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, state: InstallState) -> MarketplaceEntry {
        MarketplaceEntry {
            reference: format!("plugin:official/{name}"),
            registry: "official".to_string(),
            name: name.to_string(),
            description: format!("{name} description"),
            tags: vec!["utility".to_string()],
            latest_version: Some("1.0.0".to_string()),
            permission_lines: vec!["  Network access: api.example".to_string()],
            state,
            in_config: false,
        }
    }

    fn populated() -> Marketplace {
        let mut market = Marketplace::new();
        market.set_entries(vec![
            entry("slate/weather", InstallState::NotInstalled),
            entry(
                "slate/github",
                InstallState::Installed {
                    version: "1.0.0".to_string(),
                },
            ),
            entry(
                "ada/istats",
                InstallState::UpdateAvailable {
                    installed: "1.0.0".to_string(),
                    latest: "2.0.0".to_string(),
                },
            ),
        ]);
        market
    }

    #[test]
    fn starts_loading_and_clears_once_entries_arrive() {
        let mut market = Marketplace::new();
        assert!(market.loading);

        market.set_entries(vec![entry("slate/weather", InstallState::NotInstalled)]);
        assert!(!market.loading);
        assert_eq!(market.visible().len(), 1);
    }

    #[test]
    fn navigation_wraps_in_both_directions() {
        let mut market = populated();
        assert_eq!(market.selected_index(), 0);

        market.handle_key(MarketplaceKey::Down);
        market.handle_key(MarketplaceKey::Down);
        assert_eq!(market.selected_index(), 2);

        market.handle_key(MarketplaceKey::Down);
        assert_eq!(market.selected_index(), 0);

        market.handle_key(MarketplaceKey::Up);
        assert_eq!(market.selected_index(), 2);
    }

    #[test]
    fn navigation_is_a_noop_on_an_empty_list() {
        let mut market = Marketplace::new();
        market.set_entries(vec![]);
        assert!(market.handle_key(MarketplaceKey::Down).is_none());
        assert_eq!(market.selected_index(), 0);
        assert!(market.selected_entry().is_none());
    }

    #[test]
    fn search_filters_by_name_description_and_tags() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Char('/'));
        assert!(market.searching);

        for ch in "istats".chars() {
            market.handle_key(MarketplaceKey::Char(ch));
        }
        assert_eq!(market.visible().len(), 1);
        assert_eq!(market.visible()[0].name, "ada/istats");

        market.handle_key(MarketplaceKey::Backspace);
        assert_eq!(market.query, "istat");
        assert_eq!(market.visible().len(), 1);
    }

    #[test]
    fn search_matches_tags_and_descriptions() {
        let mut market = populated();
        market.query = "utility".to_string();
        assert_eq!(market.visible().len(), 3);

        market.query = "weather description".to_string();
        assert_eq!(market.visible().len(), 1);
    }

    #[test]
    fn enter_accepts_the_search_and_escape_leaves_search_mode() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Char('/'));
        market.handle_key(MarketplaceKey::Char('a'));
        market.handle_key(MarketplaceKey::Enter);
        assert!(!market.searching);
        assert_eq!(market.query, "a");

        market.handle_key(MarketplaceKey::Char('/'));
        market.handle_key(MarketplaceKey::Escape);
        assert!(!market.searching);
    }

    #[test]
    fn typing_in_search_does_not_trigger_actions() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Char('/'));
        // 'x' would be "uninstall" outside search mode.
        assert!(market.handle_key(MarketplaceKey::Char('x')).is_none());
        assert_eq!(market.query, "x");
    }

    #[test]
    fn installing_routes_through_the_confirmation_screen() {
        let mut market = populated();
        assert!(market.handle_key(MarketplaceKey::Enter).is_none());
        assert_eq!(market.view, MarketplaceView::Confirm);

        let request = market.handle_key(MarketplaceKey::Char('y')).unwrap();
        assert_eq!(
            request,
            MarketplaceRequest::Install {
                reference: "plugin:official/slate/weather".to_string()
            }
        );
        assert_eq!(market.view, MarketplaceView::Browse);
    }

    #[test]
    fn declining_confirmation_installs_nothing() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Enter);
        assert!(market.handle_key(MarketplaceKey::Char('n')).is_none());
        assert_eq!(market.view, MarketplaceView::Browse);
    }

    #[test]
    fn escape_backs_out_of_confirmation_without_installing() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Enter);
        assert!(market.handle_key(MarketplaceKey::Escape).is_none());
        assert_eq!(market.view, MarketplaceView::Browse);
    }

    #[test]
    fn confirming_an_outdated_plugin_requests_an_update() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Down);
        market.handle_key(MarketplaceKey::Down);
        market.handle_key(MarketplaceKey::Enter);
        assert_eq!(market.view, MarketplaceView::Confirm);

        let request = market.handle_key(MarketplaceKey::Enter).unwrap();
        assert_eq!(
            request,
            MarketplaceRequest::Update {
                reference: "plugin:official/ada/istats".to_string()
            }
        );
    }

    #[test]
    fn enter_on_an_installed_plugin_adds_it_to_the_dashboard() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Down);

        let request = market.handle_key(MarketplaceKey::Enter).unwrap();
        assert_eq!(
            request,
            MarketplaceRequest::AddToDashboard {
                reference: "plugin:official/slate/github".to_string()
            }
        );
    }

    #[test]
    fn enter_on_a_plugin_already_on_the_dashboard_reports_instead_of_duplicating() {
        let mut market = populated();
        market.set_in_config("plugin:official/slate/github", true);
        market.handle_key(MarketplaceKey::Down);

        assert!(market.handle_key(MarketplaceKey::Enter).is_none());
        assert_eq!(market.status.as_deref(), Some("Already on the dashboard"));
    }

    #[test]
    fn a_toggles_dashboard_placement() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Down);

        let add = market.handle_key(MarketplaceKey::Char('a')).unwrap();
        assert!(matches!(add, MarketplaceRequest::AddToDashboard { .. }));

        market.set_in_config("plugin:official/slate/github", true);
        let remove = market.handle_key(MarketplaceKey::Char('a')).unwrap();
        assert!(matches!(
            remove,
            MarketplaceRequest::RemoveFromDashboard { .. }
        ));
    }

    #[test]
    fn a_refuses_to_place_an_uninstalled_plugin() {
        let mut market = populated();
        assert!(market.handle_key(MarketplaceKey::Char('a')).is_none());
        assert_eq!(market.status.as_deref(), Some("Install the plugin first"));
    }

    #[test]
    fn x_uninstalls_an_installed_plugin() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Down);

        let request = market.handle_key(MarketplaceKey::Char('x')).unwrap();
        assert_eq!(
            request,
            MarketplaceRequest::Remove {
                reference: "plugin:official/slate/github".to_string()
            }
        );
    }

    #[test]
    fn x_reports_when_nothing_is_installed() {
        let mut market = populated();
        assert!(market.handle_key(MarketplaceKey::Char('x')).is_none());
        assert_eq!(market.status.as_deref(), Some("Not installed"));
    }

    #[test]
    fn working_entries_ignore_activation() {
        let mut market = populated();
        market.set_state("plugin:official/slate/weather", InstallState::Working);
        assert!(market.handle_key(MarketplaceKey::Enter).is_none());
        assert_eq!(market.view, MarketplaceView::Browse);
    }

    #[test]
    fn a_failed_install_can_be_retried() {
        let mut market = populated();
        market.set_state(
            "plugin:official/slate/weather",
            InstallState::Failed {
                message: "network".to_string(),
            },
        );
        market.handle_key(MarketplaceKey::Enter);
        assert_eq!(market.view, MarketplaceView::Confirm);

        let request = market.handle_key(MarketplaceKey::Char('y')).unwrap();
        assert!(matches!(request, MarketplaceRequest::Install { .. }));
    }

    #[test]
    fn r_requests_a_registry_refresh() {
        let mut market = populated();
        assert_eq!(
            market.handle_key(MarketplaceKey::Char('r')),
            Some(MarketplaceRequest::RefreshRegistries)
        );
    }

    #[test]
    fn g_opens_and_closes_the_registry_view() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Char('g'));
        assert_eq!(market.view, MarketplaceView::Registries);

        market.handle_key(MarketplaceKey::Escape);
        assert_eq!(market.view, MarketplaceView::Browse);
    }

    #[test]
    fn registry_view_navigates_and_refreshes() {
        let mut market = populated();
        market.set_registries(vec![
            RegistryRow {
                name: "official".to_string(),
                url: "https://example.test/index.toml".to_string(),
                plugin_count: Some(3),
                error: None,
            },
            RegistryRow {
                name: "work".to_string(),
                url: "https://work.example/index.toml".to_string(),
                plugin_count: None,
                error: Some("unreachable".to_string()),
            },
        ]);
        market.handle_key(MarketplaceKey::Char('g'));

        market.handle_key(MarketplaceKey::Down);
        assert_eq!(market.selected_registry().unwrap().name, "work");
        assert_eq!(market.registry_selected_index(), 1);

        market.handle_key(MarketplaceKey::Down);
        assert_eq!(market.selected_registry().unwrap().name, "official");

        market.handle_key(MarketplaceKey::Up);
        assert_eq!(market.selected_registry().unwrap().name, "work");

        assert_eq!(
            market.handle_key(MarketplaceKey::Char('r')),
            Some(MarketplaceRequest::RefreshRegistries)
        );
    }

    #[test]
    fn registry_navigation_is_safe_when_empty() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Char('g'));
        assert!(market.handle_key(MarketplaceKey::Down).is_none());
        assert!(market.selected_registry().is_none());
    }

    #[test]
    fn set_registries_clamps_the_selection() {
        let mut market = populated();
        market.set_registries(vec![
            RegistryRow {
                name: "a".to_string(),
                url: "u".to_string(),
                plugin_count: Some(1),
                error: None,
            },
            RegistryRow {
                name: "b".to_string(),
                url: "u".to_string(),
                plugin_count: Some(1),
                error: None,
            },
        ]);
        market.handle_key(MarketplaceKey::Char('g'));
        market.handle_key(MarketplaceKey::Down);
        assert_eq!(market.registry_selected_index(), 1);

        market.set_registries(vec![RegistryRow {
            name: "a".to_string(),
            url: "u".to_string(),
            plugin_count: Some(1),
            error: None,
        }]);
        assert_eq!(market.registry_selected_index(), 0);
    }

    #[test]
    fn refreshing_entries_keeps_the_selection_on_the_same_plugin() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Down);
        assert_eq!(market.selected_entry().unwrap().name, "slate/github");

        // A refresh that reorders the list must not move the cursor to a
        // different plugin, or a keystroke could act on the wrong thing.
        market.set_entries(vec![
            entry("ada/istats", InstallState::NotInstalled),
            entry("slate/weather", InstallState::NotInstalled),
            entry(
                "slate/github",
                InstallState::Installed {
                    version: "1.0.0".to_string(),
                },
            ),
        ]);
        assert_eq!(market.selected_entry().unwrap().name, "slate/github");
    }

    #[test]
    fn refreshing_resets_selection_when_the_plugin_disappears() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Down);
        market.set_entries(vec![entry("new/plugin", InstallState::NotInstalled)]);
        assert_eq!(market.selected_index(), 0);
        assert_eq!(market.selected_entry().unwrap().name, "new/plugin");
    }

    #[test]
    fn filtering_clamps_a_selection_past_the_end() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Down);
        market.handle_key(MarketplaceKey::Down);
        market.query = "weather".to_string();
        market.set_entries(market.visible().into_iter().cloned().collect());
        assert_eq!(market.selected_index(), 0);
    }

    #[test]
    fn set_state_updates_only_the_named_plugin() {
        let mut market = populated();
        market.set_state("plugin:official/slate/weather", InstallState::Working);
        assert_eq!(market.visible()[0].state, InstallState::Working);
        assert_ne!(market.visible()[1].state, InstallState::Working);

        // Unknown references are ignored rather than panicking.
        market.set_state("plugin:official/nope/nope", InstallState::Working);
    }

    #[test]
    fn install_state_labels_are_human_readable() {
        assert_eq!(InstallState::NotInstalled.label(), "");
        assert_eq!(
            InstallState::Installed {
                version: "1.0.0".to_string()
            }
            .label(),
            "installed 1.0.0"
        );
        assert_eq!(
            InstallState::UpdateAvailable {
                installed: "1.0.0".to_string(),
                latest: "2.0.0".to_string()
            }
            .label(),
            "1.0.0 → 2.0.0 available"
        );
        assert_eq!(InstallState::Working.label(), "working…");
        assert_eq!(
            InstallState::Failed {
                message: "boom".to_string()
            }
            .label(),
            "failed: boom"
        );
    }

    #[test]
    fn escape_only_closes_the_overlay_from_the_browse_view() {
        let mut market = populated();
        assert!(market.escape_closes_overlay());

        market.handle_key(MarketplaceKey::Char('/'));
        assert!(!market.escape_closes_overlay());

        market.handle_key(MarketplaceKey::Escape);
        market.handle_key(MarketplaceKey::Char('g'));
        assert!(!market.escape_closes_overlay());
    }

    #[test]
    fn hints_describe_the_current_view() {
        let mut market = populated();
        assert!(market.hints().contains("install"));

        market.handle_key(MarketplaceKey::Char('/'));
        assert!(market.hints().contains("filter"));

        market.handle_key(MarketplaceKey::Escape);
        market.handle_key(MarketplaceKey::Enter);
        assert!(market.hints().contains("approve"));

        market.handle_key(MarketplaceKey::Escape);
        market.handle_key(MarketplaceKey::Char('g'));
        assert!(market.hints().contains("back"));
    }

    #[test]
    fn status_clears_on_the_next_keypress() {
        let mut market = populated();
        market.handle_key(MarketplaceKey::Char('a'));
        assert!(market.status.is_some());

        market.handle_key(MarketplaceKey::Down);
        assert!(market.status.is_none());
    }

    #[test]
    fn unhandled_keys_are_ignored_in_every_view() {
        let mut market = populated();
        assert!(market.handle_key(MarketplaceKey::Char('z')).is_none());

        market.handle_key(MarketplaceKey::Enter);
        assert!(market.handle_key(MarketplaceKey::Char('z')).is_none());
        assert_eq!(market.view, MarketplaceView::Confirm);

        market.handle_key(MarketplaceKey::Escape);
        market.handle_key(MarketplaceKey::Char('g'));
        assert!(market.handle_key(MarketplaceKey::Char('z')).is_none());
    }
}
