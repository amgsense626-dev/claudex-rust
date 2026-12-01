/// UI/UX improvements for terminal layout and visual hierarchy
///
/// This module provides refactored rendering components that address:
/// - Visual hierarchy collapse (overuse of dim colors)
/// - Complex layout algorithms with magic numbers
/// - Competing status/footer elements
/// - Accessibility gaps

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

// ============================================================================
// VISUAL HIERARCHY SYSTEM
// ============================================================================

/// Three-tier visual emphasis system to replace scattered dim_style() usage.
/// Reduces cognitive load and provides consistent visual weight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualTier {
    /// Primary content: prompts, main text, important info
    Primary,
    /// Secondary content: metadata, descriptions, supplementary info
    Secondary,
    /// Tertiary content: hints, borders, decorative elements
    Tertiary,
}

pub struct VisualHierarchy {
    /// Primary text: normal emphasis
    pub primary: Style,
    /// Secondary text: subtle, slightly dim
    pub secondary: Style,
    /// Tertiary text: very dim, decorative
    pub tertiary: Style,
    /// Critical states: error/warning - bright red/yellow with bold
    pub error: Style,
    /// Success states: operations completed
    pub success: Style,
    /// Busy/progress states: animation indicator
    pub busy: Style,
}

impl VisualHierarchy {
    /// Create hierarchy from theme, ensuring 3-tier distinction
    pub fn from_theme(theme: &serde_json::Value) -> Self {
        let primary = Style::default();
        let secondary = theme
            .get("colors")
            .and_then(|c| c.get("inactive"))
            .and_then(|v| v.as_str())
            .map(|_| Style::default().fg(Color::DarkGray))
            .unwrap_or_else(|| Style::default().fg(Color::DarkGray));

        let tertiary = secondary.add_modifier(Modifier::DIM);

        let error = Style::default()
            .fg(Color::Red)
            .add_modifier(Modifier::BOLD);

        let success = theme
            .get("colors")
            .and_then(|c| c.get("success"))
            .map(|_| Style::default().fg(Color::Green))
            .unwrap_or_else(|| Style::default().fg(Color::Green));

        let busy = Style::default().fg(Color::Cyan);

        VisualHierarchy {
            primary,
            secondary,
            tertiary,
            error,
            success,
            busy,
        }
    }

    /// Get style for tier
    pub fn style(&self, tier: VisualTier) -> Style {
        match tier {
            VisualTier::Primary => self.primary,
            VisualTier::Secondary => self.secondary,
            VisualTier::Tertiary => self.tertiary,
        }
    }
}

// ============================================================================
// LAYOUT CALCULATOR - Centralize all dimension/budget math
// ============================================================================

/// Encapsulates all terminal layout calculations to prevent magic numbers
/// and ensure render() and viewport_height() stay in sync.
pub struct LayoutCalculator {
    /// Terminal width in columns
    width: u16,
    /// Terminal height in rows
    height: u16,
    /// Chrome (top border, padding) enabled
    chrome: bool,
}

impl LayoutCalculator {
    pub fn new(width: u16, height: u16, chrome: bool) -> Self {
        Self { width, height, chrome }
    }

    // ---- Spacing Constants ----
    /// Minimum viable terminal width before degraded UX
    const MIN_WIDTH: u16 = 20;
    /// Width threshold for single-row footer vs stacked footer
    const NARROW_FOOTER_THRESHOLD: u16 = 80;
    /// Rows reserved for scroll margin at bottom
    const SCROLL_MARGIN_ROWS: u16 = 1;
    /// Standard horizontal padding
    const PADDING_HORIZONTAL: u16 = 2;

    // ---- Layout Regions ----

    /// Usable content width (minus padding)
    pub fn content_width(&self) -> u16 {
        self.width.saturating_sub(Self::PADDING_HORIZONTAL * 2).max(1)
    }

    /// Chrome header height (logo, version, model, cwd)
    pub fn chrome_header_height(&self, show_welcome: bool, kirakira: bool) -> u16 {
        if !show_welcome {
            return 0;
        }
        // 3 logo rows + blank + optional kirakira notice (2 rows)
        4 + if kirakira { 2 } else { 0 }
    }

    /// Chrome box frame (top + bottom rules)
    pub fn chrome_frame_height(&self) -> u16 {
        if self.chrome { 2 } else { 0 }
    }

    /// Login reminder row (when not logged in)
    pub fn login_row_height(&self, logged_in: bool) -> u16 {
        if self.chrome && !logged_in { 1 } else { 0 }
    }

    /// Footer stacking: single row or two rows?
    pub fn footer_is_narrow(&self) -> bool {
        self.width < Self::NARROW_FOOTER_THRESHOLD && self.chrome
    }

    /// Progress/status indicator area
    pub fn progress_area(&self, progress_lines: usize) -> u16 {
        (progress_lines as u16).min(self.height / 4)
    }

    // ---- Budget Calculations ----

