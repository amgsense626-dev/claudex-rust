//! The `/skills` dialog, following doge's `SkillsMenu.tsx`.
//!
//! The data and grouping come from [`crate::skills::collect_skill_panel_rows`],
//! the same core that owns the legacy admission filter, source buckets,
//! frontmatter token estimate and within-group ordering.

use std::path::{Path, PathBuf};

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use super::{OverlayKey, picker_frame, picker_styles, ui};
use crate::{
    skills::{SkillPanelGroup, collect_skill_panel_rows},
    tty::theme::Theme,
};

pub const TITLE: &str = "Skills";
pub const EMPTY_MESSAGE: &str = "No skills found";
pub const EMPTY_CREATE_HINT: &str = "Create skills in .codeness/skills/ or ~/.codeness/skills/";
pub const CLOSE_HINT: &str = "Esc to close";
pub const DISMISS_MESSAGE: &str = "Skills dialog dismissed";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillsDialogOutcome {
    Redraw,
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    Select(String),
    Close,
}

#[derive(Clone, Debug, Default)]
pub struct SkillsDialogState {
    groups: Vec<SkillPanelGroup>,
    project: PathBuf,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SkillsDialogState {
    pub fn load(project: &Path, plugin_dirs: &[PathBuf]) -> Self {
        Self {
            groups: collect_skill_panel_rows(project, plugin_dirs),
            project: project.to_path_buf(),
        }
    }

    /// `SkillsMenu` is a read-only list with only Esc bound. The retained
    /// outcome enum matches the host seam, but selection keys are inert.
    pub fn apply(&mut self, key: OverlayKey) -> SkillsDialogOutcome {
        match key {
            OverlayKey::Cancel => SkillsDialogOutcome::Close,
            _ => SkillsDialogOutcome::Redraw,
        }
    }

    pub fn len(&self) -> usize {
        self.groups.iter().map(|group| group.skills.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn selected_index(&self) -> Option<usize> {
        None
    }

    pub fn selected_name(&self) -> Option<&str> {
        None
    }

    pub fn render(&self, width: u16, theme: &Theme) -> ui::Rendered {
        let (subtle, highlight, _selected) = picker_styles(theme);
        // `picker_frame` wraps every row it is given, and a wrapped skill row is
        // indistinguishable from a second skill (the continuation carries no
        // marker of its own), while the extra row comes out of the dialog's
        // fixed budget. Clip each dynamic row to the pane instead.
        let room = usize::from(width.max(1));
        let mut lines = vec![Line::from(Span::styled(
            TITLE.to_owned(),
            highlight.add_modifier(Modifier::BOLD),
        ))];

        if self.is_empty() {
            lines.push(Line::from(Span::styled(EMPTY_MESSAGE.to_owned(), subtle)));
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                EMPTY_CREATE_HINT.to_owned(),
                subtle,
            )));
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                CLOSE_HINT.to_owned(),
                subtle.add_modifier(Modifier::ITALIC),
            )));
            return picker_frame(lines, width);
        }

        let total = self.len();
        lines.push(Line::from(Span::styled(
            format!("{total} {}", if total == 1 { "skill" } else { "skills" }),
            subtle,
        )));

        for group in &self.groups {
            lines.push(Line::default());
            let subtitle = self.group_subtitle(group);
            let heading = match subtitle {
                Some(subtitle) => format!("{} ({subtitle})", group.title),
                None => group.title.clone(),
            };
            lines.push(Line::from(Span::styled(
                super::truncate_to_width(&heading, room),
                Style::default().add_modifier(Modifier::BOLD | Modifier::DIM),
            )));
            for row in &group.skills {
                let mut text = row.name.clone();
                if let Some(plugin) = &row.plugin_name {
                    text.push_str(&format!(" \u{b7} {plugin}"));
                }
                text.push_str(&format!(
                    " \u{b7} ~{} description tokens",
                    format_tokens(row.description_tokens)
                ));
                lines.push(Line::from(Span::styled(
                    super::truncate_to_width(&text, room),
                    subtle,
                )));
            }
        }

        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            CLOSE_HINT.to_owned(),
            subtle.add_modifier(Modifier::ITALIC),
        )));
        picker_frame(lines, width)
    }

    fn group_subtitle(&self, group: &SkillPanelGroup) -> Option<String> {
        if group.subtitle_roots.is_empty() {
            return None;
        }
        Some(
            group
                .subtitle_roots
                .iter()
                .map(|root| display_path(&self.project, root))
                .collect::<Vec<_>>()
                .join(", "),
        )
    }
}

fn display_path(project: &Path, path: &Path) -> String {
    if let Ok(relative) = path.strip_prefix(project) {
        let text = relative.display().to_string();
        return if cfg!(windows) {
            text.replace('/', "\\")
        } else {
            text
        };
    }
    if let Some(home) = dirs::home_dir()
        && let Ok(relative) = path.strip_prefix(&home)
    {
        return format!("~/{}", relative.display());
    }
    path.display().to_string()
}

