mod loader;
mod locale;
mod formatter;
pub mod ui;
pub mod config;

pub use loader::TranslationLoader;
pub use locale::{Locale, LocaleDetector};
pub use formatter::{LocaleFormatter, FormatOptions};
pub use ui::LanguageSelector;
pub use config::I18nConfig;

use anyhow::{Context, Result};
use std::sync::{Arc, RwLock};

/// Main i18n manager for the application
#[derive(Clone)]
pub struct I18n {
    current_locale: Arc<RwLock<Locale>>,
    translations: Arc<TranslationLoader>,
    formatter: Arc<LocaleFormatter>,
}

impl I18n {
    /// Create a new i18n instance with the system default locale
    pub fn new() -> Result<Self> {
        Self::with_locale_detection()
    }

    /// Create with automatic locale detection
    pub fn with_locale_detection() -> Result<Self> {
        let detector = LocaleDetector::new();
        let locale = detector.detect();
        Self::with_locale(locale)
    }

    /// Create with a specific locale
    pub fn with_locale(locale: Locale) -> Result<Self> {
        let translations = TranslationLoader::new()
            .context("Failed to load translations")?;
        let formatter = LocaleFormatter::new(locale.clone());

        Ok(Self {
            current_locale: Arc::new(RwLock::new(locale)),
            translations: Arc::new(translations),
            formatter: Arc::new(formatter),
        })
    }

    /// Get the current locale
    pub fn current_locale(&self) -> Locale {
        self.current_locale.read().unwrap().clone()
    }

    /// Set a new locale and update formatter
    pub fn set_locale(&self, locale: Locale) -> Result<()> {
        *self.current_locale.write().unwrap() = locale.clone();
        self.formatter.set_locale(locale);
        Ok(())
    }

    /// Translate a key
    pub fn t(&self, key: &str) -> String {
        let locale = self.current_locale();
        self.translations.get(&locale, key)
            .unwrap_or_else(|| {
                // Fallback to English if translation not found
                if locale != Locale::English {
                    self.translations.get(&Locale::English, key)
                        .unwrap_or_else(|| key.to_string())
                } else {
                    key.to_string()
                }
            })
    }

    /// Translate with parameter substitution
    /// Parameters are in the format {param_name}
    pub fn t_with(&self, key: &str, params: &[(&str, &str)]) -> String {
        let mut translation = self.t(key);
        for (name, value) in params {
            let placeholder = format!("{{{}}}", name);
            translation = translation.replace(&placeholder, value);
        }
        translation
    }

    /// Translate with count-based pluralization
    pub fn t_plural(&self, key: &str, count: usize) -> String {
        let plural_key = if count == 1 {
            format!("{}.one", key)
        } else {
            format!("{}.other", key)
        };

        let translation = self.t(&plural_key);
        translation.replace("{count}", &count.to_string())
    }

    /// Get the formatter for dates/times/numbers
    pub fn formatter(&self) -> &LocaleFormatter {
        &self.formatter
    }

    /// List all available locales
    pub fn available_locales() -> Vec<Locale> {
        vec![
            Locale::English,
            Locale::ChineseSimplified,
            Locale::Japanese,
            Locale::Spanish,
        ]
    }
}

impl Default for I18n {
    fn default() -> Self {
        Self::new().unwrap_or_else(|_| {
            // Ultimate fallback: English with empty translations
            Self::with_locale(Locale::English).unwrap()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_i18n_creation() {
        let i18n = I18n::new();
        assert!(i18n.is_ok());
    }

    #[test]
    fn test_locale_switching() {
        let i18n = I18n::with_locale(Locale::English).unwrap();
        assert_eq!(i18n.current_locale(), Locale::English);

        i18n.set_locale(Locale::Spanish).unwrap();
        assert_eq!(i18n.current_locale(), Locale::Spanish);
    }

    #[test]
    fn test_translation_with_params() {
        let i18n = I18n::with_locale(Locale::English).unwrap();
        // This will fall back to the key if no translation exists
        let result = i18n.t_with("test.key", &[("name", "World")]);
        assert!(!result.is_empty());
    }
}
