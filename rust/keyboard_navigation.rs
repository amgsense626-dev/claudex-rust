//! Enhanced keyboard navigation for WCAG 2.1 compliance
//!
//! Provides:
//! - Focus management and tab order (WCAG 2.4.3)
//! - Skip links and navigation shortcuts (WCAG 2.4.1)
//! - Keyboard traps prevention (WCAG 2.1.2)
//! - Focus visible indicators (WCAG 2.4.7)

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashMap;

/// Navigation context - where the user currently is
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NavigationContext {
    /// Main prompt input area
    PromptInput,
    /// Transcript/history view
    Transcript,
    /// Suggestion menu
    SuggestionMenu,
    /// Help menu
    HelpMenu,
    /// Dialog/modal
    Dialog,
    /// Panel (tasks/teammates)
    Panel,
    /// Settings/configuration
    Settings,
    /// Search input
    Search,
}

/// Focusable element within a context
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusableElement {
    /// Unique identifier
    pub id: String,
    /// Display label for screen readers
    pub label: String,
    /// Context this element belongs to
    pub context: NavigationContext,
    /// Tab order index (lower = earlier)
    pub tab_index: usize,
    /// Whether element is currently enabled
    pub enabled: bool,
    /// Keyboard shortcut to jump to this element
    pub shortcut: Option<String>,
}

/// Focus manager for keyboard navigation
#[derive(Debug)]
pub struct FocusManager {
    /// Current navigation context
    current_context: NavigationContext,
    /// All focusable elements by context
    elements: HashMap<NavigationContext, Vec<FocusableElement>>,
    /// Currently focused element ID within context
    focused_id: Option<String>,
    /// Focus history for restoration
    history: Vec<(NavigationContext, Option<String>)>,
}

impl FocusManager {
    pub fn new() -> Self {
        Self {
            current_context: NavigationContext::PromptInput,
            elements: HashMap::new(),
            focused_id: None,
            history: Vec::new(),
        }
    }

    /// Register a focusable element
    pub fn register(&mut self, element: FocusableElement) {
        let context = element.context;
        self.elements
            .entry(context)
            .or_insert_with(Vec::new)
            .push(element);

        // Sort by tab_index
        if let Some(list) = self.elements.get_mut(&context) {
            list.sort_by_key(|e| e.tab_index);
        }
    }

    /// Change navigation context
    pub fn set_context(&mut self, context: NavigationContext) {
        // Save current state to history
        self.history.push((self.current_context, self.focused_id.clone()));

        self.current_context = context;
        self.focused_id = None;

        // Auto-focus first element in new context
        if let Some(elements) = self.elements.get(&context) {
            if let Some(first) = elements.iter().find(|e| e.enabled) {
                self.focused_id = Some(first.id.clone());
            }
        }
    }

    /// Restore previous navigation context
    pub fn restore_context(&mut self) -> bool {
        if let Some((context, focused_id)) = self.history.pop() {
            self.current_context = context;
            self.focused_id = focused_id;
            true
        } else {
            false
        }
    }

    /// Move focus to next element (Tab)
    pub fn focus_next(&mut self) -> Option<&FocusableElement> {
        let elements = self.elements.get(&self.current_context)?;
        if elements.is_empty() {
            return None;
        }

        let enabled: Vec<_> = elements.iter().filter(|e| e.enabled).collect();
        if enabled.is_empty() {
            return None;
        }

        let current_idx = if let Some(id) = &self.focused_id {
            enabled.iter().position(|e| &e.id == id).unwrap_or(0)
        } else {
            0
        };

        let next_idx = (current_idx + 1) % enabled.len();
        let next = enabled[next_idx];
        self.focused_id = Some(next.id.clone());
        Some(next)
    }

