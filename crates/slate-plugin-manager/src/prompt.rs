//! Rendering permission prompts.
//!
//! Install and update both need to answer "what is this plugin allowed to do?" in
//! the CLI and in the in-app marketplace. The formatting lives here so both surfaces
//! present identical text and there is only one thing to test.

use crate::perms::{PermissionDiff, PermissionSet, PERMISSION_KINDS};

/// A human-readable label for a permission kind.
pub fn kind_label(kind: &str) -> &str {
    match kind {
        "network" => "Network access",
        "network_from_config" => "Network access (hosts from config)",
        "exec" => "Run commands",
        "system" => "System information",
        "filesystem_read" => "Read files",
        "secrets" => "Secrets",
        "storage" => "Persistent storage",
        "raw_network" => "Raw network (ping/ICMP)",
        other => other,
    }
}

/// Lines describing everything a permission set grants.
///
/// Used when installing a plugin for the first time, where there is no previous
/// state to compare against.
pub fn describe(set: &PermissionSet) -> Vec<String> {
    if set.is_empty() {
        return vec!["This plugin requests no special permissions.".to_string()];
    }

    let mut lines = Vec::new();
    for kind in PERMISSION_KINDS {
        let entries = set.entries(kind);
        if entries.is_empty() {
            continue;
        }
        let label = kind_label(kind);
        if is_boolean_kind(kind) {
            lines.push(format!("  {label}"));
        } else {
            lines.push(format!("  {label}: {}", entries.join(", ")));
        }
    }
    lines
}

/// Lines describing how a permission set changed, with `+`/`-` markers.
pub fn describe_diff(diff: &PermissionDiff) -> Vec<String> {
    if diff.is_empty() {
        return vec!["Permissions are unchanged.".to_string()];
    }

    let mut lines = Vec::new();
    for change in &diff.changes {
        let label = kind_label(&change.kind);
        let boolean = is_boolean_kind(&change.kind);
        for entry in &change.added {
            if boolean {
                lines.push(format!("  + {label}"));
            } else {
                lines.push(format!("  + {label}: {entry}"));
            }
        }
        for entry in &change.removed {
            if boolean {
                lines.push(format!("  - {label}"));
            } else {
                lines.push(format!("  - {label}: {entry}"));
            }
        }
    }
    lines
}

/// The full prompt shown before installing a plugin for the first time.
pub fn install_prompt(plugin: &str, version: &str, set: &PermissionSet) -> String {
    let mut out = format!("{plugin} v{version} requests the following permissions:\n");
    out.push_str(&describe(set).join("\n"));
    out
}

/// The full prompt shown before updating to a version that wants more access.
///
/// Only additions warrant a prompt: a plugin dropping a capability is strictly safer
/// than what the user already approved.
pub fn update_prompt(plugin: &str, from: &str, to: &str, diff: &PermissionDiff) -> String {
    let mut out = format!("{plugin} v{from} -> v{to} changes the permissions it requests:\n");
    out.push_str(&describe_diff(diff).join("\n"));
    out
}

fn is_boolean_kind(kind: &str) -> bool {
    matches!(kind, "storage" | "raw_network")
}

#[cfg(test)]
mod tests {
    use super::*;
    use slate_plugin_sdk::Permissions;

    fn full_set() -> PermissionSet {
        PermissionSet::from_declared(&Permissions {
            network: vec!["api.github.com".to_string()],
            network_from_config: vec!["url".to_string()],
            exec: vec!["docker".to_string()],
            system: vec!["cpu".to_string()],
            filesystem_read: vec!["~/.config".to_string()],
            secrets: vec!["token".to_string()],
            storage: true,
            raw_network: true,
        })
    }

    #[test]
    fn describes_an_empty_permission_set() {
        let lines = describe(&PermissionSet::default());
        assert_eq!(lines, vec!["This plugin requests no special permissions."]);
    }

