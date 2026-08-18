//! Plugin reference parsing and version resolution.
//!
//! A registry-sourced plugin is always written `plugin:<registry>/<publisher>/<name>`.
//! Both qualifiers are mandatory: there is no registry search order, so adding a
//! registry (or a registry adding a plugin) can never silently change which code an
//! existing config resolves to.

use anyhow::{bail, Result};

use crate::registry::{Registry, RegistryPlugin, RegistryVersion};

/// A fully qualified reference to a plugin in a named registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginRef {
    pub registry: String,
    pub publisher: String,
    pub name: String,
}

impl PluginRef {
    /// The `<publisher>/<name>` identifier used inside a registry index.
    pub fn qualified_name(&self) -> String {
        format!("{}/{}", self.publisher, self.name)
    }

    /// The canonical config string for this reference.
    pub fn to_config_string(&self) -> String {
        format!("plugin:{}/{}/{}", self.registry, self.publisher, self.name)
    }

    /// Parse a `plugin:<registry>/<publisher>/<name>` widget type.
    pub fn parse(widget_type: &str) -> Result<Self> {
        let Some(rest) = widget_type.strip_prefix("plugin:") else {
            bail!(unsupported_source_message(widget_type));
        };
        Self::parse_qualified(rest)
    }

    /// Parse a `<registry>/<publisher>/<name>` triple without the `plugin:` prefix.
    ///
    /// This is the form CLI arguments take.
    pub fn parse_qualified(value: &str) -> Result<Self> {
        let parts: Vec<&str> = value.split('/').collect();
        match parts.as_slice() {
            [registry, publisher, name]
                if !registry.is_empty() && !publisher.is_empty() && !name.is_empty() =>
            {
                Ok(Self {
                    registry: (*registry).to_string(),
                    publisher: (*publisher).to_string(),
                    name: (*name).to_string(),
                })
            }
            _ => bail!(underqualified_message(value)),
        }
    }
}

fn unsupported_source_message(widget_type: &str) -> String {
    if widget_type.starts_with("github.com/") || widget_type.starts_with("https://") {
        format!(
            "Direct plugin sources are no longer supported: {widget_type:?}.\n\
             Plugins must be installed from a registry, which pins a checksum and \
             declares permissions.\n\
             Use type = \"plugin:<registry>/<publisher>/<name>\" instead."
        )
    } else {
        format!(
            "Unrecognized plugin source {widget_type:?}. Expected \
             \"plugin:<registry>/<publisher>/<name>\"."
        )
    }
}

fn underqualified_message(value: &str) -> String {
    format!(
        "Plugin reference {value:?} must be fully qualified as \
         \"<registry>/<publisher>/<name>\".\n\
         The registry and publisher are always required so a plugin reference \
         cannot silently resolve to a different registry."
    )
}

/// Suggest fully qualified alternatives for an unqualified plugin name.
///
/// Turns "I typed `weather`" into a copy-pasteable fix rather than a dead end.
pub fn suggestions_for(registries: &[(String, Registry)], short_name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (registry_name, registry) in registries {
        for plugin in registry.plugins_named(short_name) {
            out.push(format!("plugin:{registry_name}/{}", plugin.name));
        }
    }
    out.sort();
    out
}

/// A version requested by config: either an exact pin or "latest published".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionReq {
    Latest,
    Exact(String),
}

impl VersionReq {
    /// Interpret an optional `version = "..."` config value.
    ///
    /// Only exact versions are accepted. Range syntax is rejected outright so that
    /// what a config says is what gets installed.
    pub fn parse(value: Option<&str>) -> Result<Self> {
        let Some(value) = value else {
            return Ok(Self::Latest);
        };
        let trimmed = value.trim();
        if trimmed.is_empty() {
            bail!("Version requirement is empty. Remove the field to take the latest version.");
        }
        if let Some(reason) = non_exact_reason(trimmed) {
            bail!(
                "Invalid version {trimmed:?}: {reason}.\n\
                 Slate only supports exact versions (for example version = \"1.2.0\"). \
                 Omit the field to install the latest published version."
            );
        }
        Ok(Self::Exact(trimmed.to_string()))
    }
}

fn non_exact_reason(value: &str) -> Option<&'static str> {
    if value.eq_ignore_ascii_case("latest") {
        return Some("\"latest\" is not a version");
    }
    let first = value.chars().next()?;
    if matches!(first, '^' | '~' | '>' | '<' | '=' | '*') {
        return Some("range operators are not supported");
    }
    if value.contains('*') {
        return Some("wildcards are not supported");
    }
    if value.contains(',') {
        return Some("multiple requirements are not supported");
    }
    None
}