    /// Move focus to previous element (Shift+Tab)
    pub fn focus_previous(&mut self) -> Option<&FocusableElement> {
        let elements = self.elements.get(&self.current_context)?;
        if elements.is_empty() {
            return None;
        }

        let enabled: Vec<_> = elements.iter().filter(|e| e.enabled).collect();
        if enabled.is_empty() {
            return None;
        }

        let current_idx = if let Some(id) = &self.focused_id {
            enabled.iter().position(|e| &e.id == id).unwrap_or(0)
        } else {
            0
        };

        let prev_idx = if current_idx == 0 {
            enabled.len() - 1
        } else {
            current_idx - 1
        };

        let prev = enabled[prev_idx];
        self.focused_id = Some(prev.id.clone());
        Some(prev)
    }

    /// Get currently focused element
    pub fn current_focus(&self) -> Option<&FocusableElement> {
        let id = self.focused_id.as_ref()?;
        let elements = self.elements.get(&self.current_context)?;
        elements.iter().find(|e| &e.id == id)
    }

    /// Jump to element by ID
    pub fn focus_by_id(&mut self, id: &str) -> bool {
        if let Some(elements) = self.elements.get(&self.current_context) {
            if elements.iter().any(|e| e.id == id && e.enabled) {
                self.focused_id = Some(id.to_owned());
                return true;
            }
        }
        false
    }

    /// Jump to element by keyboard shortcut
    pub fn focus_by_shortcut(&mut self, shortcut: &str) -> bool {
        if let Some(elements) = self.elements.get(&self.current_context) {
            if let Some(element) = elements.iter().find(|e| {
                e.enabled && e.shortcut.as_deref() == Some(shortcut)
            }) {
                self.focused_id = Some(element.id.clone());
                return true;
            }
        }
        false
    }

    /// Get current navigation context
    pub fn context(&self) -> NavigationContext {
        self.current_context
    }

    /// Clear all registered elements (for context rebuild)
    pub fn clear_context(&mut self, context: NavigationContext) {
        self.elements.remove(&context);
        if self.current_context == context {
            self.focused_id = None;
        }
    }
}

impl Default for FocusManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Keyboard shortcut handler
#[derive(Debug)]
pub struct ShortcutHandler {
    /// Registered shortcuts: key -> (label, callback_id)
    shortcuts: HashMap<String, (String, String)>,
}

impl ShortcutHandler {
    pub fn new() -> Self {
        Self {
            shortcuts: HashMap::new(),
        }
    }

    /// Register a keyboard shortcut
    pub fn register(&mut self, key: &str, label: &str, callback_id: &str) {
        self.shortcuts.insert(
            key.to_owned(),
            (label.to_owned(), callback_id.to_owned()),
        );
    }

    /// Check if key event matches a registered shortcut
    pub fn matches(&self, event: &KeyEvent) -> Option<(&str, &str)> {
        let key_str = format_key_event(event);
        self.shortcuts
            .get(&key_str)
            .map(|(label, id)| (label.as_str(), id.as_str()))
    }

    /// Get all registered shortcuts
    pub fn all(&self) -> Vec<(&str, &str, &str)> {
        self.shortcuts
            .iter()
            .map(|(key, (label, id))| (key.as_str(), label.as_str(), id.as_str()))
            .collect()
    }

    /// Get shortcuts for display (grouped by category)
    pub fn for_display(&self) -> Vec<(String, String)> {
        let mut result: Vec<_> = self.shortcuts
            .iter()
            .map(|(key, (label, _))| (format_key_display(key), label.clone()))
            .collect();
        result.sort();
        result
    }
}

impl Default for ShortcutHandler {
    fn default() -> Self {
        Self::new()
    }
}

