//! Update checking against cached registry indexes.
//!
//! Because a registry index lists every version of every plugin, checking for
//! updates is a pure comparison against already-fetched data: no per-plugin API
//! calls, no rate limits, and no network in the tests.

use std::collections::HashMap;

use crate::lockfile::{LockedPlugin, Lockfile};
use crate::perms::{PermissionDiff, PermissionSet};
use crate::registry::Registry;

/// An available newer version of an installed plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    /// Qualified `<registry>/<publisher>/<name>` reference.
    pub reference: String,
    pub registry: String,
    /// Namespaced `<publisher>/<name>` identifier.
    pub name: String,
    pub current_version: String,
    pub latest_version: String,
    /// True when the new version requests capabilities the current one does not.
    ///
    /// Drives whether updating needs an explicit confirmation.
    pub permissions_changed: bool,
}

/// Why a locked plugin could not be checked for updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateProblem {
    pub reference: String,
    pub message: String,
}

/// The result of checking every locked plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateReport {
    pub updates: Vec<AvailableUpdate>,
    pub problems: Vec<UpdateProblem>,
}

impl UpdateReport {
    pub fn is_empty(&self) -> bool {
        self.updates.is_empty() && self.problems.is_empty()
    }
}

/// Compare one locked plugin against its registry index.
///
/// Returns `None` when the plugin is already on the newest installable version.
pub fn check_single(
    reference: &str,
    locked: &LockedPlugin,
    registry: &Registry,
    os: &str,
) -> Result<Option<AvailableUpdate>, String> {
    let Some(plugin) = registry.plugin(&locked.name) else {
        return Err(format!(
            "'{}' is no longer published in registry '{}'",
            locked.name, locked.registry
        ));
    };

    let Some(latest) = plugin.latest_installable(os) else {
        return Err(format!(
            "no installable version of '{}' is available for {os}",
            locked.name
        ));
    };

    if latest.version == locked.version {
        return Ok(None);
    }

    let permissions_changed = latest
        .permission_set()
        .diff(&locked_permission_set(locked, registry, os))
        .has_additions();

    Ok(Some(AvailableUpdate {
        reference: reference.to_string(),
        registry: locked.registry.clone(),
        name: locked.name.clone(),
        current_version: locked.version.clone(),
        latest_version: latest.version.clone(),
        permissions_changed,
    }))
}

/// Permissions of the currently locked version, for diffing against the newest.
///
/// Falls back to an empty set when the locked version has been removed from the
/// index, which makes any capability in the new version show up as an addition —
/// the conservative direction.
fn locked_permission_set(locked: &LockedPlugin, registry: &Registry, _os: &str) -> PermissionSet {
    registry
        .plugin(&locked.name)
        .and_then(|p| p.version(&locked.version))
        .map(|v| v.permission_set())
        .unwrap_or_default()
}

/// Permission changes a specific update would introduce.
pub fn permission_diff_for_update(
    update: &AvailableUpdate,
    registry: &Registry,
) -> Option<PermissionDiff> {
    let plugin = registry.plugin(&update.name)?;
    let next = plugin.version(&update.latest_version)?.permission_set();
    let current = plugin
        .version(&update.current_version)
        .map(|v| v.permission_set())
        .unwrap_or_default();
    Some(next.diff(&current))
}

