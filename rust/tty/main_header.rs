//! The session identity shown above the first prompt: version, model and working directory.

const MODEL_PREFIX: &str = "Model   ";
const PROJECT_PREFIX: &str = "Project ";
const LABELLED_WIDTH: u16 = 40;

pub(super) fn title(version: &str) -> String {
    if version.is_empty() {
        "CodeNess".to_owned()
    } else {
        format!("CodeNess v{version}")
    }
}

pub fn text_width(columns: u16) -> usize {
    if columns >= LABELLED_WIDTH {
        usize::from(columns) - MODEL_PREFIX.len()
    } else {
        usize::from(columns)
    }
}

/// Port of `logoV2Utils.ts`'s `truncatePath`: preserve the first and last `/`
/// components, then retain as many right-hand middle components as fit.
pub fn truncate_path(path: &str, max_length: usize) -> String {
    use ratatui::text::Span;
    if Span::raw(path).width() <= max_length {
        return path.to_owned();
    }
    if max_length < 3 {
        return super::truncate_to_width(path, max_length);
    }
    let separator = if path.contains('\\') { '\\' } else { '/' };
    let parts = path.split(['/', '\\']).collect::<Vec<_>>();
    let first = parts.first().copied().unwrap_or_default();
    let last = parts.last().copied().unwrap_or_default();
    let first_width = Span::raw(first).width();
    let last_width = Span::raw(last).width();
    if parts.len() == 1 {
        return super::truncate_to_width(path, max_length);
    }
    if first.is_empty() && last_width + 2 >= max_length {
        return format!(
            "{separator}{}",
            super::truncate_to_width(last, max_length - 1)
        );
    }
    if !first.is_empty() && last_width + 3 >= max_length {
        return format!(
            "…{separator}{}",
            super::truncate_to_width(last, max_length - 2)
        );
    }
    if parts.len() == 2 {
        let available = max_length.saturating_sub(last_width + 2);
        return format!("{}…{separator}{last}", truncate_prefix(first, available));
    }
    let mut available = max_length as isize - first_width as isize - last_width as isize - 3;
    if available <= 0 {
        let room = max_length.saturating_sub(last_width + 3);
        return format!(
            "{}{separator}…{separator}{last}",
            truncate_prefix(first, room)
        );
    }
    let mut middle = Vec::new();
    for part in parts[1..parts.len() - 1].iter().rev() {
        let width = Span::raw(*part).width();
        if !part.is_empty() && width + 1 <= available as usize {
            middle.insert(0, *part);
            available -= (width + 1) as isize;
        } else {
            break;
        }
    }
    if middle.is_empty() {
        format!("{first}{separator}…{separator}{last}")
    } else {
        format!(
            "{first}{separator}…{separator}{}{separator}{last}",
            middle.join(&separator.to_string())
        )
    }
}

/// Keep both ends of an identifier that does not fit, because a model id's
/// deployment suffix is what distinguishes it from its siblings, while the
/// provider prefix still says where the id came from.
///
/// The right half gets half the available cells (rounded up), so a one-cell
/// width still renders `…` and a two-cell width renders `…c` rather than a
/// clipped prefix that hides every distinguishing character.
pub(super) fn elide_middle(text: &str, max_width: usize) -> String {
    use ratatui::style::Style;
    use ratatui::text::Span;
    if max_width == 0 {
        return String::new();
    }
    let span = Span::raw(text);
    if span.width() <= max_width {
        return text.to_owned();
    }
    if max_width == 1 {
        return "\u{2026}".to_owned();
    }
    let glyphs: Vec<&str> = span
        .styled_graphemes(Style::default())
        .map(|glyph| glyph.symbol)
        .collect();
    let available = max_width - 1;
    let mut right_width = available.div_ceil(2);
    let mut right_start = glyphs.len();
    let mut used = 0;
    while right_start > 0 {
        let glyph_width = Span::raw(glyphs[right_start - 1]).width();
        if used + glyph_width > right_width {
            break;
        }
        used += glyph_width;
        right_start -= 1;
    }
    right_width = used;
    let left_room = available - right_width;
    let mut left = String::new();
    let mut left_used = 0;
    for glyph in &glyphs[..right_start] {
        let glyph_width = Span::raw(*glyph).width();
        if left_used + glyph_width > left_room {
            break;
        }
        left.push_str(glyph);
        left_used += glyph_width;
    }
    let right = glyphs[right_start..].concat();
    format!("{left}\u{2026}{right}")
}