/// Format KeyEvent as string for matching
fn format_key_event(event: &KeyEvent) -> String {
    let mut parts = Vec::new();

    if event.modifiers.contains(KeyModifiers::CONTROL) {
        parts.push("ctrl");
    }
    if event.modifiers.contains(KeyModifiers::ALT) {
        parts.push("alt");
    }
    if event.modifiers.contains(KeyModifiers::SHIFT) {
        parts.push("shift");
    }

    let key = match event.code {
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Enter => "enter".to_owned(),
        KeyCode::Tab => "tab".to_owned(),
        KeyCode::Esc => "esc".to_owned(),
        KeyCode::Backspace => "backspace".to_owned(),
        KeyCode::Delete => "delete".to_owned(),
        KeyCode::Up => "up".to_owned(),
        KeyCode::Down => "down".to_owned(),
        KeyCode::Left => "left".to_owned(),
        KeyCode::Right => "right".to_owned(),
        KeyCode::Home => "home".to_owned(),
        KeyCode::End => "end".to_owned(),
        KeyCode::PageUp => "pageup".to_owned(),
        KeyCode::PageDown => "pagedown".to_owned(),
        KeyCode::F(n) => format!("f{}", n),
        _ => return String::new(),
    };

    parts.push(&key);
    parts.join("+")
}

