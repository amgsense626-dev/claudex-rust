/// REFACTORED UI COMPONENTS - Before/After Examples
///
/// This file demonstrates how the new abstractions from ui_improvements.rs
/// fix the identified issues in ui.rs.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

// Import our new abstractions
use super::ui_improvements::{
    ColorPalette, LayoutCalculator, SemanticColor, StatusLine, StatusPriority,
    VisualHierarchy, VisualTier, focus_style, format_shortcut, safe_width,
    truncate_with_ellipsis,
};

// ============================================================================
// BEFORE/AFTER: status_line() - Fix competing states problem
// ============================================================================

/* BEFORE: Original status_line() from ui.rs:2370

   Problems:
   - 8+ different states compete for one line
   - No clear priority - first match wins
   - Hard to understand which state is showing
   - Early returns make it brittle to modify

fn status_line(state: &InteractiveState) -> Line<'static> {
    if let Some(search) = &state.search {
        return Line::from(...); // Search
    }
    if let Some(status) = &state.status {
        return Line::from(...); // Host message
    }
    if let Some(index) = state.selected_suggestion {
        return Line::from(...); // Suggestion
    }
    if let Some(text) = suggestion_footer_text(state) {
        return Line::from(...); // Suggestion list
    }
    if state.busy {
        return Line::from(...); // Busy
    }
    if let Some(key) = state.exit.key_name {
        return Line::from(...); // Exit confirm
    }
    if let Some(stashed) = &state.stash {
        return Line::from(...); // Stash hint
    }
    // ... more branches
    Line::from("? for shortcuts") // Idle
}
*/

// AFTER: Explicit priority system

pub fn status_line_refactored(
    state: &InteractiveState,
    visual: &VisualHierarchy,
    palette: &ColorPalette,
) -> Line<'static> {
    let mut statuses = Vec::new();

    // Build all possible statuses with explicit priorities
    if state.busy {
        statuses.push(StatusLine::new(
            StatusPriority::Busy,
            render_busy_status(state, visual),
        ));
    }

    if let Some(status) = &state.status {
        statuses.push(StatusLine::new(
            StatusPriority::HostMessage,
            Line::from(palette.span(status, SemanticColor::Warning)),
        ));
    }

    if let Some(key) = state.exit.key_name {
        let text = format!("Press {} again to exit", format_key_name(key));
        statuses.push(StatusLine::new(
            StatusPriority::ExitConfirm,
            Line::from(palette.span(&text, SemanticColor::Warning)),
        ));
    }

    if let Some(search) = &state.search {
        statuses.push(StatusLine::new(
            StatusPriority::Search,
            render_search_status(search, palette),
        ));
    }

    if let Some(index) = state.selected_suggestion {
        if let Some(suggestion) = state.suggestions.get(index) {
            statuses.push(StatusLine::new(
                StatusPriority::Suggestion,
                render_selected_suggestion(suggestion, visual),
            ));
        }
    }

    // Mode indicators (vim, permission)
    if let Some(mode_line) = render_mode_indicator(state, palette) {
        statuses.push(StatusLine::new(StatusPriority::Mode, mode_line));
    }

    // Hints and idle state
    if !state.input.text().is_empty() {
        // Suppress hints when user is typing
        statuses.push(StatusLine::new(StatusPriority::Idle, Line::from("")));
    } else {
        let hint = render_idle_hint(state, visual);
        statuses.push(StatusLine::new(StatusPriority::Hint, hint));
    }

    // Return highest priority status
    StatusLine::render_highest(statuses).unwrap_or_else(|| Line::from(""))
}

// Helper functions with clear responsibilities

fn render_busy_status(state: &InteractiveState, visual: &VisualHierarchy) -> Line<'static> {
    let spinner_char = super::ui::spinner(state.spinner);
    let verb = &state.spinner_verb;
    let interrupt_key = format_shortcut("esc");

    let mut parts = vec![format!("{} {}… ({} to interrupt)", spinner_char, verb, interrupt_key)];

    if let Some(toggle_hint) = render_toggle_hint(state) {
        parts.push(toggle_hint);
    }

    Line::from(Span::styled(
        parts.join(" · "),
        visual.style(VisualTier::Secondary),
    ))
}

