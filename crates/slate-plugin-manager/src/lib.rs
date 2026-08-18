//! Slate Plugin Manager
//!
//! Handles plugin installation from GitHub, version resolution,
//! lockfile management, update checking, and registry search.

pub mod cache;
pub mod install;
pub mod lockfile;
pub mod manifest;
pub mod perms;
pub mod prompt;
pub mod publisher;
pub mod registry;
pub mod resolver;
pub mod update;

pub use cache::RegistryCache;
pub use install::PluginInstaller;
pub use lockfile::Lockfile;
pub use manifest::PublishedManifest;
pub use perms::{PermissionDiff, PermissionSet};
pub use publisher::{Publisher, RegistrySource};
pub use registry::Registry;
pub use resolver::{PluginRef, VersionReq};
