//! Extended theme system with colors, fonts, and spacing.
//!
//! This module extends the existing `tty::theme` color system with:
//! - Additional built-in themes (Solarized, Nord, eye-care)
//! - Font configuration (family, size, weight)
//! - Spacing/layout properties
//! - Runtime theme switching (via Arc<RwLock<ThemeConfig>>)
//!
//! The original color token system (69 tokens per palette) is preserved
//! for compatibility with existing UI code.

use std::sync::{Arc, RwLock, OnceLock};

pub mod palettes;
pub mod config;
pub mod switcher;

#[cfg(test)]
mod tests;

pub use config::{ThemeConfig, FontConfig, SpacingConfig};
pub use switcher::ThemeSwitcher;

/// Global theme instance for runtime switching
static THEME: OnceLock<Arc<RwLock<ThemeConfig>>> = OnceLock::new();

/// Initialize theme system
fn init_theme() -> Arc<RwLock<ThemeConfig>> {
    Arc::new(RwLock::new(ThemeConfig::from_settings()))
}

/// Get theme instance
fn theme() -> &'static Arc<RwLock<ThemeConfig>> {
    THEME.get_or_init(init_theme)
}

/// Get current theme configuration (read lock)
pub fn current() -> ThemeConfig {
    theme().read().unwrap_or_else(|e| {
        eprintln!("Theme lock poisoned: {}", e);
        e.into_inner()
    }).clone()
}

/// Switch to a new theme at runtime
pub fn switch_to(name: &str) -> Result<(), String> {
    let mut theme_lock = theme().write().map_err(|e| format!("Lock poisoned: {}", e))?;
    *theme_lock = ThemeConfig::from_name(name)?;
    Ok(())
}

/// Save current theme to config
pub fn save_current() -> Result<(), String> {
    let theme_config = current();
    theme_config.save_to_config()
}