fn render_search_status(search: &SearchState, palette: &ColorPalette) -> Line<'static> {
    let label = if search.failed {
        "no matching prompt: "
    } else {
        "search prompts: "
    };

    Line::from(vec![
        palette.span(label, SemanticColor::Info),
        palette.span(&format!("{}: ", search.query), SemanticColor::Warning),
        Span::raw(search.current().unwrap_or("").to_owned()),
    ])
}

fn render_selected_suggestion(
    suggestion: &Suggestion,
    visual: &VisualHierarchy,
) -> Line<'static> {
    let name = match suggestion.kind {
        SuggestionKind::Command => format!("▸ {} ", suggestion.display_text),
        SuggestionKind::File => format!("+ {} ", suggestion.display_text),
    };

    Line::from(vec![
        Span::styled(name, visual.busy), // Use semantic color
        Span::styled(
            suggestion.description.clone(),
            visual.style(VisualTier::Secondary),
        ),
    ])
}

fn render_idle_hint(state: &InteractiveState, visual: &VisualHierarchy) -> Line<'static> {
    let mut spans = vec![Span::styled(
        "? for shortcuts".to_owned(),
        visual.style(VisualTier::Tertiary),
    )];

    if let Some(toggle_hint) = render_toggle_hint(state) {
        spans.push(Span::styled(
            format!(" · {}", toggle_hint),
            visual.style(VisualTier::Tertiary),
        ));
    }

    Line::from(spans)
}

// ============================================================================
// BEFORE/AFTER: chrome_row() - Fix complex width calculation
// ============================================================================

/* BEFORE: Original chrome_row() from ui.rs:2117

   Problems:
   - Manual padding calculation is error-prone
   - Multiple saturating_sub calls
   - Logic is duplicated for narrow footer case
   - Hard to understand what's happening

fn chrome_row(
    state: &InteractiveState,
    left: Line<'static>,
    segments: &[(String, Style)],
) -> Line<'static> {
    let content = usize::from(state.size.0);
    let right_edge = content.saturating_sub(2);
    let segment_text = segments.iter().map(|(text, _)| text.as_str()).collect::<Vec<_>>().join(" ");
    let segment_width = Span::raw(segment_text.as_str()).width();
    let used = left.width();
    let mut spans = left.spans;
    if used > content {
        return Line::from(spans);
    }
    let segments_fit = !segments.is_empty()
        && segment_width > 0
        && used + 1 <= right_edge.saturating_sub(segment_width);
    if segments_fit {
        spans.push(Span::raw(" ".repeat(right_edge - used - segment_width)));
        for (index, (text, style)) in segments.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(text.clone(), *style));
        }
        spans.push(Span::raw(" ".repeat(content - right_edge)));
    } else {
        spans.push(Span::raw(" ".repeat(content - used)));
    }
    Line::from(spans)
}
*/

// AFTER: Use LayoutCalculator

pub fn chrome_row_refactored(
    calc: &LayoutCalculator,
    left: Line<'static>,
    right_segments: &[(String, Style)],
) -> Line<'static> {
    let content_width = calc.content_width() as usize;
    let left_width = left.width();

    // Early exit if left content already overflows
    if left_width >= content_width {
        return left;
    }

    // Calculate right segment total width
    let right_text: Vec<&str> = right_segments.iter().map(|(t, _)| t.as_str()).collect();
    let right_width = if right_text.is_empty() {
        0
    } else {
        right_text.join(" ").len() // Simple width for now
    };

    let mut spans = left.spans;

    // Check if right segments fit
    if !right_segments.is_empty() && left_width + right_width + 1 <= content_width {
        // Right-align: add padding between left and right
        let padding = safe_width(content_width, left_width + right_width);
        spans.push(Span::raw(" ".repeat(padding)));

        // Add right segments with separators
        for (index, (text, style)) in right_segments.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(text.clone(), *style));
        }
    } else {
        // Right segments don't fit, fill remainder with spaces
        let padding = safe_width(content_width, left_width);
        spans.push(Span::raw(" ".repeat(padding)));
    }

    Line::from(spans)
}

