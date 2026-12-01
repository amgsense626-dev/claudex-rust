use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// Supported locales in claudex
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Locale {
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-CN")]
    ChineseSimplified,
    #[serde(rename = "ja")]
    Japanese,
    #[serde(rename = "es")]
    Spanish,
}

impl Locale {
    /// Get language code (e.g., "en", "zh-CN")
    pub fn code(&self) -> &'static str {
        match self {
            Locale::English => "en",
            Locale::ChineseSimplified => "zh-CN",
            Locale::Japanese => "ja",
            Locale::Spanish => "es",
        }
    }

    /// Get display name in English
    pub fn display_name(&self) -> &'static str {
        match self {
            Locale::English => "English",
            Locale::ChineseSimplified => "中文 (简体)",
            Locale::Japanese => "日本語",
            Locale::Spanish => "Español",
        }
    }

    /// Get display name in the locale's own language
    pub fn native_name(&self) -> &'static str {
        match self {
            Locale::English => "English",
            Locale::ChineseSimplified => "简体中文",
            Locale::Japanese => "日本語",
            Locale::Spanish => "Español",
        }
    }

    /// Get region code for formatting
    pub fn region(&self) -> &'static str {
        match self {
            Locale::English => "US",
            Locale::ChineseSimplified => "CN",
            Locale::Japanese => "JP",
            Locale::Spanish => "ES",
        }
    }

    /// Get locale identifier (e.g., "en_US", "zh_CN")
    pub fn identifier(&self) -> String {
        format!("{}_{}", self.code().replace("-", "_"), self.region())
    }
}

impl Default for Locale {
    fn default() -> Self {
        Locale::English
    }
}

impl FromStr for Locale {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "en" | "en-us" | "en_us" | "english" => Ok(Locale::English),
            "zh" | "zh-cn" | "zh_cn" | "chinese" | "simplified" => Ok(Locale::ChineseSimplified),
            "ja" | "jp" | "japanese" => Ok(Locale::Japanese),
            "es" | "spanish" => Ok(Locale::Spanish),
            _ => Err(anyhow::anyhow!("Unknown locale: {}", s)),
        }
    }
}

impl std::fmt::Display for Locale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code())
    }
}

/// Detects the system locale
pub struct LocaleDetector;

impl LocaleDetector {
    pub fn new() -> Self {
        Self
    }

    /// Detect locale from environment variables
    pub fn detect(&self) -> Locale {
        // Check CLAUDEX_LANG first
        if let Ok(lang) = std::env::var("CLAUDEX_LANG") {
            if let Ok(locale) = lang.parse::<Locale>() {
                return locale;
            }
        }

        // Check standard locale env vars
        for var in &["LANG", "LC_ALL", "LC_MESSAGES"] {
            if let Ok(lang) = std::env::var(var) {
                if let Some(locale) = self.parse_lang_var(&lang) {
                    return locale;
                }
            }
        }

        // Platform-specific detection
        #[cfg(target_os = "windows")]
        {
            if let Some(locale) = self.detect_windows_locale() {
                return locale;
            }
        }

        // Default to English
        Locale::English
    }

    fn parse_lang_var(&self, lang: &str) -> Option<Locale> {
        let lang = lang.split('.').next()?.to_lowercase();

        if lang.contains("zh") {
            Some(Locale::ChineseSimplified)
        } else if lang.contains("ja") {
            Some(Locale::Japanese)
        } else if lang.contains("es") {
            Some(Locale::Spanish)
        } else if lang.starts_with("en") {
            Some(Locale::English)
        } else {
            None
        }
    }

    #[cfg(target_os = "windows")]
    fn detect_windows_locale(&self) -> Option<Locale> {
        // Try to get Windows locale using Windows API would go here
        // For now, we'll use environment variables as the primary method
        None
    }

    #[cfg(not(target_os = "windows"))]
    fn detect_windows_locale(&self) -> Option<Locale> {
        None
    }
}

impl Default for LocaleDetector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_locale_codes() {
        assert_eq!(Locale::English.code(), "en");
        assert_eq!(Locale::ChineseSimplified.code(), "zh-CN");
        assert_eq!(Locale::Japanese.code(), "ja");
        assert_eq!(Locale::Spanish.code(), "es");
    }

    #[test]
    fn test_locale_parsing() {
        assert_eq!("en".parse::<Locale>().unwrap(), Locale::English);
        assert_eq!(
            "zh-CN".parse::<Locale>().unwrap(),
            Locale::ChineseSimplified
        );
        assert_eq!("ja".parse::<Locale>().unwrap(), Locale::Japanese);
        assert_eq!("es".parse::<Locale>().unwrap(), Locale::Spanish);
    }

    #[test]
    fn test_locale_display() {
        assert_eq!(Locale::English.to_string(), "en");
        assert_eq!(Locale::ChineseSimplified.to_string(), "zh-CN");
    }

    #[test]
    fn test_detector() {
        let detector = LocaleDetector::new();
        let locale = detector.detect();
        // Should always return a valid locale
        assert!(
            [
                Locale::English,
                Locale::ChineseSimplified,
                Locale::Japanese,
                Locale::Spanish,
            ]
            .contains(&locale)
        );
    }
}
