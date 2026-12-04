//! Keybindings help panel: searchable, filterable display of all active shortcuts.
//!
//! Mounted with `?` or `/keybindings` command. Shows context-grouped bindings,
//! supports search/filter, and displays which preset is active.

use crate::tty::keybindings::{Binding, DisplayPlatform, VALID_CONTEXTS, chord_to_display_string};
use crossterm::event::{KeyCode, KeyEvent};
use std::collections::HashMap;

/// Keybinding help panel state.
#[derive(Clone, Debug)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct KeybindingsHelpPanel {
    /// All bindings currently loaded (defaults + user overrides).
    pub bindings: Vec<Binding>,
    /// Current search filter (empty = show all).
    pub search_query: String,
    /// Selected context filter (None = all contexts).
    pub selected_context: Option<String>,
    /// Current scroll offset (top visible line).
    pub scroll_offset: usize,
    /// Active preset name, if any.
    pub preset_name: Option<String>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl KeybindingsHelpPanel {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(bindings: Vec<Binding>, preset_name: Option<String>) -> Self {
        Self {
            bindings,
            search_query: String::new(),
            selected_context: None,
            scroll_offset: 0,
            preset_name,
        }
    }

    /// Filter bindings by current search query and context.
    pub fn filtered_bindings(&self) -> Vec<&Binding> {
        let query_lower = self.search_query.to_lowercase();
        self.bindings
            .iter()
            .filter(|binding| {
                // Context filter
                if let Some(ref filter_ctx) = self.selected_context {
                    if binding.context.as_ref() != Some(filter_ctx) {
                        return false;
                    }
                }

                // Search query filter
                if !query_lower.is_empty() {
                    let action_match = binding
                        .action
                        .as_ref()
                        .map(|a| a.to_lowercase().contains(&query_lower))
                        .unwrap_or(false);

                    let context_match = binding
                        .context
                        .as_ref()
                        .map(|c| c.to_lowercase().contains(&query_lower))
                        .unwrap_or(false);

                    let chord_match =
                        chord_to_display_string(&binding.chord, DisplayPlatform::Windows)
                            .to_lowercase()
                            .contains(&query_lower);

                    if !action_match && !context_match && !chord_match {
                        return false;
                    }
                }

                true
            })
            .collect()
    }

    /// Group filtered bindings by context.
    pub fn grouped_bindings(&self) -> Vec<(String, Vec<&Binding>)> {
        let filtered = self.filtered_bindings();
        let mut groups: HashMap<String, Vec<&Binding>> = HashMap::new();

        for binding in filtered {
            let context = binding
                .context
                .clone()
                .unwrap_or_else(|| "Unknown".to_string());
            groups.entry(context).or_insert_with(Vec::new).push(binding);
        }

        // Sort by context order from VALID_CONTEXTS
        let mut result: Vec<(String, Vec<&Binding>)> = groups.into_iter().collect();
        result.sort_by_key(|(context, _)| {
            VALID_CONTEXTS
                .iter()
                .position(|c| *c == context)
                .unwrap_or(usize::MAX)
        });

        result
    }

    /// Total number of visible lines (for scroll calculations).
    pub fn total_lines(&self) -> usize {
        let groups = self.grouped_bindings();
        let mut count = 0;

        for (_, bindings) in groups {
            count += 1; // Context header
            count += bindings.len(); // Each binding
            count += 1; // Empty line between groups
        }

        count
    }

    /// Handle key input while help panel is open.
    pub fn handle_key(&mut self, key: &KeyEvent, available_height: usize) -> HelpPanelAction {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => HelpPanelAction::Close,
            KeyCode::Char('/') => HelpPanelAction::StartSearch,
            KeyCode::Char('c')
                if key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
            {
                HelpPanelAction::Close
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let max_scroll = self.total_lines().saturating_sub(available_height);
                self.scroll_offset = (self.scroll_offset + 1).min(max_scroll);
                HelpPanelAction::Continue
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll_offset = self.scroll_offset.saturating_sub(1);
                HelpPanelAction::Continue
            }
            KeyCode::PageDown => {
                let max_scroll = self.total_lines().saturating_sub(available_height);
                self.scroll_offset = (self.scroll_offset + available_height).min(max_scroll);
                HelpPanelAction::Continue
            }
            KeyCode::PageUp => {
                self.scroll_offset = self.scroll_offset.saturating_sub(available_height);
                HelpPanelAction::Continue
            }
            KeyCode::Home => {
                self.scroll_offset = 0;
                HelpPanelAction::Continue
            }
            KeyCode::End => {
                self.scroll_offset = self.total_lines().saturating_sub(available_height);
                HelpPanelAction::Continue
            }
            KeyCode::Tab => {
                // Cycle through context filters
                self.cycle_context_filter();
                self.scroll_offset = 0;
                HelpPanelAction::Continue
            }
            _ => HelpPanelAction::Continue,
        }
    }

    /// Cycle through context filters (All -> Global -> Chat -> ... -> All).
    fn cycle_context_filter(&mut self) {
        self.selected_context = match &self.selected_context {
            None => Some("Global".to_string()),
            Some(current) => {
                let position = VALID_CONTEXTS
                    .iter()
                    .position(|c| *c == current)
                    .unwrap_or(0);
                if position + 1 < VALID_CONTEXTS.len() {
                    Some(VALID_CONTEXTS[position + 1].to_string())
                } else {
                    None // Back to "All"
                }
            }
        };
    }

    /// Render the help panel as a list of lines.
    ///
    /// The historical 79-column frame is kept as the default so existing
    /// callers do not change width; new callers should pass their terminal
    /// width to [`Self::render_lines_at`].
    pub fn render_lines(&self, platform: DisplayPlatform) -> Vec<String> {
        self.render_lines_at(79, platform)
    }

    /// Render the help panel as a frame exactly `width` columns wide.
    ///
    /// Every row is padded or ellipsized to the same width, so a narrow
    /// terminal no longer clips the closing border and the `q to close`
    /// action is the last thing dropped from the filter row.
    pub fn render_lines_at(&self, width: u16, platform: DisplayPlatform) -> Vec<String> {
        // A box needs two borders and at least two cells of content.
        let width = usize::from(width.max(4));
        let inner = width - 2;
        let mut lines = Vec::new();

        let title = if let Some(ref preset) = self.preset_name {
            format!("Keybindings - {} Preset", preset)
        } else {
            "Keybindings".to_string()
        };
        lines.push(top_border(inner, &title));

        let filter = filter_text(
            self.selected_context.as_deref(),
            &self.search_query,
            inner.saturating_sub(1),
        );
        lines.push(content_row(inner, &format!(" {filter}")));
        lines.push(format!("├{}┤", "─".repeat(inner)));

        let groups = self.grouped_bindings();
        if groups.is_empty() {
            lines.push(content_row(
                inner,
                " No keybindings match the current filter.",
            ));
        } else {
            for (context, bindings) in groups {
                lines.push(content_row(inner, &format!(" ▸ {context}:")));
                lines.push(content_row(inner, ""));

                let mut sorted_bindings = bindings;
                sorted_bindings
                    .sort_by_key(|b| b.action.as_ref().map(|a| a.as_str()).unwrap_or(""));

                let chord_width = 20.min(inner.saturating_sub(6).max(1));
                for binding in sorted_bindings {
                    let chord = chord_to_display_string(&binding.chord, platform);
                    let action = binding.action.as_deref().unwrap_or("(unbound)");
                    let row = format!("   {chord:<chord_width$} → {action}");
                    lines.push(content_row(inner, &row));
                }

                lines.push(content_row(inner, ""));
            }
        }

        lines.push(format!("╰{}╯", "─".repeat(inner)));
        lines
    }
}