/// Format key string for user display
fn format_key_display(key: &str) -> String {
    key.split('+')
        .map(|part| match part {
            "ctrl" => "Ctrl",
            "alt" => "Alt",
            "shift" => "Shift",
            "enter" => "Enter",
            "tab" => "Tab",
            "esc" => "Esc",
            "backspace" => "Backspace",
            "delete" => "Delete",
            "up" => "↑",
            "down" => "↓",
            "left" => "←",
            "right" => "→",
            "pageup" => "PgUp",
            "pagedown" => "PgDn",
            other => {
                // Capitalize single char
                if other.len() == 1 {
                    &other.to_uppercase()
                } else {
                    other
                }
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// Navigation hint for screen readers and keyboard users
#[derive(Clone, Debug)]
pub struct NavigationHint {
    /// Action description
    pub action: String,
    /// Keyboard shortcut
    pub keys: String,
    /// Context where this hint applies
    pub context: NavigationContext,
}

impl NavigationHint {
    /// Format as screen reader text
    pub fn to_screen_reader_text(&self) -> String {
        format!("{}: {}", self.action, self.keys)
    }

    /// Format for display
    pub fn to_display_text(&self) -> String {
        format!("{} ({})", self.action, format_key_display(&self.keys))
    }
}

/// Get default navigation hints for a context
pub fn default_hints(context: NavigationContext) -> Vec<NavigationHint> {
    match context {
        NavigationContext::PromptInput => vec![
            NavigationHint {
                action: "Submit".to_owned(),
                keys: "ctrl+enter".to_owned(),
                context,
            },
            NavigationHint {
                action: "Open help".to_owned(),
                keys: "?".to_owned(),
                context,
            },
            NavigationHint {
                action: "Toggle panel".to_owned(),
                keys: "ctrl+t".to_owned(),
                context,
            },
            NavigationHint {
                action: "View transcript".to_owned(),
                keys: "ctrl+o".to_owned(),
                context,
            },
        ],
        NavigationContext::Dialog => vec![
            NavigationHint {
                action: "Close".to_owned(),
                keys: "esc".to_owned(),
                context,
            },
            NavigationHint {
                action: "Next option".to_owned(),
                keys: "tab".to_owned(),
                context,
            },
            NavigationHint {
                action: "Previous option".to_owned(),
                keys: "shift+tab".to_owned(),
                context,
            },
            NavigationHint {
                action: "Select".to_owned(),
                keys: "enter".to_owned(),
                context,
            },
        ],
        NavigationContext::SuggestionMenu => vec![
            NavigationHint {
                action: "Next suggestion".to_owned(),
                keys: "down".to_owned(),
                context,
            },
            NavigationHint {
                action: "Previous suggestion".to_owned(),
                keys: "up".to_owned(),
                context,
            },
            NavigationHint {
                action: "Accept".to_owned(),
                keys: "tab".to_owned(),
                context,
            },
            NavigationHint {
                action: "Dismiss".to_owned(),
                keys: "esc".to_owned(),
                context,
            },
        ],
        NavigationContext::Transcript => vec![
            NavigationHint {
                action: "Scroll up".to_owned(),
                keys: "up".to_owned(),
                context,
            },
            NavigationHint {
                action: "Scroll down".to_owned(),
                keys: "down".to_owned(),
                context,
            },
            NavigationHint {
                action: "Back to prompt".to_owned(),
                keys: "ctrl+o".to_owned(),
                context,
            },
        ],
        NavigationContext::HelpMenu => vec![
            NavigationHint {
                action: "Close".to_owned(),
                keys: "?".to_owned(),
                context,
            },
            NavigationHint {
                action: "Scroll".to_owned(),
                keys: "up/down".to_owned(),
                context,
            },
        ],
        NavigationContext::Panel => vec![
            NavigationHint {
                action: "Next item".to_owned(),
                keys: "down".to_owned(),
                context,
            },
            NavigationHint {
                action: "Previous item".to_owned(),
                keys: "up".to_owned(),
                context,
            },
            NavigationHint {
                action: "Toggle panel".to_owned(),
                keys: "ctrl+t".to_owned(),
                context,
            },
        ],
        NavigationContext::Search => vec![
            NavigationHint {
                action: "Search".to_owned(),
                keys: "enter".to_owned(),
                context,
            },
            NavigationHint {
                action: "Cancel".to_owned(),
                keys: "esc".to_owned(),
                context,
            },
            NavigationHint {
                action: "Previous match".to_owned(),
                keys: "ctrl+p".to_owned(),
                context,
            },
            NavigationHint {
                action: "Next match".to_owned(),
                keys: "ctrl+n".to_owned(),
                context,
            },
        ],
        NavigationContext::Settings => vec![
            NavigationHint {
                action: "Save".to_owned(),
                keys: "ctrl+s".to_owned(),
                context,
            },
            NavigationHint {
                action: "Cancel".to_owned(),
                keys: "esc".to_owned(),
                context,
            },
            NavigationHint {
                action: "Next field".to_owned(),
                keys: "tab".to_owned(),
                context,
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_focus_manager_tab_order() {
        let mut manager = FocusManager::new();

        manager.register(FocusableElement {
            id: "first".to_owned(),
            label: "First".to_owned(),
            context: NavigationContext::Dialog,
            tab_index: 1,
            enabled: true,
            shortcut: None,
        });

        manager.register(FocusableElement {
            id: "second".to_owned(),
            label: "Second".to_owned(),
            context: NavigationContext::Dialog,
            tab_index: 2,
            enabled: true,
            shortcut: None,
        });

        manager.set_context(NavigationContext::Dialog);

        assert_eq!(manager.current_focus().unwrap().id, "first");

        manager.focus_next();
        assert_eq!(manager.current_focus().unwrap().id, "second");

        manager.focus_next(); // Wraps around
        assert_eq!(manager.current_focus().unwrap().id, "first");
    }

    #[test]
    fn test_shortcut_handler() {
        let mut handler = ShortcutHandler::new();
        handler.register("ctrl+s", "Save", "save_action");

        let event = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        let result = handler.matches(&event);

        assert!(result.is_some());
        let (label, id) = result.unwrap();
        assert_eq!(label, "Save");
        assert_eq!(id, "save_action");
    }

    #[test]
    fn test_key_display_formatting() {
        assert_eq!(format_key_display("ctrl+s"), "Ctrl+S");
        assert_eq!(format_key_display("ctrl+shift+up"), "Ctrl+Shift+↑");
        assert_eq!(format_key_display("alt+enter"), "Alt+Enter");
    }

    #[test]
    fn test_context_restoration() {
        let mut manager = FocusManager::new();

        manager.register(FocusableElement {
            id: "input1".to_owned(),
            label: "Input 1".to_owned(),
            context: NavigationContext::PromptInput,
            tab_index: 1,
            enabled: true,
            shortcut: None,
        });

        manager.set_context(NavigationContext::Dialog);
        assert_eq!(manager.context(), NavigationContext::Dialog);

        assert!(manager.restore_context());
        assert_eq!(manager.context(), NavigationContext::PromptInput);
    }
}