/// The identity cell's priority order: the model id first, the provider or
/// subscription label second. A narrow terminal drops the label whole, then
/// middle-elides the id so its prefix *and* deployment suffix survive.
fn session_line(model_and_billing: &str, width: usize) -> String {
    use ratatui::text::Span;
    if Span::raw(model_and_billing).width() <= width {
        return model_and_billing.to_owned();
    }
    let model = model_and_billing
        .split_once(" · ")
        .map_or(model_and_billing, |(model, _)| model);
    if Span::raw(model).width() <= width {
        model.to_owned()
    } else {
        elide_middle(model, width)
    }
}

fn truncate_prefix(text: &str, max_width: usize) -> String {
    if ratatui::text::Span::raw(text).width() <= max_width {
        return text.to_owned();
    }
    let mut result = String::new();
    let mut width = 0;
    for grapheme in
        ratatui::text::Span::raw(text).styled_graphemes(ratatui::style::Style::default())
    {
        let next = ratatui::text::Span::raw(grapheme.symbol).width();
        if width + next > max_width {
            break;
        }
        result.push_str(grapheme.symbol);
        width += next;
    }
    result
}

/// The git status appended to the project row: `main ±3` when there are
/// modified files, the branch name alone when the tree is clean, `None` when
/// the session is not in a repository. A narrow terminal drops the `±n`
/// count before it drops the branch (see [`project_line`]).
pub(super) fn git_badge(branch: &str, modified: usize) -> String {
    if modified == 0 {
        branch.to_owned()
    } else {
        format!("{branch} ±{modified}")
    }
}

pub(super) fn project_line(
    cwd: &str,
    agent: Option<&str>,
    git: Option<&str>,
    width: usize,
) -> String {
    use ratatui::text::Span;
    let project = cwd.rsplit(['/', '\\']).next().unwrap_or(cwd);
    let path_room = Span::raw(project).width().saturating_add(3);
    let agent_room = (width / 2).min(width.saturating_sub(path_room + 3));
    let prefix = agent
        .filter(|name| !name.is_empty() && agent_room >= 4)
        .map(|name| {
            format!(
                "{} · ",
                super::truncate_to_width(&format!("@{name}"), agent_room)
            )
        })
        .unwrap_or_default();
    let room = width.saturating_sub(Span::raw(&prefix).width());
    let path = truncate_path(cwd, room);
    let path_width = Span::raw(&path).width();
    let git_suffix = match git.filter(|badge| !badge.is_empty()) {
        Some(badge) => {
            const SEP: &str = " · ";
            const SEP_W: usize = 3;
            let available = room.saturating_sub(path_width + SEP_W);
            if Span::raw(badge).width() <= available {
                format!("{SEP}{badge}")
            } else {
                // Narrow terminal: keep the branch name, drop the `±n` count.
                let branch = badge.split(" ±").next().unwrap_or(badge);
                if Span::raw(branch).width() <= available {
                    format!("{SEP}{branch}")
                } else if available > SEP_W {
                    // Tighter still: clip the branch to what fits instead of
                    // dropping the badge whole, so a narrow row still says
                    // which branch, and the count is always the first to go.
                    format!(
                        "{SEP}{}",
                        super::truncate_to_width(branch, available - SEP_W)
                    )
                } else {
                    String::new()
                }
            }
        }
        None => String::new(),
    };
    format!("{prefix}{path}{git_suffix}")
}

/// A long model or provider gets its own full row instead of losing identity
/// to a fixed column. Short values share a content-sized label/value grid.
pub(super) fn model_column(identity: &str, width: usize) -> Option<usize> {
    let actual = ratatui::text::Span::raw(identity).width();
    let limit = width.saturating_sub(4) * 3 / 8;
    (actual.max(18) <= limit).then_some(actual.max(18))
}

/// The three deterministic text rows. Version/model/cwd are supplied by the
/// live state; no machine-specific value is baked into the renderer.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn rows(version: &str, model_and_billing: &str, cwd: &str, columns: u16) -> [String; 3] {
    rows_with(version, model_and_billing, cwd, None, None, columns)
}