/// Display columns used by `text`, matching the terminal's own measurement.
fn display_width(text: &str) -> usize {
    ratatui::text::Span::raw(text).width()
}

/// Pad or ellipsize `text` to exactly `room` display columns.
fn fit_cell(text: &str, room: usize) -> String {
    let mut out = crate::tty::truncate_to_width(text, room);
    out.push_str(&" ".repeat(room.saturating_sub(display_width(&out))));
    out
}

fn content_row(inner: usize, text: &str) -> String {
    format!("│{}│", fit_cell(text, inner))
}

fn top_border(inner: usize, title: &str) -> String {
    // Keep the historical `╭─ Title …` shape so existing snapshots and the
    // `starts_with("╭─")` contract still hold.
    let label = format!("─ {title} ");
    if display_width(&label) <= inner {
        format!("╭{label}{}╮", "─".repeat(inner - display_width(&label)))
    } else {
        format!("╭{}╮", fit_cell(&label, inner))
    }
}

/// Choose the widest filter hint that fits, keeping `q to close` longest.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn filter_text(context: Option<&str>, query: &str, room: usize) -> String {
    let scope = match (context, query.is_empty()) {
        (Some(ctx), true) => format!("Context: {ctx}"),
        (Some(ctx), false) => format!("Context: {ctx} | Search: \"{query}\""),
        (None, true) => "All contexts".to_owned(),
        (None, false) => format!("All contexts | Search: \"{query}\""),
    };
    let candidates = [
        format!("{scope} | Tab to cycle | / to search | q to close"),
        format!("{scope} | Tab cycle | / search | q close"),
        format!("{scope} | / search | q close"),
        format!("{scope} | q close"),
        "q to close".to_owned(),
    ];
    candidates
        .into_iter()
        .find(|candidate| display_width(candidate) <= room)
        .unwrap_or_else(|| "q close".to_owned())
}

