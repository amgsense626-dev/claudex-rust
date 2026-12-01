//! Responsive layout optimization for WCAG 2.1 compliance
//!
//! Provides adaptive layouts that respond to terminal size and user preferences
//! Supporting WCAG 2.1 reflow (1.4.10) and text spacing (1.4.12)

use ratatui::layout::{Constraint, Direction, Layout, Rect};

/// Responsive breakpoints (terminal width in columns)
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Breakpoint {
    /// Very narrow (<60 cols) - mobile-like
    XSmall,
    /// Narrow (60-79 cols)
    Small,
    /// Medium (80-119 cols) - standard terminal
    Medium,
    /// Wide (120-159 cols)
    Large,
    /// Very wide (160+ cols)
    XLarge,
}

impl Breakpoint {
    /// Determine breakpoint from terminal width
    pub fn from_width(width: u16) -> Self {
        match width {
            0..=59 => Self::XSmall,
            60..=79 => Self::Small,
            80..=119 => Self::Medium,
            120..=159 => Self::Large,
            _ => Self::XLarge,
        }
    }

    /// Get recommended input height (rows) for this breakpoint
    pub fn input_height(&self) -> u16 {
        match self {
            Self::XSmall => 3,  // Minimal
            Self::Small => 5,   // Compact
            Self::Medium => 8,  // Standard
            Self::Large => 10,  // Comfortable
            Self::XLarge => 12, // Spacious
        }
    }

    /// Get help menu column count for this breakpoint
    pub fn help_columns(&self) -> usize {
        match self {
            Self::XSmall => 1,
            Self::Small => 1,
            Self::Medium => 2,
            Self::Large => 3,
            Self::XLarge => 3,
        }
    }

    /// Get suggestion menu max height for this breakpoint
    pub fn suggestion_max_height(&self) -> u16 {
        match self {
            Self::XSmall => 3,
            Self::Small => 4,
            Self::Medium => 6,
            Self::Large => 8,
            Self::XLarge => 10,
        }
    }

    /// Whether to show chrome header at this breakpoint
    pub fn show_chrome(&self) -> bool {
        matches!(self, Self::Medium | Self::Large | Self::XLarge)
    }

    /// Whether to show full shortcuts in footer
    pub fn show_full_shortcuts(&self) -> bool {
        matches!(self, Self::Large | Self::XLarge)
    }
}

/// Adaptive layout calculator
#[derive(Clone, Debug)]
pub struct ResponsiveLayout {
    /// Terminal dimensions
    width: u16,
    height: u16,
    /// Current breakpoint
    breakpoint: Breakpoint,
    /// Text scaling factor
    text_scale: f32,
    /// Text spacing factor (line height)
    text_spacing: f32,
}

impl ResponsiveLayout {
    /// Create new responsive layout calculator
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            breakpoint: Breakpoint::from_width(width),
            text_scale: 1.0,
            text_spacing: 1.0,
        }
    }

    /// Set text scaling factor (1.0 = normal, 1.5 = 150%, 2.0 = 200%)
    pub fn with_text_scale(mut self, scale: f32) -> Self {
        self.text_scale = scale.clamp(1.0, 2.0);
        self
    }

    /// Set text spacing factor (line height multiplier)
    pub fn with_text_spacing(mut self, spacing: f32) -> Self {
        self.text_spacing = spacing.clamp(1.0, 2.0);
        self
    }

    /// Get current breakpoint
    pub fn breakpoint(&self) -> Breakpoint {
        self.breakpoint
    }

    /// Calculate adaptive input area height
    pub fn input_height(&self) -> u16 {
        let base = self.breakpoint.input_height();
        let scaled = (f32::from(base) * self.text_spacing) as u16;
        scaled.clamp(3, self.height / 2)
    }

    /// Calculate chrome header height
    pub fn chrome_height(&self) -> u16 {
        if !self.breakpoint.show_chrome() {
            return 0;
        }
        let base = 3u16; // Logo + model info + divider
        (f32::from(base) * self.text_spacing) as u16
    }

    /// Calculate footer height
    pub fn footer_height(&self) -> u16 {
        let base = if self.width < 80 { 2 } else { 1 };
        (f32::from(base) * self.text_spacing) as u16
    }

    /// Calculate maximum content height (excluding chrome and footer)
    pub fn content_height(&self) -> u16 {
        self.height
            .saturating_sub(self.chrome_height())
            .saturating_sub(self.footer_height())
            .max(1)
    }

    /// Calculate adaptive column layout
    pub fn split_columns(&self, area: Rect, ratios: &[u16]) -> Vec<Rect> {
        // For narrow terminals, force single column
        if self.breakpoint <= Breakpoint::Small {
            return vec![area];
        }

        let constraints: Vec<Constraint> = ratios
            .iter()
            .map(|&r| Constraint::Ratio(r as u32, ratios.iter().sum::<u16>() as u32))
            .collect();

        Layout::default()
            .direction(Direction::Horizontal)
            .constraints(constraints)
            .split(area)
            .to_vec()
    }

    /// Calculate adaptive row layout
    pub fn split_rows(&self, area: Rect, heights: &[RowHeight]) -> Vec<Rect> {
        let constraints: Vec<Constraint> = heights
            .iter()
            .map(|h| match h {
                RowHeight::Fixed(n) => {
                    let scaled = (f32::from(*n) * self.text_spacing) as u16;
                    Constraint::Length(scaled)
                }
                RowHeight::Min(n) => {
                    let scaled = (f32::from(*n) * self.text_spacing) as u16;
                    Constraint::Min(scaled)
                }
                RowHeight::Percentage(p) => Constraint::Percentage(*p),
                RowHeight::Ratio(n, d) => Constraint::Ratio(*n as u32, *d as u32),
                RowHeight::Fill => Constraint::Min(0),
            })
            .collect();

        Layout::default()
            .direction(Direction::Vertical)
            .constraints(constraints)
            .split(area)
            .to_vec()
    }

    /// Calculate margins with text spacing applied
    pub fn margin(&self) -> u16 {
        let base = match self.breakpoint {
            Breakpoint::XSmall => 0,
            Breakpoint::Small => 1,
            _ => 2,
        };
        (f32::from(base) * self.text_spacing) as u16
    }

    /// Calculate padding with text spacing applied
    pub fn padding(&self) -> u16 {
        let base = 1u16;
        (f32::from(base) * self.text_spacing) as u16
    }

    /// Whether to stack elements vertically (narrow terminal)
    pub fn should_stack(&self) -> bool {
        self.breakpoint <= Breakpoint::Small
    }

    /// Get column width for multi-column layout
    pub fn column_width(&self, column_count: usize) -> u16 {
        if column_count == 0 {
            return self.width;
        }
        let spacing = self.padding() * (column_count.saturating_sub(1) as u16);
        (self.width.saturating_sub(spacing) / column_count as u16).max(20)
    }
}

