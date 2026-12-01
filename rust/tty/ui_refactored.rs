// Refactored UI rendering with separated concerns
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    text::Line,
};
use std::time::Instant;
use super::{InteractiveState, Rendered, Screen};

/// Main render dispatcher - delegates to specialized renderers
pub fn render(state: &InteractiveState, width: u16, now: Instant) -> Rendered {
    state.clear_frame_links();

    // Dialog rendering - priority order
    if let Some(rendered) = try_render_dialogs(state, width) {
        return rendered;
    }

    // Screen-specific rendering
    match state.screen {
        Screen::Transcript => render_transcript_screen(state, width),
        _ => render_prompt_screen(state, width, now),
    }
}

/// Try rendering any active dialog
fn try_render_dialogs(state: &InteractiveState, width: u16) -> Option<Rendered> {
    // Plugin manager
    if let Some(manager) = &state.plugin_manager {
        return Some(manager.render(width, &state.theme));
    }

    // Dialogs with direct rendering
    if let Some(dialog) = &state.feedback_dialog {
        return Some(dialog.render(width, &state.theme));
    }

    if let Some(dialog) = &state.add_dir {
        return Some(dialog.render(width, &state.theme));
    }

    if let Some(dialog) = &state.global_search {
        return Some(dialog.render_with_theme(width, state.size.1, &state.theme));
    }

    // Model pickers
    if let Some(picker) = &state.model_picker {
        return Some(render_model_picker(state, picker, width));
    }

    if let Some(picker) = &state.model_tier {
        return Some(picker.render(width, &state.theme));
    }

    // Dialogs with rule/indent decoration
    if let Some(dialog) = render_decorated_dialog(state, width) {
        return Some(dialog);
    }

    // Session/rewind pickers
    if let Some(rendered) = render_pickers(state, width) {
        return Some(rendered);
    }

    // Modal dialogs with cancel shortcut
    if let Some(rendered) = render_modal_dialogs(state, width) {
        return Some(rendered);
    }

    None
}

fn render_decorated_dialog(state: &InteractiveState, width: u16) -> Option<Rendered> {
    use super::{prepend_rule, indent_rendered, dim_style};

    if let Some(dialog) = &state.diff_dialog {
        return Some(prepend_rule(
            dialog.render(width, &state.theme),
            width,
            dim_style(state),
        ));
    }

    if let Some(dialog) = &state.stats_dialog {
        return Some(prepend_rule(
            dialog.render(width, &state.theme),
            width,
            dim_style(state),
        ));
    }

    if let Some(dialog) = &state.memory_dialog {
        return Some(prepend_rule(
            indent_rendered(
                dialog.render(width.saturating_sub(2), &state.theme),
                width,
                2,
            ),
            width,
            dim_style(state),
        ));
    }

    if let Some(dialog) = &state.skills_dialog {
        return Some(prepend_rule(
            indent_rendered(
                dialog.render(width.saturating_sub(2), &state.theme),
                width,
                2,
            ),
            width,
            dim_style(state),
        ));
    }

    None
}

fn render_modal_dialogs(state: &InteractiveState, width: u16) -> Option<Rendered> {
    use super::{prepend_rule, dim_style};

    let cancel = super::keybindings::get_shortcut_display(
        "confirm:no",
        "Confirmation",
        "Esc",
        &state.bindings,
    );

    if let Some(editor) = &state.theme_editor {
        return Some(prepend_rule(
            editor.render(width, &cancel, &state.theme, &state.bindings),
            width,
            dim_style(state),
        ));
    }

    if let Some(editor) = &state.permissions_editor {
        return Some(editor.render(width, &cancel, &state.theme));
    }

    if let Some(editor) = &state.hooks_menu {
        return Some(editor.render(width, &cancel, &state.theme));
    }

    if let Some(menu) = &state.agents_menu {
        return Some(menu.render(width, &cancel, &state.theme));
    }

    if let Some(menu) = &state.mcp_menu {
        return Some(menu.render(width, &cancel, &state.theme));
    }

    if let Some(editor) = &state.teleport_picker {
        return Some(editor.render(width, &cancel, &state.theme));
    }

    if let Some(picker) = &state.tasks_picker {
        return Some(picker.render(width, &cancel, &state.theme));
    }

    if let Some(dialog) = &state.setup_dialog {
        return Some(dialog.render(width, &cancel, &state.theme));
    }

    if let Some(picker) = &state.ide_picker {
        return Some(picker.render(width, &cancel, &state.theme));
    }

    None
}

fn render_pickers(state: &InteractiveState, width: u16) -> Option<Rendered> {
    if state.session_picker.is_none() && state.rewind_picker.is_none() {
        return None;
    }

    let cancel = super::keybindings::get_shortcut_display(
        "confirm:no",
        "Confirmation",
        "Esc",
        &state.bindings,
    );

    if let Some(picker) = &state.session_picker {
        return Some(picker.render(width, state.size.1, &cancel, &state.theme));
    }

    if let Some(picker) = &state.rewind_picker {
        return Some(picker.render(width, &cancel, &state.theme));
    }

    None
}

fn render_model_picker(
    state: &InteractiveState,
    picker: &super::model_picker::ModelPickerState,
    width: u16,
) -> Rendered {
    let shortcut = super::keybindings::get_shortcut_display(
        "select:cancel",
        "Select",
        "Esc",
        &state.bindings,
    );

    picker.render(
        width,
        if state.exit.pending {
            state.status.as_deref().unwrap_or(&shortcut)
        } else {
            &shortcut
        },
    )
}