/// Lay out the live `?` menu's fixed legacy shortcut sheet.
///
/// This is the same data the `?` footer has always printed. The difference is
/// that the columns are chosen from the room actually available *inside* the
/// border, and every row is clipped with the terminal's width rules, so a
/// narrow frame cannot push the box's right edge off screen. Wide frames keep
/// the original three-column shape; medium frames use two columns; narrow
/// frames print one action per row.
pub(crate) fn shortcut_menu_rows(width: usize, rows: &[[&str; 3]]) -> Vec<String> {
    let fitted = |line: String| crate::tty::truncate_to_width(&line, width);
    let three: Vec<String> = rows
        .iter()
        .map(|[first, second, third]| {
            format!("  {}{}{}", pad_to(first, 24), pad_to(second, 35), third)
        })
        .collect();
    if three.iter().all(|line| display_width(line) <= width) {
        return three;
    }
    if width >= 64 {
        let two: Vec<String> = rows
            .iter()
            .flat_map(|[first, second, third]| {
                [
                    format!("  {}{}", pad_to(first, 24), second),
                    format!("  {third}"),
                ]
            })
            .filter(|line| !line.trim().is_empty())
            .collect();
        return two.into_iter().map(fitted).collect();
    }
    rows.iter()
        .flatten()
        .filter(|entry| !entry.is_empty())
        .map(|entry| fitted(format!("  {entry}")))
        .collect()
}

/// Render the live `?` shortcut menu as a width-exact bordered block.
///
/// `budget` is the total number of terminal rows the menu may occupy,
/// including both borders. When there is room for two rows the closing border
/// is reserved even if that means showing fewer actions; a short terminal gets
/// a smaller menu, never a clipped border or an over-budget frame. The title
/// carries the dismiss affordance so it survives even on a two-row menu.
pub(crate) fn render_shortcut_menu_at(
    width: u16,
    budget: usize,
    title: &str,
    rows: &[[&str; 3]],
) -> Vec<String> {
    if budget == 0 {
        return Vec::new();
    }
    let width = usize::from(width.max(4));
    let inner = width - 2;
    let mut lines = vec![top_border(inner, title)];
    if budget == 1 {
        return lines;
    }

    let body = shortcut_menu_rows(inner, rows);
    let available = budget - 2;
    let omitted = body.len() > available;
    let take = available.saturating_sub(usize::from(omitted && available >= 2));
    lines.extend(
        body.into_iter()
            .take(take)
            .map(|entry| content_row(inner, &entry)),
    );
    if omitted && lines.len() + 1 < budget {
        lines.push(content_row(inner, "  /help for more"));
    }
    lines.push(format!("╰{}╯", "─".repeat(inner)));
    lines
}