    #[test]
    fn describes_every_permission_kind() {
        let lines = describe(&full_set());
        assert_eq!(lines.len(), PERMISSION_KINDS.len());
        assert!(lines
            .iter()
            .any(|l| l.contains("Network access: api.github.com")));
        assert!(lines
            .iter()
            .any(|l| l.contains("Network access (hosts from config): url")));
        assert!(lines.iter().any(|l| l.contains("Run commands: docker")));
        assert!(lines.iter().any(|l| l.contains("System information: cpu")));
        assert!(lines.iter().any(|l| l.contains("Read files: ~/.config")));
        assert!(lines.iter().any(|l| l.contains("Secrets: token")));
    }

    #[test]
    fn boolean_permissions_render_without_a_value() {
        let lines = describe(&full_set());
        assert!(lines.iter().any(|l| l.trim() == "Persistent storage"));
        assert!(lines.iter().any(|l| l.trim() == "Raw network (ping/ICMP)"));
    }

    #[test]
    fn describe_omits_kinds_that_are_not_requested() {
        let set = PermissionSet::from_declared(&Permissions {
            network: vec!["a.example".to_string()],
            ..Default::default()
        });
        let lines = describe(&set);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("Network access: a.example"));
    }

    #[test]
    fn describe_joins_multiple_entries_of_one_kind() {
        let set = PermissionSet::from_declared(&Permissions {
            network: vec!["b.example".to_string(), "a.example".to_string()],
            ..Default::default()
        });
        assert!(describe(&set)[0].contains("a.example, b.example"));
    }

    #[test]
    fn describes_an_empty_diff() {
        let lines = describe_diff(&PermissionDiff::default());
        assert_eq!(lines, vec!["Permissions are unchanged."]);
    }

    #[test]
    fn diff_marks_additions_and_removals() {
        let previous = PermissionSet::from_declared(&Permissions {
            secrets: vec!["token".to_string()],
            ..Default::default()
        });
        let next = PermissionSet::from_declared(&Permissions {
            network: vec!["api.github.com".to_string()],
            ..Default::default()
        });

        let lines = describe_diff(&next.diff(&previous));
        assert!(lines.contains(&"  + Network access: api.github.com".to_string()));
        assert!(lines.contains(&"  - Secrets: token".to_string()));
    }

    #[test]
    fn diff_marks_boolean_permissions_without_a_value() {
        let previous = PermissionSet::default();
        let next = PermissionSet {
            storage: true,
            ..Default::default()
        };

        let lines = describe_diff(&next.diff(&previous));
        assert_eq!(lines, vec!["  + Persistent storage"]);
    }

    #[test]
    fn diff_marks_removed_boolean_permissions() {
        let previous = PermissionSet {
            raw_network: true,
            ..Default::default()
        };
        let next = PermissionSet::default();

        let lines = describe_diff(&next.diff(&previous));
        assert_eq!(lines, vec!["  - Raw network (ping/ICMP)"]);
    }

    #[test]
    fn install_prompt_names_the_plugin_and_version() {
        let prompt = install_prompt("slate/github", "1.2.0", &full_set());
        assert!(prompt.starts_with("slate/github v1.2.0 requests"));
        assert!(prompt.contains("Run commands: docker"));
    }

    #[test]
    fn install_prompt_handles_a_plugin_with_no_permissions() {
        let prompt = install_prompt("slate/clock", "1.0.0", &PermissionSet::default());
        assert!(prompt.contains("no special permissions"));
    }

    #[test]
    fn update_prompt_shows_the_version_transition() {
        let previous = PermissionSet::default();
        let next = PermissionSet::from_declared(&Permissions {
            exec: vec!["docker".to_string()],
            ..Default::default()
        });

        let prompt = update_prompt("slate/docker", "1.0.0", "2.0.0", &next.diff(&previous));
        assert!(prompt.contains("v1.0.0 -> v2.0.0"));
        assert!(prompt.contains("+ Run commands: docker"));
    }

    #[test]
    fn kind_label_falls_back_to_the_raw_kind() {
        assert_eq!(kind_label("network"), "Network access");
        assert_eq!(kind_label("unknown_kind"), "unknown_kind");
    }
}
