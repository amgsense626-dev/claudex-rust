//! Static content and width rules for `CondensedLogo`'s three startup rows.
//!
//! These are deliberately separate from terminal painting: the byte tests pin
//! the stable UTF-8 text without pretending that cursor motion, styling, or a
//! spinner is deterministic across a whole ConPTY frame.

/// `CondensedLogo`: Clawd (9) + gap (2) + Ink's measured padding allowance (4).
/// The legacy source uses `Math.max(columns - 15, 20)`, including at 100 columns.
pub fn text_width(columns: u16) -> usize {
    usize::from(columns).saturating_sub(15).max(20)
}

pub const MODEL_ART_PREFIX: &str = "▝▜█████▛▘  ";

/// Port of `logoV2Utils.ts`'s `truncatePath`: preserve the first and last `/`
/// components, then retain as many right-hand middle components as fit.
pub fn truncate_path(path: &str, max_length: usize) -> String {
    use ratatui::text::Span;
    if Span::raw(path).width() <= max_length {
        return path.to_owned();
    }
    let parts = path.split('/').collect::<Vec<_>>();
    let first = parts.first().copied().unwrap_or_default();
    let last = parts.last().copied().unwrap_or_default();
    let first_width = Span::raw(first).width();
    let last_width = Span::raw(last).width();
    if parts.len() == 1 {
        return super::truncate_to_width(path, max_length);
    }
    if first.is_empty() && last_width + 2 >= max_length {
        return format!(
            "/{}",
            super::truncate_to_width(last, max_length.saturating_sub(1).max(1))
        );
    }
    if !first.is_empty() && last_width + 3 >= max_length {
        return format!(
            "…/{}",
            super::truncate_to_width(last, max_length.saturating_sub(2).max(1))
        );
    }
    if parts.len() == 2 {
        let available = max_length.saturating_sub(last_width + 2);
        return format!("{}…/{}", truncate_prefix(first, available), last);
    }
    let mut available = max_length as isize - first_width as isize - last_width as isize - 3;
    if available <= 0 {
        let room = max_length.saturating_sub(last_width + 3);
        return format!("{}/…/{}", truncate_prefix(first, room), last);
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
        format!("{first}/…/{last}")
    } else {
        format!("{first}/…/{}/{last}", middle.join("/"))
    }
}

fn truncate_prefix(text: &str, max_width: usize) -> String {
    if ratatui::text::Span::raw(text).width() <= max_width {
        return text.to_owned();
    }
    let mut result = String::new();
    let mut width = 0;
    for character in text.chars() {
        let next = ratatui::text::Span::raw(character.to_string()).width();
        if width + next > max_width {
            break;
        }
        result.push(character);
        width += next;
    }
    result
}

/// The three deterministic text rows. Version/model/cwd are supplied by the
/// live state; no machine-specific value is baked into the renderer.
pub fn rows(version: &str, model_and_billing: &str, cwd: &str, columns: u16) -> [String; 3] {
    rows_with(version, model_and_billing, cwd, None, columns)
}

/// [`rows`] with the optional `@agent` cwd prefix legacy prints
/// (`CondensedLogo.tsx:80-114`).
pub fn rows_with(
    version: &str,
    model_and_billing: &str,
    cwd: &str,
    agent: Option<&str>,
    columns: u16,
) -> [String; 3] {
    let room = text_width(columns);
    // `truncate(version, Math.max(textWidth - 13, 6))`
    // (`CondensedLogo.tsx:72-73`).
    let version = super::truncate_to_width(version, room.saturating_sub(13).max(6));
    let (cwd_prefix, cwd_room) = match agent.filter(|name| !name.is_empty()) {
        Some(agent) => (
            format!("@{agent} \u{b7} "),
            room.saturating_sub(1 + agent.chars().count() + 3).max(10),
        ),
        None => (String::new(), room),
    };
    [
        format!(" ▐▛███▜▌   Claude Code v{version}"),
        format!(
            "{MODEL_ART_PREFIX}{}",
            super::truncate_to_width(model_and_billing, room)
        ),
        format!(
            "  ▘▘ ▝▝    {cwd_prefix}{}",
            truncate_path(cwd, cwd_room)
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn condensed_logo_static_rows_match_legacy_utf8_bytes() {
        let rows = rows(
            "0.1.0-legacy",
            "Sonnet 4.6 · API Usage FREE!",
            "C:\\work",
            100,
        );
        let expected = [
            " ▐▛███▜▌   Claude Code v0.1.0-legacy",
            "▝▜█████▛▘  Sonnet 4.6 · API Usage FREE!",
            "  ▘▘ ▝▝    C:\\work",
        ];
        for (actual, expected) in rows.iter().zip(expected) {
            assert_eq!(actual.as_bytes(), expected.as_bytes());
        }
    }

    #[test]
    fn cwd_uses_legacy_condensed_text_width() {
        assert_eq!(text_width(100), 85);
        assert_eq!(text_width(20), 20);
        let cwd = "x".repeat(85);
        assert!(rows("v", "m", &cwd, 100)[2].ends_with(&cwd));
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
    fn cwd_rows_elide_at_terminal_boundaries() {
        let cwd = "alpha/beta/gamma/delta";
        assert_eq!(rows("v", "m", cwd, 32)[2], "  ▘▘ ▝▝    alpha/…/gamma/delta");
        assert!(rows("v", "m", cwd, 34)[2].ends_with("alpha/…/gamma/delta"));
        assert!(rows("v", "m", cwd, 36)[2].ends_with("alpha/…/gamma/delta"));
        // Below 35 columns legacy retains its twenty-column minimum.
        assert!(rows("v", "m", cwd, 30)[2].ends_with("alpha/…/gamma/delta"));
    }
}