fn pad_to(text: &str, room: usize) -> String {
    let mut out = crate::tty::truncate_to_width(text, room);
    out.push_str(&" ".repeat(room.saturating_sub(display_width(&out))));
    out
}

/// Action to take after handling a key in the help panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum HelpPanelAction {
    /// Keep the panel open.
    Continue,
    /// Close the panel.
    Close,
    /// Start search mode (focus search input).
    StartSearch,
}

/// Render a compact keybindings summary (for inline help hints).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn render_quick_reference(bindings: &[Binding], context: &str) -> Vec<String> {
    let context_bindings: Vec<&Binding> = bindings
        .iter()
        .filter(|b| b.context.as_deref() == Some(context))
        .collect();

    let mut lines = Vec::new();
    lines.push(format!("Quick Reference - {}:", context));

    for binding in context_bindings.iter().take(10) {
        let chord = chord_to_display_string(&binding.chord, DisplayPlatform::Windows);
        let action = binding.action.as_deref().unwrap_or("(unbound)");
        lines.push(format!("  {} → {}", chord, action));
    }

    if context_bindings.len() > 10 {
        lines.push(format!(
            "  ... and {} more (press ? for full list)",
            context_bindings.len() - 10
        ));
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tty::keybindings::{Binding, parse_chord};

    fn test_binding(context: &str, keys: &str, action: &str) -> Binding {
        Binding {
            chord: parse_chord(keys),
            action: Some(action.to_string()),
            context: Some(context.to_string()),
        }
    }

    #[test]
    fn help_panel_filters_by_search_query() {
        let bindings = vec![
            test_binding("Global", "ctrl+c", "app:interrupt"),
            test_binding("Global", "ctrl+l", "app:redraw"),
            test_binding("Chat", "enter", "chat:submit"),
        ];

        let mut panel = KeybindingsHelpPanel::new(bindings, None);

        // No filter - all bindings
        assert_eq!(panel.filtered_bindings().len(), 3);

        // Filter by action
        panel.search_query = "interrupt".to_string();
        assert_eq!(panel.filtered_bindings().len(), 1);

        // Filter by context
        panel.search_query = "chat".to_string();
        assert_eq!(panel.filtered_bindings().len(), 1);

        // No matches
        panel.search_query = "nonexistent".to_string();
        assert_eq!(panel.filtered_bindings().len(), 0);
    }

    #[test]
    fn help_panel_filters_by_context() {
        let bindings = vec![
            test_binding("Global", "ctrl+c", "app:interrupt"),
            test_binding("Global", "ctrl+l", "app:redraw"),
            test_binding("Chat", "enter", "chat:submit"),
        ];

        let mut panel = KeybindingsHelpPanel::new(bindings, None);

        // No filter
        assert_eq!(panel.filtered_bindings().len(), 3);

        // Filter to Global only
        panel.selected_context = Some("Global".to_string());
        assert_eq!(panel.filtered_bindings().len(), 2);

        // Filter to Chat only
        panel.selected_context = Some("Chat".to_string());
        assert_eq!(panel.filtered_bindings().len(), 1);

        // Unknown context
        panel.selected_context = Some("Unknown".to_string());
        assert_eq!(panel.filtered_bindings().len(), 0);
    }

    #[test]
    fn help_panel_groups_bindings_by_context() {
        let bindings = vec![
            test_binding("Global", "ctrl+c", "app:interrupt"),
            test_binding("Chat", "enter", "chat:submit"),
            test_binding("Global", "ctrl+l", "app:redraw"),
        ];

        let panel = KeybindingsHelpPanel::new(bindings, None);
        let groups = panel.grouped_bindings();

        assert_eq!(groups.len(), 2);

        // Find Global group
        let global_group = groups.iter().find(|(ctx, _)| ctx == "Global").unwrap();
        assert_eq!(global_group.1.len(), 2);

        // Find Chat group
        let chat_group = groups.iter().find(|(ctx, _)| ctx == "Chat").unwrap();
        assert_eq!(chat_group.1.len(), 1);
    }

    #[test]
    fn help_panel_cycles_context_filter() {
        let bindings = vec![test_binding("Global", "ctrl+c", "app:interrupt")];
        let mut panel = KeybindingsHelpPanel::new(bindings, None);

        // Start with no filter
        assert_eq!(panel.selected_context, None);

        // Cycle to first context
        panel.cycle_context_filter();
        assert_eq!(panel.selected_context, Some("Global".to_string()));

        // Cycle forward
        panel.cycle_context_filter();
        assert_eq!(panel.selected_context, Some("Chat".to_string()));

        for expected in &VALID_CONTEXTS[2..] {
            panel.cycle_context_filter();
            assert_eq!(panel.selected_context.as_deref(), Some(*expected));
        }
        panel.cycle_context_filter();
        assert_eq!(panel.selected_context, None);
    }

    #[test]
    fn help_panel_handles_scroll_keys() {
        let bindings = vec![test_binding("Global", "ctrl+c", "app:interrupt")];
        let mut panel = KeybindingsHelpPanel::new(bindings, None);

        // Initial scroll
        assert_eq!(panel.scroll_offset, 0);

        // Down arrow increases scroll
        let key = KeyEvent::new(KeyCode::Down, crossterm::event::KeyModifiers::empty());
        panel.handle_key(&key, 1);
        assert_eq!(panel.scroll_offset, 1);

        // Up arrow decreases scroll
        let key = KeyEvent::new(KeyCode::Up, crossterm::event::KeyModifiers::empty());
        panel.handle_key(&key, 1);
        assert_eq!(panel.scroll_offset, 0);

        let key = KeyEvent::new(KeyCode::Down, crossterm::event::KeyModifiers::empty());
        panel.handle_key(&key, 10);
        assert_eq!(panel.scroll_offset, 0);

        // Home resets to top
        panel.scroll_offset = 10;
        let key = KeyEvent::new(KeyCode::Home, crossterm::event::KeyModifiers::empty());
        panel.handle_key(&key, 10);
        assert_eq!(panel.scroll_offset, 0);
    }

    #[test]
    fn help_panel_closes_on_q_or_escape() {
        let bindings = vec![test_binding("Global", "ctrl+c", "app:interrupt")];
        let mut panel = KeybindingsHelpPanel::new(bindings, None);

        let key = KeyEvent::new(KeyCode::Char('q'), crossterm::event::KeyModifiers::empty());
        assert_eq!(panel.handle_key(&key, 10), HelpPanelAction::Close);

        let key = KeyEvent::new(KeyCode::Esc, crossterm::event::KeyModifiers::empty());
        assert_eq!(panel.handle_key(&key, 10), HelpPanelAction::Close);
    }

    #[test]
    fn render_lines_produces_bordered_output() {
        let bindings = vec![
            test_binding("Global", "ctrl+c", "app:interrupt"),
            test_binding("Chat", "enter", "chat:submit"),
        ];

        let panel = KeybindingsHelpPanel::new(bindings, Some("Vim".to_string()));
        let lines = panel.render_lines(DisplayPlatform::Windows);

        // Should have borders
        assert!(lines[0].starts_with("╭─"));
        assert!(lines.last().unwrap().starts_with("╰─"));

        // Should mention preset in title
        assert!(lines[0].contains("Vim Preset"));

        // Should have both contexts
        let text = lines.join("\n");
        assert!(text.contains("Global"));
        assert!(text.contains("Chat"));
    }

    #[test]
    fn frame_is_width_bounded_and_keeps_the_close_action_on_narrow_terminals() {
        let bindings = vec![
            test_binding("Global", "ctrl+c", "app:interrupt"),
            test_binding("Chat", "enter", "chat:submit"),
        ];
        let panel = KeybindingsHelpPanel::new(bindings, Some("Vim".to_string()));
        for width in [4u16, 8, 12, 20, 40, 79, 120] {
            let lines = panel.render_lines_at(width, DisplayPlatform::Windows);
            assert!(!lines.is_empty(), "{width}");
            for line in &lines {
                assert!(
                    display_width(line) <= usize::from(width.max(4)),
                    "width {width}: {line:?}"
                );
            }
            assert!(
                lines[0].starts_with('╭') && lines[0].ends_with('╮'),
                "width {width}: {lines:?}"
            );
            assert!(
                lines.last().unwrap().starts_with('╰') && lines.last().unwrap().ends_with('╯'),
                "width {width}: {lines:?}"
            );
            // The filter row always keeps the exit affordance whenever there
            // is room for the phrase itself.
            if width >= 14 {
                assert!(
                    lines.iter().any(|line| line.contains("close")),
                    "width {width}: {lines:?}"
                );
            }
        }
    }

    #[test]
    fn live_shortcut_menu_is_budgeted_width_exact_and_keeps_its_borders() {
        let rows = [
            [
                "! for bash mode",
                "double tap esc to clear input",
                "ctrl + shift + - to undo",
            ],
            [
                "/ for commands",
                "shift + tab to auto-accept edits",
                "alt + v to paste images",
            ],
            [
                "@ for file paths",
                "ctrl + o for verbose output",
                "meta + p to switch model",
            ],
            [
                "& for background",
                "ctrl + t to toggle tasks",
                "meta + o to toggle fast mode",
            ],
            [
                "/btw for side question",
                "backslash (\\) + return (\u{23ce}) for",
                "ctrl + s to stash prompt",
            ],
            [
                "F6 for multiline drafts",
                "newline",
                "ctrl + g to edit in $EDITOR",
            ],
        ];
        for width in [4u16, 8, 12, 20, 40, 60, 80, 120] {
            let title = if width >= 36 {
                "Shortcuts · Esc or ? to close"
            } else if width >= 14 {
                "Esc to close"
            } else {
                "Esc"
            };
            for budget in [0usize, 1, 2, 3, 4, 6, 12, 24] {
                let lines = render_shortcut_menu_at(width, budget, title, &rows);
                assert!(
                    lines.len() <= budget,
                    "width={width} budget={budget}: {lines:?}"
                );
                for line in &lines {
                    assert_eq!(
                        display_width(line),
                        usize::from(width.max(4)),
                        "width={width} budget={budget}: {line:?}"
                    );
                }
                if budget >= 1 {
                    let top = &lines[0];
                    assert!(
                        top.starts_with('╭') && top.ends_with('╮'),
                        "width={width} budget={budget}: missing top border in {lines:?}"
                    );
                }
                if budget >= 2 {
                    let bottom = lines.last().unwrap();
                    assert!(
                        bottom.starts_with('╰') && bottom.ends_with('╯'),
                        "width={width} budget={budget}: missing bottom border in {lines:?}"
                    );
                }
                if budget >= 1 && width >= 20 {
                    assert!(
                        lines.iter().any(|line| line.contains("to close")),
                        "width={width} budget={budget}: dismiss hint vanished in {lines:?}"
                    );
                }
                if budget >= 1 && width >= 40 {
                    assert!(
                        lines.iter().all(|line| !line.contains('\u{2026}')),
                        "width={width} budget={budget}: an action was clipped in {lines:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn quick_reference_limits_to_10_entries() {
        let mut bindings = Vec::new();
        for i in 0..20 {
            bindings.push(test_binding(
                "Chat",
                &format!("ctrl+{}", i),
                &format!("action:{}", i),
            ));
        }

        let lines = render_quick_reference(&bindings, "Chat");

        // Header + 10 bindings + "... and N more" line
        assert_eq!(lines.len(), 12);
        assert!(lines.last().unwrap().contains("and 10 more"));
    }
}
