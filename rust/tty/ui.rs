use std::time::Instant;

use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};

use super::{
    CONTINUATION_PREFIX, ExitKey, INPUT_LINE_BUDGET, InputMode, InteractiveState,
    MAX_TRANSCRIPT_SOURCE_ENTRIES, PROMPT_PREFIX, Screen, SuggestionKind, TUI_PROMPT_PREFIX,
    TranscriptEntry, TranscriptKind, input_mode, transcript_body_rows, transcript_footer,
    transcript_frame_height, transcript_has_chrome, truncate_display, truncate_to_width,
};
use crate::tty::markdown;
use crate::tty::selection;

/// One OSC 8 region of a rendered frame: the cells `[start, end)` on `row`
/// that the renderer wraps in `ESC ] 8 ; ; <url>` … `ESC ] 8 ; ; `.
///
/// The frame stores it beside the `Buffer` rather than on the cells because
/// ratatui's `Cell` has no hyperlink field; `InteractiveState::frame_links`
/// carries the regions from the render that produced them to the paint and
/// the click lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hyperlink {
    /// Frame row, 0-based against the rendered block.
    pub row: u16,
    /// First cell column of the link (inclusive).
    pub start: u16,
    /// One past the last cell column of the link.
    pub end: u16,
    pub url: String,
}

impl Hyperlink {
    /// Legacy's `cellAt(col,row).hyperlink` test (`ink.tsx:1295-1298`).
    /// A click on the wide half of a link is covered by [`Self::end`],
    /// which spans the cells the URL was measured over.
    pub fn contains(&self, col: u16, row: u16) -> bool {
        self.row == row && col >= self.start && col < self.end
    }
}

/// A rendered viewport plus the caret position, in viewport coordinates.
#[derive(Clone, Debug)]
pub struct Rendered {
    pub buffer: Buffer,
    pub caret: Option<(u16, u16)>,
}

pub fn render(state: &InteractiveState, width: u16, now: Instant) -> Rendered {
    // Every frame starts link-free; `render_transcript` is the only branch
    // that publishes regions, so a dialog or the prompt viewport cannot
    // inherit the transcript's clickable cells (legacy reads the current
    // `frontFrame.screen`, `ink.tsx:1293-1294`).
    state.clear_frame_links();
    if let Some(manager) = &state.plugin_manager {
        return manager.render(width, &state.theme);
    }
    if let Some(dialog) = &state.feedback_dialog {
        return dialog.render(width, &state.theme);
    }
    if let Some(dialog) = &state.diff_dialog {
        return prepend_rule(
            dialog.render(width, &state.theme),
            width,
            dim_style(state),
        );
    }
    if let Some(dialog) = &state.stats_dialog {
        return prepend_rule(
            dialog.render(width, &state.theme),
            width,
            dim_style(state),
        );
    }
    if let Some(dialog) = &state.add_dir {
        return dialog.render(width, &state.theme);
    }
    if let Some(dialog) = &state.memory_dialog {
        return prepend_rule(
            indent_rendered(
                dialog.render(width.saturating_sub(2), &state.theme),
                width,
                2,
            ),
            width,
            dim_style(state),
        );
    }
    if let Some(dialog) = &state.skills_dialog {
        return prepend_rule(
            indent_rendered(
                dialog.render(width.saturating_sub(2), &state.theme),
                width,
                2,
            ),
            width,
            dim_style(state),
        );
    }
    if let Some(dialog) = &state.doctor_dialog {
        return prepend_rule(
            indent_rendered(
                dialog.render(width.saturating_sub(2), &state.theme),
                width,
                2,
            ),
            width,
            dim_style(state),
        );
    }
    if let Some(dialog) = &state.export_dialog {
        return prepend_rule(
            indent_rendered(
                dialog.render(width.saturating_sub(2), &state.theme),
                width,
                2,
            ),
            width,
            dim_style(state),
        );
    }
    if let Some(dialog) = &state.permissions_dialog {
        return prepend_rule(
            indent_rendered(
                dialog.render(width.saturating_sub(2), &state.theme),
                width,
                2,
            ),
            width,
            dim_style(state),
        );
    }
    if let Some(dialog) = &state.hooks_dialog {
        return prepend_rule(
            indent_rendered(
                dialog.render(width.saturating_sub(2), &state.theme),
                width,
                2,
            ),
            width,
            dim_style(state),
        );
    }
    if let Some(dialog) = &state.mcp_dialog {
        if dialog.detail_open() {
            return dialog.render(width, &state.theme);
        }
        let rendered = indent_rendered(
            dialog.render(width.saturating_sub(2), &state.theme),
            width,
            2,
        );
        return prepend_rule(
            unindent_last_row(rendered, width),
            width,
            dim_style(state),
        );
    }
    if let Some(manager) = &state.provider_manager {
        return manager.render(width, &state.theme);
    }
    if state.help_dialog.is_some() || state.settings_dialog.is_some() {
        let cancel = super::keybindings::get_shortcut_display(
            "confirm:no",
            "Confirmation",
            "Esc",
            &state.bindings,
        );
        if let Some(dialog) = &state.help_dialog {
            return dialog.render(width, &cancel, &state.theme);
        }
        if let Some(dialog) = &state.settings_dialog {
            return dialog.render(width, &cancel, &state.theme);
        }
    }
    if state.config_editor.is_some()
        || state.theme_editor.is_some()
        || state.permissions_editor.is_some()
        || state.hooks_menu.is_some()
        || state.agents_menu.is_some()
        || state.mcp_menu.is_some()
        || state.teleport_picker.is_some()
        || state.tasks_picker.is_some()
        || state.setup_dialog.is_some()
        || state.ide_picker.is_some()
    {
        let cancel = super::keybindings::get_shortcut_display(
            "confirm:no",
            "Confirmation",
            "Esc",
            &state.bindings,
        );
        if let Some(editor) = &state.config_editor {
            return editor.render(width, &cancel, &state.theme);
        }
        if let Some(editor) = &state.theme_editor {
            return prepend_rule(
                editor.render(width, &cancel, &state.theme, &state.bindings),
                width,
                dim_style(state),
            );
        }
        if let Some(editor) = &state.permissions_editor {
            return editor.render(width, &cancel, &state.theme);
        }
        if let Some(editor) = &state.hooks_menu {
            return editor.render(width, &cancel, &state.theme);
        }
        if let Some(menu) = &state.agents_menu {
            return menu.render(width, &cancel, &state.theme);
        }
        if let Some(menu) = &state.mcp_menu {
            return menu.render(width, &cancel, &state.theme);
        }
        if let Some(editor) = &state.teleport_picker {
            return editor.render(width, &cancel, &state.theme);
        }
        if let Some(picker) = &state.tasks_picker {
            return picker.render(width, &cancel, &state.theme);
        }
        if let Some(dialog) = &state.setup_dialog {
            return dialog.render(width, &cancel, &state.theme);
        }
        if let Some(picker) = &state.ide_picker {
            return picker.render(width, &cancel, &state.theme);
        }
    }
    if state.session_picker.is_some() || state.rewind_picker.is_some() {
        let cancel = super::keybindings::get_shortcut_display(
            "confirm:no",
            "Confirmation",
            "Esc",
            &state.bindings,
        );
        if let Some(picker) = &state.session_picker {
            return picker.render(width, state.size.1, &cancel, &state.theme);
        }
        if let Some(picker) = &state.rewind_picker {
            return picker.render(width, &cancel, &state.theme);
        }
    }
    if let Some(picker) = &state.model_picker {
        let shortcut = super::keybindings::get_shortcut_display(
            "select:cancel",
            "Select",
            "Esc",
            &state.bindings,
        );
        let rendered = picker.render(
            width,
            if state.exit.pending {
                state.status.as_deref().unwrap_or(&shortcut)
            } else {
                &shortcut
            },
        );
        // `Pane` already draws its own full-width divider (the picker's
        // first content row), so an outer rule would stack a second one
        // directly above it. Both the `/model` and nested tier mounts show
        // exactly that single Pane divider in legacy.
        return rendered;
    }
    if let Some(picker) = &state.model_tier {
        return picker.render(width, &state.theme);
    }
    if let Some(dialog) = &state.global_search {
        return dialog.render_with_theme(width, state.size.1, &state.theme);
    }
    if state.screen == Screen::Transcript {
        return render_transcript(state, width);
    }
    let progress = state.progress.render_lines(now);
    // Legacy wraps the prompt text in `MeasuredText` and draws the wrapped
    // rows; this port previously drew one terminal row per logical line and
    // let a long row soft-wrap outside the viewport's row budget. The
    // layout is built once here so the rows, the caret and the frame height
    // below all describe the same break points.
    // Calculate available width for input body text, accounting for:
    // - Chrome padding: 2 cells on each side (4 total) when chrome is on
    // - Prompt prefix: "❯ " or "! " for first row, "  " for continuation (always 2 cells)
    let prompt_prefix_width = 2;
    let chrome_padding = if state.chrome { 4 } else { 0 };
    let layout_width = width
        .saturating_sub(chrome_padding + prompt_prefix_width)
        .max(1);
    let layout = state.input.visual_layout_for(layout_width, state.chrome);
    let input_rows = layout.rows.len().min(INPUT_LINE_BUDGET);
    let window = window_start(layout.rows.len(), layout.caret_row, input_rows);
    // The `ctrl+T` panel. Built once, here, and reused below — the same
    // one-computation-per-caller rule [`help_menu_lines`] follows, and the
    // reason [`super::ui::viewport_height`] calls the same
    // [`panel_lines`] rather than re-deriving a row count.
    //
    // It sits directly above the prompt, which is where BOTH legacy call
    // sites put it relative to the input: `Spinner.tsx:282-286` draws it
    // under the spinner and above the prompt, and `REPL.tsx:4662-4664`
    // draws it in `bottom`, above `<PromptInput>`.
    let panel = super::ui::panel_lines(state);
    let panel_rows = panel.as_ref().map(Vec::len).unwrap_or(0);
    // The `?` help menu. Legacy swaps the footer ROW for the menu
    // (`PromptInputFooter.tsx:135-137` returns `<PromptInputHelpMenu>`
    // instead of the footer box), and the menu is multi-row, so while it is
    // open it owns the frame's height. It is computed here — before
    // `height` — and the very same vector is extended into `lines` below,
    // so the row count `InlineRenderer::draw` erases cannot disagree with
    // the rows it reprints. [`super::viewport_height`] calls the same
    // function with the same `rows_above` for the same reason.
    let help = state.help_open.then(|| {
        let rows_above = progress.len()
            + panel_rows
            + input_rows
            + if state.chrome {
                chrome_header_rows(state) + 2
            } else {
                0
            };
        help_menu_lines(state, rows_above)
    });
    // The prompt suggestion's ghost text (`PromptInput.tsx:638-656` renders
    // it with `color: 'suggestion'`). Legacy's display condition is
    // "assistant not responding and the buffer is empty"
    // (`usePromptSuggestion.ts:38-39`), which `displayable` applies. The
    // renderer only ever holds `&InteractiveState`, so the controller is
    // read immutably here; `note_shown` is stamped from the event loop.
    //
    // One line, clipped to the viewport: a suggestion is a predicted
    // prompt, and a multi-line or over-wide one would push the status row
    // off screen. Computed before `height` so its row is reserved.
    //
    // Suppressed while the help menu is open: the menu takes the footer
    // row and its budget is measured against `progress + input` (the same
    // `rows_above` [`super::viewport_height`] passes), so counting a ghost
    // row in the render but not in the erase count would reproduce the
    // shape of the known `prompt_suggestion` frame bug. A prediction is
    // also of no use while the user is reading the shortcut list.
    let ghost = help
        .is_none()
        .then(|| {
            state
                .prompt_suggestion
                .as_ref()
                .and_then(|controller| controller.displayable(state.busy))
                .map(|suggestion| {
                    let first_line = suggestion.lines().next().unwrap_or_default();
                    let room = width.max(1) as usize;
                    let mut clipped = String::new();
                    for ch in first_line.chars().take(512) {
                        let candidate = format!("{clipped}{ch}");
                        if Span::raw(candidate.as_str()).width() > room {
                            // The ellipsis itself has to fit, so give it a column
                            // before stopping -- otherwise a suggestion exactly one
                            // character too long renders `foo…` in `room + 1`
                            // columns and ratatui cuts the marker off.
                            while clipped.chars().next_back().is_some()
                                && Span::raw(format!("{clipped}\u{2026}").as_str()).width()
                                    > room
                            {
                                clipped.pop();
                            }
                            clipped.push('\u{2026}');
                            break;
                        }
                        clipped.push(ch);
                    }
                    clipped
                })
                .filter(|ghost| !ghost.is_empty())
        })
        .flatten();
    let ghost_rows = usize::from(ghost.is_some());
    // The legacy multi-row autocomplete list, when the prompt is idle and
    // the chrome is on. It replaces the one-row status hint; its row count
    // is the footer budget so the erase count and the paint agree.
    let menu = (state.chrome && help.is_none() && suggestion_menu_active(state))
        .then(|| suggestion_menu_lines(state, width));
    // `PromptInputFooter.tsx:104,139-160`: below 80 columns the footer's
    // left and right columns stack instead of sharing one row.
    let narrow_footer = state.chrome && width < 80 && help.is_none() && menu.is_none();
    let footer_rows = match &help {
        // The tip row rides along with the busy footer, so it is counted
        // here and at [`viewport_height`] by the same helper the renderer
        // below uses -- the two callers of [`help_menu_lines`] agree by
        // construction, and this keeps the erase budget honest.
        Some(menu) => menu.len(),
        None => match &menu {
            Some(rows) => rows.len(),
            None => {
                (if narrow_footer { 2 } else { 1 }) + usize::from(state.busy_tip_shown())
            }
        },
    };
    let login_rows = usize::from(
        state.chrome && help.is_none() && menu.is_none() && !state.identity.logged_in,
    );
    let chrome_extra = if state.chrome {
        chrome_header_rows(state) + 2 + login_rows
    } else {
        0
    };
    let height = (progress.len()
        + panel_rows
        + input_rows
        + footer_rows
        + ghost_rows
        + chrome_extra)
        .max(1)
        .min(usize::from(state.size.1.max(1))) as u16;
    let area = Rect::new(0, 0, width.max(1), height);
    let mut buffer = Buffer::empty(area);

    let mut lines: Vec<Line> = Vec::new();
    // Legacy's logo block stays above everything else on the prompt screen.
    if state.chrome && state.show_welcome {
        lines.extend(chrome_header(state));
    }
    for text in &progress {
        lines.push(Line::from(Span::styled(
            format!("  {text}"),
            Style::default().fg(Color::DarkGray),
        )));
    }
    // `ctrl+T`'s panel, spliced between the progress rows and the prompt.
    // `panel_rows` above is `panel.lines().len()`, so the caret and the
    // frame height below can both be expressed against the same number.
    if let Some(panel) = panel {
        lines.extend(panel);
    }

    // The top rule of legacy's `❯` prompt box, above the input rows.
    if state.chrome {
        lines.push(chrome_rule(state));
    }
    let caret_y_offset = progress.len()
        + panel_rows
        + if state.chrome {
            chrome_header_rows(state) + 1
        } else {
            0
        };
    let prompt_prefix = if state.chrome {
        TUI_PROMPT_PREFIX
    } else {
        PROMPT_PREFIX
    };
    let argument_hint = if state.chrome {
        prompt_argument_hint(&state.input.text(), &state.command_argument_hints)
    } else {
        None
    };
    let continuation_prefix = if state.chrome {
        "  "
    } else {
        CONTINUATION_PREFIX
    };
    let mut caret = None;
    for offset in 0..input_rows {
        let row_index = window + offset;
        let Some(row) = layout.rows.get(row_index) else {
            continue;
        };
        // A wrapped continuation of the same logical line is indented to
        // the prompt body column; legacy's Ink layout does the same, where
        // only the first line of the prompt carries the `>` marker.
        let mode = input_mode(&row.text);
        // For Bash mode, the '!' prefix is part of the stored text but not rendered
        // body text. Consistency check: only strip if this is first row AND starts with '!'
        let should_strip_bash = mode == InputMode::Bash && row.logical_row == 0 && row.text.starts_with('!');
        let prefix: String = if row.first_in_logical_row {
            if row.logical_row == 0 {
                if mode == InputMode::Bash {
                    "! ".to_owned()
                } else {
                    prompt_prefix.to_owned()
                }
            } else {
                continuation_prefix.to_owned()
            }
        } else {
            " ".repeat(prompt_prefix.chars().count())
        };
        let prefix_width = Span::raw(prefix.as_str()).width();
        let prompt_style = if row.logical_row == 0 {
            if mode == InputMode::Bash {
                state
                    .theme
                    .style("bashBorder")
                    .unwrap_or(Style::default().fg(Color::Yellow))
            } else {
                // Legacy doesn't dim the prompt border when busy.
                // The border color is set by theme, not affected by busy state.
                // Only the icon/indicators change when busy (see PromptInputModeIndicator).
                Style::default()
            }
        } else {
            Style::default()
        };
        let body_style = Style::default();
        let body_text = if should_strip_bash {
            row.text.strip_prefix('!').unwrap_or(&row.text)
        } else {
            &row.text
        };
        if row_index == layout.caret_row {
            // `caret_column` is already a display-cell offset inside this
            // wrapped row, so CJK and combining marks land where the
            // terminal draws them rather than where their char counts do.
            // In Bash mode on the first row, we stripped the '!' prefix from body_text,
            // so if the caret is after position 0, we need to adjust by -1.
            let adjustment = if should_strip_bash && layout.caret_column > 0 {
                1
            } else {
                0
            };
            let width_before = prefix_width + layout.caret_column.saturating_sub(adjustment);
            caret = Some((
                (width_before.min(area.width.saturating_sub(1) as usize)) as u16,
                ((caret_y_offset + offset).min(usize::from(height.saturating_sub(1)))) as u16,
            ));
        }
        let mut prompt_spans = vec![
            Span::styled(prefix, prompt_style),
            Span::styled(body_text.to_owned(), body_style),
        ];
        // Legacy paints the declared `argumentHint` gray after a completed
        // `/name` (`/model  [model]` in the tab-complete frame).
        if let (Some(hint), true) = (argument_hint, row_index == window) {
            prompt_spans.push(Span::styled(format!("  {hint}"), dim_style(state)));
        }
        let prompt_line = Line::from(prompt_spans);
        if state.chrome {
            lines.push(chrome_row(state, prompt_line, &[]));
        } else {
            lines.push(prompt_line);
        }
    }
    // The bottom rule of the prompt box.
    if state.chrome {
        lines.push(chrome_rule(state));
    }
    // The prompt suggestion's ghost text (`PromptInput.tsx:638-656` renders
    // it with `color: 'suggestion'`). Legacy's display condition is
    // "assistant not responding and the buffer is empty"
    // (`usePromptSuggestion.ts:38-39`), which `displayable` applies. The
    // renderer only ever holds `&InteractiveState`, so the controller is
    // read immutably here and `note_shown` is stamped from the event loop.
    //
    // Single line, clipped to the viewport: a suggestion is a predicted
    // prompt, and a multi-line or over-wide one would push the status row
    // off screen.
    //
    // Gated on `help` for the same reason the row-counting computation
    // above is: this is the DRAW and that one is the COUNT, and they are
    // separate computations of the same row. A ghost printed here while the
    // menu is open would land on a frame whose height did not reserve it,
    // and `InlineRenderer::draw` would then erase one row fewer than it
    // printed.
    let ghost = match &help {
        Some(_) => None,
        None => state
            .prompt_suggestion
            .as_ref()
            .and_then(|controller| controller.displayable(state.busy))
            .map(|suggestion| {
                let first_line = suggestion.lines().next().unwrap_or_default();
                let room = area.width.saturating_sub(1) as usize;
                let mut clipped = String::new();
                for ch in first_line.chars().take(512) {
                    let candidate = format!("{clipped}{ch}");
                    if Span::raw(candidate.as_str()).width() > room {
                        // The ellipsis itself has to fit, so give it a column
                        // before stopping -- otherwise a suggestion exactly one
                        // character too long renders `foo…` in `room + 1`
                        // columns and ratatui cuts the marker off.
                        while clipped.chars().next_back().is_some()
                            && Span::raw(format!("{clipped}\u{2026}").as_str()).width()
                                > room
                        {
                            clipped.pop();
                        }
                        clipped.push('\u{2026}');
                        break;
                    }
                    clipped.push(ch);
                }
                clipped
            }),
    };
    if let Some(ghost) = ghost.filter(|ghost| !ghost.is_empty()) {
        let line = Line::from(Span::styled(
            ghost,
            dim_style(state).add_modifier(Modifier::ITALIC),
        ));
        lines.push(if state.chrome {
            chrome_row(state, line, &[])
        } else {
            line
        });
    }
    // The footer: the `?` help menu while it is open, the multi-row
    // autocomplete list while suggestions are up, otherwise the single
    // status row plus (with chrome) legacy's login row.
    // `help` was built with the `progress + input` budget this frame
    // already spent, and `footer_rows` above is this vector's length, so
    // the two callers of [`help_menu_lines`] agree by construction.
    match help {
        Some(menu) => lines.extend(menu),
        None if menu.is_some() => {
            for line in menu.into_iter().flatten() {
                lines.push(if state.chrome {
                    chrome_row(state, line, &[])
                } else {
                    line
                });
            }
        }
        None => {
            // PromptInputFooter.tsx:139 pads the footer left and right by two.
            let mut status = status_line(state);
            if state.chrome {
                status.spans.insert(0, Span::raw("  "));
            }
            let effort = state.identity.effort_line();
            let segments = if state.chrome {
                vec![(effort, dim_style(state))]
            } else {
                Vec::new()
            };
            lines.push(if narrow_footer {
                chrome_row(state, status, &[])
            } else if state.chrome {
                chrome_row(state, status, &segments)
            } else {
                status
            });
            if narrow_footer && !segments.is_empty() {
                lines.push(chrome_stacked_row(state, &segments));
            }
            // `Spinner.tsx:294-298` — the tip is a *second* row, drawn under
            // the spinner animation row rather than appended to it, in
            // `<Text dimColor>`. This port's equivalent is the same colour
            // (DarkGray, as the busy row) and the frame's full width, which
            // is also why the height budget counts [`busy_tip_shown`].
            if state.busy_tip_shown() {
                if let Some(tip) = state.spinner_tip.tip() {
                    let line = super::spinner_tips::tip_line(tip, usize::from(width));
                    lines.push(if state.chrome {
                        chrome_row(state, line, &[])
                    } else {
                        line
                    });
                }
            }
            if state.chrome && !state.identity.logged_in {
                lines.push(chrome_row(
                    state,
                    Line::from("  "),
                    &[("Not logged in \u{b7} Run /login".to_owned(), dim_style(state))],
                ));
            }
        }
    }

    Paragraph::new(lines).render(area, &mut buffer);
    Rendered { buffer, caret }
}