/// A plugin version selected for installation.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub plugin_ref: PluginRef,
    pub plugin: RegistryPlugin,
    pub version: RegistryVersion,
    /// Set when an explicitly pinned version has been yanked.
    pub yank_warning: Option<String>,
}

/// Select the version to install for a reference against a registry index.
pub fn resolve(
    plugin_ref: &PluginRef,
    registry: &Registry,
    requirement: &VersionReq,
    os: &str,
) -> Result<Resolved> {
    let qualified = plugin_ref.qualified_name();
    let Some(plugin) = registry.plugin(&qualified) else {
        bail!(missing_plugin_message(plugin_ref, registry));
    };

    if plugin.versions.is_empty() {
        bail!(
            "Plugin '{qualified}' in registry '{}' has no published versions.",
            plugin_ref.registry
        );
    }

    match requirement {
        VersionReq::Exact(version) => {
            let Some(selected) = plugin.version(version) else {
                bail!(
                    "Plugin '{qualified}' has no version {version:?} in registry '{}'.\n\
                     Available versions: {}",
                    plugin_ref.registry,
                    available_versions(plugin)
                );
            };
            if !selected.supports_os(os) {
                bail!(
                    "Plugin '{qualified}' v{version} does not support {os}. Supported: {}",
                    selected.os.join(", ")
                );
            }
            if !selected.is_compatible_api() {
                bail!(
                    "Plugin '{qualified}' v{version} requires a newer slate (plugin API {}). Upgrade slate.",
                    selected.slate_api
                );
            }
            let yank_warning = selected.yanked.then(|| yank_message(&qualified, selected));
            Ok(Resolved {
                plugin_ref: plugin_ref.clone(),
                plugin: plugin.clone(),
                version: selected.clone(),
                yank_warning,
            })
        }
        VersionReq::Latest => {
            let Some(selected) = plugin.latest_installable(os) else {
                bail!(no_installable_version_message(&qualified, plugin, os));
            };
            Ok(Resolved {
                plugin_ref: plugin_ref.clone(),
                plugin: plugin.clone(),
                version: selected.clone(),
                yank_warning: None,
            })
        }
    }
}

fn yank_message(qualified: &str, version: &RegistryVersion) -> String {
    match &version.yank_reason {
        Some(reason) => format!(
            "Plugin '{qualified}' v{} has been yanked: {reason}",
            version.version
        ),
        None => format!("Plugin '{qualified}' v{} has been yanked", version.version),
    }
}

