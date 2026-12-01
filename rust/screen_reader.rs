//! Screen reader support for WCAG 2.1 compliance
//!
//! Provides semantic output and ARIA-equivalent annotations for TUI
//! to support screen readers and assistive technologies (WCAG 4.1.2)

use crate::accessibility::{SemanticLabel, SemanticRole};
use crate::keyboard_navigation::NavigationContext;
use std::sync::{Arc, Mutex};

/// Screen reader output buffer
static SCREEN_READER_BUFFER: once_cell::sync::Lazy<Arc<Mutex<ScreenReaderBuffer>>> =
    once_cell::sync::Lazy::new(|| Arc::new(Mutex::new(ScreenReaderBuffer::new())));

/// Buffer for screen reader announcements
#[derive(Debug)]
pub struct ScreenReaderBuffer {
    /// Pending announcements (priority, message)
    announcements: Vec<(AnnouncementPriority, String)>,
    /// Live region content (constantly updated)
    live_region: Option<String>,
    /// Current focus description
    focus_description: Option<String>,
}

/// Priority levels for screen reader announcements
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AnnouncementPriority {
    /// Background updates (logs, progress)
    Low,
    /// Normal user actions and responses
    Medium,
    /// Important state changes
    High,
    /// Critical alerts and errors
    Critical,
}

impl ScreenReaderBuffer {
    fn new() -> Self {
        Self {
            announcements: Vec::new(),
            live_region: None,
            focus_description: None,
        }
    }

    /// Add an announcement to the queue
    fn announce(&mut self, priority: AnnouncementPriority, message: String) {
        self.announcements.push((priority, message));
        // Keep only last 50 announcements to prevent memory growth
        if self.announcements.len() > 50 {
            self.announcements.drain(0..10);
        }
    }

    /// Update live region content
    fn update_live_region(&mut self, content: String) {
        self.live_region = Some(content);
    }

    /// Update focus description
    fn update_focus(&mut self, description: String) {
        self.focus_description = Some(description);
    }

    /// Get pending announcements (sorted by priority)
    fn drain_announcements(&mut self) -> Vec<String> {
        // Sort by priority (highest first)
        self.announcements.sort_by(|a, b| b.0.cmp(&a.0));
        self.announcements.drain(..).map(|(_, msg)| msg).collect()
    }

    /// Get current live region content
    fn live_region(&self) -> Option<&str> {
        self.live_region.as_deref()
    }

    /// Get current focus description
    fn focus_description(&self) -> Option<&str> {
        self.focus_description.as_deref()
    }
}

/// Announce message to screen reader
pub fn announce(priority: AnnouncementPriority, message: impl Into<String>) {
    if let Ok(mut buffer) = SCREEN_READER_BUFFER.lock() {
        buffer.announce(priority, message.into());
    }
}

/// Update live region content
pub fn update_live_region(content: impl Into<String>) {
    if let Ok(mut buffer) = SCREEN_READER_BUFFER.lock() {
        buffer.update_live_region(content.into());
    }
}

/// Update focus description
pub fn update_focus_description(description: impl Into<String>) {
    if let Ok(mut buffer) = SCREEN_READER_BUFFER.lock() {
        buffer.update_focus(description.into());
    }
}

/// Get all pending announcements
pub fn drain_announcements() -> Vec<String> {
    SCREEN_READER_BUFFER
        .lock()
        .ok()
        .map(|mut b| b.drain_announcements())
        .unwrap_or_default()
}

/// Get current live region content
pub fn get_live_region() -> Option<String> {
    SCREEN_READER_BUFFER
        .lock()
        .ok()
        .and_then(|b| b.live_region().map(String::from))
}

/// Get current focus description
pub fn get_focus_description() -> Option<String> {
    SCREEN_READER_BUFFER
        .lock()
        .ok()
        .and_then(|b| b.focus_description().map(String::from))
}

/// Screen reader context builder
pub struct ScreenReaderContext {
    /// Navigation context
    pub context: NavigationContext,
    /// Content description
    pub content: String,
    /// Available actions
    pub actions: Vec<String>,
    /// Current state
    pub state: Option<String>,
}

impl ScreenReaderContext {
    /// Create a new context description
    pub fn new(context: NavigationContext) -> Self {
        Self {
            context,
            content: String::new(),
            actions: Vec::new(),
            state: None,
        }
    }

    /// Set content description
    pub fn content(mut self, content: impl Into<String>) -> Self {
        self.content = content.into();
        self
    }

    /// Add an available action
    pub fn action(mut self, action: impl Into<String>) -> Self {
        self.actions.push(action.into());
        self
    }

    /// Set current state
    pub fn state(mut self, state: impl Into<String>) -> Self {
        self.state = Some(state.into());
        self
    }

    /// Build the complete screen reader description
    pub fn build(&self) -> String {
        let mut parts = vec![format!("Context: {:?}", self.context)];

        if !self.content.is_empty() {
            parts.push(self.content.clone());
        }

        if let Some(state) = &self.state {
            parts.push(format!("State: {}", state));
        }

        if !self.actions.is_empty() {
            parts.push(format!("Actions: {}", self.actions.join(", ")));
        }

        parts.join(". ")
    }

    /// Announce this context
    pub fn announce(&self, priority: AnnouncementPriority) {
        announce(priority, self.build());
    }
}

