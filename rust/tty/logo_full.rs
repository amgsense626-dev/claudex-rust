//! First-run welcome panel with the active model, working directory and project tips.

use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use std::path::Path;

use super::{main_header, theme::Theme};
use crate::tty::truncate_to_width;

const MIN_HORIZONTAL_WIDTH: u16 = 70;
const INIT_TIP: &str = "/init · Add project instructions to CLAUDE.md";
const EMPTY_PROJECT_TIP: &str = "Create a project or clone a repository";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FullLogoData {
    pub version: String,
    pub welcome: String,
    pub model: String,
    pub billing: String,
    pub cwd: String,
    pub agent: Option<String>,
    /// Git branch name, `None` when not in a repository or detached HEAD.
    pub git_branch: Option<String>,
    /// Number of modified files in the working tree; `0` means clean.
    pub git_modified_count: usize,
    pub tips: Vec<String>,
    pub recent: Vec<String>,
    pub submit_key: Option<String>,
}

impl FullLogoData {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(version: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            welcome: "Welcome back!".to_owned(),
            cwd: cwd.into(),
            ..Self::default()
        }
    }
}

pub fn is_horizontal(columns: u16) -> bool {
    columns >= MIN_HORIZONTAL_WIDTH
}

pub fn should_show_full_logo(force: bool, onboarding_complete: bool, onboarding_seen: u64) -> bool {
    force || (!onboarding_complete && onboarding_seen < 4)
}