// ============================================================================
// BEFORE/AFTER: Visual hierarchy in transcript
// ============================================================================

/* BEFORE: Overuse of dim_style() makes everything equally unimportant

   transcript_rows() uses dim_style() for:
   - Timestamps
   - Model names
   - Tree branches
   - Descriptions
   - Blockers
   - Footer hints
   - Quote bars

   Result: No focal point, everything looks the same
*/

// AFTER: Explicit three-tier hierarchy

pub fn transcript_entry_styled(
    entry: &TranscriptEntry,
    visual: &VisualHierarchy,
    palette: &ColorPalette,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();

    // Metadata row - tertiary (least important)
    if let Some(timestamp) = entry.timestamp {
        let time_str = format_timestamp(timestamp);
        let model_str = entry.model.as_deref().unwrap_or("");
        let metadata = format!("{}  {}", time_str, model_str);

        lines.push(Line::from(Span::styled(
            metadata,
            visual.style(VisualTier::Tertiary),
        )));
    }

    // Content marker + text
    let marker = entry.kind.marker();
    let marker_style = match entry.kind {
        TranscriptKind::Assistant => visual.primary, // PRIMARY: main content
        TranscriptKind::User => visual.primary.add_modifier(Modifier::BOLD),
        TranscriptKind::Thinking => visual.style(VisualTier::Secondary), // SECONDARY: less important
        TranscriptKind::ToolUse => visual.busy, // Use semantic color
        _ => visual.style(VisualTier::Secondary),
    };

    let body_style = match entry.kind {
        TranscriptKind::Assistant | TranscriptKind::User => visual.primary, // PRIMARY
        TranscriptKind::Thinking => visual.style(VisualTier::Secondary), // SECONDARY
        _ => visual.style(VisualTier::Secondary),
    };

    // Render entry with appropriate hierarchy
    for line in entry.text.lines() {
        lines.push(Line::from(vec![
            Span::styled(marker.to_owned(), marker_style),
            Span::styled(line.to_owned(), body_style),
        ]));
    }

    lines
}

// ============================================================================
// BEFORE/AFTER: Help menu with responsive columns
// ============================================================================

/* BEFORE: Hardcoded column widths in help_menu_lines()

   Line 2637: format!("  {first:<24}{second:<35}{third}")

   Problems:
   - Breaks at narrow widths
   - No adaptation to terminal size
   - Truncation happens too late (via truncate_to_width)
*/

// AFTER: Responsive column calculation

pub fn help_menu_lines_refactored(
    state: &InteractiveState,
    calc: &LayoutCalculator,
    visual: &VisualHierarchy,
    rows_above: u16,
) -> Vec<Line<'static>> {
    let budget = calc.help_menu_budget(rows_above);
    if budget == 0 {
        return Vec::new();
    }

    let content_width = calc.content_width() as usize;

    // Responsive column widths based on available space
    let (col1_width, col2_width, col3_width) = if content_width < 60 {
        // Narrow: single column
        (content_width - 2, 0, 0)
    } else if content_width < 90 {
        // Medium: two columns
        let col1 = (content_width - 2) / 2;
        (col1, content_width - 2 - col1, 0)
    } else {
        // Wide: three columns (legacy behavior)
        (24, 35, content_width.saturating_sub(24 + 35 + 2))
    };

    let mut lines = vec![Line::from(Span::styled(
        format!("Shortcuts · {} to close", format_shortcut("esc")),
        visual.primary.add_modifier(Modifier::BOLD),
    ))];

    // Render shortcuts adaptively
    for [first, second, third] in super::HELP_SHORTCUT_GRID {
        let formatted = if col3_width == 0 && col2_width == 0 {
            // Single column: show only first
            truncate_with_ellipsis(first, col1_width)
        } else if col3_width == 0 {
            // Two columns
            format!(
                "  {:<width1$}{}",
                truncate_with_ellipsis(first, col1_width),
                truncate_with_ellipsis(second, col2_width),
                width1 = col1_width
            )
        } else {
            // Three columns (original)
            format!(
                "  {:<24}{:<35}{}",
                truncate_with_ellipsis(first, 24),
                truncate_with_ellipsis(second, 35),
                truncate_with_ellipsis(third, col3_width)
            )
        };

        lines.push(Line::from(Span::styled(
            formatted,
            visual.style(VisualTier::Secondary),
        )));
    }

    lines.truncate(budget as usize);
    lines
}

