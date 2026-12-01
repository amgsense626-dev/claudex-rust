//! Shared visual rules for the inline TUI.
//!
//! The renderer keeps its low-level wrapping and paint machinery separate from
//! these decisions. This module owns the breakpoints, horizontal rhythm and
//! semantic colour roles used by the composer, progress rows and transcript so
//! those surfaces do not each invent their own threshold or palette token.

use ratatui::style::{Modifier, Style};

use crate::tty::{TranscriptKind, theme::Theme};

/// Below this width the TUI keeps only the controls needed to type and act.
pub(super) const COMPACT_MAX_WIDTH: u16 = 47;
/// Wide terminals get roomier metadata and full status labels.
pub(super) const WIDE_MIN_WIDTH: u16 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ViewportClass {
    Compact,
    Standard,
    Wide,
}

impl ViewportClass {
    pub(super) fn from_width(width: u16) -> Self {
        match width {
            0..=COMPACT_MAX_WIDTH => Self::Compact,
            WIDE_MIN_WIDTH.. => Self::Wide,
            _ => Self::Standard,
        }
    }

    pub(super) fn is_compact(self) -> bool {
        self == Self::Compact
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MessageRole {
    User,
    Assistant,
    Tool,
    Thinking,
}

/// Primary text keeps the terminal's default foreground and emphasis.
pub(super) fn primary_text(theme: &Theme) -> Style {
    theme.style("text").unwrap_or_default()
}

/// Secondary text is readable metadata, not decoration.
pub(super) fn secondary_text(theme: &Theme) -> Style {
    theme.style("inactive").unwrap_or_default()
}

/// Interactive accents use the palette's suggestion colour.
pub(super) fn interactive_text(theme: &Theme) -> Style {
    theme.style("suggestion").unwrap_or_default()
}

/// Message markers carry identity while their bodies stay readable.
pub(super) fn message_marker(theme: &Theme, role: MessageRole) -> Style {
    match role {
        MessageRole::User => interactive_text(theme).add_modifier(Modifier::BOLD),
        MessageRole::Assistant => theme.style("claude").unwrap_or_default(),
        MessageRole::Tool => theme.style("professionalBlue").unwrap_or_default(),
        MessageRole::Thinking => theme.style("permission").unwrap_or_default(),
    }
}

/// A tool marker changes once its paired result has terminal state.
pub(super) fn tool_marker(theme: &Theme, success: Option<bool>) -> Style {
    match success {
        Some(true) => theme.style("success").unwrap_or_default(),
        Some(false) => theme.style("error").unwrap_or_default(),
        None => message_marker(theme, MessageRole::Tool),
    }
}

/// A single horizontal inset used by the composer and transient status area.
pub(in crate::tty) fn content_inset(width: u16) -> usize {
    if width < 18 {
        0
    } else if ViewportClass::from_width(width).is_compact() {
        1
    } else {
        2
    }
}

/// Compact terminals trade editor decoration for conversation rows.
pub(super) fn show_editor_frame(width: u16) -> bool {
    width >= 40
}

/// Progress is deliberately capped lower on narrow terminals.
pub(super) fn progress_row_budget(width: u16) -> usize {
    if ViewportClass::from_width(width).is_compact() {
        2
    } else {
        3
    }
}

/// Optional labels such as "Ready" and the submit affordance appear only after
/// the composer has enough room for the current mode and interrupt control.
pub(super) fn show_full_status_labels(width: u16) -> bool {
    width >= 64
}

/// Whether a blank row should separate two visible transcript blocks.
///
/// Tool output stays attached to its call. User turns, assistant replies and
/// recovered tool failures form the larger conversation rhythm.
pub(super) fn needs_block_gap(previous: TranscriptKind, next: TranscriptKind) -> bool {
    match next {
        TranscriptKind::User => previous != TranscriptKind::System,
        TranscriptKind::Assistant => {
            matches!(
                previous,
                TranscriptKind::User
                    | TranscriptKind::ToolResult
                    | TranscriptKind::Thinking
                    | TranscriptKind::System
            )
        }
        TranscriptKind::Thinking | TranscriptKind::System => {
            matches!(
                previous,
                TranscriptKind::Assistant | TranscriptKind::ToolResult | TranscriptKind::User
            )
        }
        TranscriptKind::ToolUse | TranscriptKind::GroupedToolUse | TranscriptKind::ToolResult => {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_classes_match_the_layout_contract() {
        assert_eq!(ViewportClass::from_width(0), ViewportClass::Compact);
        assert_eq!(
            ViewportClass::from_width(COMPACT_MAX_WIDTH),
            ViewportClass::Compact
        );
        assert_eq!(
            ViewportClass::from_width(COMPACT_MAX_WIDTH + 1),
            ViewportClass::Standard
        );
        assert_eq!(
            ViewportClass::from_width(WIDE_MIN_WIDTH - 1),
            ViewportClass::Standard
        );
        assert_eq!(
            ViewportClass::from_width(WIDE_MIN_WIDTH),
            ViewportClass::Wide
        );
    }

    #[test]
    fn narrow_frames_remove_decoration_before_content() {
        assert_eq!(content_inset(1), 0);
        assert_eq!(content_inset(18), 1);
        assert_eq!(content_inset(80), 2);
        assert!(!show_editor_frame(32));
        assert!(show_editor_frame(80));
        assert_eq!(progress_row_budget(32), 2);
        assert_eq!(progress_row_budget(80), 3);
        assert!(!show_full_status_labels(47));
        assert!(show_full_status_labels(80));
    }

    #[test]
    fn transcript_gaps_follow_conversation_blocks_not_tool_pairs() {
        assert!(needs_block_gap(
            TranscriptKind::User,
            TranscriptKind::Assistant
        ));
        assert!(needs_block_gap(
            TranscriptKind::ToolResult,
            TranscriptKind::Assistant
        ));
        assert!(!needs_block_gap(
            TranscriptKind::ToolUse,
            TranscriptKind::ToolResult
        ));
        assert!(!needs_block_gap(
            TranscriptKind::Assistant,
            TranscriptKind::ToolUse
        ));
    }
}
