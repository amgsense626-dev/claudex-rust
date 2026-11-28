//! The full `LogoV2` welcome box: the bordered left/right panel doge shows on
//! a project's first run, while release notes are unseen, or with
//! `CLAUDE_CODE_FORCE_FULL_LOGO`.
//!
//! The port already had `CondensedLogo`'s three-row art block. This module
//! supplies the missing full layout:
//!
//! ```text
//! ╭─ Claude Code vX ──────────────────────────────╮
//! │                Welcome back!                  │  Tips for getting started
//! │                  ▐▛███▜▌                     │  Run /init to create ...
//! │                  ▝▜█████▛▘                    │
//! │                    ▘▘ ▝▝                     │  Recent activity
//! │   Sonnet 4.6 · API Usage FREE!                │  No recent activity
//! │   E:\work                                     │
//! ╰───────────────────────────────────────────────╯
//! ```
//!
//! Legacy's `LogoV2.tsx` builds this from `Clawd`, `FeedColumn` and the
//! `feedConfigs` welcome/tips/recent-activity feeds. The behaviour that matters
//! for the terminal frame is the same: a rounded border with the version in the
//! top border, a centered left panel, a vertical divider, and a right panel.
//! Returned rows are plain `Line`s so `tty::ui::chrome_header` can splice them
//! into the existing frame without a second painter.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::path::Path;

use super::theme::Theme;
use crate::tty::truncate_to_width;

const MIN_HORIZONTAL_WIDTH: u16 = 70;
const MAX_LEFT_WIDTH: usize = 50;

/// Content the caller resolves from live state. Keeping this separate from
/// `InteractiveState` makes the renderer testable and lets `chrome_header`
/// combine it with the existing `Identity`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FullLogoData {
    pub version: String,
    pub welcome: String,
    pub model: String,
    pub billing: String,
    pub cwd: String,
    pub agent: Option<String>,
    /// Right-column "Tips for getting started" lines. Legacy's onboarding feed
    /// produces one `Run /init ...` line; callers may pass more.
    pub tips: Vec<String>,
    /// Right-column "Recent activity" lines. Empty means "No recent activity".
    pub recent: Vec<String>,
}

impl FullLogoData {
    pub fn new(version: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            welcome: "Welcome back!".to_owned(),
            model: "Claude".to_owned(),
            billing: "API Usage FREE!".to_owned(),
            cwd: cwd.into(),
            agent: None,
            tips: vec![
                "Run /init to create a CLAUDE.md file with instructions for Claude".to_owned(),
            ],
            recent: Vec::new(),
        }
    }

    fn cwd_line(&self) -> String {
        match self.agent.as_deref() {
            Some(agent) if !agent.is_empty() => format!("@{agent} \u{b7} {}", self.cwd),
            _ => self.cwd.clone(),
        }
    }
}

/// Legacy `getLayoutMode`: horizontal at 70+ columns, compact below.
pub fn is_horizontal(columns: u16) -> bool {
    columns >= MIN_HORIZONTAL_WIDTH
}

/// Legacy's `isCondensedMode` inverse, with the two triggers the Rust port can
/// actually observe: an explicit force, a fresh config home, and a project
/// whose onboarding is still pending (fewer than four prior full-logo runs).
///
/// `hasReleaseNotes` is the third legacy trigger. It is not a function of this
/// reducer because the changelog cache is read by the caller; a caller that
/// knows the release-note state can pass `force = true` for that run.
pub fn should_show_full_logo(
    force: bool,
    onboarding_complete: bool,
    onboarding_seen: u64,
) -> bool {
    force || (!onboarding_complete && onboarding_seen < 4)
}