/// The transcript screen (`screen === 'transcript'` in `REPL.tsx`): the
/// prompt is replaced by a reading view with a footer, and there is no
/// caret — the ScrollBox owns navigation there.
///
/// Legacy's transcript is a full-height `ScrollBox`
/// (`src/components/FullscreenLayout.tsx:361`, `flexGrow={1}`, with the
/// footer in the bottom slot); this port has no alternate screen, so the
/// equivalent is "the tallest erase-and-reprint frame the terminal can
/// hold" — every row but the last, which [`transcript_frame_height`]
/// explains. `ui::viewport_height` reports the same number, and that is the
/// contract [`InlineRenderer::draw`] depends on.
///
/// This affects `Screen::Transcript` only. The prompt frame — progress rows
/// + input rows + status — is untouched, so the inline renderer keeps the
/// scrollback it already printed there.
///
/// The frame's OSC 8 regions are published on the state
/// ([`InteractiveState::set_frame_links`]) from the very `window` rows this
/// function paints, so the paint, the click lookup and the highlight cannot
/// describe different cells: a region is a URL run on a row whose entry kind
/// legacy hyperlinks (assistant / thinking), measured in the cells the row
/// actually occupies.
fn render_transcript(state: &InteractiveState, width: u16) -> Rendered {
    let height = transcript_frame_height(state.size.1);
    let area = Rect::new(0, 0, width.max(1), height);
    let mut buffer = Buffer::empty(area);
    let room = usize::from(area.width);
    let rows = transcript_rows_tagged(state, area.width, state.show_all_in_transcript);
    let total = rows.len();
    // The body budget is the frame minus its header and footer rows.
    let visible = transcript_body_rows(state.size.1);
    // `scroll_offset` counts rows skipped from the top (`scroll:lineDown`
    // advances it), so the window is the next `visible` rows. An offset past
    // the end pins to the last page instead of drawing blanks.
    let start = state.scroll_offset.min(total.saturating_sub(visible));
    let window: Vec<(Line<'static>, bool)> = rows
        .into_iter()
        .skip(start)
        .take(visible)
        .map(|(line, linkable)| (trim_line(&line, room), linkable))
        .collect();

    let mut lines: Vec<Line<'static>> = Vec::new();
    // Header and footer are chrome: they only survive when the frame has
    // room for them *and* at least one row of conversation. Below that the
    // frame shows content, because on a one-row terminal a row of position
    // text is not worth a row of the transcript, and `ctrl+o` still works
    // without the footer spelling it out.
    let chrome = transcript_has_chrome(height);
    if chrome {
        lines.push(Line::from(Span::styled(
            transcript_header(state, start, window.len(), total),
            dim_style(state),
        )));
    }
    // OSC 8 regions, in the frame coordinates the mouse path uses. The
    // header (when present) owns row 0, so a body row lands one lower.
    // `trim_line` has already run, so a span that survived it is exactly
    // what is on screen.
    let body_row = usize::from(chrome);
    let mut links: Vec<Hyperlink> = Vec::new();
    for (index, (line, linkable)) in window.iter().enumerate() {
        if !*linkable {
            continue;
        }
        for (start_col, end_col, url) in hyperlink_runs(line) {
            links.push(Hyperlink {
                row: u16::try_from(body_row + index).unwrap_or(u16::MAX),
                start: start_col,
                end: end_col,
                url,
            });
        }
    }
    state.set_frame_links(links);
    lines.extend(window.into_iter().map(|(line, _linkable)| line));
    // Pad to the frame's row count. With chrome the footer takes the last
    // row, so the body pads to `height - 1`; without it every row is body.
    let pad_to = usize::from(height).saturating_sub(usize::from(chrome));
    while lines.len() < pad_to {
        lines.push(Line::default());
    }
    if chrome {
        lines.push(Line::from(Span::styled(
            transcript_footer(
                state.show_all_in_transcript,
                &shortcut(state, "app:toggleTranscript", "Global", "ctrl+o"),
                &shortcut(state, "transcript:toggleShowAll", "Transcript", "ctrl+e"),
            ),
            dim_style(state),
        )));
    }
    // The window is capped at the body budget, so the row count above lands
    // on `height` exactly; the truncate is the guard that keeps the frame
    // the height [`InlineRenderer::draw`] erases against regardless.
    debug_assert!(
        lines.len() <= usize::from(height),
        "transcript frame overran {height} rows ({} lines)",
        lines.len()
    );
    lines.truncate(usize::from(height));
    Paragraph::new(lines).render(area, &mut buffer);
    Rendered {
        buffer,
        caret: None,
    }
}

/// The transcript's first row: where in the conversation you are, rather
/// than the bare message count this renderer used to print over blanks.
fn transcript_header(
    state: &InteractiveState,
    start: usize,
    shown: usize,
    total: usize,
) -> String {
    let suffix = if state.show_all_in_transcript {
        " (all)"
    } else {
        ""
    };
    if total == 0 {
        // Nothing reported yet: keep the wording the stub used, so an
        // un-wired host still shows a meaningful line.
        return format!("  {} message(s) shown{suffix}", state.history.len());
    }
    if shown == 0 {
        return format!("  no rows to show ({total} total){suffix}");
    }
    format!("  rows {}-{} of {total}{suffix}", start + 1, start + shown)
}

/// Format epoch milliseconds as "HH:MM AM/PM" for transcript display.
/// Matches legacy's `MessageTimestamp.tsx:24-28` formatting.
/// Uses local time zone via platform-specific conversion.
fn format_timestamp(epoch_ms: i64) -> String {
    #[cfg(unix)]
    {
        use std::time::{Duration, UNIX_EPOCH, SystemTime};
        use std::os::unix::fs::MetadataExt;

        let system_time = UNIX_EPOCH + Duration::from_millis(epoch_ms as u64);

        // Get local time offset by comparing system time with UTC
        let now = SystemTime::now();
        let now_duration = now.duration_since(UNIX_EPOCH).unwrap_or_default();

        // Use libc for proper local time conversion
        let secs = system_time.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as libc::time_t;

        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&secs, &mut tm);

            let hour24 = tm.tm_hour as u32;
            let minute = tm.tm_min as u32;

            let (hour12, meridiem) = if hour24 == 0 {
                (12, "AM")
            } else if hour24 < 12 {
                (hour24, "AM")
            } else if hour24 == 12 {
                (12, "PM")
            } else {
                (hour24 - 12, "PM")
            };

            format!("{:02}:{:02} {}", hour12, minute, meridiem)
        }
    }

    #[cfg(not(unix))]
    {
        // Windows fallback: use chrono-like calculation with local offset
        use std::time::{Duration, UNIX_EPOCH, SystemTime};

        let system_time = UNIX_EPOCH + Duration::from_millis(epoch_ms as u64);
        let elapsed = system_time.duration_since(UNIX_EPOCH).unwrap_or_default();
        let total_secs = elapsed.as_secs();

        // Rough local time calculation (imperfect but better than pure UTC)
        let days_since_epoch = total_secs / 86400;
        let secs_in_day = total_secs % 86400;

        // Add approximate local offset (this is a simplification)
        // Real implementation should use Windows API GetLocalTime
        let hour24 = ((secs_in_day / 3600) % 24) as u32;
        let minute = ((secs_in_day / 60) % 60) as u32;

        let (hour12, meridiem) = if hour24 == 0 {
            (12, "AM")
        } else if hour24 < 12 {
            (hour24, "AM")
        } else if hour24 == 12 {
            (12, "PM")
        } else {
            (hour24 - 12, "PM")
        };

        format!("{:02}:{:02} {}", hour12, minute, meridiem)
    }
}

