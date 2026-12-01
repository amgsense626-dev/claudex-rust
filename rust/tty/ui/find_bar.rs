use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
};

use super::{
    InteractiveState, TranscriptRow, dim_style, shortcut, transcript_footer, truncate_to_width,
};
use crate::tty::transcript_find::binding;

pub(super) fn footer(state: &InteractiveState, room: usize, available: bool) -> Line<'static> {
    if available {
        if let Some(query) = state.transcript_find.editing() {
            return Line::from(editing_text(query, room));
        }
        if let Some(result) = state.transcript_find.result() {
            return Line::from(result_text(
                room,
                result,
                state.transcript_find.hit().map(|hit| hit.start),
                binding(state, "transcript:findNext").as_deref(),
                binding(state, "transcript:findPrevious").as_deref(),
            ));
        }
    }
    let find = available
        .then(|| binding(state, "transcript:find"))
        .flatten();
    Line::styled(
        navigation_text(
            room,
            state.show_all_in_transcript,
            &shortcut(state, "app:toggleTranscript", "Global", "ctrl+o"),
            &shortcut(state, "transcript:toggleShowAll", "Transcript", "ctrl+e"),
            find.as_deref(),
        ),
        dim_style(state),
    )
}

fn width(text: &str) -> usize {
    Span::raw(text).width()
}

fn navigation_text(
    room: usize,
    show_all: bool,
    back: &str,
    expand: &str,
    find: Option<&str>,
) -> String {
    let full = transcript_footer(show_all, back, expand);
    let action = if show_all { "collapse" } else { "show all" };
    let compact = format!("{back} back · {expand} {action}");
    let back_hint = format!("{back} back");
    if let Some(key) = find {
        let label = format!("{key} find");
        let shortest = if width(&compact) <= room {
            &compact
        } else {
            &back_hint
        };
        for base in [&full, shortest] {
            let gap = room.saturating_sub(width(base) + width(&label));
            if gap > 0 {
                let separator = if gap >= 3 { " · " } else { " " };
                return format!("{base}{separator}{label}");
            }
        }
    }
    [full, compact, back_hint]
        .into_iter()
        .find(|base| width(base) <= room)
        .unwrap_or_else(|| truncate_to_width(back, room))
}

fn editing_text(query: &str, room: usize) -> String {
    const LABEL: &str = "Find: ";
    if room < LABEL.len() {
        return truncate_to_width(LABEL.trim_end(), room);
    }
    format!("{LABEL}{}", query_tail(query, room - LABEL.len()))
}

fn query_tail(query: &str, room: usize) -> String {
    let span = Span::raw(query);
    let glyphs: Vec<_> = span
        .styled_graphemes(Style::default())
        .map(|g| (g.symbol, width(g.symbol)))
        .filter(|&(_, cells)| cells != 0)
        .collect();
    let mut first = glyphs.len();
    let mut used = 0;
    while first > 0 && used + glyphs[first - 1].1 <= room {
        first -= 1;
        used += glyphs[first].1;
    }
    let mut text = String::new();
    if first != 0 && used < room {
        text.push('…');
    }
    for &(symbol, _) in &glyphs[first..] {
        text.push_str(symbol);
    }
    text
}

fn result_text(
    room: usize,
    (query, current, collected, more): (&str, usize, usize, bool),
    position: Option<(usize, usize)>,
    next: Option<&str>,
    previous: Option<&str>,
) -> String {
    let count = if collected == 0 {
        if room < "No matches".len() {
            "No match"
        } else {
            "No matches"
        }
        .to_owned()
    } else {
        format!("{current}/{collected}{}", if more { "+" } else { "" })
    };
    if count.len() >= room {
        return truncate_to_width(&count, room);
    }
    let rest = room - count.len();
    let hint_budget = rest.saturating_sub(1 + width(query).min(room / 2));
    let actions = [(next, "next", "↓"), (previous, "prev", "↑")];
    let mut hints = String::new();
    for (key, label, _) in actions {
        if let Some(key) = key {
            hints.push_str(&format!(" · {key} {label}"));
        }
    }
    if width(&hints) > hint_budget {
        hints.clear();
        for (key, _, arrow) in actions {
            if let Some(key) = key {
                let hint = format!(" {key}{arrow}");
                if width(&hints) + width(&hint) <= hint_budget {
                    hints.push_str(&hint);
                }
            }
        }
    }
    if let Some((row, col)) = position {
        let at = format!(" @{}:{}", row.saturating_add(1), col.saturating_add(1));
        if width(&hints) + at.len() <= hint_budget {
            hints.push_str(&at);
        }
    }
    let query = query_tail(query, rest.saturating_sub(width(&hints) + 1));
    if query.is_empty() {
        format!("{count}{hints}")
    } else {
        format!("{count} {query}{hints}")
    }
}

