use super::{OverlayKey, picker_frame, picker_styles, ui};
use crate::tty::model_picker::ModelTier;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelTierOutcome {
    Choose(ModelTier),
    Done(String),
    Cancel,
}

#[derive(Clone, Debug)]
pub struct ModelTierState {
    summary: String,
    focus: usize,
}

impl ModelTierState {
    pub fn new(summary: String) -> Self {
        Self { summary, focus: 0 }
    }

    pub fn apply(&mut self, key: OverlayKey) -> Option<ModelTierOutcome> {
        match key {
            OverlayKey::Up | OverlayKey::Char('k') => {
                self.focus = (self.focus + 3) % 4;
                None
            }
            OverlayKey::Down | OverlayKey::Char('j') => {
                self.focus = (self.focus + 1) % 4;
                None
            }
            OverlayKey::Submit => match self.focus {
                0 => Some(ModelTierOutcome::Choose(ModelTier::Fast)),
                1 => Some(ModelTierOutcome::Choose(ModelTier::Balance)),
                2 => Some(ModelTierOutcome::Choose(ModelTier::Quality)),
                3 => Some(ModelTierOutcome::Done(format!(
                    "Updated model mappings: {}",
                    self.display_summary()
                ))),
                _ => None,
            },
            OverlayKey::Cancel => Some(ModelTierOutcome::Cancel),
            _ => None,
        }
    }

    fn mapping(&self, tier: &str) -> &str {
        self.summary
            .split(" · ")
            .find_map(|part| part.strip_prefix(tier))
            .unwrap_or("Default")
            .trim()
    }

    /// `renderActiveModelSetting` prints the current default model's marketing
    /// name. The host currently supplies the short alias (`Sonnet`) for the
    /// implicit default, while legacy's table renders `Sonnet 4.6`; expand
    /// only that display segment so explicit user aliases stay untouched.
    fn display_summary(&self) -> String {
        let Some((active, rest)) = self.summary.split_once(" · ") else {
            return self.summary.clone();
        };
        let Some(model) = active.strip_prefix("Active ") else {
            return self.summary.clone();
        };
        let model = match model {
            "Sonnet (default)" => "Sonnet 4.6 (default)",
            "Opus (default)" => "Opus 4.6 (default)",
            "Haiku (default)" => "Haiku 4.5 (default)",
            other => other,
        };
        format!("Active {model} · {rest}")
    }

    pub fn render(&self, width: u16, theme: &crate::tty::theme::Theme) -> ui::Rendered {
        use ratatui::{
            style::Modifier,
            text::{Line, Span},
        };
        let (subtle, highlight, selected) = picker_styles(theme);
        let mut lines = vec![
            Line::default(),
            Line::from(Span::styled(
                "─".repeat(usize::from(width.max(1))),
                theme.style("permission").unwrap_or_else(|| {
                    ratatui::style::Style::default().fg(ratatui::style::Color::Cyan)
                }),
            )),
            Line::from(Span::styled(
                "  Model Selection".to_owned(),
                highlight.add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                "  Configure global Fast / Balance / Quality model redirection.".to_owned(),
                subtle,
            )),
            Line::default(),
            Line::from(Span::styled(
                "  Current model and mappings".to_owned(),
                highlight,
            )),
            Line::from(Span::styled(
                format!("  {}", self.display_summary()),
                subtle,
            )),
            Line::default(),
        ];
        let rows = [
            (
                "Fast Model",
                format!("Haiku alias → {}", self.mapping("Fast")),
            ),
            (
                "Balance Model",
                format!("Sonnet alias → {}", self.mapping("Balance")),
            ),
            (
                "Quality Model",
                format!("Opus alias → {}", self.mapping("Quality")),
            ),
            ("Done", "Close model selection.".to_owned()),
        ];
        let index_width = rows.len().to_string().len() + 2;
        let label_width = rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0);
        for (index, (label, description)) in rows.into_iter().enumerate() {
            let marker = if self.focus == index { "❯" } else { " " };
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(marker.to_owned(), selected),
                Span::raw(" "),
                Span::styled(
                    format!("{:<width$}", format!("{}.", index + 1), width = index_width),
                    subtle,
                ),
                Span::styled(
                    format!("{label:<label_width$}"),
                    if self.focus == index {
                        selected
                    } else {
                        ratatui::style::Style::default()
                    },
                ),
                Span::raw("  "),
                Span::styled(description, subtle),
            ]));
        }
        lines.push(Line::from(Span::styled(
            "  Enter to select · Esc to cancel",
            subtle.add_modifier(Modifier::ITALIC),
        )));
        picker_frame(lines, width)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain_rows(rendered: &ui::Rendered) -> Vec<String> {
        ui::lines(&rendered.buffer)
            .iter()
            .map(|row| crate::tty::strip_ansi_sequences(row))
            .collect()
    }

    #[test]
    fn tier_menu_selects_each_model_family_and_done() {
        let mut state = ModelTierState::new(
            "Active Sonnet (default) · Fast Haiku · Balance Default · Quality Opus".to_owned(),
        );
        assert_eq!(
            state.apply(OverlayKey::Submit),
            Some(ModelTierOutcome::Choose(ModelTier::Fast))
        );
        state.apply(OverlayKey::Down);
        assert_eq!(
            state.apply(OverlayKey::Submit),
            Some(ModelTierOutcome::Choose(ModelTier::Balance))
        );
        state.apply(OverlayKey::Down);
        assert_eq!(
            state.apply(OverlayKey::Submit),
            Some(ModelTierOutcome::Choose(ModelTier::Quality))
        );
        state.apply(OverlayKey::Down);
        assert_eq!(
            state.apply(OverlayKey::Submit),
            Some(ModelTierOutcome::Done(
                "Updated model mappings: Active Sonnet 4.6 (default) · Fast Haiku · Balance Default · Quality Opus".to_owned()
            ))
        );
        assert_eq!(state.mapping("Fast"), "Haiku");
        assert_eq!(state.mapping("Balance"), "Default");
        assert_eq!(
            state.apply(OverlayKey::Cancel),
            Some(ModelTierOutcome::Cancel)
        );
    }

    #[test]
    fn menu_has_doge_pane_numbering_and_active_model_version() {
        let state = ModelTierState::new(
            "Active Sonnet (default) · Fast Default · Balance Default · Quality Default".to_owned(),
        );
        let rendered = state.render(80, &crate::tty::theme::Theme::from_name("dark"));
        let rows = plain_rows(&rendered);
        assert_eq!(rows[0], "");
        assert_eq!(rows[1], "─".repeat(80), "{rows:?}");
        assert_eq!(rows[2], "  Model Selection");
        assert_eq!(
            rows[6],
            "  Active Sonnet 4.6 (default) · Fast Default · Balance Default · Quality Default"
        );
        assert_eq!(rows[8], "  ❯ 1. Fast Model     Haiku alias → Default");
        assert_eq!(rows[9], "    2. Balance Model  Sonnet alias → Default");
        assert_eq!(rows[11], "    4. Done           Close model selection.");
        assert_eq!(rows[12], "  Enter to select · Esc to cancel");
    }
}