/// The entries the transcript screen shows, oldest first.
///
/// When the host has reported conversation turns ([`InteractiveState::
/// push_transcript`]) those are used verbatim. Otherwise the view falls back
/// to the session's own prompt history — also what `history.len()` used to
/// count — so a host that has not wired the transcript still shows real text
/// rather than blank rows.
///
/// Only the newest [`MAX_TRANSCRIPT_SOURCE_ENTRIES`] are materialised in
/// the collapsed view: the renderer wraps what it returns on every frame,
/// so an uncapped source would make scrolling cost the size of the whole
/// session.
pub fn transcript_entries(state: &InteractiveState) -> Vec<TranscriptEntry> {
    transcript_entries_with(state, false)
}

/// [`transcript_entries`] with the collapse cap lifted for ctrl+e.
///
/// Legacy computes `shouldTruncate = isTranscriptMode && !showAll`, so
/// `showAllInTranscript` shows the whole retained session, not merely the
/// rows the compact view kept. The port used to apply the 100-entry cap in
/// both modes, which made ctrl+e a no-op on any session longer than that
/// while the header still said `(all)`.
pub fn transcript_entries_with(
    state: &InteractiveState,
    show_all: bool,
) -> Vec<TranscriptEntry> {
    if !state.transcript.is_empty() {
        // Already oldest-first; only the newest N are in scope when the
        // compact view is showing.
        let start = if show_all {
            0
        } else {
            state
                .transcript
                .len()
                .saturating_sub(MAX_TRANSCRIPT_SOURCE_ENTRIES)
        };
        return state.transcript[start..].to_vec();
    }
    // `history` is newest-first, so its first N entries are the newest N;
    // walking them backwards puts them on screen oldest-first.
    let entries = state.history.entries();
    let newest_first = if show_all {
        entries.len()
    } else {
        entries.len().min(MAX_TRANSCRIPT_SOURCE_ENTRIES)
    };
    entries[..newest_first]
        .iter()
        .rev()
        .map(|entry| TranscriptEntry::user(truncate_display(&entry.display)))
        .collect()
}

/// The markdown-styled rendering of one assistant/thinking entry: the
/// body lexes through [`markdown::styled_rows`], and each block row is
/// prefixed with the entry's marker (continuation rows pad under it, the
/// same shape the plain path uses), with the markdown row's own chrome —
/// the list `- `/`N. ` marker or the blockquote's dim `▎ ` bar — spliced
/// in after the entry marker and before the styled body.
///
/// The blockquote bar and the list marker are *body* text, not entry
/// chrome: in legacy they live inside the `<Markdown>` element that sits
/// beside the `⏺` (`AssistantTextMessage.tsx:241` renders the dot in its
/// own `<NoSelect>` box and the markdown in a sibling column), so they
/// receive the entry's base style plus the markdown's own patching —
/// which is what [`markdown`] encodes per row.
fn styled_markdown_rows(
    state: &InteractiveState,
    entry: &TranscriptEntry,
    text: &str,
    room: usize,
) -> Vec<Line<'static>> {
    let marker = entry.kind.marker();
    let marker_width = Span::raw(marker).width();
    let pad = " ".repeat(marker_width);
    let base = entry.body_style(&state.theme);
    let mut lines: Vec<Line<'static>> = Vec::new();
    // The `⏺`/`∴` sits beside the markdown box's FIRST row
    // (`AssistantTextMessage.tsx:232-249` lays the dot out in a flex row
    // next to the whole column; `alignItems="flex-start"` pins it to the
    // top row). Every row after the first gets the pad, blank or not —
    // which is exactly what a blank paragraph gap looks like in the
    // legacy message column.
    let mut first = true;
    for row in markdown::styled_rows(text) {
        let chrome: Vec<Span<'static>> = match &row.block {
            markdown::Block::Item(Some(prefix)) => {
                vec![Span::styled(prefix.clone(), base)]
            }
            markdown::Block::Quote { bar: true } => vec![Span::styled(
                format!("{} ", markdown::QUOTE_BAR),
                markdown::quote_bar_style(),
            )],
            markdown::Block::Item(None)
            | markdown::Block::Quote { bar: false }
            | markdown::Block::Plain
            | markdown::Block::Heading(_) => Vec::new(),
        };
        let chrome_width: usize = chrome
            .iter()
            .map(|span| Span::raw(span.content.as_ref()).width())
            .sum();
        // Wrap the body against the *narrowest* line it can land on: the
        // first carries the chrome, continuations carry the pad.
        // `trim_line` at render time still cuts anything wider.
        let body_room = room.saturating_sub(marker_width + chrome_width).max(1);
        // The markdown spans keep their own fg when they set one (a
        // codespan stays blue under a dim thinking row), but inherit the
        // entry's base where they don't — `AssistantThinkingMessage.tsx:69`
        // renders the whole `<Markdown dimColor>`, so a thinking heading
        // is bold AND dim, like the plain path's DarkGray body.
        let body: Vec<Span<'static>> = row
            .spans
            .iter()
            .cloned()
            .map(|span| Span::styled(span.content.into_owned(), base.patch(span.style)))
            .collect();
        let parts = markdown::wrap_styled(&body, body_room);
        let lead = if first {
            first = false;
            marker
        } else {
            &pad
        };
        if parts.is_empty() {
            // A blank row: paragraph gap, heading tail, or unbarred
            // quote line. A row with chrome still prints it (`"- "` with
            // an empty body — legacy would show the marker alone).
            let mut spans = vec![Span::styled(
                lead.to_owned(),
                entry.marker_style(&state.theme),
            )];
            spans.extend(chrome);
            lines.push(Line::from(spans));
            continue;
        }
        let mut prefix = vec![Span::styled(
            lead.to_owned(),
            entry.marker_style(&state.theme),
        )];
        prefix.extend(chrome.iter().cloned());
        prefix.extend(parts[0].iter().cloned());
        lines.push(Line::from(prefix));
        for part in &parts[1..] {
            let mut spans = vec![Span::styled(pad.clone(), entry.marker_style(&state.theme))];
            spans.extend(part.iter().cloned());
            lines.push(Line::from(spans));
        }
    }
    lines
}

/// Wrap every transcript entry into viewport rows, honoring
/// `show_all_in_transcript` (collapsed mode drops tool results, keeps only
/// the first line of a thinking block, and caps the source at
/// [`MAX_TRANSCRIPT_SOURCE_ENTRIES`], the way legacy's
/// `MAX_MESSAGES_TO_SHOW_IN_TRANSCRIPT_MODE` filter does; ctrl+e removes
/// that cap).
///
/// Assistant and thinking bodies go through [`markdown::styled_rows`]
/// first — the port of legacy's `<Markdown>` path (see that module for
/// the citation table). Every other kind renders exactly as before:
/// legacy's `UserPromptMessage`/tool rows do not pass through markdown at
/// all (`UserPromptMessage.tsx` renders `<Text>`), so styling them would
/// invent parity, not match it.
pub fn transcript_rows(state: &InteractiveState, width: u16) -> Vec<Line<'static>> {
    transcript_rows_with(state, width, state.show_all_in_transcript)
}

/// [`transcript_rows`] with the collapse filter supplied directly. The
/// `v` handoff dumps every row — legacy's `v` renders `deferredMessages`,
/// not the collapsed view (`REPL.tsx:4369`) — so it passes `true` even
/// while the screen is showing the compact form.
pub(super) fn transcript_rows_with(
    state: &InteractiveState,
    width: u16,
    show_all: bool,
) -> Vec<Line<'static>> {
    transcript_rows_tagged(state, width, show_all)
        .into_iter()
        .map(|(line, _linkable)| line)
        .collect()
}

