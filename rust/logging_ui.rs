#![allow(dead_code)]

//! Log viewer UI panel for claudex terminal.
//!
//! Provides interactive log viewing with filtering, search, and real-time updates.

use std::sync::{Arc, Mutex};

use ratatui::{
    backend::Backend,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};

use crate::logging::{LogEntry, LogFilter, LogLevel, LogSubscriber, LoggingSystem};

/// Log viewer state for UI rendering.
pub struct LogViewerState {
    /// Filtered and displayed log entries.
    entries: Vec<LogEntry>,

    /// List scroll state.
    list_state: ListState,

    /// Current filter settings.
    filter: LogFilter,

    /// Search/filter input buffer.
    filter_input: String,

    /// Whether filter input is active.
    filter_input_active: bool,

    /// Auto-scroll to latest.
    auto_scroll: bool,

    /// Selected log level filter.
    selected_level: Option<LogLevel>,

    /// Reference to logging system.
    logger: Arc<LoggingSystem>,
}

impl LogViewerState {
    /// Create new log viewer state.
    pub fn new(logger: Arc<LoggingSystem>) -> Self {
        let mut state = Self {
            entries: Vec::new(),
            list_state: ListState::default(),
            filter: LogFilter::default(),
            filter_input: String::new(),
            filter_input_active: false,
            auto_scroll: true,
            selected_level: None,
            logger,
        };

        state.refresh_entries();
        state
    }

    /// Refresh entries from logging system.
    fn refresh_entries(&mut self) {
        self.entries = self.logger.query_logs(&self.filter, None);

        if self.auto_scroll && !self.entries.is_empty() {
            self.list_state.select(Some(self.entries.len() - 1));
        }
    }

    /// Scroll up in log list.
    pub fn scroll_up(&mut self) {
        if self.entries.is_empty() {
            return;
        }

        let selected = self.list_state.selected().unwrap_or(0);
        if selected > 0 {
            self.list_state.select(Some(selected - 1));
            self.auto_scroll = false;
        }
    }

    /// Scroll down in log list.
    pub fn scroll_down(&mut self) {
        if self.entries.is_empty() {
            return;
        }

        let selected = self.list_state.selected().unwrap_or(0);
        if selected < self.entries.len() - 1 {
            self.list_state.select(Some(selected + 1));
        } else {
            self.auto_scroll = true;
        }
    }

    /// Jump to top of logs.
    pub fn scroll_to_top(&mut self) {
        if !self.entries.is_empty() {
            self.list_state.select(Some(0));
            self.auto_scroll = false;
        }
    }

    /// Jump to bottom of logs.
    pub fn scroll_to_bottom(&mut self) {
        if !self.entries.is_empty() {
            self.list_state.select(Some(self.entries.len() - 1));
            self.auto_scroll = true;
        }
    }

    /// Set log level filter.
    pub fn set_level_filter(&mut self, level: Option<LogLevel>) {
        self.selected_level = level;
        self.filter.min_level = level;
        self.refresh_entries();
    }

    /// Cycle through log level filters.
    pub fn cycle_level_filter(&mut self) {
        self.selected_level = match self.selected_level {
            None => Some(LogLevel::Trace),
            Some(LogLevel::Trace) => Some(LogLevel::Debug),
            Some(LogLevel::Debug) => Some(LogLevel::Info),
            Some(LogLevel::Info) => Some(LogLevel::Warn),
            Some(LogLevel::Warn) => Some(LogLevel::Error),
            Some(LogLevel::Error) => None,
        };
        self.filter.min_level = self.selected_level;
        self.refresh_entries();
    }

    /// Toggle filter input mode.
    pub fn toggle_filter_input(&mut self) {
        self.filter_input_active = !self.filter_input_active;
    }

    /// Add character to filter input.
    pub fn filter_input_char(&mut self, c: char) {
        if self.filter_input_active {
            self.filter_input.push(c);
        }
    }