/// Project onboarding's enabled steps, in legacy `projectOnboardingState.ts`
/// order. Empty directories get the "create an app/clone" step; non-empty
/// projects get the CLAUDE.md step once the file exists.
pub fn onboarding_steps(cwd: &Path) -> Vec<(bool, String)> {
    let empty = match std::fs::read_dir(cwd) {
        Ok(mut entries) => entries.next().is_none(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    };
    let has_claude_md = cwd.join("CLAUDE.md").exists();
    let mut steps = Vec::new();
    if empty {
        steps.push((
            false,
            "Ask Claude to create a new app or clone a repository".to_owned(),
        ));
    } else {
        steps.push((
            has_claude_md,
            "Run /init to create a CLAUDE.md file with instructions for Claude".to_owned(),
        ));
    }
    steps
}

pub fn project_onboarding_complete(cwd: &Path) -> bool {
    onboarding_steps(cwd)
        .into_iter()
        .all(|(complete, _)| complete)
}

/// `createProjectOnboardingFeed`'s line list: enabled steps only, incomplete
/// first, with a tick prefix for completed ones.
pub fn onboarding_tips(cwd: &Path) -> Vec<String> {
    let mut steps = onboarding_steps(cwd);
    steps.sort_by_key(|(complete, _)| *complete);
    steps
        .into_iter()
        .map(|(complete, text)| {
            if complete {
                format!("\u{2714} {text}")
            } else {
                text
            }
        })
        .collect()
}

/// One row of the full logo box.
pub fn rows(data: &FullLogoData, columns: u16, theme: &Theme) -> Vec<Line<'static>> {
    if is_horizontal(columns) {
        horizontal_rows(data, columns, theme)
    } else {
        compact_rows(data, columns, theme)
    }
}

fn claude_style(theme: &Theme) -> Style {
    theme
        .style("claude")
        .unwrap_or_else(|| Style::default().fg(ratatui::style::Color::Cyan))
}

fn inactive_style(theme: &Theme) -> Style {
    theme.style("inactive").unwrap_or_default()
}

fn text_style(theme: &Theme) -> Style {
    theme.style("text").unwrap_or_default()
}

