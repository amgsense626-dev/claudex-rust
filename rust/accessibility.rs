//! WCAG 2.1 AA accessibility infrastructure for TUI
//!
//! Provides core accessibility features:
//! - Focus management with visual indicators beyond color
//! - Screen reader support via semantic output
//! - Color-blind friendly color differentiation
//! - Keyboard navigation enhancements
//! - Text scaling and spacing support

use ratatui::style::{Color, Modifier, Style};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};

/// Global accessibility configuration
static ACCESSIBILITY_CONFIG: once_cell::sync::Lazy<Arc<RwLock<AccessibilityConfig>>> =
    once_cell::sync::Lazy::new(|| {
        Arc::new(RwLock::new(AccessibilityConfig::default()))
    });

/// WCAG 2.1 AA accessibility configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccessibilityConfig {
    /// Enable high-contrast mode (enhanced contrast ratios)
    pub high_contrast: bool,

    /// Color-blind mode (protanopia, deuteranopia, tritanopia, monochrome)
    pub color_blind_mode: ColorBlindMode,

    /// Enhanced focus indicators (shapes + borders, not just color)
    pub enhanced_focus: bool,

    /// Screen reader mode (verbose semantic labels)
    pub screen_reader: bool,

    /// Text scaling multiplier (1.0 = normal, 1.5 = 150%, 2.0 = 200%)
    pub text_scale: f32,

    /// Increased text spacing (line height multiplier)
    pub text_spacing: f32,

    /// Motion reduction (disable animations, smooth scrolling)
    pub reduce_motion: bool,

    /// Keyboard-only mode (optimize for keyboard navigation)
    pub keyboard_only: bool,

    /// Show keyboard shortcuts in UI
    pub show_shortcuts: bool,
}

impl Default for AccessibilityConfig {
    fn default() -> Self {
        Self {
            high_contrast: false,
            color_blind_mode: ColorBlindMode::None,
            enhanced_focus: true, // Always on for better UX
            screen_reader: false,
            text_scale: 1.0,
            text_spacing: 1.0,
            reduce_motion: false,
            keyboard_only: false,
            show_shortcuts: true,
        }
    }
}

/// Color-blind simulation modes
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorBlindMode {
    /// No color-blind adjustments
    None,
    /// Protanopia (red-blind) - 1% of males
    Protanopia,
    /// Deuteranopia (green-blind) - 1% of males
    Deuteranopia,
    /// Tritanopia (blue-blind) - 0.001% of population
    Tritanopia,
    /// Monochrome (complete color blindness)
    Monochrome,
}

/// Focus indicator style (WCAG 2.4.7)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusStyle {
    /// No focus (not focused)
    None,
    /// Primary focus (current active element)
    Primary,
    /// Secondary focus (related/grouped element)
    Secondary,
    /// Keyboard focus (tab navigation)
    Keyboard,
}

impl FocusStyle {
    /// Get visual indicator for focus state
    /// Returns (prefix, suffix, style_modifiers)
    pub fn indicator(&self, enhanced: bool) -> (&'static str, &'static str, Modifier) {
        if !enhanced {
            // Basic mode: minimal indicators
            match self {
                Self::None => ("", "", Modifier::empty()),
                Self::Primary => (">", "<", Modifier::BOLD),
                Self::Secondary => ("·", "·", Modifier::empty()),
                Self::Keyboard => ("[", "]", Modifier::UNDERLINED),
            }
        } else {
            // Enhanced mode: clear visual indicators
            match self {
                Self::None => ("", "", Modifier::empty()),
                Self::Primary => ("► ", " ◄", Modifier::BOLD | Modifier::UNDERLINED),
                Self::Secondary => ("▸ ", " ◂", Modifier::empty()),
                Self::Keyboard => ("[ ", " ]", Modifier::BOLD | Modifier::UNDERLINED | Modifier::REVERSED),
            }
        }
    }
}

/// Semantic role for screen reader output (WCAG 4.1.2)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticRole {
    /// Static text content
    Text,
    /// Interactive button
    Button,
    /// Text input field
    Input,
    /// List container
    List,
    /// List item
    ListItem,
    /// Menu container
    Menu,
    /// Menu item
    MenuItem,
    /// Dialog/modal
    Dialog,
    /// Status message
    Status,
    /// Alert/error message
    Alert,
    /// Progress indicator
    Progress,
    /// Heading (level specified separately)
    Heading,
    /// Link/hyperlink
    Link,
}

impl SemanticRole {
    /// Get verbose label for screen reader output
    pub fn label(&self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Button => "button",
            Self::Input => "input field",
            Self::List => "list",
            Self::ListItem => "list item",
            Self::Menu => "menu",
            Self::MenuItem => "menu item",
            Self::Dialog => "dialog",
            Self::Status => "status",
            Self::Alert => "alert",
            Self::Progress => "progress",
            Self::Heading => "heading",
            Self::Link => "link",
        }
    }
}

/// Semantic annotation for UI element
#[derive(Clone, Debug)]
pub struct SemanticLabel {
    /// Role of the element
    pub role: SemanticRole,
    /// Human-readable label
    pub label: String,
    /// Current value (for inputs, progress, etc.)
    pub value: Option<String>,
    /// Current state (for buttons: "pressed", "disabled", etc.)
    pub state: Option<String>,
    /// Keyboard shortcut
    pub shortcut: Option<String>,
}

impl SemanticLabel {
    /// Format as screen reader output
    pub fn to_screen_reader_text(&self) -> String {
        let mut parts = vec![self.label.clone(), self.role.label().to_owned()];

        if let Some(value) = &self.value {
            parts.push(format!("value: {}", value));
        }

        if let Some(state) = &self.state {
            parts.push(state.clone());
        }

        if let Some(shortcut) = &self.shortcut {
            parts.push(format!("shortcut: {}", shortcut));
        }

        parts.join(", ")
    }
}