    /// Remove character from filter input.
    pub fn filter_input_backspace(&mut self) {
        if self.filter_input_active {
            self.filter_input.pop();
        }
    }

    /// Apply filter input.
    pub fn apply_filter(&mut self) {
        if !self.filter_input.is_empty() {
            self.filter.keyword = Some(self.filter_input.clone());
        } else {
            self.filter.keyword = None;
        }
        self.filter_input_active = false;
        self.refresh_entries();
    }

    /// Clear all filters.
    pub fn clear_filters(&mut self) {
        self.filter = LogFilter::default();
        self.selected_level = None;
        self.filter_input.clear();
        self.filter_input_active = false;
        self.refresh_entries();
    }

    /// Toggle auto-scroll.
    pub fn toggle_auto_scroll(&mut self) {
        self.auto_scroll = !self.auto_scroll;
        if self.auto_scroll {
            self.scroll_to_bottom();
        }
    }

    /// Get current log count.
    pub fn log_count(&self) -> usize {
        self.entries.len()
    }

    /// Export visible logs to file.
    pub fn export_logs(&self, path: &std::path::Path) -> std::io::Result<()> {
        self.logger.export_logs(path, Some(&self.filter))
    }
}

/// Render log viewer panel.
pub fn render_log_viewer<B: Backend>(
    frame: &mut Frame<B>,
    area: Rect,
    state: &mut LogViewerState,
) {
    // Split area into header, content, and footer
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header with filters
            Constraint::Min(0),     // Log content
            Constraint::Length(2),  // Footer with help
        ])
        .split(area);

    // Render header with filter status
    render_header(frame, chunks[0], state);

    // Render log content
    render_log_content(frame, chunks[1], state);

    // Render footer with shortcuts
    render_footer(frame, chunks[2], state);
}

/// Render header with filter controls.
fn render_header<B: Backend>(frame: &mut Frame<B>, area: Rect, state: &LogViewerState) {
    let level_text = match state.selected_level {
        None => "ALL".to_string(),
        Some(level) => format!("{}+", level.as_str()),
    };

    let filter_text = if let Some(ref keyword) = state.filter.keyword {
        format!(" | Filter: \"{}\"", keyword)
    } else {
        String::new()
    };

    let header_spans = vec![
        Span::styled("Log Viewer", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" | Level: "),
        Span::styled(
            level_text,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(&filter_text),
        Span::raw(format!(
            " | Logs: {} | Auto-scroll: {}",
            state.entries.len(),
            if state.auto_scroll { "ON" } else { "OFF" }
        )),
    ];

    let header = Paragraph::new(Line::from(header_spans))
        .block(Block::default().borders(Borders::ALL).title("Logging System"))
        .wrap(Wrap { trim: true });

    frame.render_widget(header, area);

    // Render filter input if active
    if state.filter_input_active {
        let input_area = Rect {
            x: area.x + 2,
            y: area.y + 2,
            width: area.width.saturating_sub(4),
            height: 1,
        };

        let input_text = format!("Search: {}_", state.filter_input);
        let input_widget = Paragraph::new(input_text)
            .style(Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD));

        frame.render_widget(input_widget, input_area);
    }
}