fn render_transcript_screen(state: &InteractiveState, width: u16) -> Rendered {
    super::ui::render_transcript(state, width)
}

fn render_prompt_screen(state: &InteractiveState, width: u16, now: Instant) -> Rendered {
    // Delegate to prompt renderer
    PromptRenderer::new(state, width, now).render()
}

/// Separated prompt screen renderer
struct PromptRenderer<'a> {
    state: &'a InteractiveState,
    width: u16,
    now: Instant,
}

impl<'a> PromptRenderer<'a> {
    fn new(state: &'a InteractiveState, width: u16, now: Instant) -> Self {
        Self { state, width, now }
    }

    fn render(self) -> Rendered {
        // Calculate layout components
        let layout_calc = LayoutCalculation::new(self.state, self.width, self.now);

        // Build frame
        let area = Rect::new(0, 0, self.width.max(1), layout_calc.height);
        let mut buffer = Buffer::empty(area);
        let mut lines: Vec<Line> = Vec::new();

        // Render components in order
        self.render_header(&mut lines, &layout_calc);
        self.render_progress(&mut lines, &layout_calc);
        self.render_panel(&mut lines, &layout_calc);
        self.render_input(&mut lines, &layout_calc);
        self.render_ghost(&mut lines, &layout_calc);
        self.render_footer(&mut lines, &layout_calc);

        // Convert to buffer
        lines.truncate(usize::from(layout_calc.height));
        use ratatui::widgets::{Paragraph, Widget};
        Paragraph::new(lines).render(area, &mut buffer);

        Rendered {
            buffer,
            caret: layout_calc.caret,
        }
    }

    fn render_header(&self, lines: &mut Vec<Line>, _calc: &LayoutCalculation) {
        if self.state.chrome && self.state.show_welcome {
            lines.extend(super::ui::chrome_header(self.state));
        }
    }

    fn render_progress(&self, lines: &mut Vec<Line>, calc: &LayoutCalculation) {
        use ratatui::text::Span;
        use ratatui::style::{Color, Style};

        for text in &calc.progress {
            lines.push(Line::from(Span::styled(
                format!("  {text}"),
                Style::default().fg(Color::DarkGray),
            )));
        }
    }

    fn render_panel(&self, lines: &mut Vec<Line>, calc: &LayoutCalculation) {
        if let Some(panel) = &calc.panel {
            lines.extend(panel.clone());
        }
    }

    fn render_input(&self, lines: &mut Vec<Line>, calc: &LayoutCalculation) {
        // Chrome top rule
        if self.state.chrome {
            lines.push(super::ui::chrome_rule(self.state));
        }

        // Input rows
        for row in &calc.input_rows {
            lines.push(row.clone());
        }

        // Chrome bottom rule
        if self.state.chrome {
            lines.push(super::ui::chrome_rule(self.state));
        }
    }

    fn render_ghost(&self, lines: &mut Vec<Line>, calc: &LayoutCalculation) {
        if let Some(ghost_line) = &calc.ghost_line {
            lines.push(ghost_line.clone());
        }
    }

    fn render_footer(&self, lines: &mut Vec<Line>, calc: &LayoutCalculation) {
        if let Some(help_menu) = &calc.help_menu {
            lines.extend(help_menu.clone());
        } else if let Some(suggestion_menu) = &calc.suggestion_menu {
            lines.extend(suggestion_menu.clone());
        } else {
            self.render_status_footer(lines, calc);
        }
    }

    fn render_status_footer(&self, lines: &mut Vec<Line>, calc: &LayoutCalculation) {
        let mut status = super::ui::status_line(self.state);

        if self.state.chrome {
            // Chrome footer formatting
            lines.push(super::ui::chrome_row(
                self.state,
                status,
                &super::ui::footer_account(self.state),
            ));

            if !self.state.identity.logged_in && calc.help_menu.is_none() && calc.suggestion_menu.is_none() {
                lines.push(super::ui::login_prompt_line(self.state));
            }

            if self.state.busy_tip_shown() {
                lines.push(super::ui::busy_tip_line(self.state));
            }
        } else {
            lines.push(status);
        }
    }
}

/// Pre-calculated layout components
struct LayoutCalculation {
    height: u16,
    progress: Vec<String>,
    panel: Option<Vec<Line<'static>>>,
    input_rows: Vec<Line<'static>>,
    ghost_line: Option<Line<'static>>,
    help_menu: Option<Vec<Line<'static>>>,
    suggestion_menu: Option<Vec<Line<'static>>>,
    caret: Option<(u16, u16)>,
}

impl LayoutCalculation {
    fn new(state: &InteractiveState, width: u16, now: Instant) -> Self {
        // Extract calculation logic from original render function
        // This is a simplified structure - full implementation would mirror original logic
        let progress = state.progress.render_lines(now);
        let panel = super::ui::panel_lines(state);

        // Placeholder - actual implementation would calculate all components
        Self {
            height: 10,
            progress,
            panel,
            input_rows: Vec::new(),
            ghost_line: None,
            help_menu: None,
            suggestion_menu: None,
            caret: None,
        }
    }
}
