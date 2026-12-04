use crate::i18n::Locale;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// I18n configuration for persistence
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct I18nConfig {
    pub locale: String,
    pub use_24h: bool,
    pub include_seconds: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl I18nConfig {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(locale: Locale) -> Self {
        Self {
            locale: locale.code().to_string(),
            use_24h: false,
            include_seconds: false,
        }
    }

    pub fn get_locale(&self) -> Result<Locale> {
        self.locale.parse()
    }

    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale.code().to_string();
    }

    /// Load config from file
    pub fn load(path: &PathBuf) -> Result<Self> {
        if path.exists() {
            let content = std::fs::read_to_string(path)?;
            let config = serde_json::from_str(&content)?;
            Ok(config)
        } else {
            Ok(Self::default())
        }
    }

    /// Save config to file
    pub fn save(&self, path: &PathBuf) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = serde_json::to_string_pretty(self)?;
        std::fs::write(path, content)?;
        Ok(())
    }
}

impl Default for I18nConfig {
    fn default() -> Self {
        Self {
            locale: Locale::English.code().to_string(),
            use_24h: false,
            include_seconds: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_config_creation() {
        let config = I18nConfig::new(Locale::English);
        assert_eq!(config.locale, "en");
    }

    #[test]
    fn test_config_serialization() {
        let config = I18nConfig::new(Locale::Spanish);
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("es"));
    }

    #[test]
    fn test_config_persistence() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let config_path = temp_dir.path().join("i18n.json");

        let config = I18nConfig::new(Locale::Japanese);
        config.save(&config_path)?;

        let loaded = I18nConfig::load(&config_path)?;
        assert_eq!(loaded.get_locale()?, Locale::Japanese);

        Ok(())
    }
}