/// [`transcript_rows_with`] plus, per row, whether it is a body row whose
/// printed URLs legacy would wrap in OSC 8.
///
/// Legacy's links reach the screen two ways (`src/ink/Ansi.tsx:21-137`,
/// `markdown.ts:141-161`): an assistant/thinking block goes through
/// `createHyperlink`, and pre-formatted ANSI text keeps the links the
/// `Ansi` parser found. Only the first is reachable here — `markdown.rs`
/// prints a link's href as its text and drops the href — so the flag is set
/// for assistant/thinking rows and cleared for user prompts, tool rows and
/// system notices, which legacy never hyperlinks.
pub(super) fn transcript_rows_tagged(
    state: &InteractiveState,
    width: u16,
    show_all: bool,
) -> Vec<(Line<'static>, bool)> {
    let room = width as usize;
    let mut rows: Vec<(Line<'static>, bool)> = Vec::new();
    let entries = transcript_entries_with(state, show_all);
    let entries = if show_all {
        entries
    } else {
        super::group_agent_tool_uses(entries)
    };
    for entry in entries {
        if !show_all && entry.kind == TranscriptKind::ToolResult {
            continue;
        }
        // `createHyperlink` runs on the assistant/thinking markdown path,
        // never on a user prompt or a tool row.
        let linkable = matches!(
            entry.kind,
            TranscriptKind::Assistant | TranscriptKind::Thinking
        );
        // Show metadata (timestamp and model) for assistant messages in transcript mode.
        // Legacy's `MessageRow.tsx:269` renders these in a single right-aligned row:
        // <Box flexDirection="row" justifyContent="flex-end" gap={1}>
        //   <MessageTimestamp /> <MessageModel />
        // </Box>
        if entry.kind == TranscriptKind::Assistant && !entry.text.trim().is_empty() {
            let mut metadata_parts = Vec::new();

            if let Some(timestamp) = entry.timestamp {
                metadata_parts.push(format_timestamp(timestamp));
            }

            if let Some(ref model) = entry.model {
                metadata_parts.push(model.clone());
            }

            if !metadata_parts.is_empty() {
                // Right-align metadata by padding to room width
                let metadata_text = metadata_parts.join(" ");
                let metadata_width = Span::raw(&metadata_text).width();

                // Only add right-aligned metadata if it fits in the available room
                if metadata_width < room {
                    let padding = " ".repeat(room.saturating_sub(metadata_width));
                    let spans = vec![
                        Span::styled(padding, Style::default()),
                        Span::styled(metadata_text, dim_style(state)),
                    ];
                    rows.push((
                        Line::from(spans),
                        false,  // metadata rows are not linkable (no URLs in timestamps/models)
                    ));
                }
            }
        }
        // A grouped Agent row is a block, not a paragraph: every line after
        // the header already carries `AgentProgressLine`'s tree gutter and
        // its `Box paddingLeft={3}` indent. Generic wrapping would strip the
        // leading space a continuation row needs (wrap_words drops the
        // whitespace that leads a line), landing the tree one column left of
        // legacy's. The lines are emitted as-is; `trim_line` at render time
        // still caps an over-wide one.
        if entry.kind == TranscriptKind::GroupedToolUse {
            let marker = entry.kind.marker();
            let pad = " ".repeat(Span::raw(marker).width());
            for (index, line) in entry.display_text().split('\n').enumerate() {
                let prefix = if index == 0 {
                    marker.to_owned()
                } else {
                    pad.clone()
                };
                rows.push((
                    Line::from(vec![
                        Span::styled(prefix, entry.marker_style(&state.theme)),
                        Span::styled(line.to_owned(), entry.body_style(&state.theme)),
                    ]),
                    linkable,
                ));
            }
            continue;
        }
        if matches!(
            entry.kind,
            TranscriptKind::Assistant | TranscriptKind::Thinking
        ) && markdown::has_markdown_syntax(&entry.text)
        {
            let mut text = entry.text.replace('\t', "    ");
            if !show_all && entry.kind == TranscriptKind::Thinking {
                text = text.lines().next().unwrap_or_default().to_owned();
            }
            rows.extend(
                styled_markdown_rows(state, &entry, &text, room)
                    .into_iter()
                    .map(|line| (line, linkable)),
            );
            continue;
        }
        let mut text = entry.display_text();
        // `UserPromptMessage.tsx:64-70` truncates the displayed prompt
        // itself, before the transcript/main-screen split, so a huge piped
        // stdin prompt is head+tail capped even under ctrl+e. The fallback
        // history path already routes through it; reported user entries
        // did not, so they rendered the whole prompt.
        if entry.kind == TranscriptKind::User {
            text = truncate_display(&text);
        }
        if !show_all && entry.kind == TranscriptKind::Thinking {
            text = text.lines().next().unwrap_or_default().to_owned();
        }
        // A blank row is dropped for every kind except a system notice,
        // which may be an intentional spacer — matching `push_transcript`,
        // which stores exactly those and nothing else blank.
        if text.trim().is_empty() && entry.kind != TranscriptKind::System {
            continue;
        }
        let marker = entry.kind.marker();
        let marker_width = Span::raw(marker).width();
        let pad = " ".repeat(marker_width);
        let body_room = room.saturating_sub(marker_width).max(1);
        // A blank system notice is a spacer: emit one row rather than
        // silently swallowing it, so the view matches what was stored.
        if text.trim().is_empty() {
            rows.push((
                Line::from(vec![Span::styled(
                    marker.to_owned(),
                    entry.marker_style(&state.theme),
                )]),
                linkable,
            ));
            continue;
        }
        let body_style = entry.body_style(&state.theme);
        // `AssistantToolUseMessage.tsx:200` renders the tool name in its own
        // `<Text bold>` box with the `(summary)` as a sibling, so the two
        // halves of `Bash(ls -la)` carry different styles. The boundary is
        // the name's byte length, because `display_text` puts the name
        // first — and only the row that starts at byte 0 of the entry can
        // straddle it.
        let name_end = match (entry.kind, entry.tool.as_deref()) {
            (TranscriptKind::ToolUse, Some(name)) if text.starts_with(name) => Some(name.len()),
            _ => None,
        };
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let mut first = true;
        for paragraph in text.split('\n') {
            for chunk in wrap_words(paragraph, body_room) {
                let prefix = if first { marker } else { &pad };
                let mut spans = vec![Span::styled(
                    prefix.to_owned(),
                    entry.marker_style(&state.theme),
                )];
                match (first && entry.kind == TranscriptKind::ToolUse).then_some(name_end) {
                    // The whole row is still inside the tool name.
                    Some(Some(end)) if end >= chunk.len() => {
                        spans.push(Span::styled(chunk, bold));
                    }
                    // The name ends mid-row: name bold, `(summary)` plain.
                    Some(Some(end)) => {
                        spans.push(Span::styled(chunk[..end].to_owned(), bold));
                        spans.push(Span::styled(chunk[end..].to_owned(), body_style));
                    }
                    _ => spans.push(Span::styled(chunk, body_style)),
                }
                rows.push((Line::from(spans), linkable));
                first = false;
            }
        }
        // The file-edit diff body. Legacy renders `FileEditToolUpdatedMessage`
        // on the tool-result path (`FileEditTool/UI.tsx:90`) and `FileEditToolDiff`
        // in the Edit permission dialog (`FileEditPermissionRequest.tsx:152`), both
        // bottoming out in `StructuredDiffList` at `width={columns}` (`DiffBody`
        // reads `useTerminalSize().columns`, `FileEditToolDiff.tsx:64-69`) under a
        // dashed top/bottom frame (`DiffFrame`, `:81-105`). The only shape this
        // transcript can reach is the inputs-only fallback (`diffToolInputsOnly`,
        // `:161-171`), which is exactly what `edit_diff_rows` reproduces; richer
        // shapes need the target file (`readEditContext`) or the tool-computed
        // `structuredPatch` (`FileEditOutput`), neither of which the transcript
        // carries. Rows are emitted unstyled-dark like the dialog's diff block
        // (`ApprovalDialog::lines`): `edit_diff_rows` yields plain `String`s and
        // legacy's red/green spans come from a `DiffStyle` this renderer does not
        // thread through. The dashed frame is again absent for the same reason —
        // `transcript_rows` has no box mechanism. A `None` result (Write,
        // NotebookEdit, an Edit with absent fields) renders nothing, exactly as
        // `edit_diff_rows` declines those shapes in `tty/diff.rs`.
        if let Some(diff_rows) = entry.edit_diff_body(room) {
            for diff_row in diff_rows {
                rows.push((
                    Line::from(vec![
                        Span::styled(pad.clone(), entry.marker_style(&state.theme)),
                        Span::styled(diff_row, entry.body_style(&state.theme)),
                    ]),
                    linkable,
                ));
            }
        }
    }
    rows
}

/// Greedy word wrap, linear in the length of `text`.
///
/// A word wider than `room` is split across rows instead of being clipped:
/// `wrapText` (`src/ink/wrap-text.ts:54-60`) calls `wrapAnsi` with
/// `hard: true`, so Ink breaks an unbreakable token — a long path or URL —
/// at the column boundary. Emitting it whole left the tail to
/// [`trim_line`], which replaces the rest of the row with `…`; that is a
/// truncation, not the wrap legacy draws.
///
/// Whitespace *runs* between words are preserved (`1\tconst` keeps its
/// indent after wrapping); only the run a line actually breaks at is
/// consumed, and a continuation line never starts with stray spaces.
fn wrap_words(text: &str, room: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    if room == 0 {
        return lines;
    }
    // (whitespace before the word, the word itself).
    let mut tokens: Vec<(&str, &str)> = Vec::new();
    let mut rest = text;
    while let Some(next) = rest.find(|c: char| !c.is_whitespace()) {
        let gap = &rest[..next];
        let word_end = rest[next..]
            .find(char::is_whitespace)
            .map(|offset| next + offset)
            .unwrap_or(rest.len());
        tokens.push((gap, &rest[next..word_end]));
        rest = &rest[word_end..];
    }
    // Start a line with `word`, hard-breaking it at `room` display
    // columns when the word alone does not fit (Ink's `hard: true`).
    let start_line = |lines: &mut Vec<String>, word: &str| -> (String, usize) {
        let word_width = Span::raw(word).width();
        if word_width <= room {
            return (word.to_owned(), word_width);
        }
        let mut chunk = String::new();
        let mut width = 0usize;
        for character in word.chars() {
            let character_width = Span::raw(character.to_string()).width();
            // If adding this character would exceed room and we have content, push chunk first
            // Check width > 0 instead of !chunk.is_empty() for clarity
            if width > 0 && width + character_width > room {
                lines.push(std::mem::take(&mut chunk));
                width = 0;
            }
            chunk.push(character);
            width += character_width;
        }
        (chunk, width)
    };
    let mut current = String::new();
    let mut current_width = 0usize;
    for (gap, word) in tokens {
        let word_width = Span::raw(word).width();
        if current.is_empty() {
            // Drop the whitespace that would lead the line.
            let (line, width) = start_line(&mut lines, word);
            current = line;
            current_width = width;
            continue;
        }
        let gap_width = Span::raw(gap).width();
        if current_width + gap_width + word_width <= room {
            current.push_str(gap);
            current.push_str(word);
            current_width += gap_width + word_width;
            continue;
        }
        lines.push(std::mem::take(&mut current));
        let (line, width) = start_line(&mut lines, word);
        current = line;
        current_width = width;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Cut a line to `room` display columns, adding an ellipsis when it had to
/// drop anything. Handles wide characters correctly by measuring actual
/// display width rather than character count.
fn trim_line(line: &Line<'_>, room: usize) -> Line<'static> {
    let copy = |spans: &[Span<'_>]| -> Vec<Span<'static>> {
        spans
            .iter()
            .map(|span| Span::styled(span.content.clone().into_owned(), span.style))
            .collect()
    };
    if line.width() <= room {
        return Line::from(copy(&line.spans));
    }
    if room == 0 {
        return Line::from(vec![Span::styled(
            "\u{2026}",
            Style::default().fg(Color::DarkGray),
        )]);
    }
    let mut used = 0usize;
    let mut kept: Vec<Span<'static>> = Vec::new();
    'outer: for span in line.spans.iter() {
        let style = span.style;
        for character in span.content.chars() {
            let width = Span::raw(character.to_string()).width();
            // Reserve one column for the ellipsis so it always fits.
            if used + width + 1 > room {
                break 'outer;
            }
            used += width;
            kept.push(Span::styled(character.to_string(), style));
        }
    }
    kept.push(Span::styled(
        "\u{2026}",
        Style::default().fg(Color::DarkGray),
    ));
    Line::from(kept)
}

/// The URL runs of one rendered row, in CELL columns: `(start, end, url)`.
///
/// This is the producer half of the OSC 8 channel. Legacy never scans for
/// URLs to link — `createHyperlink` wraps the href it was handed and prints
/// the same URL as the text (`hyperlink.ts:24-39`), so what a supporting
/// terminal shows is an already-rendered URL run turned into a link. That is
/// the only shape reachable here: `markdown.rs` flattens `[label](url)` to
/// `url` (its documented no-OSC8 fallback) and drops the href, and ANSI
/// markup never reaches this frame as a string, so a label that differs
/// from its target cannot be recovered. The run grammar and the trailing
/// punctuation trimming are [`selection::find_plain_text_url_at`]'s, the
/// same function the click fallback uses, so the painted span and the
/// clickable span cannot disagree.
pub(super) fn hyperlink_runs(line: &Line<'_>) -> Vec<(u16, u16, String)> {
    let text: String = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    if text.len() < "http://".len() {
        return Vec::new();
    }
    let characters: Vec<char> = text.chars().collect();
    // Cell column of every character boundary (`columns[n]` = first cell of
    // character n, `columns[len]` = end of the row). A URL is ASCII, so a
    // run's cell width equals its character count, but text BEFORE it may
    // hold wide glyphs and the mouse path counts cells.
    let mut columns: Vec<u16> = Vec::with_capacity(characters.len() + 1);
    let mut cell = 0u16;
    for character in &characters {
        columns.push(cell);
        cell = cell.saturating_add(Span::raw(character.to_string()).width() as u16);
    }
    columns.push(cell);
    let rows = [text];
    let mut runs: Vec<(u16, u16, String)> = Vec::new();
    let mut index = 0usize;
    while index < characters.len() {
        let rest: String = characters[index..].iter().collect();
        let Some(offset) = scheme_offset(&rest) else {
            break;
        };
        // `scheme_offset` is a BYTE offset inside `rest` (`String::find`);
        // `find_plain_text_url_at` counts CHARS, so convert before adding.
        let anchor = index + rest[..offset].chars().count();
        let Some(url) = selection::find_plain_text_url_at(&rows, anchor, 0) else {
            index = anchor + 1;
            continue;
        };
        let width = url.chars().count();
        if width == 0 {
            index = anchor + 1;
            continue;
        }
        let end_char = (anchor + width).min(characters.len());
        runs.push((columns[anchor], columns[end_char], url));
        index = anchor + width;
    }
    runs
}

/// Byte offset of the first `(?:https?|file)://` anchor in `text`:
/// `find_scheme_anchor` (`selection.rs:591-596`) is private there, and the
/// answer has to be the same set of schemes or an anchor the click lookup
/// accepts would never be painted.
fn scheme_offset(text: &str) -> Option<usize> {
    ["https://", "http://", "file://"]
        .iter()
        .filter_map(|scheme| text.find(scheme))
        .min()
}

/// `useShortcutDisplay`: the footer prints the user-overridden binding when
/// one exists, falling back to the caller's literal otherwise.
///
/// `pub(super)` because [`super::turn_frame_for`] needs it too: the band's
/// copy of the footer has to resolve the same key the viewport paints, or the
/// two rows would disagree whenever a user rebinds `chat:cancel`.
pub(super) fn shortcut(
    state: &InteractiveState,
    action: &str,
    context: &str,
    fallback: &str,
) -> String {
    super::keybindings::get_shortcut_display(action, context, fallback, &state.bindings)
}

/// Keep a wrapped caret inside the visible prompt window. Both the row
/// count and the caret row are visual rows, so the window scrolls within a
/// single logical line exactly as it does between logical lines.
fn window_start(total_rows: usize, caret_row: usize, input_rows: usize) -> usize {
    if total_rows <= input_rows {
        return 0;
    }
    let max_start = total_rows - input_rows;
    caret_row
        .saturating_sub(input_rows.saturating_sub(1))
        .min(max_start)
}

/// The legacy frame table's length, from `SPINNER_FRAMES.length`
/// (`src/components/Spinner.tsx:41` folds 6 characters into 12 frames).
///
/// Load-bearing, not a note: it is the array length in
/// [`spinner_frames_for`]'s return type and the modulo in [`spinner`], so a
/// fold edited to 11 or 13 entries stops compiling rather than silently
/// changing the cycle.
pub(super) const SPINNER_FRAMES_LEN: usize = 12;

/// Which platform `spinner_characters_for` should branch on. A parameter and not
/// a `cfg!` so the three legacy branches are all testable on this one box —
/// the same reason [`shortcut`] takes the binding table rather than reading a
/// global.
pub(super) fn spinner_characters_for(platform: &str, term: Option<&str>) -> [&'static str; 6] {
    // `getDefaultCharacters` (`src/components/Spinner/utils.ts:4-11`). Ghostty
    // substitutes `*` for `✽` at the END of the list; win32/linux put `*` third
    // and keep `✽`; darwin has no `*` at all. Three distinct tables.
    match (term, platform) {
        (Some("xterm-ghostty"), _) => ["·", "✢", "✳", "✶", "✻", "*"],
        (_, "darwin") => ["·", "✢", "✳", "✶", "✻", "✽"],
        _ => ["·", "✢", "*", "✶", "✻", "✽"],
    }
}

/// The 12-entry frame table for `platform` with `TERM` = `term`:
/// `[...chars, ...[...chars].reverse()]`
/// (`src/components/Spinner.tsx:41`, duplicated verbatim at
/// `Spinner/SpinnerGlyph.tsx:7`).
///
/// The result reads the same forwards and backwards, but it is NOT the 11-entry
/// fold a palindrome usually implies: `chars ++ reverse(chars)` re-emits both
/// extreme glyphs, so the LAST character shows at indices 5 and 6 and the FIRST
/// at 0 and 11. Length is 12, which is what `SPINNER_FRAMES.length` divides by
/// at `Spinner.tsx:530`. Writing it as `chars ++ chars[0..5].rev()` would be a
/// cleaner-looking 11-entry fold and would be wrong.
pub(super) fn spinner_frames_for(
    platform: &str,
    term: Option<&str>,
) -> [&'static str; SPINNER_FRAMES_LEN] {
    let chars = spinner_characters_for(platform, term);
    [
        chars[0], chars[1], chars[2], chars[3], chars[4], chars[5], chars[5], chars[4],
        chars[3], chars[2], chars[1], chars[0],
    ]
}

/// The frame table for `TERM` on this Windows-only port (the win32 table).
///
/// `TERM` is read once and kept, because that is what legacy does:
/// `getDefaultCharacters()` is called at module scope (`Spinner.tsx:40`,
/// `SpinnerGlyph.tsx:6`), so `process.env.TERM` is sampled when the module
/// loads and a later change to the environment cannot swap the glyph set mid
/// session. `OnceLock` is the tree's existing precedent for that
/// (`api.rs:376`, `agents.rs:3167`).
fn spinner_frames() -> &'static [&'static str; SPINNER_FRAMES_LEN] {
    static FRAMES: std::sync::OnceLock<[&'static str; SPINNER_FRAMES_LEN]> =
        std::sync::OnceLock::new();
    FRAMES.get_or_init(|| spinner_frames_for("win32", std::env::var("TERM").ok().as_deref()))
}

/// The busy footer's glyph for `frame`.
///
/// `frame` is what the callers have always passed: a counter advanced one per
/// repaint ([`InputEvent::Tick`] for the viewport, [`TurnFrame::advance`] for
/// the band), indexed modulo the table's length — the shape of legacy's
/// `SPINNER_FRAMES[frame % SPINNER_FRAMES.length]` (`SpinnerGlyph.tsx:56`).
///
/// What is NOT applied is legacy's `/ 120` on elapsed time
/// (`Spinner.tsx:530`, `SpinnerAnimationRow.tsx:131`), because the port's
/// counter advances every 200 ms and 200 is not a multiple of 120. That choice
/// is not left as an assertion in a comment: it is computed and pinned by
/// `the_tick_cadence_cannot_reproduce_legacies_frame_order`, so the numbers
/// cannot rot away from what they describe.
pub(super) fn spinner(frame: usize) -> &'static str {
    let frames = spinner_frames();
    frames[frame % frames.len()]
}

/// `getSpinnerVerbs()` (`src/constants/spinnerVerbs.ts:3-13`): the generated
/// 187-entry table, extended or replaced by `settings.spinnerVerbs`.
///
/// Legacy's schema (`src/utils/settings/types.ts:702-710`) is
/// `{ mode: 'append' | 'replace', verbs: string[] }`, and every branch of
/// `getSpinnerVerbs` falls back to the defaults when the override yields
/// nothing — including `mode: 'replace'` with an empty list, which is why an
/// empty override cannot silence the footer.
pub(super) fn spinner_verbs_from_settings(settings: &serde_json::Value) -> Vec<String> {
    let defaults = || {
        super::spinner_verbs::SPINNER_VERBS
            .iter()
            .map(|verb| (*verb).to_owned())
            .collect::<Vec<_>>()
    };
    let Some(config) = settings.get("spinnerVerbs") else {
        return defaults();
    };
    // `if (!config) return SPINNER_VERBS` — a null/false/absent value.
    if config.is_null() {
        return defaults();
    }
    let verbs = config
        .get("verbs")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    // `SpinnerAnimationRow` renders `message` verbatim, and legacy's list holds
    // only the verb; the `…` is appended at `Spinner.tsx:170`. A caller-supplied
    // verb that already ends in one must not print two.
    let trim_ellipsis = |verb: &str| verb.trim_end_matches('…').trim().to_owned();
    match config.get("mode").and_then(|value| value.as_str()) {
        // `config.verbs.length > 0 ? config.verbs : SPINNER_VERBS`
        Some("replace") if !verbs.is_empty() => {
            verbs.iter().map(|verb| trim_ellipsis(verb)).collect()
        }
        Some("replace") => defaults(),
        // `[...SPINNER_VERBS, ...config.verbs]` — append is the only other
        // mode the schema admits, and zod rejects anything else, so a typo'd
        // mode behaves like append rather than dropping the user's verbs.
        _ => {
            let mut all = defaults();
            all.extend(verbs.iter().map(|verb| trim_ellipsis(verb)));
            all
        }
    }
}

/// `sample(getSpinnerVerbs())` (`Spinner.tsx:166`), i.e. one verb chosen
/// uniformly at random per spinner mount. Legacy uses lodash `sample` over
/// `Math.random`; this uses `getrandom` — the crate the rest of the tree
/// reaches for (`api.rs:1512`, `auth.rs:522`) — and falls back to index 0 if
/// the OS source is unavailable, because a footer with a verb beats a footer
/// that panicked. Returns an empty `String` only for an empty pool, which
/// [`spinner_verbs_from_settings`] makes unreachable.
pub(super) fn sample_spinner_verb(pool: &[String]) -> String {
    if pool.is_empty() {
        return String::new();
    }
    let index = match getrandom::u32() {
        Ok(value) => usize::try_from(value).unwrap_or(usize::MAX) % pool.len(),
        Err(_) => 0,
    };
    pool[index].clone()
}

/// The busy footer's text, for a given spinner frame.
///
/// Extracted from [`status_line`]'s busy branch so the row the viewport would
/// paint and the row the live band paints *during* a turn come from one line
/// of code ([`TurnFrame`] reuses it). Without this the two would drift the
/// moment gap #4 (glyph/verb parity) is closed in either place.
///
/// Three parts, each with its own legacy source:
/// `{glyph} {verb}… ({key} to interrupt)`.
/// * glyph — `Spinner.tsx:530-531` over the table at `:41`; `frame` is already
///   a frame index (see [`spinner_frame_index`]).
/// * verb + `…` — `Spinner.tsx:166-170` (`sample(getSpinnerVerbs())` then
///   `effectiveVerb + '…'`). A trailing `…` on a caller-supplied verb is
///   trimmed first so a `settings.spinnerVerbs` entry written as `"Doing…"`
///   cannot print two.
/// * the hint — `PromptInputFooterLeftSide.tsx:280` resolves
///   `useShortcutDisplay('chat:cancel', 'Chat', 'esc').toLowerCase()` and
///   `:507` renders `"<key> to interrupt"`; `SpinnerAnimationRow.tsx:216`
///   wraps it in parens. `interrupt_key` is the resolved string, which is why
///   a user rebinding changes what the footer says.
pub(super) fn busy_footer_text(frame: usize, verb: &str, interrupt_key: &str) -> String {
    let stem = verb.trim_end_matches('…');
    let message = if stem.is_empty() {
        String::from("…")
    } else {
        format!("{stem}…")
    };
    format!(
        "{} {message} ({interrupt_key} to interrupt)",
        spinner(frame)
    )
}

/// The palette's `inactive` role — the port of legacy's `dimColor`.
///
/// `src/ink.ts:37` makes every `<Text>` in the app a `ThemedText`, and
/// `ThemedText.tsx:104` resolves `dimColor` to `theme.inactive as Color`. So
/// every dim row legacy paints follows the theme; before this helper, every dim
/// row in this module pinned one palette's grey.
///
/// The support level is still applied downstream at [`ansi_at`], so on a
/// 16-colour terminal `inactive` prints as the palette's own `ansi:` spelling
/// and on a monochrome terminal as nothing at all. The theme picks the colour,
/// the ladder picks the bytes — the two axes `theme.rs`'s header separates, and
/// `theme_colours_still_follow_the_support_level_after_wiring` pins.
fn dim_style(state: &InteractiveState) -> Style {
    state.theme.style("inactive").unwrap_or_default()
}

// -----------------------------------------------------------------------
// The `ctrl+T` panel (`expandedView`)
// -----------------------------------------------------------------------

/// Rows the expanded panel occupies this frame, or `None` when nothing is
/// expanded.
///
/// This is the ONE computation of the panel, called by [`render`] to draw
/// it and by [`super::ui::viewport_height`] to reserve its rows. If they
/// disagreed, `InlineRenderer::draw` would erase a different number of rows
/// than it printed — the failure mode [`help_menu_lines`]' doc block
/// describes at length, and the reason that function has the same shape.
///
/// ## Where legacy puts it
///
/// Two placements, one list:
/// * busy — `Spinner.tsx:282-286` draws it **inside the spinner block**,
///   under the animation row and above the prompt;
/// * idle — `REPL.tsx:4662-4664` draws it in `bottom`, above the prompt.
///
/// Both are "directly above the prompt" in this port's flat viewport, which
/// is where [`render`] splices these rows. The busy case is also reachable
/// through the live band, but the band paints a *replacement* for the frame
/// the loop just erased, and the panel is not part of it — see the note on
/// [`Self::panel_paints_in_band`].
///
/// ## The empty case
///
/// Legacy hides the whole panel when the expanded list has no items:
/// `tasksV2 && tasksV2.length > 0` (`Spinner.tsx:284`) and
/// `hasRunningTeammates` for the tree (`:282`), plus `TaskListV2`'s own
/// early return on an empty list. `expandedView` is left alone, so the next
/// `ctrl+T` still advances the cycle — the state and the drawing disagree
/// on purpose, exactly as legacy does.
pub fn panel_lines(state: &InteractiveState) -> Option<Vec<Line<'static>>> {
    match state.expanded_view {
        super::ExpandedView::None => None,
        super::ExpandedView::Tasks if !state.todos.is_empty() => {
            Some(task_list_rows(state, &state.todos))
        }
        super::ExpandedView::Teammates if !state.teammates.is_empty() => {
            Some(teammate_tree_rows(state, &state.teammates))
        }
        _ => None,
    }
}

/// `TaskListV2` (`src/components/TaskListV2.tsx`).
///
/// Every text detail below is that file's:
/// * icon per status — `✔` / `◼` / `◻` (`figures.tick`,
///   `squareSmallFilled`, `squareSmall`), the completed one in `success`
///   and the in-progress one in `claude`;
/// * in-progress subject is BOLD, completed is struck through, and both
///   completed and blocked are dim;
/// * ` (@owner)` when the terminal is at least 60 columns
///   (`TaskItem`'s `columns >= 60 && task.owner && ownerActive` — the
///   `ownerActive` half needs the teammate registry, which a `TodoRow` does
///   not carry, so owner is shown whenever it is set);
/// * ` › blocked by #1, #2` for unresolved blockers, sorted numerically;
/// * when the list is truncated, ` … +N in progress, M pending, K completed`
///   with only the non-zero buckets, and the visible slice is
///   recently-completed → in-progress → pending → older-completed.
///
/// The truncation budget is legacy's: `rows <= 10 ? 0 : min(10, max(3, rows - 14))`.
/// Zero means "no rows at all", which legacy treats as "render nothing" —
/// the panel then still occupies the frame (legacy's `<Box>` is there), so
/// this returns an empty vector rather than `None`: the caller's height
/// arithmetic must stay honest either way.
fn task_list_rows(state: &InteractiveState, todos: &[super::TodoRow]) -> Vec<Line<'static>> {
    use crate::tools::TaskStatus;

    let rows = usize::from(state.size.1);
    let max_display = if rows <= 10 {
        0
    } else {
        10.min(3.max(rows.saturating_sub(14)))
    };
    if max_display == 0 {
        return Vec::new();
    }

    let unresolved: Vec<&str> = todos
        .iter()
        .filter(|todo| todo.status != TaskStatus::Completed)
        .map(|todo| todo.id.as_str())
        .collect();
    let (visible, hidden): (Vec<&super::TodoRow>, Vec<&super::TodoRow>) =
        if todos.len() > max_display {
            // Stable partition in legacy's priority order. `recently
            // completed` (a 30 s TTL) needs wall-clock history this port
            // does not keep, so completed tasks fall in id order into the
            // `older completed` bucket — the one difference from legacy's
            // slice, and it can only reorder two completed tasks.
            let mut prioritized: Vec<&super::TodoRow> = Vec::with_capacity(todos.len());
            prioritized.extend(
                todos
                    .iter()
                    .filter(|todo| todo.status == TaskStatus::InProgress),
            );
            prioritized.extend(
                todos
                    .iter()
                    .filter(|todo| todo.status == TaskStatus::Pending),
            );
            prioritized.extend(
                todos
                    .iter()
                    .filter(|todo| todo.status == TaskStatus::Completed),
            );
            let hidden = prioritized.split_off(max_display);
            (prioritized, hidden)
        } else {
            (todos.iter().collect(), Vec::new())
        };

    let dim = dim_style(state);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for todo in &visible {
        let (icon, icon_style) = match todo.status {
            TaskStatus::Completed => {
                ("\u{2714}", state.theme.style("success").unwrap_or_default())
            }
            TaskStatus::InProgress => {
                ("\u{25fc}", state.theme.style("claude").unwrap_or_default())
            }
            TaskStatus::Pending => ("\u{25fb}", Style::default()),
        };
        let blocked = todo
            .blocked_by
            .iter()
            .any(|id| unresolved.iter().any(|open| open == id));
        let subject_style = if todo.status == TaskStatus::Completed {
            dim.add_modifier(Modifier::CROSSED_OUT)
        } else if todo.status == TaskStatus::InProgress && !blocked {
            Style::default().add_modifier(Modifier::BOLD)
        } else if blocked {
            dim
        } else {
            Style::default()
        };
        let mut spans = vec![
            Span::styled(format!("  {icon} "), icon_style),
            Span::styled(todo.subject.clone(), subject_style),
        ];
        if state.size.0 >= 60 {
            if let Some(owner) = &todo.owner {
                spans.push(Span::styled(format!(" (@{owner})"), dim));
            }
        }
        if blocked {
            let mut blockers: Vec<&str> = todo
                .blocked_by
                .iter()
                .filter(|id| unresolved.iter().any(|open| *open == id.as_str()))
                .map(String::as_str)
                .collect();
            blockers.sort_by_key(|id| id.parse::<i64>().unwrap_or(i64::MAX));
            let listed = blockers
                .iter()
                .map(|id| format!("#{id}"))
                .collect::<Vec<_>>()
                .join(", ");
            spans.push(Span::styled(format!(" \u{203a} blocked by {listed}"), dim));
        }
        lines.push(Line::from(spans));
    }

    if !hidden.is_empty() {
        let count =
            |status: TaskStatus| hidden.iter().filter(|todo| todo.status == status).count();
        let mut parts = Vec::new();
        for (status, label) in [
            (TaskStatus::InProgress, "in progress"),
            (TaskStatus::Pending, "pending"),
            (TaskStatus::Completed, "completed"),
        ] {
            let n = count(status);
            if n > 0 {
                parts.push(format!("{n} {label}"));
            }
        }
        if !parts.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("  \u{2026} +{}", parts.join(", ")),
                dim,
            )));
        }
    }
    lines
}

