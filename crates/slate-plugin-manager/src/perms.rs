//! Normalized permission sets, stable hashing, and diffing.
//!
//! Install and update decisions are made against a plugin's *declared* permissions,
//! so the representation has to be canonical: two declarations that grant the same
//! capabilities must produce the same hash regardless of ordering or duplicates.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use slate_plugin_sdk::Permissions;

/// A canonical, order-independent view of a plugin's declared permissions.
///
/// Lists are sorted and deduplicated so that `permissions_hash` is stable across
/// cosmetic edits to a plugin manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSet {
    #[serde(default)]
    pub network: Vec<String>,
    #[serde(default)]
    pub network_from_config: Vec<String>,
    #[serde(default)]
    pub exec: Vec<String>,
    #[serde(default)]
    pub system: Vec<String>,
    #[serde(default)]
    pub filesystem_read: Vec<String>,
    #[serde(default)]
    pub secrets: Vec<String>,
    #[serde(default)]
    pub storage: bool,
    #[serde(default)]
    pub raw_network: bool,
}

fn normalize(values: &[String]) -> Vec<String> {
    let mut out: Vec<String> = values
        .iter()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The kinds of permission a plugin can request, in display order.
pub const PERMISSION_KINDS: [&str; 8] = [
    "network",
    "network_from_config",
    "exec",
    "system",
    "filesystem_read",
    "secrets",
    "storage",
    "raw_network",
];

impl PermissionSet {
    /// Build a canonical set from a plugin's declared permissions.
    pub fn from_declared(permissions: &Permissions) -> Self {
        Self {
            network: normalize(&permissions.network),
            network_from_config: normalize(&permissions.network_from_config),
            exec: normalize(&permissions.exec),
            system: normalize(&permissions.system),
            filesystem_read: normalize(&permissions.filesystem_read),
            secrets: normalize(&permissions.secrets),
            storage: permissions.storage,
            raw_network: permissions.raw_network,
        }
    }

    /// True when the plugin requests no capabilities at all.
    pub fn is_empty(&self) -> bool {
        self.network.is_empty()
            && self.network_from_config.is_empty()
            && self.exec.is_empty()
            && self.system.is_empty()
            && self.filesystem_read.is_empty()
            && self.secrets.is_empty()
            && !self.storage
            && !self.raw_network
    }

    /// Entries of a given permission kind, as displayable strings.
    ///
    /// Boolean permissions render as a single "enabled" entry so that every kind can
    /// be diffed and displayed uniformly.
    pub fn entries(&self, kind: &str) -> Vec<String> {
        match kind {
            "network" => self.network.clone(),
            "network_from_config" => self.network_from_config.clone(),
            "exec" => self.exec.clone(),
            "system" => self.system.clone(),
            "filesystem_read" => self.filesystem_read.clone(),
            "secrets" => self.secrets.clone(),
            "storage" => bool_entries(self.storage),
            "raw_network" => bool_entries(self.raw_network),
            _ => Vec::new(),
        }
    }

    /// A stable hash over the canonical form.
    ///
    /// Used by the lockfile to detect that a plugin's requested capabilities changed
    /// between versions, which is what triggers a re-confirmation prompt.
    pub fn hash(&self) -> String {
        let mut hasher = Sha256::new();
        for kind in PERMISSION_KINDS {
            hasher.update(kind.as_bytes());
            hasher.update(b":");
            for entry in self.entries(kind) {
                hasher.update(entry.as_bytes());
                hasher.update(b",");
            }
            hasher.update(b";");
        }
        format!("{:x}", hasher.finalize())
    }

    /// Compare against a previous set, reporting what was added and removed.
    pub fn diff(&self, previous: &PermissionSet) -> PermissionDiff {
        let mut changes = Vec::new();
        for kind in PERMISSION_KINDS {
            let old = previous.entries(kind);
            let new = self.entries(kind);
            let added: Vec<String> = new.iter().filter(|e| !old.contains(e)).cloned().collect();
            let removed: Vec<String> = old.iter().filter(|e| !new.contains(e)).cloned().collect();
            if !added.is_empty() || !removed.is_empty() {
                changes.push(PermissionChange {
                    kind: kind.to_string(),
                    added,
                    removed,
                });
            }
        }
        PermissionDiff { changes }
    }
}

fn bool_entries(value: bool) -> Vec<String> {
    if value {
        vec!["enabled".to_string()]
    } else {
        Vec::new()
    }
}

/// A per-kind description of how a permission set changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionChange {
    pub kind: String,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// The full set of permission changes between two versions of a plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionDiff {
    pub changes: Vec<PermissionChange>,
}