// ============================================================================
// BEFORE/AFTER: Suggestion menu with better focus indication
// ============================================================================

/* BEFORE: Color-only selection indicator

   Line 2076: selected items get style("suggestion") color
   No other visual differentiation

   Problem: Fails WCAG color-only criterion
*/

// AFTER: Multi-attribute focus indication

pub fn suggestion_menu_item_refactored(
    suggestion: &Suggestion,
    index: usize,
    selected: bool,
    visual: &VisualHierarchy,
    calc: &LayoutCalculator,
) -> Line<'static> {
    let name_col_width = calc.suggestion_name_column_width() as usize;

    let marker = if selected { "▸ " } else { "  " };

    let name = match suggestion.kind {
        SuggestionKind::Command => suggestion.display_text.clone(),
        SuggestionKind::File => format!("+ {}", suggestion.display_text),
    };

    // Base style for name
    let name_style = if selected {
        // FOCUSED: color + bold + underline
        focus_style(visual.busy, true)
    } else {
        // UNFOCUSED: normal
        visual.primary
    };

    // Description uses secondary tier unless focused
    let desc_style = if selected {
        visual.style(VisualTier::Secondary).add_modifier(Modifier::UNDERLINED)
    } else {
        visual.style(VisualTier::Secondary)
    };

    let name_text = format!("{}{}", marker, name);
    let name_padded = format!("{:<width$}", name_text, width = name_col_width);

    let desc_width = calc.content_width() as usize - name_col_width - 4;
    let description = truncate_with_ellipsis(&suggestion.description, desc_width);

    Line::from(vec![
        Span::styled(name_padded, name_style),
        Span::styled(description, desc_style),
    ])
}

// ============================================================================
// MOCK TYPES (for demonstration - real implementations in actual code)
// ============================================================================

struct InteractiveState {
    busy: bool,
    status: Option<String>,
    exit: ExitState,
    search: Option<SearchState>,
    selected_suggestion: Option<usize>,
    suggestions: Vec<Suggestion>,
    input: InputState,
    spinner: usize,
    spinner_verb: String,
}

struct SearchState {
    query: String,
    failed: bool,
}

impl SearchState {
    fn current(&self) -> Option<&str> {
        Some("mock result")
    }
}

struct ExitState {
    key_name: Option<ExitKey>,
}

#[derive(Clone, Copy)]
enum ExitKey {
    CtrlC,
    CtrlD,
}

struct InputState;
impl InputState {
    fn text(&self) -> &str {
        ""
    }
}

struct Suggestion {
    kind: SuggestionKind,
    display_text: String,
    description: String,
}

enum SuggestionKind {
    Command,
    File,
}

struct TranscriptEntry {
    kind: TranscriptKind,
    timestamp: Option<i64>,
    model: Option<String>,
    text: String,
}

enum TranscriptKind {
    Assistant,
    User,
    Thinking,
    ToolUse,
}

impl TranscriptKind {
    fn marker(&self) -> &'static str {
        match self {
            Self::Assistant => "⏺ ",
            Self::User => "❯ ",
            Self::Thinking => "∴ ",
            Self::ToolUse => "⚙ ",
        }
    }
}

// Mock helper functions
fn format_key_name(key: ExitKey) -> &'static str {
    match key {
        ExitKey::CtrlC => "Ctrl-C",
        ExitKey::CtrlD => "Ctrl-D",
    }
}

fn render_toggle_hint(_state: &InteractiveState) -> Option<String> {
    Some("ctrl+t to show tasks".to_owned())
}

fn render_mode_indicator(
    _state: &InteractiveState,
    _palette: &ColorPalette,
) -> Option<Line<'static>> {
    None
}

fn format_timestamp(epoch_ms: i64) -> String {
    "12:34 PM".to_owned() // Mock
}