/// Row height specification
#[derive(Clone, Copy, Debug)]
pub enum RowHeight {
    /// Fixed height in rows
    Fixed(u16),
    /// Minimum height in rows
    Min(u16),
    /// Percentage of available space
    Percentage(u16),
    /// Ratio (numerator, denominator)
    Ratio(u16, u16),
    /// Fill remaining space
    Fill,
}

/// Create responsive layout regions for main UI
pub fn create_main_layout(layout: &ResponsiveLayout) -> MainLayoutRegions {
    let total = Rect {
        x: 0,
        y: 0,
        width: layout.width,
        height: layout.height,
    };

    let chrome_h = layout.chrome_height();
    let footer_h = layout.footer_height();
    let input_h = layout.input_height();

    let regions = layout.split_rows(
        total,
        &[
            RowHeight::Fixed(chrome_h),     // Chrome header
            RowHeight::Fill,                // Content area
            RowHeight::Fixed(input_h),      // Input area
            RowHeight::Fixed(footer_h),     // Footer
        ],
    );

    MainLayoutRegions {
        chrome: if chrome_h > 0 { Some(regions[0]) } else { None },
        content: regions[1],
        input: regions[2],
        footer: regions[3],
    }
}

/// Main layout regions
#[derive(Clone, Copy, Debug)]
pub struct MainLayoutRegions {
    /// Chrome header (logo, model info) - optional
    pub chrome: Option<Rect>,
    /// Main content area (transcript, dialogs, etc.)
    pub content: Rect,
    /// Input area
    pub input: Rect,
    /// Footer (status, shortcuts)
    pub footer: Rect,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_breakpoint_detection() {
        assert_eq!(Breakpoint::from_width(50), Breakpoint::XSmall);
        assert_eq!(Breakpoint::from_width(70), Breakpoint::Small);
        assert_eq!(Breakpoint::from_width(100), Breakpoint::Medium);
        assert_eq!(Breakpoint::from_width(140), Breakpoint::Large);
        assert_eq!(Breakpoint::from_width(200), Breakpoint::XLarge);
    }

    #[test]
    fn test_adaptive_input_height() {
        let layout = ResponsiveLayout::new(80, 24);
        assert_eq!(layout.input_height(), 8); // Medium breakpoint

        let narrow = ResponsiveLayout::new(50, 24);
        assert_eq!(narrow.input_height(), 3); // XSmall breakpoint
    }

    #[test]
    fn test_text_spacing_scales_height() {
        let normal = ResponsiveLayout::new(80, 24);
        let spaced = ResponsiveLayout::new(80, 24).with_text_spacing(1.5);

        assert!(spaced.input_height() > normal.input_height());
    }

    #[test]
    fn test_narrow_terminal_stacking() {
        let narrow = ResponsiveLayout::new(50, 24);
        assert!(narrow.should_stack());

        let wide = ResponsiveLayout::new(120, 24);
        assert!(!wide.should_stack());
    }

    #[test]
    fn test_chrome_visibility() {
        let narrow = ResponsiveLayout::new(70, 24);
        assert_eq!(narrow.chrome_height(), 0);

        let normal = ResponsiveLayout::new(80, 24);
        assert!(normal.chrome_height() > 0);
    }

    #[test]
    fn test_main_layout_regions() {
        let layout = ResponsiveLayout::new(80, 24);
        let regions = create_main_layout(&layout);

        // Should have all regions
        assert!(regions.chrome.is_some());
        assert!(regions.content.height > 0);
        assert!(regions.input.height > 0);
        assert!(regions.footer.height > 0);

        // Heights should sum to total
        let total_height = regions.chrome.unwrap().height
            + regions.content.height
            + regions.input.height
            + regions.footer.height;
        assert_eq!(total_height, 24);
    }

    #[test]
    fn test_column_width_calculation() {
        let layout = ResponsiveLayout::new(120, 24);

        let width_2col = layout.column_width(2);
        let width_3col = layout.column_width(3);

        assert!(width_2col > width_3col);
        assert!(width_2col >= 20); // Minimum width
    }
}