/// Format element as screen reader text
pub fn describe_element(label: &SemanticLabel) -> String {
    label.to_screen_reader_text()
}

/// Describe navigation context for screen reader
pub fn describe_context(context: NavigationContext) -> String {
    match context {
        NavigationContext::PromptInput => {
            "Main prompt. Type your message. Press Ctrl+Enter to submit, question mark for help."
        }
        NavigationContext::Transcript => {
            "Transcript view. Use arrow keys to scroll. Press Ctrl+O to return to prompt."
        }
        NavigationContext::SuggestionMenu => {
            "Suggestion menu. Use arrow keys to navigate, Tab to accept, Escape to dismiss."
        }
        NavigationContext::HelpMenu => {
            "Help menu. Use arrow keys to scroll. Press question mark to close."
        }
        NavigationContext::Dialog => {
            "Dialog. Use Tab to navigate options, Enter to select, Escape to close."
        }
        NavigationContext::Panel => {
            "Side panel. Use arrow keys to navigate items. Press Ctrl+T to toggle."
        }
        NavigationContext::Settings => {
            "Settings. Use Tab to navigate fields, Ctrl+S to save, Escape to cancel."
        }
        NavigationContext::Search => {
            "Search. Type to search, Enter to execute, Escape to cancel."
        }
    }
    .to_owned()
}

/// Describe UI state change for screen reader
pub fn describe_state_change(old_state: &str, new_state: &str) -> String {
    format!("State changed from {} to {}", old_state, new_state)
}

/// Describe progress for screen reader
pub fn describe_progress(current: usize, total: usize, label: &str) -> String {
    let percent = if total > 0 {
        (current * 100) / total
    } else {
        0
    };
    format!("{}: {} of {} ({}% complete)", label, current, total, percent)
}

/// Describe error for screen reader
pub fn describe_error(error: &str, context: Option<&str>) -> String {
    if let Some(ctx) = context {
        format!("Error in {}: {}", ctx, error)
    } else {
        format!("Error: {}", error)
    }
}

/// Describe success for screen reader
pub fn describe_success(action: &str, result: Option<&str>) -> String {
    if let Some(res) = result {
        format!("Success: {}. {}", action, res)
    } else {
        format!("Success: {}", action)
    }
}

/// Helper: Announce context change
pub fn announce_context_change(from: NavigationContext, to: NavigationContext) {
    let message = format!(
        "Navigated from {:?} to {:?}. {}",
        from,
        to,
        describe_context(to)
    );
    announce(AnnouncementPriority::Medium, message);
}

/// Helper: Announce focus change
pub fn announce_focus_change(element: &SemanticLabel) {
    let message = describe_element(element);
    update_focus_description(message.clone());
    announce(AnnouncementPriority::Low, format!("Focused: {}", message));
}

/// Helper: Announce error
pub fn announce_error(error: &str, context: Option<&str>) {
    let message = describe_error(error, context);
    announce(AnnouncementPriority::Critical, message);
}

/// Helper: Announce success
pub fn announce_success(action: &str, result: Option<&str>) {
    let message = describe_success(action, result);
    announce(AnnouncementPriority::Medium, message);
}

/// Helper: Announce progress update
pub fn announce_progress(current: usize, total: usize, label: &str) {
    let message = describe_progress(current, total, label);
    update_live_region(message.clone());
    // Only announce every 10% to avoid spam
    if current == 0 || total == 0 || (current * 10) % total < 10 {
        announce(AnnouncementPriority::Low, message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_announcement_priority_order() {
        let mut buffer = ScreenReaderBuffer::new();

        buffer.announce(AnnouncementPriority::Low, "Low priority".to_owned());
        buffer.announce(AnnouncementPriority::Critical, "Critical".to_owned());
        buffer.announce(AnnouncementPriority::Medium, "Medium".to_owned());

        let announcements = buffer.drain_announcements();

        // Critical should be first
        assert_eq!(announcements[0], "Critical");
        assert_eq!(announcements[1], "Medium");
        assert_eq!(announcements[2], "Low priority");
    }

    #[test]
    fn test_context_description() {
        let desc = describe_context(NavigationContext::PromptInput);
        assert!(desc.contains("prompt"));
        assert!(desc.contains("Ctrl+Enter"));
    }

    #[test]
    fn test_progress_description() {
        let desc = describe_progress(5, 10, "Processing");
        assert!(desc.contains("Processing"));
        assert!(desc.contains("5 of 10"));
        assert!(desc.contains("50%"));
    }

    #[test]
    fn test_screen_reader_context_builder() {
        let context = ScreenReaderContext::new(NavigationContext::Dialog)
            .content("Select an option")
            .action("Press Enter to confirm")
            .action("Press Escape to cancel")
            .state("Option 2 of 5 selected")
            .build();

        assert!(context.contains("Dialog"));
        assert!(context.contains("Select an option"));
        assert!(context.contains("Press Enter"));
        assert!(context.contains("Option 2 of 5"));
    }

    #[test]
    fn test_buffer_size_limit() {
        let mut buffer = ScreenReaderBuffer::new();

        // Add 100 announcements
        for i in 0..100 {
            buffer.announce(AnnouncementPriority::Low, format!("Message {}", i));
        }

        // Should have trimmed to 50
        assert!(buffer.announcements.len() <= 50);
    }
}