/// Render log content list.
fn render_log_content<B: Backend>(
    frame: &mut Frame<B>,
    area: Rect,
    state: &mut LogViewerState,
) {
    let items: Vec<ListItem> = state
        .entries
        .iter()
        .map(|entry| {
            let level_color = match entry.level {
                LogLevel::Trace => Color::DarkGray,
                LogLevel::Debug => Color::Cyan,
                LogLevel::Info => Color::Green,
                LogLevel::Warn => Color::Yellow,
                LogLevel::Error => Color::Red,
            };

            let level_badge = format!("[{}]", entry.level.as_str());

            // Format timestamp (show only time part for brevity)
            let time_str = if let Some(time_part) = entry.timestamp.split('T').nth(1) {
                time_part.split('.').next().unwrap_or("--:--:--")
            } else {
                "--:--:--"
            };

            let module_str = if let Some(ref module) = entry.module {
                format!(" [{}]", module)
            } else {
                String::new()
            };

            let spans = vec![
                Span::styled(time_str, Style::default().fg(Color::DarkGray)),
                Span::raw(" "),
                Span::styled(
                    level_badge,
                    Style::default()
                        .fg(level_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(module_str, Style::default().fg(Color::Magenta)),
                Span::raw(" "),
                Span::raw(&entry.message),
            ];

            ListItem::new(Line::from(spans))
        })
        .collect();

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title("Logs"))
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▶ ");

    frame.render_stateful_widget(list, area, &mut state.list_state);
}

/// Render footer with keyboard shortcuts.
fn render_footer<B: Backend>(frame: &mut Frame<B>, area: Rect, state: &LogViewerState) {
    let shortcuts = if state.filter_input_active {
        "Enter: Apply | Esc: Cancel"
    } else {
        "↑/↓: Scroll | Home/End: Jump | L: Level | /: Search | C: Clear | A: Auto-scroll | E: Export | Q: Close"
    };

    let footer = Paragraph::new(shortcuts)
        .style(Style::default().fg(Color::DarkGray))
        .alignment(Alignment::Center);

    frame.render_widget(footer, area);
}

/// Real-time log subscriber that updates UI.
pub struct LogViewerSubscriber {
    viewer_state: Arc<Mutex<LogViewerState>>,
}

impl LogViewerSubscriber {
    pub fn new(viewer_state: Arc<Mutex<LogViewerState>>) -> Self {
        Self { viewer_state }
    }
}

impl LogSubscriber for LogViewerSubscriber {
    fn on_log_entry(&self, _entry: &LogEntry) {
        if let Ok(mut state) = self.viewer_state.try_lock() {
            state.refresh_entries();
        }
    }
}

/// Handle keyboard input for log viewer.
pub fn handle_log_viewer_input(
    state: &mut LogViewerState,
    key: crossterm::event::KeyEvent,
) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};

    if state.filter_input_active {
        match key.code {
            KeyCode::Enter => {
                state.apply_filter();
                return true;
            }
            KeyCode::Esc => {
                state.filter_input_active = false;
                return true;
            }
            KeyCode::Backspace => {
                state.filter_input_backspace();
                return true;
            }
            KeyCode::Char(c) => {
                state.filter_input_char(c);
                return true;
            }
            _ => {}
        }
    } else {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                state.scroll_up();
                return true;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                state.scroll_down();
                return true;
            }
            KeyCode::Home | KeyCode::Char('g') => {
                state.scroll_to_top();
                return true;
            }
            KeyCode::End | KeyCode::Char('G') => {
                state.scroll_to_bottom();
                return true;
            }
            KeyCode::Char('l') | KeyCode::Char('L') => {
                state.cycle_level_filter();
                return true;
            }
            KeyCode::Char('/') => {
                state.toggle_filter_input();
                return true;
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                state.clear_filters();
                return true;
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                state.toggle_auto_scroll();
                return true;
            }
            KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => {
                return false; // Signal to close viewer
            }
            _ => {}
        }
    }

    true // Keep viewer open
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn test_log_viewer_state_creation() {
        let logger = Arc::new(LoggingSystem::new(LogLevel::Info));
        let state = LogViewerState::new(logger);

        assert_eq!(state.log_count(), 0);
        assert!(state.auto_scroll);
    }

    #[test]
    fn test_level_filter_cycle() {
        let logger = Arc::new(LoggingSystem::new(LogLevel::Trace));
        let mut state = LogViewerState::new(logger);

        assert_eq!(state.selected_level, None);

        state.cycle_level_filter();
        assert_eq!(state.selected_level, Some(LogLevel::Trace));

        state.cycle_level_filter();
        assert_eq!(state.selected_level, Some(LogLevel::Debug));

        state.cycle_level_filter();
        assert_eq!(state.selected_level, Some(LogLevel::Info));
    }
}