pub(super) fn hit_areas(
    window: &[TranscriptRow],
    first_row: usize,
    body_row: usize,
    width: u16,
    start: (usize, usize),
    end: (usize, usize),
) -> Vec<Rect> {
    let mut marks = Vec::new();
    for (index, row) in window.iter().enumerate() {
        let absolute = first_row + index;
        if !(start.0..=end.0).contains(&absolute) {
            continue;
        }
        let lo = if absolute == start.0 { start.1 } else { 0 }.max(row.copy.prefix);
        let hi = if absolute == end.0 { end.1 } else { usize::MAX }.min(usize::from(width));
        if lo >= hi {
            continue;
        }
        let mut column = 0;
        let mut left = None;
        for glyph in row.line.styled_graphemes(Style::default()) {
            let right = column + Span::raw(glyph.symbol).width();
            if column >= hi || right > usize::from(width) {
                break;
            }
            if column >= row.copy.prefix && column < right && lo < right {
                left.get_or_insert(column);
            }
            column = right;
        }
        if let Some(left) = left {
            marks.push(Rect::new(
                left as u16,
                (body_row + index) as u16,
                (column - left) as u16,
                1,
            ));
        }
    }
    marks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tty::{HistoryStore, InputEvent, Screen, TranscriptEntry, selection, ui};
    use ratatui::style::{Color, Modifier};
    use std::time::Instant;

    #[test]
    fn entry_hint_keeps_the_navigation_that_already_fit() {
        let nav = |room, find| navigation_text(room, false, "ctrl+o", "ctrl+e", find);
        for room in 0..=100 {
            let original = nav(room, None);
            let with_find = nav(room, Some("/"));
            assert!(width(&with_find) <= room);
            if original.contains("ctrl+e") {
                assert!(with_find.contains("ctrl+e") && with_find.contains("show all"));
            }
            if room <= 16 {
                assert_eq!(original, with_find);
            }
        }
        assert_eq!(nav(18, Some("/")), "ctrl+o back / find");
        assert_eq!(nav(32, Some("/")), "ctrl+o back · ctrl+e show all");
        assert_eq!(nav(40, Some("/")), "ctrl+o back · ctrl+e show all · / find");
        assert_eq!(nav(90, Some("F3")), format!("{} · F3 find", nav(90, None)));
    }

    #[test]
    fn editing_shows_recent_whole_printable_graphemes() {
        assert_eq!(editing_text("old界👩‍💻e\u{301}", 10), "Find: …👩‍💻e\u{301}");
        assert_eq!(editing_text("old界", 8), "Find: 界");
        assert_eq!(editing_text("abcdef", 8), "Find: ef");
        assert_eq!(editing_text("🧑🏽‍💻", 8), "Find: 🧑🏽‍💻");
        assert_eq!(editing_text("a\x1b\n\0b", 80), "Find: ab");
        for room in 0..=24 {
            let text = editing_text("prefix 👩‍💻🇹🇼界e\u{301}", room);
            assert!(width(&text) <= room, "{room}: {text}");
        }
    }

    #[test]
    fn result_counter_query_navigation_and_location_fit_in_one_row() {
        assert_eq!(
            result_text(
                80,
                ("界", 2, 4096, true),
                Some((99, 1)),
                Some("F3"),
                Some("shift+F3")
            ),
            "2/4096+ 界 · F3 next · shift+F3 prev @100:2"
        );
        assert_eq!(
            result_text(21, ("Case", 1, 2, false), None, Some("n"), Some("N")),
            "1/2 Case n↓ N↑"
        );
        assert_eq!(
            result_text(40, ("missing", 0, 0, false), None, None, None),
            "No matches missing"
        );
        for room in 0..=120 {
            for (current, total, more) in [(0, 0, false), (1, 2, false), (4096, 4096, true)] {
                let text = result_text(
                    room,
                    ("界👩‍💻e\u{301}".repeat(15).as_str(), current, total, more),
                    Some((987, 63)),
                    Some("ctrl+shift+F3"),
                    None,
                );
                assert!(width(&text) <= room, "{room}: {text}");
            }
        }
    }

    #[test]
    fn cross_row_highlight_never_paints_the_gutter_padding_or_half_a_glyph() {
        let window = ["» a界", "| 👩‍💻e\u{301}", "| ", "  界Q"]
            .map(|s| TranscriptRow::hard(Line::from(s), false, 2));
        assert_eq!(
            hit_areas(&window, 10, 1, 16, (10, 4), (13, 3)),
            [
                Rect::new(3, 1, 2, 1),
                Rect::new(2, 2, 3, 1),
                Rect::new(2, 4, 2, 1)
            ]
        );
        assert_eq!(
            hit_areas(&window[1..], 11, 1, 16, (10, 4), (13, 2)),
            [Rect::new(2, 1, 3, 1)]
        );
        assert!(hit_areas(&window, 10, 1, 16, (0, 0), (9, 16)).is_empty());
    }

    #[test]
    fn rendered_hit_keeps_copy_and_link_cells_and_sits_below_selection() {
        let query = "界👩‍💻e\u{301} https://a.test";
        let size = (80, 9);
        let now = Instant::now();
        let mut state =
            InteractiveState::with_history(HistoryStore::in_memory("find paint", None), size);
        state.screen = Screen::Transcript;
        state
            .history
            .push("history without a current session")
            .unwrap();
        let before_entries = ui::render(&state, size.0, now);
        assert!(
            !ui::plain_rows(&before_entries.buffer)
                .last()
                .unwrap()
                .contains("/ find")
        );
        for label in ["first", "second"] {
            state.push_transcript(TranscriptEntry::assistant(format!("{label}: {query} done")));
        }
        let rows = ui::transcript_rows_tagged(&state, size.0, false);
        let draw =
            |s: &InteractiveState| ui::render_with_transcript_rows(s, size.0, now, Some(&rows));
        let plain = draw(&state);
        let old_links = state.frame_links().clone();
        assert_eq!(old_links.len(), 2);
        assert!(
            ui::plain_rows(&plain.buffer)
                .last()
                .unwrap()
                .contains("/ find")
        );
        state.apply(InputEvent::TranscriptFind, now);
        state.apply(InputEvent::Paste(query.into()), now);
        let editing = draw(&state);
        assert_eq!(
            ui::lines_at(&editing.buffer, 0).last().unwrap(),
            &format!("Find: {query}")
        );
        state.apply(InputEvent::Submit, now);
        state.apply_follow_scroll();
        let mut result = draw(&state);
        let painted = ui::plain_rows(&result.buffer);
        let left = width(painted[1].split_once(query).unwrap().0) as u16;
        let right = left + width(query) as u16;
        let footer = ui::lines_at(&result.buffer, 0).pop().unwrap();
        assert!(
            footer.contains(&format!("1/2 {query}"))
                && footer.contains(&format!("@1:{}", left + 1))
        );
        assert_eq!(state.frame_links().as_slice(), &old_links);
        assert!(old_links[0].contains(left + width("界👩‍💻e\u{301} ") as u16, 1));
        for y in 0..result.buffer.area.height - 1 {
            for x in 0..size.0 {
                let actual = &result.buffer[(x, y)];
                let original = &plain.buffer[(x, y)];
                if y == 1 && (left..right).contains(&x) {
                    assert!(
                        actual
                            .modifier
                            .contains(Modifier::BOLD | Modifier::UNDERLINED)
                    );
                    assert_eq!(
                        (actual.symbol(), actual.fg, actual.bg),
                        (original.symbol(), original.fg, original.bg)
                    );
                } else {
                    assert_eq!(actual, original, "non-hit cell ({x}, {y})");
                }
            }
        }
        selection::start_selection(&mut state.selection, i32::from(left + 1), 1);
        selection::update_selection(&mut state.selection, i32::from(right - 1), 1);
        assert_eq!(state.selected_text(&painted).as_deref(), Some(query));
        selection::apply_selection_overlay(
            &mut result.buffer,
            &state.selection,
            selection::SelectionStyle::Background(Color::Cyan),
            &[],
        );
        assert_eq!(result.buffer[(left, 1)].bg, Color::Cyan);
        assert_eq!(
            state
                .selected_text(&ui::plain_rows(&result.buffer))
                .as_deref(),
            Some(query)
        );
    }
}