pub fn onboarding_steps(cwd: &Path) -> Vec<(bool, String)> {
    let empty = match std::fs::read_dir(cwd) {
        Ok(mut entries) => entries.next().is_none(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    };
    if empty {
        vec![(false, EMPTY_PROJECT_TIP.to_owned())]
    } else {
        vec![(cwd.join("CLAUDE.md").exists(), INIT_TIP.to_owned())]
    }
}

pub fn project_onboarding_complete(cwd: &Path) -> bool {
    onboarding_steps(cwd)
        .into_iter()
        .all(|(complete, _)| complete)
}

pub fn onboarding_tips(cwd: &Path) -> Vec<String> {
    onboarding_steps(cwd)
        .into_iter()
        .filter_map(|(complete, text)| (!complete).then_some(text))
        .collect()
}

pub(super) fn rows(
    data: &FullLogoData,
    columns: u16,
    budget: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    if columns == 0 || budget == 0 {
        return Vec::new();
    }
    let width = usize::from(columns);
    let primary = theme
        .style("text")
        .unwrap_or_default()
        .add_modifier(Modifier::BOLD);
    let text = theme.style("text").unwrap_or_default();
    let dim = theme.style("inactive").unwrap_or_default();
    let accent = theme.style("suggestion").unwrap_or_default();
    let clean = |s: &str| super::clean_multiline_text(s).replace(['\n', '\t'], " ");
    let model = clean(&data.model);
    let billing = clean(&data.billing);
    let session = super::identity::model_and_source(&model, &billing);
    let cwd = clean(&data.cwd);
    let agent = data.agent.as_deref().map(clean);
    let git = data
        .git_branch
        .as_deref()
        .map(|branch| main_header::git_badge(branch, data.git_modified_count));
    let [title, model_row, project_row] = main_header::rows_with(
        &clean(&data.version),
        &session,
        &cwd,
        agent.as_deref(),
        git.as_deref(),
        columns,
    );
    let mut lines = Vec::with_capacity(budget.min(4));
    if budget <= 2 {
        if budget == 1 {
            let leaf = cwd
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or("");
            let combined = format!("{} · {leaf}", model.trim());
            if !leaf.is_empty() && Span::raw(&combined).width() <= width {
                return vec![Line::from(vec![
                    Span::styled(model.trim().to_owned(), primary),
                    Span::styled(" · ", dim),
                    Span::styled(leaf.to_owned(), text),
                ])];
            }
        }
        lines.push(Line::styled(model_row, primary));
        if budget == 2 {
            lines.push(Line::styled(project_row, text));
        }
        return lines;
    }
    let mut heading = Line::from(Span::styled(
        title,
        theme
            .style("claude")
            .unwrap_or_default()
            .add_modifier(Modifier::BOLD),
    ));
    if !data.welcome.is_empty() {
        let greeting = format!(" · {}", clean(data.welcome.trim()));
        if heading.width() + Span::raw(&greeting).width() <= width {
            heading.spans.push(Span::styled(greeting, dim));
        }
    }
    lines.push(heading);
    if is_horizontal(columns)
        && let Some(left) = main_header::model_column(&session, width)
    {
        let gap = "    ";
        let project = main_header::project_line(
            &cwd,
            agent.as_deref(),
            git.as_deref(),
            width - left - gap.len(),
        );
        lines.push(Line::from(vec![
            Span::styled("Model", dim),
            Span::raw(" ".repeat(left - 5 + gap.len())),
            Span::styled("Project", dim),
        ]));
        let mut values = vec![Span::styled(model.trim().to_owned(), primary)];
        if !billing.trim().is_empty() && !model.trim().is_empty() {
            values.push(Span::styled(" · ", dim));
        }
        values.push(Span::styled(billing.trim().to_owned(), text));
        values.push(Span::raw(
            " ".repeat(left - Span::raw(&session).width() + gap.len()),
        ));
        values.push(Span::styled(project, text));
        lines.push(Line::from(values));
    } else {
        lines.push(Line::styled(model_row, primary));
        lines.push(Line::styled(project_row, text));
    }
    if budget >= 4 && columns >= 20 {
        let tip = data.tips.iter().map(|s| s.trim()).find(|s| !s.is_empty());
        let recent = data.recent.iter().map(|s| s.trim()).find(|s| !s.is_empty());
        let (label, value) = match (tip, recent) {
            (Some(tip), _) => ("Getting started", clean(tip)),
            (None, Some(recent)) => ("Recent activity", clean(recent)),
            _ => ("Start", "Type a question".to_owned()),
        };
        let mut action = if Span::raw(label).width() + 3 + Span::raw(&value).width() <= width {
            Line::from(vec![
                Span::styled(label, accent),
                Span::styled(" · ", dim),
                Span::styled(value, text),
            ])
        } else {
            Line::from(Span::styled(truncate_to_width(&value, width), text))
        };
        if tip.is_none()
            && recent.is_none()
            && let Some(key) = &data.submit_key
        {
            let hint = format!(" · {} to send", clean(key));
            if action.width() + Span::raw(&hint).width() <= width {
                action.spans.push(Span::styled(hint, dim));
            }
        }
        lines.push(action);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> FullLogoData {
        let mut data = FullLogoData::new("2.7.1", r"E:\work");
        data.model = "Sonnet 4.6".into();
        data.agent = Some("writer".into());
        data.tips.push(INIT_TIP.into());
        data
    }

    fn plain(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn horizontal_welcome_uses_real_identity_and_only_nonempty_feeds() {
        let mut data = data();
        data.billing = "Claude Max".into();
        let theme = Theme::from_name("dark");
        let lines = rows(&data, 100, 4, &theme);
        let body: Vec<_> = lines.iter().map(plain).collect();
        assert_eq!(body.len(), 4);
        assert_eq!(body[0], "CodeNess v2.7.1 · Welcome back!");
        let column = body[1].find("Project").unwrap();
        assert!(body[1].starts_with("Model "));
        assert!(body[2].starts_with("Sonnet 4.6 · Claude Max"));
        let (before, _) = body[2].split_once(r"@writer · E:\work").unwrap();
        assert_eq!(Span::raw(before).width(), column);
        assert_eq!(body[3], format!("Getting started · {INIT_TIP}"));
        assert!(body.iter().all(|s| !s.contains("Recent")));
        assert!(lines.iter().all(|line| line.width() < 100));

        data.tips.clear();
        data.recent = vec![String::new(), "Review parser".into()];
        assert_eq!(
            plain(&rows(&data, 100, 4, &theme)[3]),
            "Recent activity · Review parser"
        );
        data.recent.clear();
        assert_eq!(
            plain(&rows(&data, 100, 4, &theme)[3]),
            "Start · Type a question"
        );
    }

    #[test]
    fn compact_and_tiny_welcome_prioritize_model_and_project_before_the_hint() {
        let data = data();
        let theme = Theme::from_name("dark");
        let compact = rows(&data, 60, 4, &theme);
        assert_eq!(compact.len(), 4);
        assert!(plain(&compact[0]).contains("CodeNess v2.7.1"));
        assert!(plain(&compact[1]).contains("Model   Sonnet 4.6"));
        assert!(plain(&compact[2]).contains(r"Project @writer · E:\work"));
        assert!(plain(&compact[3]).contains(INIT_TIP));
        let narrow = rows(&data, 28, 4, &theme);
        assert_eq!(narrow.len(), 4);
        assert_eq!(plain(&narrow[1]), "Sonnet 4.6");
        assert_eq!(plain(&narrow[2]), r"@writer · E:\work");
        assert!(plain(&narrow[3]).starts_with("/init · Add project"));
        let tiny = rows(&data, 10, 4, &theme);
        assert_eq!(tiny.len(), 3);
        assert_eq!(plain(&tiny[1]), "Sonnet 4.6");
        assert_eq!(plain(&tiny[2]), r"E:\work");
    }

    #[test]
    fn unicode_session_data_stays_within_every_layout_boundary() {
        let mut data = data();
        data.version = "version".repeat(25);
        data.model = "模型👩‍💻".repeat(20);
        data.billing = "source".repeat(10);
        data.cwd = format!(r"E:\{}\项目", "路径".repeat(20));
        data.agent = Some("write".repeat(30));
        data.tips = vec!["起步🚀".repeat(30)];
        data.recent = vec!["最近活动".repeat(30)];
        let theme = Theme::from_name("dark");
        for width in 0..=140 {
            let lines = rows(&data, width, 4, &theme);
            assert!(
                lines.iter().all(|line| line.width() <= usize::from(width)),
                "{width}: {lines:?}"
            );
            if width >= 12 {
                assert!(plain(&lines[2]).contains("项目"), "{width}: {lines:?}");
            }
        }
    }

    #[test]
    fn full_logo_triggers_on_fresh_or_pending_onboarding() {
        assert!(should_show_full_logo(false, false, 0));
        assert!(should_show_full_logo(false, false, 3));
        assert!(!should_show_full_logo(false, false, 4));
        assert!(!should_show_full_logo(false, true, 0));
        assert!(should_show_full_logo(true, true, 50));
    }

    #[test]
    fn onboarding_tips_only_offer_pending_actions_for_this_directory() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            onboarding_tips(root.path()),
            ["Create a project or clone a repository"]
        );
        assert!(!project_onboarding_complete(root.path()));
        std::fs::write(root.path().join("README.md"), "x").unwrap();
        assert_eq!(
            onboarding_tips(root.path()),
            ["/init · Add project instructions to CLAUDE.md"]
        );
        assert!(!project_onboarding_complete(root.path()));
        std::fs::write(root.path().join("CLAUDE.md"), "# x").unwrap();
        assert!(project_onboarding_complete(root.path()));
        assert!(onboarding_tips(root.path()).is_empty());
    }
}
