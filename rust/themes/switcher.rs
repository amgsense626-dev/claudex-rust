//! Runtime theme switching with preview support

use super::ThemeConfig;

/// Theme switcher for runtime theme changes with preview
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ThemeSwitcher {
    /// Original theme before preview
    original: Option<ThemeConfig>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl ThemeSwitcher {
    /// Create new theme switcher
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self { original: None }
    }

    /// Preview a theme without saving
    pub fn preview(&mut self, name: &str) -> Result<(), String> {
        // Save original if not already saved
        if self.original.is_none() {
            self.original = Some(super::current());
        }

        // Apply preview theme
        super::switch_to(name)?;
        Ok(())
    }

    /// Accept current preview and save to config
    pub fn accept(&mut self) -> Result<(), String> {
        let current = super::current();
        current.save_to_config()?;
        self.original = None;
        Ok(())
    }

    /// Cancel preview and restore original theme
    pub fn cancel(&mut self) -> Result<(), String> {
        if let Some(original) = self.original.take() {
            super::switch_to(&original.name)?;
        }
        Ok(())
    }

    /// Switch to a theme directly (no preview)
    pub fn switch_to(&mut self, name: &str, save: bool) -> Result<(), String> {
        super::switch_to(name)?;

        if save {
            super::save_current()?;
        }
        self.original = None;
        Ok(())
    }

    /// List all available themes
    pub fn available_themes() -> Vec<(&'static str, &'static str)> {
        vec![
            ("auto", "Auto (follow system)"),
            ("dark", "Dark"),
            ("light", "Light"),
            ("dark-daltonized", "Dark (Colorblind)"),
            ("light-daltonized", "Light (Colorblind)"),
            ("dark-ansi", "Dark (ANSI)"),
            ("light-ansi", "Light (ANSI)"),
            ("solarized-dark", "Solarized Dark"),
            ("solarized-light", "Solarized Light"),
            ("nord", "Nord"),
            ("eye-care", "Eye Care (Low Blue Light)"),
            ("high-contrast-dark", "High Contrast Dark"),
            ("high-contrast-light", "High Contrast Light"),
        ]
    }
}

impl Default for ThemeSwitcher {
    fn default() -> Self {
        Self::new()
    }
}