fn available_versions(plugin: &RegistryPlugin) -> String {
    plugin
        .versions
        .iter()
        .map(|v| v.version.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn missing_plugin_message(plugin_ref: &PluginRef, registry: &Registry) -> String {
    let qualified = plugin_ref.qualified_name();
    let same_name = registry.plugins_named(&plugin_ref.name);
    if same_name.is_empty() {
        format!(
            "Plugin '{qualified}' was not found in registry '{}'.",
            plugin_ref.registry
        )
    } else {
        let alternatives = same_name
            .iter()
            .map(|p| format!("plugin:{}/{}", plugin_ref.registry, p.name))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Plugin '{qualified}' was not found in registry '{}'. \
             That registry does publish '{}' under: {alternatives}",
            plugin_ref.registry, plugin_ref.name
        )
    }
}

fn no_installable_version_message(qualified: &str, plugin: &RegistryPlugin, os: &str) -> String {
    if plugin.versions.iter().all(|v| v.yanked) {
        return format!("Every published version of '{qualified}' has been yanked.");
    }
    if !plugin.versions.iter().any(|v| v.supports_os(os)) {
        return format!("No published version of '{qualified}' supports {os}.");
    }
    if !plugin.versions.iter().any(|v| v.is_compatible_api()) {
        return format!(
            "Every published version of '{qualified}' requires a newer slate. Upgrade slate."
        );
    }
    format!("No installable version of '{qualified}' is available for {os}.")
}

/// The OS identifier used in registry `os` lists for the current host.
pub fn current_os() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::sample_index;

    fn registry() -> Registry {
        Registry::parse(&sample_index()).unwrap()
    }

    fn weather_ref() -> PluginRef {
        PluginRef::parse("plugin:official/slate/weather").unwrap()
    }

    #[test]
    fn parses_a_fully_qualified_reference() {
        let parsed = weather_ref();
        assert_eq!(parsed.registry, "official");
        assert_eq!(parsed.publisher, "slate");
        assert_eq!(parsed.name, "weather");
        assert_eq!(parsed.qualified_name(), "slate/weather");
        assert_eq!(parsed.to_config_string(), "plugin:official/slate/weather");
    }

    #[test]
    fn parse_qualified_accepts_cli_style_argument() {
        let parsed = PluginRef::parse_qualified("official/slate/weather").unwrap();
        assert_eq!(parsed, weather_ref());
    }

    #[test]
    fn rejects_unqualified_plugin_reference() {
        let err = PluginRef::parse("plugin:weather").unwrap_err();
        assert!(err.to_string().contains("must be fully qualified"));
    }

    #[test]
    fn rejects_reference_missing_publisher() {
        let err = PluginRef::parse("plugin:official/weather").unwrap_err();
        assert!(err.to_string().contains("must be fully qualified"));
    }

    #[test]
    fn rejects_reference_with_extra_segments() {
        let err = PluginRef::parse("plugin:official/slate/weather/extra").unwrap_err();
        assert!(err.to_string().contains("must be fully qualified"));
    }

    #[test]
    fn rejects_reference_with_empty_segment() {
        let err = PluginRef::parse("plugin:official//weather").unwrap_err();
        assert!(err.to_string().contains("must be fully qualified"));
    }

    #[test]
    fn rejects_direct_github_source_with_migration_hint() {
        let err = PluginRef::parse("github.com/owner/repo").unwrap_err();
        let message = err.to_string();
        assert!(message.contains("no longer supported"));
        assert!(message.contains("plugin:<registry>/<publisher>/<name>"));
    }

    #[test]
    fn rejects_direct_https_source() {
        let err = PluginRef::parse("https://example.test/plugin.wasm").unwrap_err();
        assert!(err.to_string().contains("no longer supported"));
    }

    #[test]
    fn rejects_unknown_source_scheme() {
        let err = PluginRef::parse("builtin:clock").unwrap_err();
        assert!(err.to_string().contains("Unrecognized plugin source"));
    }

    #[test]
    fn suggestions_offer_qualified_alternatives() {
        let registries = vec![("official".to_string(), registry())];
        let suggestions = suggestions_for(&registries, "istats");
        assert_eq!(suggestions, vec!["plugin:official/ada/istats"]);
        assert!(suggestions_for(&registries, "nope").is_empty());
    }

    #[test]
    fn version_req_defaults_to_latest() {
        assert_eq!(VersionReq::parse(None).unwrap(), VersionReq::Latest);
    }

    #[test]
    fn version_req_accepts_exact_versions() {
        assert_eq!(
            VersionReq::parse(Some("1.2.0")).unwrap(),
            VersionReq::Exact("1.2.0".to_string())
        );
        assert_eq!(
            VersionReq::parse(Some("  1.2.0  ")).unwrap(),
            VersionReq::Exact("1.2.0".to_string())
        );
    }

    #[test]
    fn version_req_rejects_range_operators() {
        for value in ["^1.2", "~1.2.3", ">=1.0", "<2.0", "=1.0.0", "*"] {
            let err = VersionReq::parse(Some(value)).unwrap_err();
            assert!(
                err.to_string().contains("only supports exact versions"),
                "expected rejection for {value}"
            );
        }
    }

    #[test]
    fn version_req_rejects_latest_keyword() {
        let err = VersionReq::parse(Some("latest")).unwrap_err();
        assert!(err.to_string().contains("not a version"));
    }

    #[test]
    fn version_req_rejects_wildcards_and_lists() {
        assert!(VersionReq::parse(Some("1.*")).is_err());
        assert!(VersionReq::parse(Some(">=1.0,<2.0")).is_err());
        assert!(VersionReq::parse(Some("1.0.0,2.0.0")).is_err());
    }

    #[test]
    fn version_req_rejects_empty_string() {
        let err = VersionReq::parse(Some("   ")).unwrap_err();
        assert!(err.to_string().contains("is empty"));
    }

    #[test]
    fn resolves_latest_installable_version() {
        let resolved = resolve(&weather_ref(), &registry(), &VersionReq::Latest, "linux").unwrap();
        assert_eq!(resolved.version.version, "1.2.0");
        assert!(resolved.yank_warning.is_none());
    }

    #[test]
    fn resolves_an_exact_pin() {
        let resolved = resolve(
            &weather_ref(),
            &registry(),
            &VersionReq::Exact("1.2.0".to_string()),
            "linux",
        )
        .unwrap();
        assert_eq!(resolved.version.version, "1.2.0");
        assert_eq!(resolved.plugin.name, "slate/weather");
    }

    #[test]
    fn pinning_a_yanked_version_warns_but_resolves() {
        let resolved = resolve(
            &weather_ref(),
            &registry(),
            &VersionReq::Exact("1.1.0".to_string()),
            "linux",
        )
        .unwrap();
        let warning = resolved.yank_warning.unwrap();
        assert!(warning.contains("yanked"));
        assert!(warning.contains("Leaked the API key"));
    }

    #[test]
    fn yank_warning_without_reason_still_reports_yank() {
        let mut registry = registry();
        registry.plugins[0].versions[1].yank_reason = None;
        let resolved = resolve(
            &weather_ref(),
            &registry,
            &VersionReq::Exact("1.1.0".to_string()),
            "linux",
        )
        .unwrap();
        assert_eq!(
            resolved.yank_warning.unwrap(),
            "Plugin 'slate/weather' v1.1.0 has been yanked"
        );
    }

    #[test]
    fn latest_skips_yanked_versions() {
        let mut registry = registry();
        registry.plugins[0].versions[0].yanked = true;
        let err = resolve(&weather_ref(), &registry, &VersionReq::Latest, "linux").unwrap_err();
        assert!(err.to_string().contains("has been yanked"));
    }

    #[test]
    fn reports_unknown_plugin() {
        let plugin_ref = PluginRef::parse("plugin:official/slate/nope").unwrap();
        let err = resolve(&plugin_ref, &registry(), &VersionReq::Latest, "linux").unwrap_err();
        assert!(err.to_string().contains("was not found in registry"));
    }

    #[test]
    fn suggests_correct_publisher_when_only_namespace_is_wrong() {
        let plugin_ref = PluginRef::parse("plugin:official/slate/istats").unwrap();
        let err = resolve(&plugin_ref, &registry(), &VersionReq::Latest, "linux").unwrap_err();
        assert!(err.to_string().contains("plugin:official/ada/istats"));
    }

    #[test]
    fn reports_unknown_version_with_available_list() {
        let err = resolve(
            &weather_ref(),
            &registry(),
            &VersionReq::Exact("9.9.9".to_string()),
            "linux",
        )
        .unwrap_err();
        let message = err.to_string();
        assert!(message.contains("has no version"));
        assert!(message.contains("1.2.0, 1.1.0"));
    }

    #[test]
    fn reports_os_mismatch_for_exact_pin() {
        let plugin_ref = PluginRef::parse("plugin:official/ada/istats").unwrap();
        let err = resolve(
            &plugin_ref,
            &registry(),
            &VersionReq::Exact("2.0.0".to_string()),
            "linux",
        )
        .unwrap_err();
        assert!(err.to_string().contains("does not support linux"));
    }

    #[test]
    fn reports_os_mismatch_for_latest() {
        let plugin_ref = PluginRef::parse("plugin:official/ada/istats").unwrap();
        let err = resolve(&plugin_ref, &registry(), &VersionReq::Latest, "linux").unwrap_err();
        assert!(err.to_string().contains("supports linux"));
    }

    #[test]
    fn reports_future_api_for_exact_pin() {
        let plugin_ref = PluginRef::parse("plugin:official/ada/future").unwrap();
        let err = resolve(
            &plugin_ref,
            &registry(),
            &VersionReq::Exact("9.0.0".to_string()),
            "linux",
        )
        .unwrap_err();
        assert!(err.to_string().contains("requires a newer slate"));
    }

    #[test]
    fn reports_future_api_for_latest() {
        let plugin_ref = PluginRef::parse("plugin:official/ada/future").unwrap();
        let err = resolve(&plugin_ref, &registry(), &VersionReq::Latest, "linux").unwrap_err();
        assert!(err.to_string().contains("requires a newer slate"));
    }

    #[test]
    fn reports_plugin_with_no_published_versions() {
        let mut registry = registry();
        registry.plugins[0].versions.clear();
        let err = resolve(&weather_ref(), &registry, &VersionReq::Latest, "linux").unwrap_err();
        assert!(err.to_string().contains("no published versions"));
    }

    #[test]
    fn generic_message_when_nothing_installable_for_other_reasons() {
        let mut registry = registry();
        // Installable on macos but not linux, and not yanked or future-API: the
        // per-cause branches above shouldn't claim it.
        registry.plugins[0].versions[0].os = vec!["macos".to_string()];
        registry.plugins[0].versions[1].os = vec!["linux".to_string()];
        registry.plugins[0].versions[1].yanked = true;

        let err = resolve(&weather_ref(), &registry, &VersionReq::Latest, "linux").unwrap_err();
        assert!(err.to_string().contains("No installable version"));
    }

    #[test]
    fn current_os_matches_the_build_target() {
        let os = current_os();
        assert!(["linux", "macos", "windows"].contains(&os));
        if cfg!(target_os = "windows") {
            assert_eq!(os, "windows");
        }
    }
}