fn format_tokens(tokens: i64) -> String {
    if tokens < 1_000 {
        return tokens.to_string();
    }
    let value = tokens as f64 / 1_000.0;
    let text = if value >= 10.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}").trim_end_matches(".0").to_owned()
    };
    format!("{text}k")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::{SkillLoadedFrom, SkillPanelRow, SkillSource};

    fn row(name: &str, plugin: Option<&str>, tokens: i64) -> SkillPanelRow {
        SkillPanelRow {
            name: name.to_owned(),
            loaded_from: SkillLoadedFrom::Skills,
            source: SkillSource::ProjectSettings,
            plugin_name: plugin.map(str::to_owned),
            root: PathBuf::from(".codeness/skills"),
            description_tokens: tokens,
        }
    }

    fn state(project: &Path, groups: Vec<SkillPanelGroup>) -> SkillsDialogState {
        SkillsDialogState {
            groups,
            project: project.to_path_buf(),
        }
    }

    fn plain(state: &SkillsDialogState) -> Vec<String> {
        ui::plain_rows(&state.render(80, &Theme::from_name("dark")).buffer)
    }

    #[test]
    fn empty_state_matches_the_doge_dialog_copy() {
        let lines = plain(&state(Path::new("E:/repo"), Vec::new()));
        assert_eq!(
            lines,
            vec![
                "Skills",
                "No skills found",
                "",
                "Create skills in .codeness/skills/ or ~/.codeness/skills/",
                "",
                "Esc to close",
            ]
        );
    }

    #[test]
    fn list_uses_single_line_rows_group_titles_and_root_subtitles() {
        let project = Path::new("E:/repo");
        let group = SkillPanelGroup {
            source: SkillSource::ProjectSettings,
            title: "Project skills".to_owned(),
            subtitle_roots: vec![project.join(".codeness/skills")],
            skills: vec![row("alpha", None, 12), row("beta", Some("demo"), 1_500)],
        };
        let lines = plain(&state(project, vec![group]));
        assert_eq!(lines[0], "Skills");
        assert_eq!(lines[1], "2 skills");
        assert_eq!(lines[2], "");
        assert_eq!(lines[3], "Project skills (.codeness\\skills)");
        assert_eq!(lines[4], "alpha · ~12 description tokens");
        assert_eq!(lines[5], "beta · demo · ~1.5k description tokens");
        assert_eq!(lines[6], "");
        assert_eq!(lines[7], "Esc to close");
    }

    #[test]
    fn only_escape_is_bound() {
        let mut dialog = state(
            Path::new("E:/repo"),
            vec![SkillPanelGroup {
                source: SkillSource::ProjectSettings,
                title: "Project skills".to_owned(),
                subtitle_roots: vec![PathBuf::from(".codeness/skills")],
                skills: vec![row("alpha", None, 9)],
            }],
        );
        assert_eq!(dialog.apply(OverlayKey::Up), SkillsDialogOutcome::Redraw);
        assert_eq!(dialog.apply(OverlayKey::Down), SkillsDialogOutcome::Redraw);
        assert_eq!(
            dialog.apply(OverlayKey::Submit),
            SkillsDialogOutcome::Redraw
        );
        assert_eq!(dialog.apply(OverlayKey::Cancel), SkillsDialogOutcome::Close);
    }

    #[test]
    fn narrow_rows_clip_instead_of_reading_as_extra_skills() {
        let theme = Theme::from_name("dark");
        let project = Path::new("E:/repo");
        let long = row(
            "code-review-with-a-very-long-name",
            Some("superpowers"),
            12_000,
        );
        let short = row("alpha", None, 9);
        for width in [24u16, 40, 60] {
            let grouped = SkillPanelGroup {
                source: SkillSource::ProjectSettings,
                title: "Project skills".to_owned(),
                subtitle_roots: vec![project.join(".codeness/skills")],
                skills: vec![long.clone(), short.clone()],
            };
            let rendered = state(project, vec![grouped]).render(width, &theme);
            let rows = ui::plain_rows(&rendered.buffer);
            // The same panel with two short rows: identical chrome, so the row
            // budget may only differ if a skill row wrapped.
            let grouped_short = SkillPanelGroup {
                source: SkillSource::ProjectSettings,
                title: "Project skills".to_owned(),
                subtitle_roots: vec![project.join(".codeness/skills")],
                skills: vec![short.clone(), short.clone()],
            };
            let short_rows = ui::plain_rows(
                &state(project, vec![grouped_short])
                    .render(width, &theme)
                    .buffer,
            );
            assert!(
                rows.iter()
                    .all(|row| Span::raw(row.as_str()).width() <= usize::from(width)),
                "width {width}: {rows:?}"
            );
            assert_eq!(
                rows.len(),
                short_rows.len(),
                "width {width}: a long skill row wrapped into a second row: {rows:?}"
            );
            assert_eq!(
                rows.iter()
                    .filter(|row| row.contains("code-review"))
                    .count(),
                1,
                "width {width}: a long row wrapped into a second skill: {rows:?}"
            );
            assert_eq!(
                rows.iter().filter(|row| row.contains("alpha")).count(),
                1,
                "width {width}: {rows:?}"
            );
            if width >= 40 {
                assert!(
                    rows.iter().any(|row| row.ends_with('\u{2026}')),
                    "width {width}: the clipped row says it continues: {rows:?}"
                );
            }
        }
    }

    #[test]
    fn live_collection_finds_a_project_skill() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let folder = project.join(".codeness/skills/menu-test");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir(project.join(".git")).unwrap();
        let outside = root.path().join(".codeness/skills/outside-menu");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            outside.join("SKILL.md"),
            "---\ndescription: outside\n---\nBody\n",
        )
        .unwrap();
        std::fs::write(
            folder.join("SKILL.md"),
            "---\nname: menu-test\ndescription: Review code before commit\n---\nBody\n",
        )
        .unwrap();
        let dialog = SkillsDialogState::load(&project, &[]);
        let text = plain(&dialog).join("\n");
        assert!(
            text.contains("Project skills (.codeness\\skills)"),
            "{text}"
        );
        assert!(text.contains("menu-test · ~9 description tokens"), "{text}");
        assert!(!text.contains("outside-menu"), "{text}");
    }
}