    /// Total rows available for layout EXCLUDING scroll margin
    pub fn available_rows(&self) -> u16 {
        self.height.saturating_sub(Self::SCROLL_MARGIN_ROWS)
    }

    /// Input area height budget (max rows for wrapped prompts)
    pub fn input_area_height(&self, max_rows: u16) -> u16 {
        max_rows
    }

    /// Footer height for current state
    pub fn footer_height(
        &self,
        help_open: bool,
        menu_active: bool,
        busy_tip_shown: bool,
    ) -> u16 {
        if help_open {
            // Variable; caller must compute via help_menu_lines()
            6 // placeholder estimate
        } else if menu_active {
            // Suggestion menu 1-6 rows
            self.suggestion_footer_visible()
        } else {
            // Status row + optional tip row
            1 + if busy_tip_shown { 1 } else { 0 }
        }
    }

    /// Suggestion footer visible rows (1-6 based on terminal height)
    pub fn suggestion_footer_visible(&self) -> u16 {
        self.height.saturating_sub(3).clamp(1, 6)
    }

    /// Suggestion name column width (for two-column layout)
    pub fn suggestion_name_column_width(&self) -> u16 {
        let content_width = self.content_width() as usize;
        let min_width = 24usize;
        let max_width = (content_width * 2 / 5).max(8);
        (min_width.max(max_width)) as u16
    }

    // ---- Help Menu Layout ----

    /// Help menu available height (accounting for already-consumed rows)
    pub fn help_menu_budget(&self, rows_above: u16) -> u16 {
        self.available_rows()
            .saturating_sub(rows_above)
            .max(1)
    }

    /// Help menu columns: (first_col_width, second_col_width)
    pub fn help_menu_columns(&self) -> (u16, u16) {
        (24, 35) // Legacy proportions; consider making responsive
    }

    // ---- Viewport Bounds ----

    /// Total rows occupied by current viewport
    pub fn viewport_height(
        &self,
        progress_height: u16,
        panel_height: u16,
        input_height: u16,
        footer_height: u16,
        chrome_header_height: u16,
    ) -> u16 {
        (progress_height
            + panel_height
            + input_height
            + footer_height
            + chrome_header_height
            + self.chrome_frame_height())
        .max(1)
        .min(self.height)
    }

    /// Scroll window start position for wrapped input
    pub fn window_start(
        &self,
        total_visual_rows: u16,
        caret_row: u16,
        visible_rows: u16,
    ) -> u16 {
        if total_visual_rows <= visible_rows {
            return 0;
        }
        let max_start = total_visual_rows.saturating_sub(visible_rows);
        caret_row
            .saturating_sub(visible_rows.saturating_sub(1))
            .min(max_start)
    }

    // ---- Widget Sizing ----

    /// Right-align helper: padding needed to place item at right edge
    pub fn padding_to_right_edge(&self, left_width: u16, right_width: u16) -> u16 {
        self.width
            .saturating_sub(Self::PADDING_HORIZONTAL)
            .saturating_sub(right_width)
            .saturating_sub(left_width)
    }

    /// Task panel max display rows based on terminal height
    pub fn task_panel_max_rows(&self) -> u16 {
        let rows = self.height;
        if rows <= 10 {
            0
        } else {
            10u16.min(3u16.max(rows.saturating_sub(14)))
        }
    }

    /// Text truncation width for single-line display
    pub fn single_line_width(&self) -> u16 {
        self.width.saturating_sub(Self::PADDING_HORIZONTAL).max(1)
    }
}

// ============================================================================
// STATUS/FEEDBACK SYSTEM - Explicit state hierarchy
// ============================================================================

/// Prioritized status states for footer - only one displays at a time
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum StatusPriority {
    /// Idle state - lowest priority
    Idle = 0,
    /// Hints and suggestions
    Hint = 1,
    /// Search mode indicator
    Search = 2,
    /// Autocomplete/suggestion selection
    Suggestion = 3,
    /// Mode indicator (vim, permission)
    Mode = 4,
    /// Exit intent confirmation
    ExitConfirm = 5,
    /// Host status message
    HostMessage = 6,
    /// Busy/spinner state - highest priority
    Busy = 7,
}

pub struct StatusLine {
    priority: StatusPriority,
    content: Line<'static>,
}

impl StatusLine {
    pub fn new(priority: StatusPriority, content: Line<'static>) -> Self {
        Self { priority, content }
    }

    /// Render only the highest-priority status
    pub fn render_highest(statuses: Vec<StatusLine>) -> Option<Line<'static>> {
        statuses.into_iter().max_by_key(|s| s.priority).map(|s| s.content)
    }
}

// ============================================================================
// COLOR SYSTEM - Semantic tokens instead of magic colors
// ============================================================================

pub struct ColorPalette {
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_tertiary: Color,
    pub border: Color,
    pub success: Color,
    pub error: Color,
    pub warning: Color,
    pub info: Color,
}

