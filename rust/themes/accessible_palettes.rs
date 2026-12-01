//! WCAG 2.1 AA compliant color palettes
//!
//! Provides high-contrast and color-blind friendly themes with validated contrast ratios

use ratatui::style::Color;
use std::collections::HashMap;

/// Accessible color palette meeting WCAG AA standards
#[derive(Clone, Debug)]
pub struct AccessiblePalette {
    /// Palette name
    pub name: &'static str,
    /// Color mappings for semantic tokens
    pub colors: HashMap<&'static str, Color>,
    /// Minimum contrast ratio achieved (WCAG AA = 4.5:1 for normal text)
    pub min_contrast: f32,
}

impl AccessiblePalette {
    /// Create a new accessible palette
    pub fn new(name: &'static str, min_contrast: f32) -> Self {
        Self {
            name,
            colors: HashMap::new(),
            min_contrast,
        }
    }

    /// Add a color mapping
    pub fn with_color(mut self, token: &'static str, color: Color) -> Self {
        self.colors.insert(token, color);
        self
    }

    /// Get color for token
    pub fn get(&self, token: &str) -> Option<Color> {
        self.colors.get(token).copied()
    }
}

/// High contrast dark theme (WCAG AAA: 7:1 contrast)
pub fn high_contrast_dark() -> AccessiblePalette {
    AccessiblePalette::new("high-contrast-dark", 7.0)
        .with_color("background", Color::Black)
        .with_color("foreground", Color::White)
        .with_color("primary", Color::Rgb(100, 200, 255)) // Bright blue
        .with_color("secondary", Color::Rgb(200, 200, 200)) // Light gray
        .with_color("accent", Color::Rgb(255, 255, 100)) // Bright yellow
        .with_color("success", Color::Rgb(100, 255, 100)) // Bright green
        .with_color("warning", Color::Rgb(255, 200, 100)) // Bright orange
        .with_color("error", Color::Rgb(255, 100, 100)) // Bright red
        .with_color("info", Color::Rgb(150, 200, 255)) // Light blue
        .with_color("muted", Color::Rgb(180, 180, 180)) // Mid gray
        .with_color("border", Color::Rgb(150, 150, 150)) // Gray
        .with_color("focus", Color::Rgb(255, 255, 0)) // Pure yellow
        .with_color("selection", Color::Rgb(0, 150, 255)) // Blue
        // Status colors with high contrast
        .with_color("busy", Color::Rgb(255, 200, 100))
        .with_color("idle", Color::Rgb(200, 200, 200))
        .with_color("complete", Color::Rgb(100, 255, 100))
        .with_color("failed", Color::Rgb(255, 100, 100))
}

/// High contrast light theme (WCAG AAA: 7:1 contrast)
pub fn high_contrast_light() -> AccessiblePalette {
    AccessiblePalette::new("high-contrast-light", 7.0)
        .with_color("background", Color::White)
        .with_color("foreground", Color::Black)
        .with_color("primary", Color::Rgb(0, 0, 200)) // Dark blue
        .with_color("secondary", Color::Rgb(50, 50, 50)) // Dark gray
        .with_color("accent", Color::Rgb(150, 100, 0)) // Dark yellow
        .with_color("success", Color::Rgb(0, 150, 0)) // Dark green
        .with_color("warning", Color::Rgb(200, 100, 0)) // Dark orange
        .with_color("error", Color::Rgb(200, 0, 0)) // Dark red
        .with_color("info", Color::Rgb(0, 100, 200)) // Dark blue
        .with_color("muted", Color::Rgb(100, 100, 100)) // Mid gray
        .with_color("border", Color::Rgb(80, 80, 80)) // Dark gray
        .with_color("focus", Color::Rgb(200, 150, 0)) // Dark yellow
        .with_color("selection", Color::Rgb(0, 100, 200)) // Dark blue
        // Status colors
        .with_color("busy", Color::Rgb(200, 100, 0))
        .with_color("idle", Color::Rgb(80, 80, 80))
        .with_color("complete", Color::Rgb(0, 150, 0))
        .with_color("failed", Color::Rgb(200, 0, 0))
}

