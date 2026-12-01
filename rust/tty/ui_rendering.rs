/// Modular rendering functions for TUI
///
/// This module demonstrates how to break down the monolithic render() function
/// into smaller, testable components that use LayoutCalculator and VisualHierarchy.

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::ui_improvements::{
    LayoutCalculator, VisualHierarchy, VisualTier, StatusLine, StatusPriority,
    ColorPalette, SemanticColor, focus_style, truncate_with_ellipsis, safe_col_width,
};

/// Rendered output with caret position
#[derive(Clone, Debug)]
pub struct Rendered {
    pub buffer: Buffer,
    pub caret: Option<(u16, u16)>,
}

/// Viewport region with layout information
pub struct ViewportRegion {
    pub lines: Vec<Line<'static>>,
    pub height: u16,
    pub caret: Option<(u16, u16)>,
}

impl ViewportRegion {
    pub fn new(lines: Vec<Line<'static>>, caret: Option<(u16, u16)>) -> Self {
        let height = lines.len() as u16;
        Self {
            lines,
            height,
            caret,
        }
    }

    pub fn empty() -> Self {
        Self {
            lines: Vec::new(),
            height: 0,
            caret: None,
        }
    }
}

// ============================================================================
// RENDERING SECTION 1: CHROME HEADER
// ============================================================================