impl PermissionDiff {
    /// True when nothing changed.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// True when the plugin now requests something it did not request before.
    ///
    /// Only additions warrant re-prompting; a plugin dropping a capability is
    /// strictly safer than what the user already approved.
    pub fn has_additions(&self) -> bool {
        self.changes.iter().any(|c| !c.added.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared() -> Permissions {
        Permissions {
            network: vec!["api.github.com".to_string()],
            secrets: vec!["token".to_string()],
            storage: true,
            ..Default::default()
        }
    }

    #[test]
    fn from_declared_sorts_and_dedupes() {
        let permissions = Permissions {
            network: vec![
                "zulu.example".to_string(),
                "alpha.example".to_string(),
                "zulu.example".to_string(),
            ],
            ..Default::default()
        };
        let set = PermissionSet::from_declared(&permissions);
        assert_eq!(set.network, vec!["alpha.example", "zulu.example"]);
    }

    #[test]
    fn from_declared_trims_and_drops_blank_entries() {
        let permissions = Permissions {
            exec: vec!["  docker  ".to_string(), "   ".to_string()],
            ..Default::default()
        };
        let set = PermissionSet::from_declared(&permissions);
        assert_eq!(set.exec, vec!["docker"]);
    }

    #[test]
    fn hash_is_order_independent() {
        let a = PermissionSet::from_declared(&Permissions {
            network: vec!["a.example".to_string(), "b.example".to_string()],
            ..Default::default()
        });
        let b = PermissionSet::from_declared(&Permissions {
            network: vec!["b.example".to_string(), "a.example".to_string()],
            ..Default::default()
        });
        assert_eq!(a.hash(), b.hash());
    }

    #[test]
    fn hash_changes_when_capability_added() {
        let base = PermissionSet::from_declared(&declared());
        let mut extended = declared();
        extended.exec = vec!["docker".to_string()];
        let extended = PermissionSet::from_declared(&extended);
        assert_ne!(base.hash(), extended.hash());
    }

    #[test]
    fn hash_distinguishes_kinds_with_same_values() {
        let network = PermissionSet::from_declared(&Permissions {
            network: vec!["thing".to_string()],
            ..Default::default()
        });
        let exec = PermissionSet::from_declared(&Permissions {
            exec: vec!["thing".to_string()],
            ..Default::default()
        });
        assert_ne!(network.hash(), exec.hash());
    }

    #[test]
    fn hash_reflects_boolean_permissions() {
        let without = PermissionSet::default();
        let with = PermissionSet {
            raw_network: true,
            ..Default::default()
        };
        assert_ne!(without.hash(), with.hash());
    }

    #[test]
    fn is_empty_detects_no_capabilities() {
        assert!(PermissionSet::default().is_empty());
        assert!(!PermissionSet::from_declared(&declared()).is_empty());
    }

    #[test]
    fn is_empty_is_false_for_boolean_only_permissions() {
        let set = PermissionSet::from_declared(&Permissions {
            storage: true,
            ..Default::default()
        });
        assert!(!set.is_empty());
    }

    #[test]
    fn entries_returns_values_per_kind() {
        let set = PermissionSet::from_declared(&declared());
        assert_eq!(set.entries("network"), vec!["api.github.com"]);
        assert_eq!(set.entries("secrets"), vec!["token"]);
        assert_eq!(set.entries("storage"), vec!["enabled"]);
        assert!(set.entries("raw_network").is_empty());
        assert!(set.entries("unknown_kind").is_empty());
    }

    #[test]
    fn entries_covers_every_declared_kind() {
        let set = PermissionSet::from_declared(&Permissions {
            network: vec!["n".to_string()],
            network_from_config: vec!["url".to_string()],
            exec: vec!["e".to_string()],
            system: vec!["s".to_string()],
            filesystem_read: vec!["f".to_string()],
            secrets: vec!["k".to_string()],
            storage: true,
            raw_network: true,
        });
        for kind in PERMISSION_KINDS {
            assert!(!set.entries(kind).is_empty(), "kind {kind} was empty");
        }
    }

    #[test]
    fn diff_reports_additions_and_removals() {
        let previous = PermissionSet::from_declared(&declared());
        let mut next_declared = declared();
        next_declared.network = vec!["api.github.com".to_string(), "cdn.example".to_string()];
        next_declared.secrets = Vec::new();
        let next = PermissionSet::from_declared(&next_declared);

        let diff = next.diff(&previous);
        assert!(!diff.is_empty());
        assert!(diff.has_additions());

        let network = diff.changes.iter().find(|c| c.kind == "network").unwrap();
        assert_eq!(network.added, vec!["cdn.example"]);
        assert!(network.removed.is_empty());

        let secrets = diff.changes.iter().find(|c| c.kind == "secrets").unwrap();
        assert_eq!(secrets.removed, vec!["token"]);
        assert!(secrets.added.is_empty());
    }

    #[test]
    fn diff_of_identical_sets_is_empty() {
        let set = PermissionSet::from_declared(&declared());
        let diff = set.diff(&set);
        assert!(diff.is_empty());
        assert!(!diff.has_additions());
    }

    #[test]
    fn diff_with_only_removals_has_no_additions() {
        let previous = PermissionSet::from_declared(&declared());
        let next = PermissionSet::default();
        let diff = next.diff(&previous);
        assert!(!diff.is_empty());
        assert!(!diff.has_additions());
    }

    #[test]
    fn diff_detects_boolean_permission_toggles() {
        let previous = PermissionSet::default();
        let next = PermissionSet {
            storage: true,
            ..Default::default()
        };
        let diff = next.diff(&previous);

        let storage = diff.changes.iter().find(|c| c.kind == "storage").unwrap();
        assert_eq!(storage.added, vec!["enabled"]);
        assert!(diff.has_additions());
    }

    #[test]
    fn permission_set_round_trips_through_toml() {
        let set = PermissionSet::from_declared(&declared());
        let encoded = toml::to_string(&set).unwrap();
        let decoded: PermissionSet = toml::from_str(&encoded).unwrap();
        assert_eq!(set, decoded);
    }
}