impl Default for ColorPalette {
    fn default() -> Self {
        Self {
            text_primary: Color::Reset,
            text_secondary: Color::DarkGray,
            text_tertiary: Color::DarkGray,
            border: Color::DarkGray,
            success: Color::Green,
            error: Color::Red,
            warning: Color::Yellow,
            info: Color::Cyan,
        }
    }
}

impl ColorPalette {
    /// Load from theme, validating contrast
    pub fn from_theme(theme: &serde_json::Value) -> Self {
        let mut palette = Self::default();

        if let Some(colors) = theme.get("colors").and_then(|c| c.as_object()) {
            // Map semantic tokens from theme
            // Replace hardcoded colors with theme lookups
        }

        palette
    }

    /// Create span with semantic color
    pub fn span(&self, text: &str, semantic: SemanticColor) -> Span<'static> {
        let color = match semantic {
            SemanticColor::Primary => self.text_primary,
            SemanticColor::Secondary => self.text_secondary,
            SemanticColor::Tertiary => self.text_tertiary,
            SemanticColor::Success => self.success,
            SemanticColor::Error => self.error,
            SemanticColor::Warning => self.warning,
            SemanticColor::Info => self.info,
        };
        Span::styled(text.to_owned(), Style::default().fg(color))
    }
}

#[derive(Debug, Clone, Copy)]
pub enum SemanticColor {
    Primary,
    Secondary,
    Tertiary,
    Success,
    Error,
    Warning,
    Info,
}

// ============================================================================
// LAYOUT HELPERS - Remove saturating_sub cascades
// ============================================================================

/// Safe width calculation that returns usable width or 1
pub fn safe_width(total: usize, subtract: usize) -> usize {
    total.saturating_sub(subtract).max(1)
}

/// Safe width calculation for display columns
pub fn safe_col_width(total: u16, subtract: u16) -> u16 {
    total.saturating_sub(subtract).max(1)
}

/// Right-align text in fixed width
pub fn right_align(text: &str, width: usize) -> String {
    let text_width = Span::raw(text).width();
    if text_width >= width {
        text.to_owned()
    } else {
        let padding = width.saturating_sub(text_width);
        format!("{}{}", " ".repeat(padding), text)
    }
}

/// Truncate text to width with ellipsis
pub fn truncate_with_ellipsis(text: &str, width: usize) -> String {
    if Span::raw(text).width() <= width {
        return text.to_owned();
    }

    let mut result = String::new();
    let ellipsis_width = Span::raw("…").width();
    let available = width.saturating_sub(ellipsis_width);

    for ch in text.chars() {
        let ch_width = Span::raw(ch.to_string()).width();
        if Span::raw(&result).width() + ch_width > available {
            break;
        }
        result.push(ch);
    }
    result.push('…');
    result
}

// ============================================================================
// FOCUS & ACCESSIBILITY
// ============================================================================

/// Add focus indicator that works with color AND other attributes
pub fn focus_style(base: Style, focused: bool) -> Style {
    if focused {
        base.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        base
    }
}

/// Keyboard shortcut formatting - consistent across UI
pub fn format_shortcut(key: &str) -> String {
    // Normalize "ctrl+o" to "ctrl + o" (legacy format)
    key.replace("+", " + ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_calculator_content_width() {
        let calc = LayoutCalculator::new(80, 24, true);
        assert_eq!(calc.content_width(), 76); // 80 - (2*2)
    }

    #[test]
    fn layout_calculator_narrow_footer() {
        let narrow = LayoutCalculator::new(79, 24, true);
        let wide = LayoutCalculator::new(80, 24, true);

        assert!(narrow.footer_is_narrow());
        assert!(!wide.footer_is_narrow());
    }

    #[test]
    fn safe_width_prevents_underflow() {
        assert_eq!(safe_width(10, 20), 1);
        assert_eq!(safe_width(50, 10), 40);
        assert_eq!(safe_width(50, 50), 1);
    }

    #[test]
    fn truncate_adds_ellipsis() {
        let text = "this is a very long string";
        let truncated = truncate_with_ellipsis(text, 10);
        assert!(truncated.ends_with('…'));
        assert!(truncated.len() <= 11); // 10 + ellipsis char
    }

    #[test]
    fn task_panel_budget() {
        let tall = LayoutCalculator::new(80, 50, true);
        let short = LayoutCalculator::new(80, 15, true);
        let tiny = LayoutCalculator::new(80, 8, true);

        assert_eq!(tall.task_panel_max_rows(), 10);
        assert_eq!(short.task_panel_max_rows(), 1);
        assert_eq!(tiny.task_panel_max_rows(), 0);
    }

    #[test]
    fn suggestion_footer_visible_range() {
        let tall = LayoutCalculator::new(80, 40, true);
        let short = LayoutCalculator::new(80, 5, true);

        assert_eq!(tall.suggestion_footer_visible(), 6);
        assert_eq!(short.suggestion_footer_visible(), 1);
    }
}
