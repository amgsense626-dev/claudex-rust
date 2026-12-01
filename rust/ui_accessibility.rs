//! UI integration helpers for WCAG 2.1 accessibility features
//!
//! Provides rendering utilities that integrate accessibility features into the TUI

use crate::accessibility::{AccessibilityConfig, FocusStyle, adjust_for_color_blind, config, contrast_ratio, meets_contrast_aa};
use crate::keyboard_navigation::{NavigationContext, NavigationHint, default_hints};
use crate::responsive_layout::{Breakpoint, ResponsiveLayout};
use crate::screen_reader;
use crate::themes::AccessiblePalette;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Apply focus indicator to text spans
pub fn apply_focus_indicator<'a>(
    spans: Vec<Span<'a>>,
    focus: FocusStyle,
    enhanced: bool,
) -> Vec<Span<'a>> {
    let (prefix, suffix, modifiers) = focus.indicator(enhanced);

    let mut result = Vec::new();

    if !prefix.is_empty() {
        result.push(Span::styled(prefix, Style::default().add_modifier(modifiers)));
    }

    for mut span in spans {
        span.style = span.style.add_modifier(modifiers);
        result.push(span);
    }

    if !suffix.is_empty() {
        result.push(Span::styled(suffix, Style::default().add_modifier(modifiers)));
    }

    result
}

/// Create accessible styled span with contrast validation
pub fn styled_span<'a>(
    text: impl Into<String>,
    fg: Color,
    bg: Color,
    palette: &AccessiblePalette,
) -> Span<'a> {
    let text_string = text.into();

    // Apply color-blind adjustments if enabled
    let config = config();
    let (adjusted_fg, adjusted_bg) = if let Ok(cfg) = config.read() {
        (
            adjust_for_color_blind(fg, cfg.color_blind_mode),
            adjust_for_color_blind(bg, cfg.color_blind_mode),
        )
    } else {
        (fg, bg)
    };

    // Check contrast and warn if insufficient
    if !meets_contrast_aa(adjusted_fg, adjusted_bg, false) {
        let ratio = contrast_ratio(adjusted_fg, adjusted_bg);
        eprintln!(
            "Warning: Poor contrast ratio {:.2}:1 for text '{}' (need 4.5:1)",
            ratio,
            text_string.chars().take(20).collect::<String>()
        );
    }

    Span::styled(
        text_string,
        Style::default().fg(adjusted_fg).bg(adjusted_bg),
    )
}

/// Create accessible button with focus indicator
pub fn render_button<'a>(
    label: &str,
    focused: bool,
    enabled: bool,
    palette: &AccessiblePalette,
) -> Line<'a> {
    let config = config();
    let enhanced = config.read().map(|c| c.enhanced_focus).unwrap_or(true);

    let fg = if enabled {
        palette.get("foreground").unwrap_or(Color::White)
    } else {
        palette.get("muted").unwrap_or(Color::Gray)
    };

    let bg = if focused {
        palette.get("selection").unwrap_or(Color::Blue)
    } else {
        palette.get("background").unwrap_or(Color::Black)
    };

    let mut style = Style::default().fg(fg).bg(bg);

    if focused && enabled {
        style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    }

    let focus_style = if focused {
        FocusStyle::Primary
    } else {
        FocusStyle::None
    };

    let text_span = Span::styled(format!(" {} ", label), style);
    let spans = apply_focus_indicator(vec![text_span], focus_style, enhanced);

    Line::from(spans)
}

/// Render navigation hints for current context
pub fn render_navigation_hints<'a>(
    context: NavigationContext,
    width: u16,
    palette: &AccessiblePalette,
) -> Vec<Line<'a>> {
    let hints = default_hints(context);
    let breakpoint = Breakpoint::from_width(width);

    // Limit hints on narrow terminals
    let display_count = match breakpoint {
        Breakpoint::XSmall => 2,
        Breakpoint::Small => 3,
        Breakpoint::Medium => 4,
        _ => hints.len(),
    };

    let fg = palette.get("muted").unwrap_or(Color::Gray);
    let accent = palette.get("accent").unwrap_or(Color::Yellow);

    hints
        .into_iter()
        .take(display_count)
        .map(|hint| {
            Line::from(vec![
                Span::styled(hint.action.clone(), Style::default().fg(fg)),
                Span::raw(": "),
                Span::styled(
                    hint.to_display_text().split('(').nth(1).unwrap_or("").trim_end_matches(')'),
                    Style::default().fg(accent).add_modifier(Modifier::BOLD),
                ),
            ])
        })
        .collect()
}

/// Render status indicator with symbol (not just color)
pub fn render_status<'a>(
    status: &str,
    message: &str,
    palette: &AccessiblePalette,
) -> Line<'a> {
    let symbol = crate::themes::status_symbol(status);
    let color = palette
        .get(status)
        .or_else(|| palette.get("foreground"))
        .unwrap_or(Color::White);

    Line::from(vec![
        Span::styled(
            format!("{} ", symbol),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(message, Style::default().fg(color)),
    ])
}