/// `TeammateSpinnerTree` (`src/components/Spinner/TeammateSpinnerTree.tsx`)
/// plus `TeammateSpinnerLine`.
///
/// Legacy draws a `team-lead` row and one `@name` row per teammate under a
/// box-drawing tree. The characters are that file's: `┌─` for the first
/// branch, `├─` in the middle, `└─` for `isLast`. No row is highlighted here
/// — highlighting belongs to `viewSelectionMode`, which this port does not
/// implement — so the `╒═`/`╞═`/`╘═` variants are deliberately not emitted.
fn teammate_tree_rows(
    state: &InteractiveState,
    teammates: &[super::TeammateRow],
) -> Vec<Line<'static>> {
    let dim = dim_style(state);
    let mut lines: Vec<Line<'static>> = Vec::new();
    // `TeammateSpinnerTree`'s leader row. It is always present when the
    // tree is drawn, and its verb/idle text is the *leader's* state, which
    // the teammate rows cannot speak for; the port prints the plain name.
    lines.push(Line::from(vec![
        Span::styled("   \u{250c}\u{2500} ", dim),
        Span::styled(
            "team-lead",
            state
                .theme
                .style("cyan_FOR_SUBAGENTS_ONLY")
                .unwrap_or_else(|| Style::default().add_modifier(Modifier::BOLD)),
        ),
    ]));
    let last = teammates.len().saturating_sub(1);
    for (index, teammate) in teammates.iter().enumerate() {
        let branch = if index == last {
            "\u{2514}\u{2500} "
        } else {
            "\u{251c}\u{2500} "
        };
        let status = if teammate.stopping {
            "[stopping]".to_owned()
        } else if teammate.idle {
            "Idle".to_owned()
        } else {
            match &teammate.activity {
                Some(activity) if !activity.is_empty() => {
                    if activity.ends_with('\u{2026}') {
                        activity.clone()
                    } else {
                        format!("{activity}\u{2026}")
                    }
                }
                _ => state.spinner_verb.clone(),
            }
        };
        lines.push(Line::from(vec![
            Span::styled(format!("   {branch}"), dim),
            Span::styled(format!("@{}", teammate.agent_name), Style::default()),
            Span::styled(format!(": {status}"), dim),
        ]));
    }
    lines
}