/// Render chrome header (logo, version, model info)
pub fn render_chrome_header(
    version: &str,
    model: &str,
    cwd: &str,
    visual: &VisualHierarchy,
    calc: &LayoutCalculator,
    show_welcome: bool,
    kirakira_shown: bool,
) -> ViewportRegion {
    if !show_welcome {
        return ViewportRegion::empty();
    }

    let mut lines = Vec::new();

    // Logo line
    lines.push(Line::from(vec![
        Span::styled(
            "claudex".to_owned(),
            visual.style(VisualTier::Primary).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            format!("v{}", version),
            visual.style(VisualTier::Secondary),
        ),
    ]));

    // Model line
    if !model.is_empty() {
        let model_display = truncate_with_ellipsis(model, calc.content_width() as usize - 2);
        lines.push(Line::from(Span::styled(
            format!("  {}", model_display),
            visual.style(VisualTier::Secondary),
        )));
    }

    // CWD line
    if !cwd.is_empty() {
        let cwd_display = truncate_with_ellipsis(cwd, calc.content_width() as usize - 2);
        lines.push(Line::from(Span::styled(
            format!("  {}", cwd_display),
            visual.style(VisualTier::Tertiary),
        )));
    }

    // Blank line
    lines.push(Line::default());

    // Kirakira notice if shown
    if kirakira_shown {
        lines.push(Line::from(Span::styled(
            "⚡ Kirakira enabled".to_owned(),
            visual.success.add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::default());
    }

    ViewportRegion::new(lines, None)
}

// ============================================================================
// RENDERING SECTION 2: PROGRESS INDICATOR
// ============================================================================

/// Render progress/status rows
pub fn render_progress(
    progress_lines: &[String],
    visual: &VisualHierarchy,
    calc: &LayoutCalculator,
) -> ViewportRegion {
    let max_rows = calc.progress_max_rows() as usize;
    let display_lines = progress_lines.iter().take(max_rows).collect::<Vec<_>>();

    if display_lines.is_empty() {
        return ViewportRegion::empty();
    }

    let mut lines = Vec::new();

    for text in display_lines {
        lines.push(Line::from(Span::styled(
            format!("  {}", text),
            visual.style(VisualTier::Secondary),
        )));
    }

    ViewportRegion::new(lines, None)
}

// ============================================================================
// RENDERING SECTION 3: STATUS BAR (NEW)
// ============================================================================

/// Render dedicated status bar for critical information
pub fn render_status_bar(
    logged_in: bool,
    mode: Option<&str>,
    busy: bool,
    busy_message: Option<&str>,
    visual: &VisualHierarchy,
    palette: &ColorPalette,
    calc: &LayoutCalculator,
) -> ViewportRegion {
    let mut statuses = Vec::new();

    // Busy state - highest priority
    if busy {
        let msg = busy_message.unwrap_or("Processing…");
        statuses.push(StatusLine::new(
            StatusPriority::Busy,
            Line::from(vec![
                Span::styled(
                    "◆ ".to_owned(),
                    visual.busy.add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    msg.to_owned(),
                    visual.style(VisualTier::Secondary),
                ),
            ]),
        ));
    }

    // Mode indicator
    if let Some(mode_str) = mode {
        statuses.push(StatusLine::new(
            StatusPriority::Mode,
            Line::from(Span::styled(
                format!("[{}]", mode_str),
                visual.busy,
            )),
        ));
    }

    // Login warning
    if !logged_in {
        statuses.push(StatusLine::new(
            StatusPriority::HostMessage,
            Line::from(Span::styled(
                "⚠ Not logged in".to_owned(),
                visual.error.add_modifier(Modifier::BOLD),
            )),
        ));
    }

    if let Some(status) = StatusLine::render_highest(statuses) {
        ViewportRegion::new(vec![status], None)
    } else {
        ViewportRegion::empty()
    }
}

// ============================================================================
// RENDERING SECTION 4: FOOTER
// ============================================================================

/// Render footer row (shortcuts, model, effort)
pub fn render_footer(
    model: &str,
    effort: &str,
    shortcut_hint: &str,
    visual: &VisualHierarchy,
    palette: &ColorPalette,
    calc: &LayoutCalculator,
) -> ViewportRegion {
    let mut spans = Vec::new();

    // Model name (abbreviated)
    let model_short = if model.len() > 15 {
        format!("{}…", &model[..12])
    } else {
        model.to_owned()
    };

    spans.push(Span::styled(
        format!("{} · ", model_short),
        visual.style(VisualTier::Secondary),
    ));

    // Effort
    let effort_short = match effort {
        "low" => "low",
        "medium" => "med",
        "high" => "high",
        "max" | "maximum" => "max",
        other => &other[..other.len().min(3)],
    };

    spans.push(Span::styled(
        format!("{} · ", effort_short),
        visual.style(VisualTier::Secondary),
    ));

    // Shortcuts hint
    spans.push(Span::styled(
        format!("[{}]", shortcut_hint),
        visual.style(VisualTier::Tertiary),
    ));

    ViewportRegion::new(vec![Line::from(spans)], None)
}

// ============================================================================
// RENDERING SECTION 5: HELP MENU (RESPONSIVE)
// ============================================================================

/// Render help menu with responsive columns
pub fn render_help_menu(
    shortcuts: &[(&str, &str, &str)], // (shortcut, description, group)
    visual: &VisualHierarchy,
    calc: &LayoutCalculator,
    rows_above: u16,
) -> ViewportRegion {
    let budget = calc.help_menu_budget(rows_above);
    if budget == 0 {
        return ViewportRegion::empty();
    }

    let (col1_width, col2_width, col3_width) = calc.help_menu_columns();
    let mut lines = Vec::new();

    // Header
    lines.push(Line::from(Span::styled(
        "Shortcuts · Esc to close".to_owned(),
        visual.primary.add_modifier(Modifier::BOLD),
    )));

    // Shortcuts
    for (shortcut, desc, _group) in shortcuts.iter().take(budget as usize - 1) {
        let shortcut_display = format!("{:<width$}", shortcut, width = col1_width as usize);
        let desc_display = truncate_with_ellipsis(desc, col2_width as usize - 2);

        let mut spans = vec![
            Span::styled(
                format!("  {}", shortcut_display),
                visual.style(VisualTier::Primary),
            ),
            Span::raw("  "),
            Span::styled(
                desc_display,
                visual.style(VisualTier::Secondary),
            ),
        ];

        lines.push(Line::from(spans));
    }

    ViewportRegion::new(lines, None)
}

// ============================================================================
// RENDERING SECTION 6: SUGGESTION MENU
// ============================================================================

/// Suggestion item representation
pub struct SuggestionItem {
    pub name: String,
    pub description: String,
    pub selected: bool,
}

/// Render suggestion/autocomplete menu
pub fn render_suggestion_menu(
    suggestions: &[SuggestionItem],
    visual: &VisualHierarchy,
    calc: &LayoutCalculator,
) -> ViewportRegion {
    let max_rows = calc.suggestion_menu_max_rows() as usize;
    let display_items = suggestions.iter().take(max_rows);

    if suggestions.is_empty() {
        return ViewportRegion::empty();
    }

    let name_col_width = calc.suggestion_name_column_width(32);
    let desc_width = calc
        .content_width()
        .saturating_sub(name_col_width)
        .saturating_sub(4) as usize;

    let mut lines = Vec::new();

    for (index, item) in display_items.enumerate() {
        let marker = if item.selected { "▸ " } else { "  " };
        let name_text = format!("{}{:<width$}", marker, item.name, width = name_col_width as usize - 2);

        let name_style = if item.selected {
            focus_style(visual.busy, true)
        } else {
            visual.primary
        };

        let desc_style = if item.selected {
            visual.style(VisualTier::Secondary).add_modifier(Modifier::UNDERLINED)
        } else {
            visual.style(VisualTier::Secondary)
        };

        let desc_display = truncate_with_ellipsis(&item.description, desc_width);

        lines.push(Line::from(vec![
            Span::styled(name_text, name_style),
            Span::styled(desc_display, desc_style),
        ]));
    }

    ViewportRegion::new(lines, None)
}

// ============================================================================
// COMPOSITION: Merge regions into final viewport
// ============================================================================

/// Compose multiple viewport regions into final rendered output
pub fn compose_viewport(
    regions: Vec<ViewportRegion>,
    total_width: u16,
    total_height: u16,
) -> Rendered {
    let mut all_lines: Vec<Line> = Vec::new();
    let mut caret = None;

    for region in regions {
        all_lines.extend(region.lines);
        if let Some(c) = region.caret {
            caret = Some(c);
        }
    }

    // Pad to total height
    while all_lines.len() < total_height as usize {
        all_lines.push(Line::default());
    }

    // Truncate if exceeded
    all_lines.truncate(total_height as usize);

    // Render to buffer
    let area = Rect::new(0, 0, total_width, total_height);
    let mut buffer = Buffer::empty(area);
    Paragraph::new(all_lines).render(area, &mut buffer);

    Rendered { buffer, caret }
}

// ============================================================================
// INTEGRATED RENDER FUNCTION
// ============================================================================

/// New modular render function demonstrating integration
pub fn render_refactored(
    state: &RenderState,
    visual: &VisualHierarchy,
    palette: &ColorPalette,
    calc: &LayoutCalculator,
) -> Rendered {
    let mut regions = Vec::new();

    // 1. Chrome header
    let chrome_header = render_chrome_header(
        &state.version,
        &state.model,
        &state.cwd,
        visual,
        calc,
        state.show_welcome,
        state.kirakira_shown,
    );
    regions.push(chrome_header);

    // 2. Progress
    let progress = render_progress(&state.progress_lines, visual, calc);
    regions.push(progress);

    // 3. Status bar (NEW)
    let status = render_status_bar(
        state.logged_in,
        state.mode.as_deref(),
        state.busy,
        state.busy_message.as_deref(),
        visual,
        palette,
        calc,
    );
    if status.height > 0 {
        regions.push(status);
    }

    // 4. Main content (input/output)
    // TODO: render_input_section, render_panel_section, etc.

    // 5. Footer
    let footer = render_footer(&state.model, &state.effort, "?", visual, palette, calc);
    regions.push(footer);

    // Compose into final viewport
    compose_viewport(regions, calc.width(), calc.height())
}

// ============================================================================
// MOCK TYPES (for demonstration)
// ============================================================================

pub struct RenderState {
    pub version: String,
    pub model: String,
    pub cwd: String,
    pub effort: String,
    pub show_welcome: bool,
    pub kirakira_shown: bool,
    pub logged_in: bool,
    pub mode: Option<String>,
    pub busy: bool,
    pub busy_message: Option<String>,
    pub progress_lines: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compose_viewport_respects_height() {
        let region1 = ViewportRegion::new(
            vec![Line::from("Line 1"), Line::from("Line 2")],
            None,
        );
        let region2 = ViewportRegion::new(vec![Line::from("Line 3")], None);

        let rendered = compose_viewport(vec![region1, region2], 80, 24);

        // Should have 24 rows total
        assert_eq!(rendered.buffer.area.height, 24);
    }

    #[test]
    fn test_footer_abbreviates_long_model() {
        let calc = LayoutCalculator::new(80, 24, true);
        let visual = VisualHierarchy::from_theme(&serde_json::json!({}));
        let palette = ColorPalette::default();

        let region = render_footer(
            "this-is-a-very-long-model-name-that-should-be-abbreviated",
            "high",
            "?",
            &visual,
            &palette,
            &calc,
        );

        // Should have rendered something
        assert_eq!(region.height, 1);
        assert!(!region.lines.is_empty());
    }

    #[test]
    fn test_help_menu_responsive() {
        let narrow_calc = LayoutCalculator::new(60, 24, true);
        let wide_calc = LayoutCalculator::new(120, 24, true);

        let visual = VisualHierarchy::from_theme(&serde_json::json!({}));
        let shortcuts = vec![("Ctrl+C", "Exit", "misc")];

        let narrow_menu = render_help_menu(&shortcuts, &visual, &narrow_calc, 10);
        let wide_menu = render_help_menu(&shortcuts, &visual, &wide_calc, 10);

        // Both should render
        assert!(narrow_menu.height > 0);
        assert!(wide_menu.height > 0);
    }
}