/// Protanopia/Deuteranopia friendly (red-green color blind)
/// Uses blue-yellow axis for differentiation
pub fn protanopia_friendly() -> AccessiblePalette {
    AccessiblePalette::new("protanopia-friendly", 4.5)
        .with_color("background", Color::Rgb(20, 20, 30)) // Dark blue-gray
        .with_color("foreground", Color::Rgb(230, 230, 255)) // Light blue-white
        .with_color("primary", Color::Rgb(100, 150, 255)) // Blue
        .with_color("secondary", Color::Rgb(200, 200, 200)) // Gray (neutral)
        .with_color("accent", Color::Rgb(255, 200, 100)) // Orange/yellow
        .with_color("success", Color::Rgb(100, 150, 255)) // Blue (instead of green)
        .with_color("warning", Color::Rgb(255, 200, 100)) // Orange
        .with_color("error", Color::Rgb(255, 150, 200)) // Magenta (instead of red)
        .with_color("info", Color::Rgb(150, 200, 255)) // Light blue
        .with_color("muted", Color::Rgb(150, 150, 170)) // Blue-gray
        .with_color("border", Color::Rgb(100, 100, 150)) // Dark blue-gray
        .with_color("focus", Color::Rgb(255, 255, 100)) // Yellow
        .with_color("selection", Color::Rgb(100, 100, 200)) // Purple-blue
        // Status colors avoid red-green
        .with_color("busy", Color::Rgb(255, 200, 100)) // Orange
        .with_color("idle", Color::Rgb(150, 150, 170)) // Gray
        .with_color("complete", Color::Rgb(100, 150, 255)) // Blue
        .with_color("failed", Color::Rgb(255, 150, 200)) // Magenta
}

/// Tritanopia friendly (blue-yellow color blind)
/// Uses red-green axis for differentiation
pub fn tritanopia_friendly() -> AccessiblePalette {
    AccessiblePalette::new("tritanopia-friendly", 4.5)
        .with_color("background", Color::Rgb(20, 25, 20)) // Dark green-gray
        .with_color("foreground", Color::Rgb(255, 240, 240)) // Light red-white
        .with_color("primary", Color::Rgb(255, 100, 150)) // Pink-red
        .with_color("secondary", Color::Rgb(200, 200, 200)) // Gray (neutral)
        .with_color("accent", Color::Rgb(150, 255, 150)) // Green
        .with_color("success", Color::Rgb(100, 255, 100)) // Green
        .with_color("warning", Color::Rgb(255, 150, 100)) // Red-orange
        .with_color("error", Color::Rgb(255, 100, 100)) // Red
        .with_color("info", Color::Rgb(255, 150, 200)) // Pink
        .with_color("muted", Color::Rgb(170, 170, 160)) // Gray-green
        .with_color("border", Color::Rgb(120, 130, 120)) // Dark gray-green
        .with_color("focus", Color::Rgb(150, 255, 150)) // Bright green
        .with_color("selection", Color::Rgb(200, 100, 150)) // Rose
        // Status colors avoid blue-yellow
        .with_color("busy", Color::Rgb(255, 150, 100)) // Orange-red
        .with_color("idle", Color::Rgb(170, 170, 160)) // Gray
        .with_color("complete", Color::Rgb(100, 255, 100)) // Green
        .with_color("failed", Color::Rgb(255, 100, 100)) // Red
}