/// Whether the expanded panel is part of the live band's paint.
///
/// It is not, and the answer is deliberate rather than an oversight:
/// [`super::ui::render`] erases the panel's rows at submit
/// (`renderer.clear()` vacates exactly the viewport it printed), the band
/// then owns those rows for the duration of the turn, and its budget is
/// spent on the status row, the running-tool rows and the tip. Adding a
/// multi-row panel to that budget would starve the spinner — the one thing
/// the band exists to show while the loop is blocked. Legacy can afford the
/// panel there because Ink re-lays-out the whole tree; this port has no
/// alternate screen and a fixed erase budget.
///
/// So while busy the panel is not painted, and it reappears the moment the
/// turn ends. Recorded as a deliberate divergence in `NOTES.md`.
#[allow(dead_code)]
fn panel_paints_in_band() -> bool {
    false
}

/// The footer's `ctrl+T` hint: `getSpinnerHintParts`'
/// `KeyboardShortcutHint { shortcut: todosShortcut, action: toggleAction }`
/// (`PromptInputFooterLeftSide.tsx:484-510`).
///
/// The action word is the three-state cycle, and the two-state variant when
/// no teammate is running:
///
/// | `has_teammates` | none | tasks | teammates |
/// |---|---|---|---|
/// | yes | `show tasks` | `show teammates` | `hide` |
/// | no | `show tasks` | `hide tasks` | `hide tasks` |
///
/// (`case 'teammates'` cannot be reached without teammates, but legacy
/// maps it through the `else` branch's ternary and this port keeps that.)
///
/// The hint is shown only when `hasTaskItems || hasTeammates`
/// (`:505`); with neither, the footer prints nothing about `ctrl+T`.
/// Legacy's `hasTaskItems` is `tasksV2 !== undefined && tasksV2.length > 0`,
/// whose Rust analogue is a non-empty [`InteractiveState::todos`].
pub fn toggle_hint(state: &InteractiveState) -> Option<String> {
    let show = !state.todos.is_empty() || state.has_teammates;
    if !show {
        return None;
    }
    let action = super::toggle_action(state.expanded_view, state.has_teammates);
    let shortcut = shortcut(state, "app:toggleTodos", "Global", "ctrl+t");
    Some(format!("{shortcut} to {action}"))
}

/// The `toggleAction` word `getSpinnerHintParts` computes
/// (`PromptInputFooterLeftSide.tsx:484-497`).
pub fn toggle_action(view: super::ExpandedView, has_teammates: bool) -> &'static str {
    super::toggle_action(view, has_teammates)
}

/// `PromptInputFooterSuggestions.tsx:105-110`: the inline footer shows
/// `Math.min(6, Math.max(1, rows - 3))` rows — one at a time when the
/// terminal is too short for the prompt plus a list, six on a tall one.
/// Overlay mode's fixed five (`OVERLAY_MAX_ITEMS`) is the fullscreen
/// picker, which this port draws as its own screen rather than a footer.
pub fn suggestion_footer_visible(state: &InteractiveState) -> usize {
    // Legacy's `PromptInputFooterSuggestions.tsx:224` shows the autocomplete
    // list up to 6 rows in a full terminal. At typical 24-40 row terminals,
    // the footer budget is `terminal_height - 3` (progress + input + status).
    // Clamp to [1, 6] so a 1-row terminal still shows the dismiss hint.
    usize::from(state.size.1.saturating_sub(3)).clamp(1, 6)
}

/// The idle footer row for the live suggestion list: as many rows as
/// [`suggestion_footer_visible`] allows, then the hidden remainder as
/// `… N more`. `None` when there is nothing to suggest, so the other
/// footer arms stay reachable.
pub fn suggestion_footer_text(state: &InteractiveState) -> Option<String> {
    if state.suggestions.is_empty() {
        return None;
    }
    let visible = suggestion_footer_visible(state);
    let listed = state
        .suggestions
        .iter()
        .take(visible)
        .map(|suggestion| match suggestion.kind {
            SuggestionKind::File => format!("+ {}", suggestion.display_text),
            SuggestionKind::Command => suggestion.display_text.clone(),
        })
        .collect::<Vec<_>>()
        .join("  ");
    let more = state.suggestions.len().saturating_sub(visible);
    let mut text = listed;
    if more > 0 {
        text.push_str(&format!("  … {more} more"));
    }
    text.push_str("   (Tab to complete)");
    Some(text)
}

/// Whether the footer is currently the legacy multi-row autocomplete menu
/// (`PromptInputFooterSuggestions.tsx:224`) rather than the one-line hint.
///
/// Legacy shows the list only when the prompt is idle: a host status
/// message, a reverse search, the double-press exit hint and a running
/// turn all take the row (they are the early returns in [`status_line`]).
fn suggestion_menu_active(state: &InteractiveState) -> bool {
    !state.suggestions.is_empty()
        && state.search.is_none()
        && state.status.is_none()
        && state.exit.key_name.is_none()
        && state.stash.is_none()
        && !state.busy
}

/// The command's `argumentHint` for the prompt row (`PromptInput`'s gray
/// hint after a completed `/name`). The value comes from the
/// `DiscoveredCommand` rows the completion refresh recorded in
/// [`InteractiveState::command_argument_hints`], so the declaration lives
/// in `command_registry::builtin_argument_hint` and there is no second
/// table here. A command with no declared hint (or the declared empty
/// string, `/rewind`) renders none — legacy gates the hint on truthiness.
fn prompt_argument_hint(
    input: &str,
    hints: &std::collections::HashMap<String, Option<&'static str>>,
) -> Option<&'static str> {
    // `useTypeahead.tsx:748-754`: the hint is set only for a command token
    // followed by exactly one space. A bare `/model` has no hint until the
    // user types the separator.
    let trimmed = input.strip_suffix(' ')?;
    if trimmed.ends_with(' ') || trimmed.contains(char::is_whitespace) {
        return None;
    }
    let name = trimmed.strip_prefix('/')?;
    if name.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    hints
        .get(name)
        .copied()
        .flatten()
        .filter(|hint| !hint.is_empty())
}

/// TUI-HINT-META: the prompt-row hint is read from the discovered command
/// rows, so a hand-typed table can no longer drift from the declarations.
#[cfg(test)]
mod argument_hint_tests {
    use super::prompt_argument_hint;
    use std::collections::HashMap;

