pub mod config;
mod formatter;
mod loader;
mod locale;
pub mod ui;

pub use formatter::LocaleFormatter;
pub use loader::TranslationLoader;
pub use locale::{Locale, LocaleDetector};

use anyhow::{Context, Result};
use std::sync::{Arc, RwLock};

/// Normalize a translated value for a single-line terminal surface.
///
/// Locale packs are user-editable data. Treating them as untrusted input keeps a
/// translation from emitting terminal control sequences, changing line layout,
/// or injecting explicit bidi overrides. Text is normalized to NFC first so the
/// same accented key/value compares identically whether it was authored in
/// composed or decomposed form.
pub fn normalize_translation(text: &str) -> String {
    let normalized = icu_normalizer::ComposingNormalizerBorrowed::new_nfc()
        .normalize(text)
        .into_owned();
    let mut safe = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        match ch {
            '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}' => safe.push(' '),
            // C0/C1 controls include ESC, BEL, NUL and the 8-bit CSI. None of
            // them have a place in a label.
            ch if ch.is_control() => safe.push(' '),
            // Explicit bidi controls can visually reorder surrounding UI. Keep
            // natural RTL text, but never let a pack choose its own embedding.
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{200b}'
            | '\u{feff}' => {}
            _ => safe.push(ch),
        }
    }
    safe
}

/// Width-aware truncation for translated text.
///
/// The value is sanitized before measurement, truncation keeps whole terminal
/// graphemes, and the ellipsis counts against `max_width`. A zero budget yields
/// an empty string; a one-column budget is the ellipsis alone.
pub fn truncate_to_width(text: &str, max_width: usize) -> String {
    use ratatui::{style::Style, text::Span};

    let text = normalize_translation(text);
    if max_width == 0 {
        return String::new();
    }
    let span = Span::raw(text.as_str());
    if span.width() <= max_width {
        return text;
    }

    let mut kept = String::new();
    let mut used = 0usize;
    for grapheme in span.styled_graphemes(Style::default()) {
        let width = Span::raw(grapheme.symbol).width();
        if used + width >= max_width {
            break;
        }
        kept.push_str(grapheme.symbol);
        used += width;
    }
    kept.push('\u{2026}');
    kept
}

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
        let translations = TranslationLoader::new().context("Failed to load translations")?;
        Ok(Self::with_loader(locale, translations))
    }

    /// Create with an already prepared loader. Useful for validated locale
    /// overlays and for focused tests that need a custom catalog.
    pub fn with_loader(locale: Locale, translations: TranslationLoader) -> Self {
        let formatter = LocaleFormatter::new(locale.clone());

        Self {
            current_locale: Arc::new(RwLock::new(locale)),
            translations: Arc::new(translations),
            formatter: Arc::new(formatter),
        }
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
        if let Some(value) = self.non_empty_translation(locale, key) {
            return value;
        }
        if locale != Locale::English {
            if let Some(value) = self.non_empty_translation(Locale::English, key) {
                return value;
            }
        }
        normalize_translation(key)
    }

    fn non_empty_translation(&self, locale: Locale, key: &str) -> Option<String> {
        self.translations
            .get(locale, key)
            .filter(|value| !value.trim().is_empty())
    }

    /// Translate with parameter substitution
    /// Parameters are in the format {param_name}
    pub fn t_with(&self, key: &str, params: &[(&str, &str)]) -> String {
        let mut translation = self.t(key);
        for (name, value) in params {
            let placeholder = format!("{{{}}}", name);
            translation = translation.replace(&placeholder, &normalize_translation(value));
        }
        normalize_translation(&translation)
    }

    /// Translate with count-based pluralization
    pub fn t_plural(&self, key: &str, count: usize) -> String {
        let locale = self.current_locale();
        if let Some(value) = self.plural_translation(locale, key, count) {
            return value;
        }
        if locale != Locale::English {
            if let Some(value) = self.plural_translation(Locale::English, key, count) {
                return value;
            }
        }

        normalize_translation(&key.replace("{count}", &count.to_string()))
    }

    fn plural_translation(&self, locale: Locale, key: &str, count: usize) -> Option<String> {
        let category = locale.plural_category(count);
        let category_key = format!("{key}.{}", category.as_str());
        let other_key = format!("{key}.other");
        for candidate in [category_key.as_str(), other_key.as_str(), key] {
            if let Some(value) = self.non_empty_translation(locale, candidate) {
                return Some(normalize_translation(
                    &value.replace("{count}", &count.to_string()),
                ));
            }
        }
        None
    }

    /// Translate and truncate to a terminal column budget.
    pub fn t_truncated(&self, key: &str, max_width: usize) -> String {
        truncate_to_width(&self.t(key), max_width)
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

    #[test]
    fn missing_translation_uses_normalized_key_not_an_internal_plural_suffix() {
        let i18n = I18n::with_locale(Locale::Japanese).unwrap();
        assert_eq!(i18n.t("nonexistent.key"), "nonexistent.key");
        assert_eq!(i18n.t_plural("nonexistent.item", 1), "nonexistent.item");
        assert_eq!(i18n.t_plural("nonexistent.item", 2), "nonexistent.item");
    }

    #[test]
    fn terminal_controls_and_bidi_overrides_are_removed() {
        let injected = "ok\u{1b}[31m red\u{1b}[0m\nnext\tcell\u{202e}evil\u{2069}";
        let safe = normalize_translation(injected);
        assert!(!safe.contains('\u{1b}'));
        assert!(!safe.contains('\n'));
        assert!(!safe.contains('\t'));
        assert!(!safe.contains('\u{202e}'));
        assert!(!safe.contains('\u{2069}'));
        assert_eq!(safe, "ok [31m red [0m next cellevil");
    }

    #[test]
    fn truncation_is_width_aware_and_control_safe() {
        assert_eq!(truncate_to_width("日本語", 5), "日本\u{2026}");
        assert_eq!(truncate_to_width("abcdef", 5), "abcd\u{2026}");
        assert_eq!(truncate_to_width("abcdef", 1), "\u{2026}");
        assert_eq!(truncate_to_width("a\u{1b}[31mb", 20), "a [31mb");
        assert_eq!(truncate_to_width("abc", 0), "");
    }

    #[test]
    fn placeholders_are_sanitized_too() {
        let i18n = I18n::with_locale(Locale::English).unwrap();
        let rendered = i18n.t_with("time.minutes_ago", &[("minutes", "5\u{1b}]0;owned\u{7}")]);
        assert!(!rendered.contains('\u{1b}'));
        assert!(!rendered.contains('\u{7}'));
    }

    #[test]
    fn missing_locale_key_falls_back_to_english_before_the_key() {
        let mut loader = TranslationLoader::builtin();
        loader
            .apply_locale_bytes(Locale::English, br#"{"extra":{"label":"English only"}}"#)
            .unwrap();
        let i18n = I18n::with_loader(Locale::Japanese, loader);
        assert_eq!(i18n.t("extra.label"), "English only");
    }

    #[test]
    fn plural_fallback_uses_the_fallback_locale_category() {
        let mut loader = TranslationLoader::builtin();
        loader
            .apply_locale_bytes(
                Locale::English,
                br#"{"items":{"count":{"one":"{count} item","other":"{count} items"}}}"#,
            )
            .unwrap();
        let i18n = I18n::with_loader(Locale::Japanese, loader);
        assert_eq!(i18n.t_plural("items.count", 1), "1 item");
        assert_eq!(i18n.t_plural("items.count", 2), "2 items");
    }
}
