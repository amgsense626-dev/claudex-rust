/// Layout calculation and viewport composition for TUI
///
/// This module centralizes all terminal layout math, eliminating magic numbers
/// and ensuring render() and viewport_height() stay synchronized.

use ratatui::layout::Rect;

/// Centralized layout calculator - all terminal dimension math in one place
pub struct LayoutCalculator {
    width: u16,
    height: u16,
    chrome: bool,
}

impl LayoutCalculator {
    // ---- Spacing Constants ----
    /// Minimum viable terminal width before degraded UX
    pub const MIN_WIDTH: u16 = 20;
    /// Width threshold for single-row footer vs stacked footer
    pub const NARROW_FOOTER_THRESHOLD: u16 = 80;
    /// Rows reserved for scroll margin at bottom
    pub const SCROLL_MARGIN_ROWS: u16 = 1;
    /// Standard horizontal padding (chrome mode)
    pub const PADDING_HORIZONTAL: u16 = 2;
    /// Maximum input rows on any terminal size
    pub const MAX_INPUT_ROWS: u16 = 12;
    /// Minimum input rows on any terminal size
    pub const MIN_INPUT_ROWS: u16 = 3;

    pub fn new(width: u16, height: u16, chrome: bool) -> Self {
        Self {
            width: width.max(1),
            height: height.max(1),
            chrome,
        }
    }

    // ---- Basic Dimensions ----

    pub fn width(&self) -> u16 {
        self.width
    }

    pub fn height(&self) -> u16 {
        self.height
    }

    /// Usable content width (minus chrome padding)
    pub fn content_width(&self) -> u16 {
        if self.chrome {
            self.width
                .saturating_sub(Self::PADDING_HORIZONTAL * 2)
                .max(1)
        } else {
            self.width.max(1)
        }
    }

    /// Total rows available for layout EXCLUDING scroll margin
    pub fn available_rows(&self) -> u16 {
        self.height.saturating_sub(Self::SCROLL_MARGIN_ROWS)
    }

    // ---- Chrome Layout ----

    /// Chrome header height (logo, version, model, cwd)
    pub fn chrome_header_height(&self, show_welcome: bool, kirakira_shown: bool) -> u16 {
        if !self.chrome || !show_welcome {
            return 0;
        }
        // 3 logo rows + 1 blank + optional kirakira notice (2 rows)
        4 + if kirakira_shown { 2 } else { 0 }
    }

    /// Chrome box frame (top + bottom rules)
    pub fn chrome_frame_height(&self) -> u16 {
        if self.chrome {
            2
        } else {
            0
        }
    }

    /// Login reminder row (when not logged in)
    pub fn login_row_height(&self, logged_in: bool) -> u16 {
        if self.chrome && !logged_in {
            1
        } else {
            0
        }
    }

    // ---- Input Area ----

    /// Adaptive input area height budget based on terminal size
    /// Small terminals get 3-6 rows, large terminals get up to 12 rows
    pub fn input_area_budget(&self) -> u16 {
        let height = self.height as usize;
        // Use 40% of terminal height, clamped to reasonable range
        let budget = (height * 40 / 100).clamp(
            Self::MIN_INPUT_ROWS as usize,
            Self::MAX_INPUT_ROWS as usize,
        );
        budget as u16
    }

    // ---- Footer Layout ----

    /// Footer stacking: single row or two rows?
    pub fn footer_is_narrow(&self) -> bool {
        self.width < Self::NARROW_FOOTER_THRESHOLD && self.chrome
    }

    /// Footer height for current state
    pub fn footer_height(&self, busy_tip_shown: bool, stacked: bool) -> u16 {
        let base = if stacked { 2 } else { 1 };
        base + if busy_tip_shown { 1 } else { 0 }
    }

    // ---- Panel/Progress Areas ----