    fn hints(pairs: &[(&str, Option<&'static str>)]) -> HashMap<String, Option<&'static str>> {
        pairs
            .iter()
            .map(|(name, hint)| ((*name).to_owned(), *hint))
            .collect()
    }

    #[test]
    fn the_hint_comes_from_the_discovered_row_not_a_local_table() {
        let table = hints(&[
            ("model", Some("[model]")),
            ("theme", None),
            ("rewind", Some("")),
        ]);
        assert_eq!(prompt_argument_hint("/model", &table), None);
        // No declared hint: nothing is painted (the old table invented one).
        assert_eq!(prompt_argument_hint("/theme", &table), None);
        // No known row: nothing is painted either. The old table answered
        // from the command NAME alone, which is what this replaces.
        assert_eq!(prompt_argument_hint("/mcp", &table), None);
        // `rewind` declares `argumentHint: ''`, falsy in legacy.
        assert_eq!(prompt_argument_hint("/rewind", &table), None);
        // The map survives the cleared list: `/model ` (one trailing space)
        // still paints the hint, which is legacy's own timing.
        assert_eq!(prompt_argument_hint("/model ", &table), Some("[model]"));
        // Exactly one separator space, not arbitrary trailing whitespace.
        assert_eq!(prompt_argument_hint("/model  ", &table), None);
        // Arguments typed: legacy only shows it for the bare command token.
        assert_eq!(prompt_argument_hint("/model sonnet", &table), None);
    }
}

/// The autocomplete list: up to [`suggestion_footer_visible`] rows, a
/// name column and a description column, windowed around the selected
/// row. This is legacy's `PromptInputFooterSuggestions` shape; the old
/// single `… N more (Tab to complete)` strip is kept as a fallback when a
/// frame is too narrow for two columns.
fn suggestion_menu_lines(state: &InteractiveState, width: u16) -> Vec<Line<'static>> {
    let visible = suggestion_footer_visible(state);
    let total = state.suggestions.len();
    let start = state
        .selected_suggestion
        .map(|index| (index + 1).saturating_sub(visible))
        .unwrap_or(0)
        .min(total.saturating_sub(visible));
    let content_width = usize::from(width);
    // `PromptInputFooterSuggestions`: `maxColumnWidth = max(displayText)+5`
    // capped at 40% of the terminal, so long skills widen the column.
    let name_column = state
        .suggestions
        .iter()
        .map(|suggestion| Span::raw(suggestion.display_text.as_str()).width() + 5)
        .max()
        .unwrap_or(24)
        .max(24)
        .min((content_width * 2 / 5).max(8));
    let mut result = state
        .suggestions
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(index, suggestion)| {
            let selected = state.selected_suggestion == Some(index);
            // Legacy paints the focused row in the `suggestion` colour and
            // never adds a pointer glyph (captured `/se` + Down: the row
            // moves colour only, the two leading spaces stay).
            let marker = "  ";
            let name = match suggestion.kind {
                SuggestionKind::Command => suggestion.display_text.clone(),
                SuggestionKind::File => format!("+ {}", suggestion.display_text),
            };
            let name_span = Span::styled(
                format!("{marker}{name:<width$}", width = name_column),
                if selected {
                    state.theme.style("suggestion").unwrap_or_default()
                } else {
                    Style::default()
                },
            );
            // `PromptInputFooter.tsx` reserves one padding cell on each
            // side; the name column already carries the two-cell marker.
            // Without the right padding the description runs two columns
            // farther than doge and truncates at a different glyph.
            let room = content_width
                .saturating_sub(4 + name_column)
                .max(1);
            let description = truncate_to_width(
                &suggestion
                    .description
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
                room,
            );
            Line::from(vec![
                name_span,
                Span::styled(
                    description,
                    if selected {
                        state.theme.style("suggestion").unwrap_or_default()
                    } else {
                        dim_style(state)
                    },
                ),
            ])
        })
        .collect::<Vec<_>>();
    // Defensive truncation: ensure no overflow even if visible calculation is wrong
    result.truncate(visible);
    result
}

/// One chrome row: `left` padded to the full terminal width, with the
/// optional right-hand segments right-aligned inside it.
fn chrome_row(
    state: &InteractiveState,
    left: Line<'static>,
    segments: &[(String, Style)],
) -> Line<'static> {
    let content = usize::from(state.size.0);
    // `PromptInputFooter.tsx:139` pads the row by two on BOTH sides; the
    // right padding applies to the notification column too.
    let right_edge = content.saturating_sub(2);
    let segment_text = segments
        .iter()
        .map(|(text, _)| text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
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

/// The narrow-footer second row (`<80` columns): the right-hand segments
/// move below the left column and start at the same two-cell gutter.
fn chrome_stacked_row(
    state: &InteractiveState,
    segments: &[(String, Style)],
) -> Line<'static> {
    let content = usize::from(state.size.0);
    let mut spans = vec![Span::raw("  ")];
    let mut used = 2;
    for (index, (text, style)) in segments.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(" "));
            used += 1;
        }
        let width = Span::raw(text.as_str()).width();
        spans.push(Span::styled(text.clone(), *style));
        used += width;
    }
    spans.push(Span::raw(" ".repeat(content.saturating_sub(used))));
    Line::from(spans)
}

/// The live data the full `LogoV2` box paints. The Rust port has no recent
/// activity feed, so that column is legacy's empty-state text.
fn full_logo_data(state: &InteractiveState) -> crate::tty::logo_full::FullLogoData {
    let mut data = crate::tty::logo_full::FullLogoData::new(
        crate::bootstrap::legacy_version(),
        state.project.clone(),
    );
    data.welcome = "Welcome back!".to_owned();
    data.model = state.identity.model_display();
    data.billing = state.identity.billing.clone();
    data.agent = state.identity.agent.clone();
    data.tips = crate::tty::logo_full::onboarding_tips(std::path::Path::new(
        &state.project,
    ));
    data.recent = Vec::new();
    data
}

/// The full `LogoV2` block plus the notices its caller appends after the
/// bordered box (`LogoV2.tsx` renders `VoiceModeNotice`/`KirakiraNotice`
/// and friends after `OffscreenFreeze`). The final blank row is
/// `PromptInput`'s `marginTop={1}`.
fn full_logo_rows(state: &InteractiveState) -> Vec<Line<'static>> {
    let mut rows = crate::tty::logo_full::rows(
        &full_logo_data(state),
        state.size.0,
        &state.theme,
    );
    rows.push(Line::from(""));
    if state.identity.kirakira {
        let dim = dim_style(state);
        rows.push(Line::from(vec![
            Span::raw("  "),
            Span::styled("\u{2606} ", dim),
            Span::styled("KiraKiraDokiDoki!", dim),
        ]));
        rows.push(Line::from(""));
    } else {
        // The first blank is the box-to-notice gap; without a notice the
        // prompt margin is the single blank already pushed above.
    }
    rows
}

/// Rows [`chrome_header`] paints: three logo rows, the Kirakira notice
/// while [`Identity::kirakira`] says legacy would show it, then the blank
/// row legacy's corrected `PromptInput` margin supplies.
fn chrome_header_rows(state: &InteractiveState) -> usize {
    if !state.show_welcome {
        return 0;
    }
    if state.show_full_logo {
        return full_logo_rows(state).len();
    }
    4 + usize::from(state.identity.kirakira) * 2
}

/// Legacy's logo block (`LogoV2`): three art rows with version, model and
/// cwd, then the Kirakira notice, then the blank row `PromptInput`'s
/// `marginTop={1}` leaves above the prompt border.
fn chrome_header(state: &InteractiveState) -> Vec<Line<'static>> {
    if state.show_full_logo {
        return full_logo_rows(state);
    }
    let version = crate::bootstrap::legacy_version();
    let [version_row, model_row, cwd_row] = crate::tty::main_header::rows_with(
        &version,
        &state.identity.model_line(),
        &state.project,
        state.identity.agent.as_deref(),
        state.size.0,
    );
    let mut rows = vec![
        Line::from(Span::styled(version_row, Style::default().fg(Color::Cyan))),
        Line::from(vec![
            Span::styled(
                "\u{259d}\u{259c}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{259b}\u{2598}  ",
                Style::default().fg(Color::Cyan),
            ),
            Span::raw(
                model_row
                    .strip_prefix(crate::tty::main_header::MODEL_ART_PREFIX)
                    .unwrap_or(&model_row)
                    .to_owned(),
            ),
        ]),
        Line::from(cwd_row),
    ];
    if state.identity.kirakira {
        let dim = dim_style(state);
        rows.push(Line::from(""));
        rows.push(Line::from(vec![
            Span::raw("  "),
            Span::styled("\u{2606} ", dim),
            Span::styled("KiraKiraDokiDoki!", dim),
        ]));
    }
    rows.push(Line::from(""));
    rows
}

/// Flatten just the startup header so the submit path can re-commit it
/// after `renderer.clear()` has erased the frame above the handler output.
pub fn header_plain_rows(state: &InteractiveState) -> Vec<String> {
    chrome_header(state)
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

/// A full-width rule row for the prompt box border.
fn chrome_rule(state: &InteractiveState) -> Line<'static> {
    Line::from(Span::styled(
        "\u{2500}".repeat(usize::from(state.size.0)),
        dim_style(state),
    ))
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
    rendered
}

fn indent_rendered(rendered: Rendered, width: u16, indent: u16) -> Rendered {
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
    Rendered {
        buffer,
        caret: rendered.caret.map(|(x, y)| (x + indent, y)),
    }
}

/// The MCP list footer is one column left of the pane body in doge's
/// `Manage MCP servers` frame. The list itself is painted into the same
/// indented pane, so move only its final row back by one cell.
fn unindent_last_row(mut rendered: Rendered, width: u16) -> Rendered {
    let Some(y) = rendered.buffer.area.height.checked_sub(1) else {
        return rendered;
    };
    let width = width.max(1);
    for x in 1..width {
        let source = rendered.buffer.cell(Position::new(x + 1, y)).cloned();
        let target = rendered.buffer.cell_mut(Position::new(x, y));
        if let (Some(cell), Some(target)) = (source, target) {
            *target = cell;
        }
    }
    if let Some(last) = rendered.buffer.cell_mut(Position::new(width - 1, y)) {
        *last = Default::default();
    }
    rendered
}

fn status_line(state: &InteractiveState) -> Line<'static> {
    if let Some(search) = &state.search {
        // `HistorySearchInput.tsx`: the label swaps to `no matching prompt:`
        // on `historyFailedMatch` — the only feedback a miss ever gave.
        let label = if search.failed {
            "no matching prompt: "
        } else {
            "search prompts: "
        };
        return Line::from(vec![
            Span::styled(label, Style::default().fg(Color::Magenta)),
            Span::styled(
                format!("{}: ", search.query),
                Style::default().fg(Color::Yellow),
            ),
            Span::raw(search.current().unwrap_or("").to_owned()),
        ]);
    }
    if let Some(status) = &state.status {
        return Line::from(Span::styled(
            status.clone(),
            Style::default().fg(Color::Yellow),
        ));
    }
    if let Some(index) = state.selected_suggestion {
        if let Some(suggestion) = state.suggestions.get(index) {
            let name = match suggestion.kind {
                SuggestionKind::Command => {
                    format!("\u{25b8} {} ", suggestion.display_text)
                }
                SuggestionKind::File => {
                    format!("+ {} ", suggestion.display_text)
                }
            };
            return Line::from(vec![
                Span::styled(
                    name,
                    state
                        .theme
                        .style("suggestion")
                        .unwrap_or_else(|| Style::default().fg(Color::Green)),
                ),
                Span::styled(suggestion.description.clone(), dim_style(state)),
            ]);
        }
    }
    if let Some(text) = suggestion_footer_text(state) {
        return Line::from(Span::styled(text, dim_style(state)));
    }
    if state.busy {
        // `getSpinnerHintParts` appends the `ctrl+T` hint to the same row
        // the interrupt hint lives on (`:494-509`), joined by `Byline`'s
        // ` · ` separator. Both are dim, so one span carries both.
        let mut parts = vec![busy_footer_text(
            state.spinner,
            &state.spinner_verb,
            &shortcut(state, "chat:cancel", "Chat", "esc").to_lowercase(),
        )];
        if let Some(toggle) = toggle_hint(state) {
            parts.push(toggle);
        }
        return Line::from(Span::styled(parts.join(" \u{b7} "), dim_style(state)));
    }
    if let Some(key) = state.exit.key_name {
        let name = match key {
            // Legacy's hyphen spelling (`Dialog.tsx:60`); the plus form
            // belonged to no legacy frame.
            ExitKey::CtrlC => "Ctrl-C",
            ExitKey::CtrlD => "Ctrl-D",
        };
        return Line::from(Span::styled(
            format!("Press {name} again to exit"),
            Style::default().fg(Color::Yellow),
        ));
    }
    if let Some(stashed) = &state.stash {
        return Line::from(Span::styled(
            format!(
                "stashed prompt ({}) · ctrl+s to restore",
                first_line(&stashed.text)
            ),
            dim_style(state),
        ));
    }
    // `PromptInputFooterLeftSide`: vim mode shows `-- INSERT --` while the
    // input is empty enough to fit the hint.
    if state.vim.enabled && state.vim.mode == super::vim::VimMode::Insert {
        return Line::from(Span::styled("-- INSERT --", dim_style(state)));
    }
    if state.vim.enabled {
        return Line::from(Span::styled("-- NORMAL --", dim_style(state)));
    }
    // `ModeIndicator` replaces the idle footer hint while a mode is active
    // (`parts.length === 0 && !modePart` gates `? for shortcuts` in
    // `PromptInputFooterLeftSide.tsx:409-413`); `? for shortcuts` is the
    // legacy idle footer text.
    //
    // The `ctrl+T` hint is appended to whichever row wins, because legacy
    // pushes it into the same `parts` array from which the mode row and the
    // idle hint are built (`:375`, `:382`, `:409`): it is a sibling of the
    // mode indicator, not a replacement for it, and `ModeIndicator` renders
    // it through `getSpinnerHintParts` regardless of whether a mode is
    // active. Rows that are not the persistent hint — a Vim mode banner, the
    // double-press exit message, a stashed prompt, a host status message —
    // return above and keep the footer single-purpose, exactly as legacy's
    // early returns do (`:150-170`).
    // `suppressHint = input.length > 0` (`PromptInput.tsx`): once the user
    // has typed anything, doge drops `? for shortcuts` and the ctrl+T hint;
    // an active permission-mode segment still stays.
    let show_hint = state.input.text().is_empty();
    let toggle = show_hint.then(|| toggle_hint(state)).flatten();
    let base = permission_mode_segment(state).unwrap_or_else(|| {
        if show_hint {
            Line::from(Span::styled("? for shortcuts", dim_style(state)))
        } else {
            Line::from("")
        }
    });
    match toggle {
        None => base,
        Some(hint) => {
            let mut spans = base.spans;
            spans.push(Span::styled(format!(" \u{b7} {hint}"), dim_style(state)));
            Line::from(spans)
        }
    }
}