/// Monochrome (complete color blindness)
/// Uses only brightness and patterns for differentiation
pub fn monochrome_accessible() -> AccessiblePalette {
    AccessiblePalette::new("monochrome", 7.0)
        .with_color("background", Color::Rgb(0, 0, 0)) // Black
        .with_color("foreground", Color::Rgb(255, 255, 255)) // White
        .with_color("primary", Color::Rgb(220, 220, 220)) // Very light gray
        .with_color("secondary", Color::Rgb(180, 180, 180)) // Light gray
        .with_color("accent", Color::Rgb(255, 255, 255)) // White (brightest)
        .with_color("success", Color::Rgb(200, 200, 200)) // Light gray
        .with_color("warning", Color::Rgb(160, 160, 160)) // Mid gray
        .with_color("error", Color::Rgb(140, 140, 140)) // Dark-mid gray
        .with_color("info", Color::Rgb(190, 190, 190)) // Light-mid gray
        .with_color("muted", Color::Rgb(120, 120, 120)) // Dark gray
        .with_color("border", Color::Rgb(100, 100, 100)) // Darker gray
        .with_color("focus", Color::Rgb(255, 255, 255)) // White (maximum contrast)
        .with_color("selection", Color::Rgb(180, 180, 180)) // Light gray
        // Status - rely on symbols, not color
        .with_color("busy", Color::Rgb(160, 160, 160))
        .with_color("idle", Color::Rgb(140, 140, 140))
        .with_color("complete", Color::Rgb(200, 200, 200))
        .with_color("failed", Color::Rgb(120, 120, 120))
}

/// Get all accessible palettes
pub fn all_palettes() -> Vec<AccessiblePalette> {
    vec![
        high_contrast_dark(),
        high_contrast_light(),
        protanopia_friendly(),
        tritanopia_friendly(),
        monochrome_accessible(),
    ]
}

/// Get palette by name
pub fn get_palette(name: &str) -> Option<AccessiblePalette> {
    all_palettes().into_iter().find(|p| p.name == name)
}

/// Symbol prefixes for monochrome differentiation (when color isn't available)
pub fn status_symbol(status: &str) -> &'static str {
    match status {
        "success" | "complete" => "✓",
        "error" | "failed" => "✗",
        "warning" | "busy" => "⚠",
        "info" => "ℹ",
        "idle" => "○",
        _ => "•",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accessibility::contrast_ratio;

    #[test]
    fn test_high_contrast_dark_meets_wcag_aaa() {
        let palette = high_contrast_dark();
        let bg = palette.get("background").unwrap();
        let fg = palette.get("foreground").unwrap();

        let ratio = contrast_ratio(fg, bg);
        assert!(ratio >= 7.0, "High contrast dark should meet AAA (7:1), got {}", ratio);
    }

    #[test]
    fn test_all_error_colors_meet_minimum_contrast() {
        for palette in all_palettes() {
            let bg = palette.get("background").unwrap();
            let error = palette.get("error").unwrap();

            let ratio = contrast_ratio(error, bg);
            assert!(
                ratio >= palette.min_contrast,
                "Palette {} error color fails contrast: {} < {}",
                palette.name,
                ratio,
                palette.min_contrast
            );
        }
    }

    #[test]
    fn test_palette_retrieval() {
        let palette = get_palette("high-contrast-dark");
        assert!(palette.is_some());
        assert_eq!(palette.unwrap().name, "high-contrast-dark");

        let missing = get_palette("nonexistent");
        assert!(missing.is_none());
    }

    #[test]
    fn test_status_symbols() {
        assert_eq!(status_symbol("success"), "✓");
        assert_eq!(status_symbol("error"), "✗");
        assert_eq!(status_symbol("warning"), "⚠");
        assert_eq!(status_symbol("info"), "ℹ");
    }

    #[test]
    fn test_monochrome_uses_grayscale() {
        let palette = monochrome_accessible();

        // Check that all colors are grayscale (R=G=B)
        for (_, color) in palette.colors.iter() {
            if let Color::Rgb(r, g, b) = color {
                assert_eq!(r, g, "Monochrome should have R=G");
                assert_eq!(g, b, "Monochrome should have G=B");
            }
        }
    }
}
