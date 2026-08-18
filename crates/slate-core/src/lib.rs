//! Slate Core
//!
//! TUI engine (ratatui), grid layout, focus management, config parsing,
//! and the main application loop.

pub mod app;
pub mod config;
pub mod config_writer;
pub mod dashboard;
mod keybindings;
pub mod layout;
pub mod marketplace;
pub mod notifications;
pub mod render;

pub use app::App;
pub use config::SlateConfig;
pub use dashboard::{Dashboard, DashboardSnapshot};
pub use marketplace::{Marketplace, MarketplaceRequest};
pub use notifications::UpdateNotifications;