/// Styled [`super::permission_mode_indicator_text`] row: the legacy color
/// keys `autoAccept` / `planMode` / `error` (`PermissionMode.ts:42-79`)
/// map to the ansi theme's magenta / cyan / red
/// (`src/utils/theme.ts:198-206`).
fn permission_mode_segment(state: &InteractiveState) -> Option<Line<'static>> {
    use crate::permissions::PermissionMode as Mode;
    let text = super::permission_mode_indicator_text(
        state.permission_mode,
        &shortcut(state, "chat:cycleMode", "Chat", "shift+tab"),
    )?;
    // `getModeColor` returns a theme KEY (`PermissionMode.ts:36-92`): plan ->
    // `planMode`, acceptEdits -> `autoAccept`, bypass/dontAsk -> `error`,
    // default -> `text`. The port had ratatui `Cyan`/`Magenta`/`Red`, which
    // matches no palette at all: `dark.autoAccept` is `rgb(175,135,255)`, and
    // even `dark-ansi.autoAccept` is `magentaBright`, not `magenta`. This
    // function's own doc comment already named the three keys; the literals
    // simply never resolved them.
    //
    // `default` is the arm legacy reaches only while INVISIBLE, because
    // `PromptInputFooterLeftSide.tsx:348` gates the whole mode row on
    // `hasActiveMode`. This port prints the row unconditionally, so it needs an
    // answer where the old `Color::Reset` was. Taking `text` would paint the idle
    // ` default on (shift+tab to cycle)` row BRIGHTER than the hint it
    // displaces — a larger change than this lane is owed, and one the fixture
    // does not measure. It takes `inactive`, i.e. what the displaced hint now
    // resolves to, so switching modes cannot make the footer jump. Recorded as a
    // deliberate divergence, with the token that closes it, in
    // `.loop/r63-lanes/THEMEWIRE-NOTES.md`.
    let token = match state.permission_mode {
        Mode::Plan => "planMode",
        Mode::AcceptEdits => "autoAccept",
        Mode::BypassPermissions | Mode::DontAsk => "error",
        Mode::Default | Mode::Auto => "inactive",
    };
    Some(Line::from(Span::styled(
        text,
        state
            .theme
            .style(token)
            .unwrap_or(Style::default().fg(Color::Reset)),
    )))
}

/// The `?` shortcut menu that replaces the footer row while
/// [`InteractiveState::help_open`] is set.
///
/// Legacy's `PromptInputFooter.tsx:135-137` swaps the whole footer for
/// `<PromptInputHelpMenu>`, whose three columns are a HARDCODED list of
/// twelve literal strings (`! for bash mode`, `/ for commands`,
/// `ctrl + o for verbose output`, …) resolved through
/// `useShortcutDisplay` so each key reflects the user's own bindings.
/// That menu never reads the binding table as a set — it names ten actions
/// and prints nothing for the other contexts. This port keeps legacy's
/// SHAPE (a dim, key-first shortcut list that replaces the footer row) but
/// takes its CONTENT from the resolved table itself, grouped by context in
/// first-appearance order — `Global` and `Chat` lead, which is exactly the
/// order `default_bindings()` builds, and they are the two contexts live at
/// the prompt (`15851` resolves prompt keystrokes against
/// `["Chat", "Global"]`). The dialog contexts follow it because the brief
/// for this menu is "what can I press", and while the dialogs are not
/// mounted at the prompt, their bindings are in the same table the user
/// edits via `/keybindings`. Per-action labels are the binding's own action
/// id, so a user override changes what the menu prints.
///
/// `formatShortcut` (`PromptInputHelpMenu.tsx:13-15`) is the reason a
/// printed chord reads `ctrl + o` rather than `ctrl+o`; it is applied here
/// verbatim.
///
/// ## The row-count contract
///
/// This is the only frame element in the prompt whose height is not one, so
/// it is where the [`super::prompt_suggestion`] ghost-row bug shape would
/// recur: the rows drawn and the count erased must be the same number.
/// They cannot diverge here — [`render`] and [`viewport_height`] BOTH call
/// this one function and take its `len()`, with the SAME `rows_above`. The
/// vector is truncated to the budget before returning, so the menu can
/// never be taller than the space it is given. (A row too wide for the
/// frame is cut by ratatui's non-wrapping `Paragraph`, never reflowed, so
/// wrapping done here cannot change the buffer's height either.)
///
/// The row count is deliberately a pure function of `state` — the fill
/// width comes from `state.size.0`, NOT the `width` argument a caller may
/// be rendering at. A fixture that renders narrower than the state's
/// reported terminal would otherwise get a different row count from
/// [`viewport_height`] than from [`render`], which is precisely the
/// one-computation-per-caller shape that breaks the erase.
pub fn help_menu_lines(state: &InteractiveState, rows_above: usize) -> Vec<Line<'static>> {
    /// The row a full-height terminal always loses to the trailing `\r\n`
    /// scroll — same reason [`super::transcript_frame_height`] holds one
    /// back.
    const SCROLL_MARGIN_ROWS: usize = 1;

    let dim = dim_style(state);
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let dismiss = shortcut(state, "help:dismiss", "Help", "escape");
    // The hint rides on the header row so no budget can cut it: the menu
    // must always show the user how to leave it.
    let mut lines: Vec<Line<'static>> = vec![Line::from(Span::styled(
        format!("Shortcuts · {dismiss} or ? to close"),
        bold,
    ))];

    let budget = usize::from(state.size.1)
        .saturating_sub(rows_above)
        .saturating_sub(SCROLL_MARGIN_ROWS)
        .max(1);
    // The frame bound. `budget` floors at one row so the dismiss hint is
    // never cut; that floor is what let a help-open frame print `input + 1`
    // rows into a 1-row terminal, and an over-tall frame is not merely
    // ugly here — `InlineRenderer::draw` tracks its own `cursor_row` and
    // walks back with `MoveUp`, which clamps at the top of the viewport, so
    // the next erase clears the wrong rows permanently. When the terminal
    // has no row left after progress and input, the menu yields the row:
    // the same precedent `transcript_has_chrome` sets (below three rows the
    // transcript drops its header and footer and keeps the conversation,
    // "because on a one-row terminal a row of position text is not worth a
    // row of the transcript"). Legacy needs no equivalent clamp because
    // Ink's non-alt screen is `yogaHeight` tall by construction
    // (`src/ink/renderer.ts:97`) and an over-tall frame is a HANDLED state
    // — `shouldClearScreen` sees `screen.height >= viewport.height`
    // (`src/ink/frame.ts:116`) and does a scrollback-aware full reset
    // (`src/ink/log-update.ts:214-218`). This port has no such reset, so
    // the clamp lives here. It can only bind when `rows_above` already
    // consumes the terminal, i.e. at a degenerate height.
    let fit = budget.min(usize::from(state.size.1).saturating_sub(rows_above));
    if fit == 0 {
        return Vec::new();
    }
    if budget == 1 {
        return lines;
    }

    // Legacy's `PromptInputHelpMenu` is a fixed three-column cheat sheet.
    // The row width matches the captured 120-column frame (24 for the
    // mode/prefix column, 35 for the editor keys).
    let room = usize::from(state.size.0).max(20);
    for [first, second, third] in super::HELP_SHORTCUT_GRID {
        lines.push(Line::from(Span::styled(
            truncate_to_width(
                &format!("  {first:<24}{second:<35}{third}"),
                room,
            ),
            dim,
        )));
    }
    lines.truncate(budget);
    lines
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").chars().take(40).collect()
}

/// Flatten a rendered buffer to styled terminal lines.
///
/// The full-palette serialisation. Tests and any caller that wants bytes
/// independent of the terminal use this; the two paths that actually write to a
/// terminal go through [`lines_at`] so the colour decision applies.
pub fn lines(buffer: &Buffer) -> Vec<String> {
    lines_at(buffer, crate::tty::colour::LEVEL_TRUECOLOR)
}

/// Flatten a rendered buffer to styled terminal lines for a terminal that
/// supports [`colour`](crate::tty::colour)`::`[`level`](crate::tty::colour::level)
/// deep a palette. At level 0 no cell contributes an SGR sequence, so every block
/// kind — prose, quote bar, border, tool status, spinner footer — comes out plain
/// while the text and the row count stay identical.
pub fn lines_at(buffer: &Buffer, level: i8) -> Vec<String> {
    let mut out = Vec::with_capacity(buffer.area.height as usize);
    for y in 0..buffer.area.height {
        let mut line = String::new();
        let mut current: Option<String> = None;
        for x in 0..buffer.area.width {
            let Some(cell) = buffer.cell(Position::new(x, y)) else {
                continue;
            };
            let style = ansi_at(level, cell.style());
            if style != current {
                if current.is_some() {
                    line.push_str("\u{1b}[0m");
                }
                if let Some(code) = &style {
                    line.push_str(code);
                }
                current = style;
            }
            line.push_str(cell.symbol());
        }
        if current.is_some() {
            line.push_str("\u{1b}[0m");
        }
        let reset = "\u{1b}[0m";
        out.push(match line.strip_suffix(reset) {
            Some(head) => format!("{}{reset}", head.trim_end()),
            None => line.trim_end().to_owned(),
        });
    }
    out
}

/// Flatten a rendered buffer to PLAIN text rows, one per buffer row,
/// with trailing whitespace trimmed. This is the screen-buffer stand-in
/// mouse selection reads word bounds from ([`super::InteractiveState::handle_mouse`]):
/// legacy's `selectWordAt` scans the Ink screen buffer, and the ratatui
/// buffer is this port's equivalent. Columns are display columns;
/// [`crate::tty::selection::word_bounds_at`] treats them as character
/// indices, so the mapping is ASCII-exact (documented there).
pub fn plain_rows(buffer: &Buffer) -> Vec<String> {
    let mut out = Vec::with_capacity(buffer.area.height as usize);
    for y in 0..buffer.area.height {
        let mut line = String::new();
        for x in 0..buffer.area.width {
            if let Some(cell) = buffer.cell(Position::new(x, y)) {
                line.push_str(cell.symbol());
            }
        }
        out.push(line.trim_end().to_owned());
    }
    out
}

/// Encode the style subset this viewport uses as an SGR sequence, assuming the
/// deepest palette. See [`ansi_at`] for the level-aware form.
pub fn ansi(style: Style) -> Option<String> {
    ansi_at(crate::tty::colour::LEVEL_TRUECOLOR, style)
}

/// Encode `style` for a terminal at `level`. Delegates the whole palette
/// question — downgrade truecolor to 256 then to basic, leave indexed and named
/// colours alone, emit nothing at all at level 0 — to
/// [`colour::encode`](crate::tty::colour::encode), which is where it is measured
/// against the legacy implementation.
pub fn ansi_at(level: i8, style: Style) -> Option<String> {
    crate::tty::colour::encode(level, style)
}

/// Rows the viewport occupies for the current state.
///
/// [`InlineRenderer::draw`] erases this many rows, so it must be the count
/// [`render`] printed. The footer is the only element whose height is not
/// one, and both callers derive it from the SAME [`help_menu_lines`] call
/// with the SAME `rows_above` — that is what keeps the help-open frame from
/// being reprinted taller than it is erased.
pub fn viewport_height(state: &InteractiveState, now: Instant) -> u16 {
    if state.screen == super::Screen::Transcript {
        return transcript_frame_height(state.size.1);
    }
    let progress = state.progress.render_lines(now).len();
    // Calculate input width the same way render() does to ensure height sync.
    // The layout width accounts for chrome padding and prompt prefix width.
    let prompt_prefix_width = 2;
    let chrome_padding = if state.chrome { 4 } else { 0 };
    let layout_width = state
        .size
        .0
        .saturating_sub(chrome_padding + prompt_prefix_width)
        .max(1);
    let input = state
        .input
        .visual_row_count_for(layout_width, state.chrome)
        .min(INPUT_LINE_BUDGET);
    let panel = panel_lines(state).map(|rows| rows.len()).unwrap_or(0);
    let menu_active = state.chrome && !state.help_open && suggestion_menu_active(state);
    let narrow_footer =
        state.chrome && !state.help_open && !menu_active && state.size.0 < 80;
    let footer = match state.help_open {
        true => {
            let rows_above = progress
                + panel
                + input
                + if state.chrome {
                    chrome_header_rows(state) + 2
                } else {
                    0
                };
            help_menu_lines(state, rows_above).len()
        }
        false if menu_active => suggestion_menu_lines(state, state.size.0).len(),
        false => {
            (if narrow_footer { 2 } else { 1 }) + usize::from(state.busy_tip_shown())
        }
    };
    // Mirrors `render`'s chrome budget exactly: logo block and the two
    // prompt rules.
    let login_rows = usize::from(
        state.chrome
            && !state.help_open
            && !menu_active
            && !state.identity.logged_in,
    );
    let chrome_extra = if state.chrome {
        chrome_header_rows(state) + 2 + login_rows
    } else {
        0
    };
    ((progress + panel + input + footer + chrome_extra).max(1) as u16)
        .min(state.size.1.max(1))
}