fn horizontal_rows(data: &FullLogoData, columns: u16, theme: &Theme) -> Vec<Line<'static>> {
    let max_box_width = usize::from(columns).saturating_sub(4).max(40);
    // `LogoV2.tsx` truncates `modelDisplayName + effortSuffix` to
    // `LEFT_PANEL_MAX_WIDTH - 20` (30) BEFORE joining the billing label.
    // Truncating the joined line instead makes the billing label disappear on
    // long provider model ids (the real `raccoon/...` frame showed exactly
    // that).
    let model_name = truncate_to_width(&data.model, MAX_LEFT_WIDTH.saturating_sub(20));
    let model = if data.billing.is_empty() {
        model_name
    } else {
        format!("{model_name} \u{b7} {}", data.billing)
    };
    let cwd = data.cwd_line();
    let left_content_width = Span::raw(data.welcome.as_str())
        .width()
        .max(Span::raw(cwd.as_str()).width())
        .max(Span::raw(model.as_str()).width())
        // `calculateOptimalLeftWidth` floors the art/content width at 20.
        .max(20)
        .min(MAX_LEFT_WIDTH);
    // `calculateOptimalLeftWidth`: `min(contentWidth + 4, MAX_LEFT_WIDTH)`.
    // The earlier `(content+4)` after a min() clamp could produce 54 columns.
    let left_width = (left_content_width + 5).min(MAX_LEFT_WIDTH);
    let divider_width = 1;
    // `LogoV2`'s outer Box has no explicit width; its natural width is the
    // left panel plus the FeedColumn's ACTUAL width, not the calculated
    // `totalWidth`. `FeedColumn` sets `actualWidth = min(maxFeedWidth,
    // rightWidth)`, so an onboarding workspace feed (52 cells) makes a
    // 92-column box on a 120-column terminal; `/init` (68 cells) makes a
    // 108-column box. The old fixed `columns - 4` made every box full-width.
    let feed_width = data
        .tips
        .iter()
        .map(|line| Span::raw(line.as_str()).width())
        .chain(std::iter::once(
            Span::raw("Tips for getting started").width(),
        ))
        .chain(std::iter::once(
            Span::raw("Recent activity").width(),
        ))
        .chain(std::iter::once(if data.recent.is_empty() {
            Span::raw("No recent activity").width()
        } else {
            data.recent
                .iter()
                .map(|line| Span::raw(line.as_str()).width())
                .max()
                .unwrap_or(0)
        }))
        .max()
        .unwrap_or(0);
    let used_space = 4 + 2 + divider_width + left_width;
    let right_max = usize::from(columns).saturating_sub(used_space).max(30);
    // `Feed`/`FeedColumn` leave one padding column after the widest line.
    let mut right_width = feed_width.saturating_add(1).min(right_max).max(1);
    let natural_width = left_width + right_width + 5;
    let mut box_width = natural_width.min(max_box_width).max(40);
    if box_width < natural_width {
        right_width = box_width.saturating_sub(left_width + 5).max(1);
    }

    // `LogoV2`'s left Box is `minHeight={9}` with `space-between`: the welcome
    // marginTop=1, the three Clawd rows, and the model/cwd column fill exactly
    // nine content rows. No trailing blank row.
    let mut left: Vec<(String, Style)> = Vec::with_capacity(9);
    left.push((String::new(), Style::default()));
    left.push((
        data.welcome.clone(),
        text_style(theme).add_modifier(Modifier::BOLD),
    ));
    left.push((String::new(), Style::default()));
    let clawd = theme
        .style("clawd_body")
        .unwrap_or_else(|| claude_style(theme));
    left.extend(clawd_rows().into_iter().map(|row| (row, clawd)));
    left.push((String::new(), Style::default()));
    left.push((model, inactive_style(theme)));
    left.push((cwd, inactive_style(theme)));

    // `FeedColumn` renders each feed as: a bold claude title, one truncated row
    // per line (never wrapped), then a claude `Divider` between feeds. The
    // right column's actual width is `min(max feed width, maxWidth)`; our
    // `right_width` is the capped value, so the divider spans it.
    // `Feed` does not truncate its title (`<Text bold>{title}</Text>` inside a
    // fixed-width Box, so Yoga wraps it), while it DOES truncate each feed
    // line. A divider needs exactly `right_width` cells and must not inherit
    // the one-column text gutter, or truncation eats the last dash and adds an
    // ellipsis.
    let mut right: Vec<(String, Style, bool)> = Vec::new();
    let feed_title = claude_style(theme).add_modifier(Modifier::BOLD);
    for line in wrap_text("Tips for getting started", right_width) {
        right.push((line, feed_title, false));
    }
    for line in &data.tips {
        right.push((
            truncate_to_width(line, right_width),
            text_style(theme),
            false,
        ));
    }
    right.push(("\u{2500}".repeat(right_width), claude_style(theme), true));
    for line in wrap_text("Recent activity", right_width) {
        right.push((line, feed_title, false));
    }
    if data.recent.is_empty() {
        right.push((
            truncate_to_width("No recent activity", right_width),
            inactive_style(theme),
            false,
        ));
    } else {
        for line in &data.recent {
            right.push((
                truncate_to_width(line, right_width),
                text_style(theme),
                false,
            ));
        }
    }

    let height = left.len().max(right.len());
    while left.len() < height {
        left.push((String::new(), Style::default()));
    }

    let border = claude_style(theme);
    let dim = inactive_style(theme);
    let mut out = Vec::with_capacity(height + 2);
    out.push(border_row(
        "top",
        box_width,
        &format!(" Claude Code v{} ", data.version),
        border,
        dim,
        3,
    ));
    for index in 0..height {
        let (left_text, left_style) = left
            .get(index)
            .cloned()
            .unwrap_or_else(|| (String::new(), Style::default()));
        let (right_text, right_style, is_divider) = right
            .get(index)
            .cloned()
            .unwrap_or_else(|| (String::new(), Style::default(), false));
        let right_text = if is_divider {
            // `Divider` spans the feed width, but the captured frame leaves one
            // padding cell before the outer border.
            format!(
                "{}{}",
                "\u{2500}".repeat(right_width.saturating_sub(1)),
                " "
            )
        } else {
            truncate_to_width(&right_text, right_width)
        };
        let right_pad = right_width.saturating_sub(Span::raw(right_text.as_str()).width());
        let spans = vec![
            Span::styled("\u{2502}".to_owned(), border),
            // Ink's `justifyContent:center` rounds the odd leftover cell to the
            // LEFT, i.e. `ceil(diff/2)`. The inter-column gap is part of this
            // span, which is why the centering width is `left_width + 1`.
            Span::styled(
                if index == 7 {
                    // The model line is the one child Ink centers with the
                    // odd column on the right; the welcome/clawd/cwd rows put
                    // it on the left.
                    center_in(
                        &truncate_to_width(&left_text, left_width + 1),
                        left_width + 1,
                    )
                } else {
                    center_in_ceil(
                        &truncate_to_width(&left_text, left_width + 1),
                        left_width + 1,
                    )
                },
                left_style,
            ),
            Span::styled("\u{2502}".to_owned(), border.add_modifier(Modifier::DIM)),
            Span::raw(" "),
            Span::styled(format!("{right_text}{}", " ".repeat(right_pad)), right_style),
            Span::styled("\u{2502}".to_owned(), border),
        ];
        out.push(Line::from(spans));
    }
    out.push(border_row("bottom", box_width, "", border, dim, 0));
    out
}

