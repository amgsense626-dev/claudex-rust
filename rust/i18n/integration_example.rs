// Example: Integrating i18n into the application state
// This shows how to wire i18n into the main TUI and config system

use crate::i18n::{I18n, Locale, LanguageSelector};
use anyhow::Result;

/// Add to your AppState or similar structure
pub struct AppWithI18n {
    pub i18n: I18n,
    pub language_selector: Option<LanguageSelector>,
}

impl AppWithI18n {
    /// Initialize with auto-detection
    pub fn new() -> Result<Self> {
        let i18n = I18n::new()?;
        Ok(Self {
            i18n,
            language_selector: None,
        })
    }

    /// Load from config
    pub fn with_config_locale(locale_str: Option<&str>) -> Result<Self> {
        let i18n = if let Some(lang) = locale_str {
            if let Ok(locale) = lang.parse::<Locale>() {
                I18n::with_locale(locale)?
            } else {
                I18n::new()?
            }
        } else {
            I18n::new()?
        };

        Ok(Self {
            i18n,
            language_selector: None,
        })
    }

    /// Open language selector dialog
    pub fn open_language_selector(&mut self) {
        let selector = LanguageSelector::new(self.i18n.clone());
        self.language_selector = Some(selector);
        if let Some(ref mut s) = self.language_selector {
            s.show();
        }
    }

    /// Close language selector
    pub fn close_language_selector(&mut self) {
        self.language_selector = None;
    }

    /// Handle language selector input
    pub fn handle_language_selector_input(
        &mut self,
        key: crossterm::event::KeyEvent,
    ) -> Result<bool> {
        if let Some(ref mut selector) = self.language_selector {
            if let Some(new_locale) = selector.handle_key(key)? {
                // User selected a new language
                self.i18n.set_locale(new_locale)?;
                self.close_language_selector();
                return Ok(true); // Language changed
            }
        }
        Ok(false)
    }

    /// Get translated string
    pub fn t(&self, key: &str) -> String {
        self.i18n.t(key)
    }

    /// Get current locale code for config persistence
    pub fn current_locale_code(&self) -> String {
        self.i18n.current_locale().code().to_string()
    }
}

// Example: Integration with existing config system
pub mod config_integration {
    use super::*;
    use serde_json::Value;

    /// Load UI language from settings
    pub fn load_ui_language(settings: &Value) -> Option<String> {
        settings
            .get("uiLanguage")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    }

    /// Save UI language to settings
    pub fn save_ui_language(settings: &mut Value, locale: &Locale) {
        if let Some(obj) = settings.as_object_mut() {
            obj.insert("uiLanguage".to_string(), Value::String(locale.code().to_string()));
        }
    }

    /// Example: Update config when language changes
    pub fn update_config_on_language_change(
        config_path: &std::path::Path,
        new_locale: Locale,
    ) -> Result<()> {
        // Read existing config
        let content = std::fs::read_to_string(config_path)?;
        let mut settings: Value = serde_json::from_str(&content)?;

        // Update language
        save_ui_language(&mut settings, &new_locale);

        // Write back
        let updated = serde_json::to_string_pretty(&settings)?;
        std::fs::write(config_path, updated)?;

        Ok(())
    }
}

// Example: Command handler for /language command
pub mod command_handler {
    use super::*;

    pub fn handle_language_command(
        app: &mut AppWithI18n,
        args: &str,
    ) -> Result<String> {
        let args = args.trim();

        if args.is_empty() {
            // Show current language
            let current = app.i18n.current_locale();
            return Ok(format!(
                "Current language: {} ({})\nAvailable: en, zh-CN, ja, es\nUsage: /language <code>",
                current.native_name(),
                current.code()
            ));
        }

        // Try to parse and set language
        match args.parse::<Locale>() {
            Ok(locale) => {
                app.i18n.set_locale(locale)?;
                Ok(format!(
                    "Language changed to: {}",
                    locale.native_name()
                ))
            }
            Err(_) => {
                Ok("Invalid language code. Available: en, zh-CN, ja, es".to_string())
            }
        }
    }
}

// Example: UI rendering with i18n
pub mod ui_rendering {
    use super::*;
    use ratatui::{
        layout::Rect,
        style::{Color, Style},
        text::{Line, Span},
        widgets::{Block, Borders, Paragraph},
        Frame,
    };

    /// Render a localized menu
    pub fn render_menu(f: &mut Frame, area: Rect, app: &AppWithI18n) {
        let items = vec![
            app.t("menu.file"),
            app.t("menu.edit"),
            app.t("menu.view"),
            app.t("menu.help"),
        ];

        let menu_text: Vec<Line> = items
            .into_iter()
            .map(|item| Line::from(Span::styled(item, Style::default().fg(Color::White))))
            .collect();

        let menu = Paragraph::new(menu_text)
            .block(Block::default().borders(Borders::ALL).title("Menu"));

        f.render_widget(menu, area);
    }

    /// Render localized status message
    pub fn render_status(f: &mut Frame, area: Rect, app: &AppWithI18n) {
        let welcome = app.t("messages.welcome");
        let status = Paragraph::new(welcome)
            .style(Style::default().fg(Color::Yellow));

        f.render_widget(status, area);
    }

    /// Render language selector if open
    pub fn render_language_selector(
        f: &mut Frame,
        area: Rect,
        app: &mut AppWithI18n,
    ) {
        if let Some(ref mut selector) = app.language_selector {
            selector.render(f, area);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_initialization() {
        let app = AppWithI18n::new().unwrap();
        assert!(!app.t("messages.welcome").is_empty());
    }

    #[test]
    fn test_language_switching() {
        let mut app = AppWithI18n::new().unwrap();

        app.i18n.set_locale(Locale::Spanish).unwrap();
        assert_eq!(app.current_locale_code(), "es");

        let welcome = app.t("messages.welcome");
        assert!(welcome.contains("Bienvenido"));
    }

    #[test]
    fn test_config_integration() {
        use config_integration::*;
        use serde_json::json;

        let mut settings = json!({"model": "opus"});
        save_ui_language(&mut settings, &Locale::Japanese);

        let loaded = load_ui_language(&settings);
        assert_eq!(loaded, Some("ja".to_string()));
    }
}