/// [`rows`] with the optional `@agent` cwd prefix legacy prints
/// (`CondensedLogo.tsx:80-114`), and optional git status badge.
pub fn rows_with(
    version: &str,
    model_and_billing: &str,
    cwd: &str,
    agent: Option<&str>,
    git: Option<&str>,
    columns: u16,
) -> [String; 3] {
    let (model, project) = if columns >= LABELLED_WIDTH {
        (MODEL_PREFIX, PROJECT_PREFIX)
    } else {
        ("", "")
    };
    let room = text_width(columns);
    [
        super::truncate_to_width(&title(version), usize::from(columns)),
        format!("{model}{}", session_line(model_and_billing, room)),
        format!("{project}{}", project_line(cwd, agent, git, room)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_header_has_three_aligned_identity_rows() {
        assert_eq!(
            rows_with(
                "2.7.1",
                "Sonnet 4.6 · Claude Max",
                r"C:\work",
                Some("writer"),
                None,
                100
            ),
            [
                "CodeNess v2.7.1",
                "Model   Sonnet 4.6 · Claude Max",
                r"Project @writer · C:\work",
            ]
        );
    }

    #[test]
    fn git_badge_appends_branch_and_modified_count_to_the_project_row() {
        assert_eq!(
            rows_with("1", "Sonnet 4.6", r"E:\work", None, Some("main ±3"), 100)[2],
            r"Project E:\work · main ±3"
        );
        // Clean tree: branch name only.
        assert_eq!(
            rows_with("1", "m", r"E:\work", None, Some("main"), 100)[2],
            r"Project E:\work · main"
        );
        // No git: no suffix at all.
        assert_eq!(
            rows_with("1", "m", r"E:\work", None, None, 100)[2],
            r"Project E:\work"
        );
    }

    #[test]
    fn narrow_terminals_keep_the_branch_and_drop_the_count() {
        // A short row cannot fit `main ±3` after the path, but the branch
        // alone fits: the count is sacrificed, the branch survives.
        let badge = "feature/branch-xyz ±3";
        let full = rows_with("1", "m", "alpha/beta", None, Some(badge), 60)[2].clone();
        assert!(full.contains("feature/branch-xyz ±3"), "{full}");
        // At 24 columns the full path plus branch does not fit. The count is
        // dropped first and the branch is clipped only after that, so the row
        // still identifies the branch instead of dropping the badge whole.
        let squeezed = rows_with("1", "m", "alpha/beta", None, Some(badge), 24)[2].clone();
        assert!(
            squeezed.contains("feature") && !squeezed.contains("±3"),
            "{squeezed}"
        );
        // Truly narrow: the 7-column path plus the separator leaves 2 columns,
        // not enough for even one branch glyph, so the row keeps only the path.
        let tiny = rows_with("1", "m", "alpha/beta", None, Some(badge), 12)[2].clone();
        assert!(!tiny.contains("feature"), "{tiny}");
    }

    #[test]
    fn git_badge_formats_branch_and_count() {
        assert_eq!(git_badge("main", 0), "main");
        assert_eq!(git_badge("main", 1), "main ±1");
        assert_eq!(git_badge("dev", 12), "dev ±12");
    }

    #[test]
    fn long_model_ids_keep_their_deployment_suffix_at_every_width() {
        const ID: &str = "raccoon/sn-deepseek-v4-1-flash-1017";
        for width in 2..=ID.chars().count() + 4 {
            let elided = elide_middle(ID, width);
            assert!(
                ratatui::text::Span::raw(elided.as_str()).width() <= width,
                "{width}: {elided:?}"
            );
        }
        assert_eq!(ratatui::text::Span::raw(elide_middle(ID, 24)).width(), 24);
        assert!(
            elide_middle(ID, 24).ends_with("1017"),
            "{}",
            elide_middle(ID, 24)
        );
        assert!(
            elide_middle(ID, 24).starts_with("raccoon"),
            "{}",
            elide_middle(ID, 24)
        );
        assert_eq!(elide_middle("abc", 1), "\u{2026}");
        assert_eq!(elide_middle("abc", 2), "\u{2026}c");
        assert_eq!(elide_middle("日本語", 4), "\u{2026}語");
    }

    #[test]
    fn the_welcome_model_row_fits_and_keeps_the_tail_at_every_width() {
        const ID: &str = "raccoon/sn-deepseek-v4-1-flash-1017";
        let identity = format!("{ID} · Work gateway provider with a very long display name");
        for width in [40u16, 60, 80, 100, 120] {
            let rows = rows("1", &identity, r"E:\work", width);
            for row in &rows {
                assert!(
                    ratatui::text::Span::raw(row.as_str()).width() <= usize::from(width),
                    "{width}: {rows:?}"
                );
            }
            if width >= 40 {
                assert!(
                    rows[1].contains("raccoon/") && rows[1].contains("1017"),
                    "{width}: {rows:?}"
                );
            }
        }
    }

    #[test]
    fn the_provider_label_yields_to_the_complete_model_name() {
        let identity = "Sonnet 4.6 · Work provider";
        for (width, model) in [(10, "Sonnet 4.6"), (25, "Sonnet 4.6"), (26, identity)] {
            assert_eq!(rows("1", identity, "work", width)[1], model, "{width}");
        }
    }

    #[test]
    fn cwd_narrow_boundaries_match_the_legacy_oracle() {
        for (path, width, expected) in [
            ("/alpha/beta/long-tail", 9, "/long-ta…"),
            ("/alpha/beta/long-tail", 12, "/…/long-tail"),
            ("/alpha/beta/long-tail", 17, "/…/beta/long-tail"),
            ("alpha/tail", 3, "…/…"),
            ("alpha/tail", 4, "…/t…"),
            ("alpha/tail", 6, "…/tail"),
            ("root/abcdefghijk/tail", 8, "r/…/tail"),
            ("root/abcdefghijk/tail", 11, "root/…/tail"),
            ("界/a/b/尾", 6, "/…/尾"),
            ("界/a/b/尾", 7, "界/…/尾"),
        ] {
            assert_eq!(truncate_path(path, width).as_bytes(), expected.as_bytes());
        }
    }

    #[test]
    fn cwd_middle_elision_matches_legacy_bytes_across_widths() {
        let cases = [
            ("alpha/beta/gamma/delta", 18, "alpha/…/delta"),
            ("alpha/beta/gamma/delta", 20, "alpha/…/gamma/delta"),
            ("/alpha/beta/long-tail", 12, "/…/long-tail"),
            ("alpha/a-very-long-tail", 12, "…/a-very-lo…"),
            ("alpha/tail", 8, "al…/tail"),
            ("/alpha/tail", 12, "/alpha/tail"),
            ("no-separator-here", 8, "no-sepa…"),
            ("界/a/b/尾", 8, "界/…/尾"),
            ("界/a/b/尾", 10, "界/a/b/尾"),
        ];
        for (path, width, expected) in cases {
            assert_eq!(
                truncate_path(path, width).as_bytes(),
                expected.as_bytes(),
                "path={path:?} width={width}"
            );
        }
    }

    #[test]
    fn narrow_rows_spend_the_label_gutter_on_the_directory() {
        let cwd = "alpha/beta/gamma/delta";
        assert_eq!(rows("1", "m", cwd, 18)[2], "alpha/…/delta");
        assert_eq!(rows("1", "m", cwd, 20)[2], "alpha/…/gamma/delta");
        for width in [30, 32, 34, 36, 39] {
            assert_eq!(rows("1", "m", cwd, width)[2], cwd);
        }
        assert_eq!(rows("1", "m", cwd, 40)[2], format!("Project {cwd}"));
    }

    #[test]
    fn a_long_windows_path_keeps_its_project_name_on_narrow_screens() {
        use ratatui::text::Span;
        let cwd = r"E:\Users\测试目录\Projects\项目";
        assert!(truncate_path(cwd, 13).ends_with(r"\项目"));
        for width in 1..40 {
            let rows = rows_with(
                "0.1.0-legacy",
                "Sonnet · 离线",
                cwd,
                Some("编辑助手"),
                None,
                width,
            );
            assert!(
                rows.iter()
                    .all(|row| Span::raw(row).width() <= usize::from(width)),
                "{width}: {rows:?}"
            );
            if width >= 19 {
                assert!(rows[2].ends_with("项目"), "{width}: {rows:?}");
            }
        }
    }
}