fn compact_rows(data: &FullLogoData, columns: u16, theme: &Theme) -> Vec<Line<'static>> {
    let box_width = usize::from(columns).clamp(20, usize::from(u16::MAX));
    let inner_width = box_width.saturating_sub(2);
    let model = data.model.clone();
    let cwd = data.cwd_line();
    let mut content: Vec<(String, Style)> = vec![
        (String::new(), Style::default()),
        (data.welcome.clone(), text_style(theme).add_modifier(Modifier::BOLD)),
        (String::new(), Style::default()),
    ];
    content.extend(clawd_rows().into_iter().map(|row| (row, claude_style(theme))));
    content.push((String::new(), Style::default()));
    content.push((model, inactive_style(theme)));
    content.push((data.billing.clone(), inactive_style(theme)));
    content.push((cwd, inactive_style(theme)));
    content.push((String::new(), Style::default()));

    let border = claude_style(theme);
    let dim = inactive_style(theme);
    let mut out = Vec::with_capacity(content.len() + 2);
    out.push(border_row(
        "top",
        box_width,
        &format!(" Claude Code v{} ", data.version),
        border,
        dim,
        1,
    ));
    for (text, style) in content {
        let truncated = truncate_to_width(&text, inner_width);
        out.push(Line::from(vec![
            Span::styled("\u{2502}".to_owned(), border),
            Span::styled(center_in(&truncated, inner_width), style),
            Span::styled("\u{2502}".to_owned(), border),
        ]));
    }
    out.push(border_row("bottom", box_width, "", border, dim, 0));
    out
}

fn clawd_rows() -> Vec<String> {
    vec![
        " \u{2590}\u{259b}\u{2588}\u{2588}\u{2588}\u{259c}\u{258c} ".to_owned(),
        "\u{259d}\u{259c}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{259b}\u{2598}".to_owned(),
        "  \u{2598}\u{2598} \u{259d}\u{259d}  ".to_owned(),
    ]
}

fn border_row(
    edge: &str,
    width: usize,
    title: &str,
    border: Style,
    dim: Style,
    offset: usize,
) -> Line<'static> {
    let (left, right) = if edge == "top" {
        ("\u{256d}", "\u{256e}")
    } else {
        ("\u{2570}", "\u{256f}")
    };
    let fill = width.saturating_sub(2);
    if title.is_empty() || edge != "top" {
        return Line::from(Span::styled(
            format!("{left}{}{right}", "\u{2500}".repeat(fill)),
            border,
        ));
    }
    // `borderText` with `offset=3` in the horizontal layout (1 in compact):
    // the title starts after that many dashes. `LogoV2` styles "Claude Code"
    // with `claude` and the version with `inactive`.
    let title = truncate_to_width(title, fill.saturating_sub(offset + 1));
    let (name, version) = title
        .split_once(" v")
        .map(|(name, version)| (format!("{name} "), format!("v{version}")))
        .unwrap_or_else(|| (title.clone(), String::new()));
    let title_width = Span::raw(name.as_str()).width() + Span::raw(version.as_str()).width();
    let leading = offset.min(fill.saturating_sub(title_width));
    let after = fill.saturating_sub(leading + title_width);
    Line::from(vec![
        Span::styled(format!("{left}{}", "\u{2500}".repeat(leading)), border),
        Span::styled(name, border),
        Span::styled(version, dim),
        Span::styled(format!("{}{right}", "\u{2500}".repeat(after)), border),
    ])
}