    /// Progress area max rows (prevent dominating screen)
    pub fn progress_max_rows(&self) -> u16 {
        self.height / 4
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

    // ---- Suggestion Menu ----

    /// Suggestion footer visible rows (1-6 based on terminal height)
    pub fn suggestion_menu_max_rows(&self) -> u16 {
        self.height.saturating_sub(3).clamp(1, 6)
    }

    /// Suggestion name column width (for two-column layout)
    pub fn suggestion_name_column_width(&self, max_name_width: u16) -> u16 {
        let content_width = self.content_width() as usize;
        let min_width = 24usize;
        let max_responsive = (content_width * 2 / 5).max(8);
        min_width.max(max_responsive.min(max_name_width as usize)) as u16
    }

    // ---- Help Menu ----

    /// Help menu available height (accounting for already-consumed rows)
    pub fn help_menu_budget(&self, rows_above: u16) -> u16 {
        self.available_rows()
            .saturating_sub(rows_above)
            .max(1)
    }

    /// Help menu columns: (first_col_width, second_col_width)
    /// Responsive based on terminal width
    pub fn help_menu_columns(&self) -> (u16, u16, u16) {
        let content_width = self.content_width() as usize;

        if content_width < 60 {
            // Narrow: single column only
            ((content_width - 2) as u16, 0, 0)
        } else if content_width < 90 {
            // Medium: two columns
            let col1 = (content_width - 2) / 2;
            let col2 = content_width - 2 - col1;
            (col1 as u16, col2 as u16, 0)
        } else {
            // Wide: three columns (legacy layout)
            let col3 = content_width.saturating_sub(24 + 35 + 2);
            (24, 35, col3 as u16)
        }
    }

    // ---- Viewport Bounds ----

    /// Total rows occupied by current viewport
    pub fn viewport_height(
        &self,
        progress_height: u16,
        panel_height: u16,
        input_height: u16,
        footer_height: u16,
        ghost_rows: u16,
        chrome_header_height: u16,
    ) -> u16 {
        (progress_height
            + panel_height
            + input_height
            + footer_height
            + ghost_rows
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

    // ---- Transcript Mode ----

    /// Transcript frame height (full terminal minus scroll margin)
    pub fn transcript_frame_height(&self) -> u16 {
        self.height.saturating_sub(Self::SCROLL_MARGIN_ROWS).max(1)
    }

    /// Transcript body rows (frame minus header/footer when chrome on)
    pub fn transcript_body_rows(&self) -> u16 {
        let frame = self.transcript_frame_height();
        let chrome_overhead = if self.chrome && frame > 2 { 2 } else { 0 };
        frame.saturating_sub(chrome_overhead).max(1)
    }

    /// Whether transcript has chrome (header/footer visible)
    pub fn transcript_has_chrome(&self) -> bool {
        self.chrome && self.transcript_frame_height() > 2
    }

    // ---- Utility Functions ----

    /// Right-align helper: padding needed to place item at right edge
    pub fn padding_to_right_edge(&self, left_width: u16, right_width: u16) -> u16 {
        let content = self.content_width();
        content
            .saturating_sub(right_width)
            .saturating_sub(left_width)
    }

    /// Create rect for full viewport
    pub fn viewport_rect(&self, height: u16) -> Rect {
        Rect::new(0, 0, self.width.max(1), height.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_calculator_content_width() {
        let calc = LayoutCalculator::new(80, 24, true);
        assert_eq!(calc.content_width(), 76); // 80 - (2*2) padding
    }

    #[test]
    fn layout_calculator_no_chrome() {
        let calc = LayoutCalculator::new(80, 24, false);
        assert_eq!(calc.content_width(), 80); // No padding
        assert_eq!(calc.chrome_frame_height(), 0);
    }

    #[test]
    fn layout_calculator_narrow_footer() {
        let narrow = LayoutCalculator::new(79, 24, true);
        let wide = LayoutCalculator::new(80, 24, true);

        assert!(narrow.footer_is_narrow());
        assert!(!wide.footer_is_narrow());
    }

    #[test]
    fn input_budget_adaptive() {
        let tiny = LayoutCalculator::new(80, 10, true);
        let small = LayoutCalculator::new(80, 24, true);
        let large = LayoutCalculator::new(80, 60, true);

        assert_eq!(tiny.input_area_budget(), 3); // 10*40%=4, clamped to 3 min
        assert_eq!(small.input_area_budget(), 9); // 24*40%=9.6
        assert_eq!(large.input_area_budget(), 12); // 60*40%=24, clamped to 12 max
    }

    #[test]
    fn task_panel_budget() {
        let tall = LayoutCalculator::new(80, 50, true);
        let short = LayoutCalculator::new(80, 15, true);
        let tiny = LayoutCalculator::new(80, 8, true);

        assert_eq!(tall.task_panel_max_rows(), 10);
        assert!(short.task_panel_max_rows() > 0 && short.task_panel_max_rows() <= 3);
        assert_eq!(tiny.task_panel_max_rows(), 0);
    }

    #[test]
    fn suggestion_menu_range() {
        let tall = LayoutCalculator::new(80, 40, true);
        let short = LayoutCalculator::new(80, 5, true);

        assert_eq!(tall.suggestion_menu_max_rows(), 6);
        assert_eq!(short.suggestion_menu_max_rows(), 1);
    }

    #[test]
    fn help_menu_responsive_columns() {
        let narrow = LayoutCalculator::new(50, 24, true);
        let medium = LayoutCalculator::new(85, 24, true);
        let wide = LayoutCalculator::new(120, 24, true);

        let (c1, c2, c3) = narrow.help_menu_columns();
        assert!(c2 == 0 && c3 == 0, "Narrow should be single column");

        let (c1, c2, c3) = medium.help_menu_columns();
        assert!(c2 > 0 && c3 == 0, "Medium should be two columns");

        let (c1, c2, c3) = wide.help_menu_columns();
        assert_eq!((c1, c2), (24, 35), "Wide should use legacy three-column layout");
        assert!(c3 > 0);
    }

    #[test]
    fn viewport_height_calculation() {
        let calc = LayoutCalculator::new(80, 24, true);

        let height = calc.viewport_height(
            2,  // progress
            5,  // panel
            6,  // input
            1,  // footer
            0,  // ghost
            4,  // chrome header
        );

        // 2+5+6+1+0+4+2(frame)=20
        assert_eq!(height, 20);
    }

    #[test]
    fn window_start_scrolling() {
        let calc = LayoutCalculator::new(80, 24, true);

        // No scroll needed
        assert_eq!(calc.window_start(5, 2, 10), 0);

        // Scroll to show caret near bottom
        assert_eq!(calc.window_start(20, 15, 8), 8);

        // Scroll to max
        assert_eq!(calc.window_start(20, 25, 8), 12);
    }

    #[test]
    fn transcript_dimensions() {
        let calc = LayoutCalculator::new(80, 24, true);

        assert_eq!(calc.transcript_frame_height(), 23); // 24-1 scroll margin
        assert_eq!(calc.transcript_body_rows(), 21); // 23-2 chrome
        assert!(calc.transcript_has_chrome());

        let tiny = LayoutCalculator::new(80, 2, true);
        assert!(!tiny.transcript_has_chrome()); // Too small
    }
}
