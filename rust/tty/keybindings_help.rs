//! Keybindings help panel: searchable, filterable display of all active shortcuts.
//!
//! Mounted with `?` or `/keybindings` command. Shows context-grouped bindings,
//! supports search/filter, and displays which preset is active.

use crate::tty::keybindings::{Binding, DisplayPlatform, VALID_CONTEXTS, chord_to_display_string};
use crossterm::event::{KeyCode, KeyEvent};
use std::collections::HashMap;

/// Keybinding help panel state.
#[derive(Clone, Debug)]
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

impl KeybindingsHelpPanel {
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
    pub fn render_lines(&self, platform: DisplayPlatform) -> Vec<String> {
        let mut lines = Vec::new();

        // Header
        let title = if let Some(ref preset) = self.preset_name {
            format!("Keybindings - {} Preset", preset)
        } else {
            "Keybindings".to_string()
        };
        lines.push(format!("╭─ {} ─╮", title));

        // Filter info
        let filter_info = match (&self.selected_context, self.search_query.is_empty()) {
            (Some(ctx), true) => {
                format!("Context: {} | Tab to cycle | / to search | q to close", ctx)
            }
            (Some(ctx), false) => format!(
                "Context: {} | Search: \"{}\" | Tab to cycle | q to close",
                ctx, self.search_query
            ),
            (None, true) => "All contexts | Tab to cycle | / to search | q to close".to_string(),
            (None, false) => format!(
                "All contexts | Search: \"{}\" | Tab to cycle | q to close",
                self.search_query
            ),
        };
        lines.push(format!("│ {} │", filter_info));
        lines.push(
            "├─────────────────────────────────────────────────────────────────────────────┤"
                .to_string(),
        );

        // Bindings grouped by context
        let groups = self.grouped_bindings();

        if groups.is_empty() {
            lines.push(
                "│ No keybindings match the current filter.                                   │"
                    .to_string(),
            );
        } else {
            for (context, bindings) in groups {
                // Context header
                lines.push(format!("│ ▸ {}:", context));
                lines.push("│".to_string());

                // Sort bindings by action for consistency
                let mut sorted_bindings = bindings;
                sorted_bindings
                    .sort_by_key(|b| b.action.as_ref().map(|a| a.as_str()).unwrap_or(""));

                for binding in sorted_bindings {
                    let chord = chord_to_display_string(&binding.chord, platform);
                    let action = binding.action.as_deref().unwrap_or("(unbound)");

                    // Format: │   ctrl+p  →  history:previous
                    let line = format!("│   {:20} → {}", chord, action);
                    lines.push(line);
                }

                lines.push("│".to_string()); // Empty line between groups
            }
        }

        lines.push(
            "╰─────────────────────────────────────────────────────────────────────────────╯"
                .to_string(),
        );

        lines
    }
}

/// Action to take after handling a key in the help panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelpPanelAction {
    /// Keep the panel open.
    Continue,
    /// Close the panel.
    Close,
    /// Start search mode (focus search input).
    StartSearch,
}

/// Render a compact keybindings summary (for inline help hints).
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