/// Render progress bar with percentage text (not just visual)
pub fn render_progress<'a>(
    current: usize,
    total: usize,
    label: &str,
    width: u16,
    palette: &AccessiblePalette,
) -> Line<'a> {
    let percent = if total > 0 {
        (current * 100) / total
    } else {
        0
    };

    let bar_width = (width as usize).saturating_sub(label.len() + 10).max(10);
    let filled = (bar_width * current) / total.max(1);
    let empty = bar_width.saturating_sub(filled);

    let fg = palette.get("primary").unwrap_or(Color::Blue);
    let bg = palette.get("muted").unwrap_or(Color::Gray);

    Line::from(vec![
        Span::styled(format!("{}: ", label), Style::default()),
        Span::styled("█".repeat(filled), Style::default().fg(fg)),
        Span::styled("░".repeat(empty), Style::default().fg(bg)),
        Span::styled(format!(" {}%", percent), Style::default()),
    ])
}

/// Create accessible menu item with keyboard shortcut
pub fn render_menu_item<'a>(
    label: &str,
    shortcut: Option<&str>,
    selected: bool,
    enabled: bool,
    palette: &AccessiblePalette,
) -> Line<'a> {
    let config = config();
    let (enhanced_focus, show_shortcuts) = config
        .read()
        .map(|c| (c.enhanced_focus, c.show_shortcuts))
        .unwrap_or((true, true));

    let fg = if enabled {
        palette.get("foreground").unwrap_or(Color::White)
    } else {
        palette.get("muted").unwrap_or(Color::Gray)
    };

    let focus_style = if selected {
        FocusStyle::Primary
    } else {
        FocusStyle::None
    };

    let mut spans = vec![Span::styled(
        label.to_owned(),
        Style::default().fg(fg),
    )];

    if let Some(sc) = shortcut {
        if show_shortcuts {
            let shortcut_fg = palette.get("accent").unwrap_or(Color::Yellow);
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                format!("({})", sc),
                Style::default().fg(shortcut_fg),
            ));
        }
    }

    let spans = apply_focus_indicator(spans, focus_style, enhanced_focus);
    Line::from(spans)
}

/// Announce UI state change to screen reader
pub fn announce_ui_change(context: NavigationContext, message: &str) {
    screen_reader::announce(
        screen_reader::AnnouncementPriority::Medium,
        format!("{:?}: {}", context, message),
    );
}

/// Get responsive layout for current terminal size
pub fn create_responsive_layout(width: u16, height: u16) -> ResponsiveLayout {
    let config = config();
    let (text_scale, text_spacing) = config
        .read()
        .map(|c| (c.text_scale, c.text_spacing))
        .unwrap_or((1.0, 1.0));

    ResponsiveLayout::new(width, height)
        .with_text_scale(text_scale)
        .with_text_spacing(text_spacing)
}

/// Render accessibility status indicator
pub fn render_accessibility_status<'a>(palette: &AccessiblePalette) -> Option<Line<'a>> {
    let config = config();
    let cfg = config.read().ok()?;

    let mut indicators = Vec::new();

    if cfg.high_contrast {
        indicators.push("HC");
    }

    if cfg.color_blind_mode != crate::accessibility::ColorBlindMode::None {
        indicators.push("CB");
    }

    if cfg.screen_reader {
        indicators.push("SR");
    }

    if cfg.text_scale > 1.0 {
        indicators.push("TS");
    }

    if indicators.is_empty() {
        return None;
    }

    let fg = palette.get("info").unwrap_or(Color::Cyan);

    Some(Line::from(vec![Span::styled(
        format!("[{}]", indicators.join(" ")),
        Style::default().fg(fg),
    )]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::themes::high_contrast_dark;

    #[test]
    fn test_focus_indicator_application() {
        let spans = vec![Span::raw("Test")];
        let result = apply_focus_indicator(spans, FocusStyle::Primary, true);

        // Should have prefix and suffix
        assert!(result.len() >= 3);
    }

    #[test]
    fn test_button_rendering() {
        let palette = high_contrast_dark();
        let line = render_button("Submit", true, true, &palette);

        // Should have spans
        assert!(!line.spans.is_empty());
    }

    #[test]
    fn test_progress_bar_rendering() {
        let palette = high_contrast_dark();
        let line = render_progress(5, 10, "Loading", 80, &palette);

        // Should contain percentage
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("50%"));
    }

    #[test]
    fn test_status_rendering_includes_symbol() {
        let palette = high_contrast_dark();
        let line = render_status("success", "Complete", &palette);

        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.starts_with('✓'));
    }

    #[test]
    fn test_menu_item_with_shortcut() {
        let palette = high_contrast_dark();
        let line = render_menu_item("Save", Some("Ctrl+S"), false, true, &palette);

        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("Save"));
    }
}
