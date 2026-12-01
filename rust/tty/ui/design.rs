//! Shared visual rules for the inline TUI.
//!
//! The renderer keeps its low-level wrapping and paint machinery separate from
//! these decisions. This module owns the breakpoints, horizontal rhythm and
//! semantic colour roles used by the composer, progress rows and transcript so
//! those surfaces do not each invent their own threshold or palette token.

use std::time::Instant;

use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};

use super::{Rendered, ellipsis_style_for, trim_line_with_style};
use crate::tty::{
    InteractiveState, TOOL_PROGRESS_LINE_BUDGET, TranscriptKind, theme::Theme, truncate_to_width,
};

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

/// Running tools share one visual rail: an animated accent glyph, a readable
/// tool name and a quiet elapsed time. Compact terminals show fewer calls.
///
/// This lives beside [`progress_row_budget`] so the row count and the rows
/// themselves cannot drift: the budget this function spends is the same one
/// the layout subtracts from the viewport.
pub(super) fn progress_lines(
    state: &InteractiveState,
    now: Instant,
    width: u16,
) -> Vec<Line<'static>> {
    let room = usize::from(width.max(1));
    let indent = content_inset(width);
    let budget = progress_row_budget(width).min(TOOL_PROGRESS_LINE_BUDGET);
    let mut active: Vec<_> = state.progress.active().iter().rev().take(budget).collect();
    active.reverse();
    let mut lines = Vec::with_capacity(active.len() + 1);
    for entry in &active {
        let glyph = if room >= indent + 3 {
            "◇ ".to_owned()
        } else {
            String::new()
        };
        let name = entry.tool_name.trim();
        let name = if name.is_empty() { "Tool" } else { name };
        let elapsed = format!(" · {:.0}s", entry.elapsed(now));
        let glyph_width = Span::raw(glyph.as_str()).width();
        let name_room = room
            .saturating_sub(indent + glyph_width + Span::raw(elapsed.as_str()).width())
            .max(1);
        let visible_name = truncate_to_width(name, name_room);
        let used = indent + glyph_width + Span::raw(visible_name.as_str()).width();
        let elapsed = if used + Span::raw(elapsed.as_str()).width() <= room {
            elapsed
        } else {
            String::new()
        };
        let line = Line::from(vec![
            Span::raw(" ".repeat(indent)),
            Span::styled(glyph, message_marker(&state.theme, MessageRole::Tool)),
            Span::styled(
                visible_name,
                primary_text(&state.theme).add_modifier(Modifier::BOLD),
            ),
            Span::styled(elapsed, secondary_text(&state.theme)),
        ]);
        lines.push(trim_line_with_style(
            &line,
            room,
            ellipsis_style_for(&state.theme),
        ));
    }
    let hidden = state.progress.len().saturating_sub(active.len());
    if hidden > 0 {
        lines.push(trim_line_with_style(
            &Line::from(Span::styled(
                format!("{}… {hidden} more running", " ".repeat(indent)),
                secondary_text(&state.theme),
            )),
            room,
            ellipsis_style_for(&state.theme),
        ));
    }
    lines
}

/// The shared shell every inline modal is painted through.
///
/// `body` is rendered to the content width (`width - inset`) and then shifted
/// onto the modal's left edge, so a dialog can no longer invent its own inset.
/// When `rule` is `Some`, the blank row and full-width rule doge's `Pane` draws
/// above a modal are prepended in the same place for every surface.
pub(in crate::tty) fn modal_shell(
    width: u16,
    inset: u16,
    rule: Option<Style>,
    body: impl FnOnce(u16) -> Rendered,
) -> Rendered {
    let inner = width.saturating_sub(inset).max(1);
    let rendered = indent_rendered(body(inner), width, inset);
    match rule {
        Some(style) => prepend_rule(rendered, width, style),
        None => rendered,
    }
}

/// Prefix a dialog with the two rows doge's modal pane adds above it:
/// one blank and a full-width rule.
fn prepend_rule(mut rendered: Rendered, width: u16, style: Style) -> Rendered {
    let height = rendered.buffer.area.height.saturating_add(2);
    let area = Rect::new(0, 0, width.max(1), height);
    let mut buffer = Buffer::empty(area);
    Paragraph::new(Line::from(Span::styled(
        "\u{2500}".repeat(usize::from(area.width)),
        style,
    )))
    .render(Rect::new(0, 1, area.width, 1), &mut buffer);
    for y in 0..rendered.buffer.area.height {
        for x in 0..rendered.buffer.area.width {
            if let Some(cell) = rendered.buffer.cell(Position::new(x, y)) {
                if let Some(target) = buffer.cell_mut(Position::new(x, y + 2)) {
                    *target = cell.clone();
                }
            }
        }
    }
    rendered.buffer = buffer;
    rendered.caret = rendered.caret.map(|(x, y)| (x, y.saturating_add(2)));
    rendered.focus_row = rendered.focus_row.map(|row| row + 2);
    rendered
}

fn indent_rendered(mut rendered: Rendered, width: u16, indent: u16) -> Rendered {
    if indent == 0 {
        return rendered;
    }
    let height = rendered.buffer.area.height;
    let area = Rect::new(0, 0, width.max(1), height.max(1));
    let mut buffer = Buffer::empty(area);
    for y in 0..height {
        for x in 0..rendered.buffer.area.width {
            if let Some(cell) = rendered.buffer.cell(Position::new(x, y))
                && let Some(target) = buffer.cell_mut(Position::new(x + indent, y))
            {
                *target = cell.clone();
            }
        }
    }
    rendered.buffer = buffer;
    rendered.caret = rendered.caret.map(|(x, y)| (x + indent, y));
    rendered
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