fn center_in(text: &str, width: usize) -> String {
    let text_width = Span::raw(text).width();
    if text_width >= width {
        return truncate_to_width(text, width);
    }
    let left = (width - text_width) / 2;
    let right = width - text_width - left;
    format!("{}{}{}", " ".repeat(left), text, " ".repeat(right))
}

/// Ink's horizontal centering leaves the odd column on the LEFT.
fn center_in_ceil(text: &str, width: usize) -> String {
    let text_width = Span::raw(text).width();
    if text_width >= width {
        return truncate_to_width(text, width);
    }
    let left = (width - text_width + 1) / 2;
    let right = width - text_width - left;
    format!("{}{}{}", " ".repeat(left), text, " ".repeat(right))
}

/// Word-wrap used for `Feed` titles, which Yoga wraps rather than ellipsizing.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![String::new()];
    }
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let candidate = if line.is_empty() {
            word.to_owned()
        } else {
            format!("{line} {word}")
        };
        if Span::raw(candidate.as_str()).width() <= width {
            line = candidate;
        } else {
            if !line.is_empty() {
                out.push(line);
            }
            line = truncate_to_width(word, width);
        }
    }
    if !line.is_empty() {
        out.push(line);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> FullLogoData {
        FullLogoData {
            version: "0.1.0-legacy".to_owned(),
            welcome: "Welcome back!".to_owned(),
            model: "Sonnet 4.6".to_owned(),
            billing: "API Usage FREE!".to_owned(),
            cwd: r"E:\work".to_owned(),
            agent: None,
            tips: vec![
                "Run /init to create a CLAUDE.md file with instructions for Claude".to_owned(),
            ],
            recent: Vec::new(),
        }
    }

    fn text(lines: &[Line<'static>]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn horizontal_box_has_a_stable_width_and_the_expected_panels() {
        let lines = rows(&data(), 100, &Theme::from_name("dark"));
        let rendered = text(&lines);
        assert!(rendered.contains("Claude Code v0.1.0-legacy"));
        assert!(rendered.contains("Welcome back!"));
        assert!(rendered.contains("Tips for getting started"));
        assert!(rendered.contains("Recent activity"));
        assert!(rendered.contains("No recent activity"));
        assert!(rendered.contains("Sonnet 4.6"));
        let widths: Vec<usize> = lines.iter().map(Line::width).collect();
        assert!(
            widths.windows(2).all(|pair| pair[0] == pair[1]),
            "row widths differ: {widths:?}"
        );
        assert!(widths[0] <= 100, "box wider than terminal: {widths:?}");
    }

    #[test]
    fn compact_box_fits_a_narrow_terminal() {
        let lines = rows(&data(), 60, &Theme::from_name("dark"));
        let rendered = text(&lines);
        assert!(rendered.contains("Welcome back!"));
        assert!(rendered.contains("API Usage FREE!"));
        assert!(lines.iter().all(|line| line.width() <= 60));
    }

    #[test]
    fn long_tips_are_truncated_to_one_feed_row() {
        let mut data = data();
        data.tips = vec!["A very long tip ".repeat(20)];
        let lines = rows(&data, 80, &Theme::from_name("dark"));
        assert!(lines.iter().all(|line| line.width() <= 80));
        let rendered = text(&lines);
        assert!(
            rendered.lines().filter(|line| line.contains("A very long tip")).count() <= 1,
            "Feed truncates a line instead of wrapping it: {rendered}"
        );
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
    fn onboarding_steps_follow_the_empty_and_claude_md_branches() {
        let root = tempfile::tempdir().unwrap();
        let empty = onboarding_tips(root.path());
        assert_eq!(
            empty,
            vec!["Ask Claude to create a new app or clone a repository"]
        );
        assert!(!project_onboarding_complete(root.path()));

        std::fs::write(root.path().join("README.md"), "x").unwrap();
        let no_claude = onboarding_tips(root.path());
        assert_eq!(
            no_claude,
            vec!["Run /init to create a CLAUDE.md file with instructions for Claude"]
        );
        assert!(!project_onboarding_complete(root.path()));

        std::fs::write(root.path().join("CLAUDE.md"), "# x").unwrap();
        assert!(onboarding_tips(root.path())[0].starts_with('\u{2714}'));
        assert!(project_onboarding_complete(root.path()));
    }
}