/// Get global accessibility config
pub fn config() -> Arc<RwLock<AccessibilityConfig>> {
    ACCESSIBILITY_CONFIG.clone()
}

/// Update accessibility config
pub fn set_config(new_config: AccessibilityConfig) {
    if let Ok(mut config) = ACCESSIBILITY_CONFIG.write() {
        *config = new_config;
    }
}

/// Apply color-blind adjustments to a color
pub fn adjust_for_color_blind(color: Color, mode: ColorBlindMode) -> Color {
    match mode {
        ColorBlindMode::None => color,
        ColorBlindMode::Monochrome => {
            // Convert to grayscale using luminance
            match color {
                Color::Rgb(r, g, b) => {
                    let luma = (0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)) as u8;
                    Color::Rgb(luma, luma, luma)
                }
                _ => color, // Keep ANSI colors as-is for terminal compatibility
            }
        }
        ColorBlindMode::Protanopia | ColorBlindMode::Deuteranopia => {
            // Red-green color blindness: use blue-yellow axis
            match color {
                Color::Red | Color::LightRed => Color::Yellow,
                Color::Green | Color::LightGreen => Color::Blue,
                _ => color,
            }
        }
        ColorBlindMode::Tritanopia => {
            // Blue-yellow color blindness: use red-green axis
            match color {
                Color::Blue | Color::LightBlue => Color::Magenta,
                Color::Yellow | Color::LightYellow => Color::Green,
                _ => color,
            }
        }
    }
}

/// Calculate contrast ratio between two colors (WCAG 1.4.3)
/// Returns ratio from 1:1 (no contrast) to 21:1 (maximum)
pub fn contrast_ratio(fg: Color, bg: Color) -> f32 {
    let fg_lum = relative_luminance(fg);
    let bg_lum = relative_luminance(bg);

    let lighter = fg_lum.max(bg_lum);
    let darker = fg_lum.min(bg_lum);

    (lighter + 0.05) / (darker + 0.05)
}

/// Check if color combination meets WCAG AA contrast requirements
pub fn meets_contrast_aa(fg: Color, bg: Color, is_large_text: bool) -> bool {
    let ratio = contrast_ratio(fg, bg);
    if is_large_text {
        ratio >= 3.0  // WCAG AA: 3:1 for large text (18pt+ or 14pt+ bold)
    } else {
        ratio >= 4.5  // WCAG AA: 4.5:1 for normal text
    }
}

/// Calculate relative luminance for a color (WCAG formula)
fn relative_luminance(color: Color) -> f32 {
    let (r, g, b) = match color {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Black => (0, 0, 0),
        Color::White => (255, 255, 255),
        Color::Gray => (128, 128, 128),
        Color::DarkGray => (64, 64, 64),
        // Approximate ANSI colors
        Color::Red => (170, 0, 0),
        Color::Green => (0, 170, 0),
        Color::Yellow => (170, 170, 0),
        Color::Blue => (0, 0, 170),
        Color::Magenta => (170, 0, 170),
        Color::Cyan => (0, 170, 170),
        Color::LightRed => (255, 85, 85),
        Color::LightGreen => (85, 255, 85),
        Color::LightYellow => (255, 255, 85),
        Color::LightBlue => (85, 85, 255),
        Color::LightMagenta => (255, 85, 255),
        Color::LightCyan => (85, 255, 255),
        _ => (128, 128, 128), // Default to mid-gray
    };

    let r = srgb_to_linear(f32::from(r) / 255.0);
    let g = srgb_to_linear(f32::from(g) / 255.0);
    let b = srgb_to_linear(f32::from(b) / 255.0);

    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Convert sRGB color component to linear RGB
fn srgb_to_linear(component: f32) -> f32 {
    if component <= 0.03928 {
        component / 12.92
    } else {
        ((component + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_contrast_ratio_black_white() {
        let ratio = contrast_ratio(Color::Black, Color::White);
        assert!((ratio - 21.0).abs() < 0.1, "Black/white should be ~21:1, got {}", ratio);
    }

    #[test]
    fn test_contrast_aa_requirements() {
        // Black on white should pass
        assert!(meets_contrast_aa(Color::Black, Color::White, false));
        assert!(meets_contrast_aa(Color::Black, Color::White, true));

        // Gray on white might fail for normal text
        let ratio = contrast_ratio(Color::Gray, Color::White);
        assert!(ratio < 4.5, "Mid-gray on white should fail AA for normal text");
    }

    #[test]
    fn test_color_blind_adjustments() {
        // Red should become yellow in protanopia mode
        assert_eq!(
            adjust_for_color_blind(Color::Red, ColorBlindMode::Protanopia),
            Color::Yellow
        );

        // No change in None mode
        assert_eq!(
            adjust_for_color_blind(Color::Red, ColorBlindMode::None),
            Color::Red
        );
    }

    #[test]
    fn test_focus_indicators() {
        let (prefix, suffix, mods) = FocusStyle::Primary.indicator(true);
        assert!(!prefix.is_empty());
        assert!(!suffix.is_empty());
        assert!(mods.contains(Modifier::BOLD));
    }

    #[test]
    fn test_semantic_labels() {
        let label = SemanticLabel {
            role: SemanticRole::Button,
            label: "Submit".to_owned(),
            value: None,
            state: Some("enabled".to_owned()),
            shortcut: Some("Ctrl+Enter".to_owned()),
        };

        let text = label.to_screen_reader_text();
        assert!(text.contains("Submit"));
        assert!(text.contains("button"));
        assert!(text.contains("enabled"));
        assert!(text.contains("Ctrl+Enter"));
    }
}