/// Check every locked plugin against the registries it came from.
///
/// Plugins whose registry is not configured, or whose entry has gone away, are
/// reported as problems rather than silently skipped.
pub fn check_outdated(
    lockfile: &Lockfile,
    registries: &HashMap<String, Registry>,
    os: &str,
) -> UpdateReport {
    let mut report = UpdateReport::default();

    for (reference, locked) in &lockfile.plugins {
        let Some(registry) = registries.get(&locked.registry) else {
            report.problems.push(UpdateProblem {
                reference: reference.clone(),
                message: format!("registry '{}' is not configured", locked.registry),
            });
            continue;
        };

        match check_single(reference, locked, registry, os) {
            Ok(Some(update)) => report.updates.push(update),
            Ok(None) => {}
            Err(message) => report.problems.push(UpdateProblem {
                reference: reference.clone(),
                message,
            }),
        }
    }

    report.updates.sort_by(|a, b| a.reference.cmp(&b.reference));
    report
        .problems
        .sort_by(|a, b| a.reference.cmp(&b.reference));
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::sample_index;

    fn registry() -> Registry {
        Registry::parse(&sample_index()).unwrap()
    }

    fn registries() -> HashMap<String, Registry> {
        let mut map = HashMap::new();
        map.insert("official".to_string(), registry());
        map
    }

    fn locked_weather(version: &str) -> LockedPlugin {
        LockedPlugin {
            registry: "official".to_string(),
            name: "slate/weather".to_string(),
            version: version.to_string(),
            artifact_url: "https://example.test/w.wasm".to_string(),
            sha256: "aaaa".to_string(),
            permissions_hash: "hash".to_string(),
        }
    }

    fn lockfile_with(reference: &str, locked: LockedPlugin) -> Lockfile {
        let mut lockfile = Lockfile::default();
        lockfile.lock(reference, locked);
        lockfile
    }

    #[test]
    fn reports_an_available_update() {
        let update = check_single(
            "official/slate/weather",
            &locked_weather("1.1.0"),
            &registry(),
            "linux",
        )
        .unwrap()
        .unwrap();

        assert_eq!(update.current_version, "1.1.0");
        assert_eq!(update.latest_version, "1.2.0");
        assert_eq!(update.name, "slate/weather");
        assert_eq!(update.registry, "official");
    }

    #[test]
    fn reports_no_update_when_current() {
        let result = check_single(
            "official/slate/weather",
            &locked_weather("1.2.0"),
            &registry(),
            "linux",
        )
        .unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn flags_permission_additions_in_an_update() {
        let update = check_single(
            "official/slate/weather",
            &locked_weather("1.1.0"),
            &registry(),
            "linux",
        )
        .unwrap()
        .unwrap();

        // 1.1.0 declares no permissions; 1.2.0 adds network and secrets.
        assert!(update.permissions_changed);
    }

    #[test]
    fn does_not_flag_permissions_when_unchanged() {
        let mut registry = registry();
        let latest = registry.plugins[0].versions[0].permissions.clone();
        registry.plugins[0].versions[1].permissions = latest;

        let update = check_single(
            "official/slate/weather",
            &locked_weather("1.1.0"),
            &registry,
            "linux",
        )
        .unwrap()
        .unwrap();
        assert!(!update.permissions_changed);
    }

    #[test]
    fn treats_missing_locked_version_as_full_permission_addition() {
        let update = check_single(
            "official/slate/weather",
            &locked_weather("0.0.9"),
            &registry(),
            "linux",
        )
        .unwrap()
        .unwrap();
        assert!(update.permissions_changed);
    }

    #[test]
    fn errors_when_plugin_is_no_longer_published() {
        let mut locked = locked_weather("1.1.0");
        locked.name = "slate/gone".to_string();

        let err = check_single("official/slate/gone", &locked, &registry(), "linux").unwrap_err();
        assert!(err.contains("no longer published"));
    }

    #[test]
    fn errors_when_nothing_is_installable_for_the_os() {
        let mut locked = locked_weather("2.0.0");
        locked.name = "ada/istats".to_string();

        let err = check_single("official/ada/istats", &locked, &registry(), "linux").unwrap_err();
        assert!(err.contains("no installable version"));
    }

    #[test]
    fn check_outdated_collects_updates_across_plugins() {
        let mut lockfile = lockfile_with("official/slate/weather", locked_weather("1.1.0"));
        lockfile.lock(
            "official/ada/istats",
            LockedPlugin {
                registry: "official".to_string(),
                name: "ada/istats".to_string(),
                version: "1.0.0".to_string(),
                artifact_url: "https://example.test/i.wasm".to_string(),
                sha256: "cccc".to_string(),
                permissions_hash: "hash".to_string(),
            },
        );

        let report = check_outdated(&lockfile, &registries(), "macos");
        assert_eq!(report.updates.len(), 2);
        assert_eq!(report.updates[0].reference, "official/ada/istats");
        assert_eq!(report.updates[1].reference, "official/slate/weather");
        assert!(report.problems.is_empty());
    }

    #[test]
    fn check_outdated_reports_unconfigured_registry() {
        let mut locked = locked_weather("1.1.0");
        locked.registry = "private".to_string();
        let lockfile = lockfile_with("private/slate/weather", locked);

        let report = check_outdated(&lockfile, &registries(), "linux");
        assert!(report.updates.is_empty());
        assert_eq!(report.problems.len(), 1);
        assert!(report.problems[0].message.contains("is not configured"));
    }

    #[test]
    fn check_outdated_reports_per_plugin_problems() {
        let mut locked = locked_weather("1.1.0");
        locked.name = "slate/gone".to_string();
        let lockfile = lockfile_with("official/slate/gone", locked);

        let report = check_outdated(&lockfile, &registries(), "linux");
        assert_eq!(report.problems.len(), 1);
        assert_eq!(report.problems[0].reference, "official/slate/gone");
        assert!(!report.is_empty());
    }

    #[test]
    fn check_outdated_is_empty_when_everything_is_current() {
        let lockfile = lockfile_with("official/slate/weather", locked_weather("1.2.0"));
        let report = check_outdated(&lockfile, &registries(), "linux");
        assert!(report.is_empty());
    }

    #[test]
    fn check_outdated_handles_an_empty_lockfile() {
        let report = check_outdated(&Lockfile::default(), &registries(), "linux");
        assert!(report.is_empty());
    }

    #[test]
    fn permission_diff_for_update_lists_added_capabilities() {
        let update = check_single(
            "official/slate/weather",
            &locked_weather("1.1.0"),
            &registry(),
            "linux",
        )
        .unwrap()
        .unwrap();

        let diff = permission_diff_for_update(&update, &registry()).unwrap();
        assert!(diff.has_additions());
        let network = diff.changes.iter().find(|c| c.kind == "network").unwrap();
        assert_eq!(network.added, vec!["api.openweathermap.org"]);
    }

    #[test]
    fn permission_diff_for_update_returns_none_for_unknown_plugin() {
        let update = AvailableUpdate {
            reference: "official/slate/nope".to_string(),
            registry: "official".to_string(),
            name: "slate/nope".to_string(),
            current_version: "1.0.0".to_string(),
            latest_version: "1.1.0".to_string(),
            permissions_changed: false,
        };
        assert!(permission_diff_for_update(&update, &registry()).is_none());
    }

    #[test]
    fn permission_diff_for_update_returns_none_for_unknown_version() {
        let update = AvailableUpdate {
            reference: "official/slate/weather".to_string(),
            registry: "official".to_string(),
            name: "slate/weather".to_string(),
            current_version: "1.1.0".to_string(),
            latest_version: "9.9.9".to_string(),
            permissions_changed: false,
        };
        assert!(permission_diff_for_update(&update, &registry()).is_none());
    }
}
