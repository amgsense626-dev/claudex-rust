use crate::pty::PtySize;

pub(super) fn screen_view(bytes: impl AsRef<[u8]>) -> String {
    screen_view_at(bytes, PtySize::default_size())
}

pub(super) fn screen_view_at(bytes: impl AsRef<[u8]>, size: PtySize) -> String {
    screen_and_cursor_at(bytes.as_ref(), size).0
}

pub(super) fn screen_and_cursor_at(bytes: &[u8], size: PtySize) -> (String, (usize, usize)) {
    replay_view(&String::from_utf8_lossy(bytes), &[(0, size)])
}

enum ViewOp<'a> {
    Char(char),
    Csi(&'a str, char),
}

fn view_ops(text: &str) -> impl Iterator<Item = (usize, ViewOp<'_>)> {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        loop {
            let (at, ch) = chars.next()?;
            if ch != '\x1b' {
                return Some((at + ch.len_utf8(), ViewOp::Char(ch)));
            }
            let (start, kind) = chars.next()?;
            match kind {
                '[' => {
                    let (end, command) = chars.by_ref().find(|(_, ch)| ('@'..='~').contains(ch))?;
                    return Some((end + 1, ViewOp::Csi(&text[start + 1..end], command)));
                }
                'P' => {
                    let tmux = text[start + 1..].starts_with("tmux;");
                    loop {
                        let (_, ch) = chars.peek().copied()?;
                        if ch == '\x1b' {
                            let mut escaped = chars.clone();
                            escaped.next();
                            match escaped.next()?.1 {
                                '\\' => {
                                    chars = escaped;
                                    break;
                                }
                                '\x1b' if tmux => chars = escaped,
                                // A new escape cancels an unterminated DCS. Leave it
                                // for the outer parser (ConPTY can elide the ST).
                                _ => break,
                            }
                        } else {
                            chars.next();
                            if matches!(ch, '\x18' | '\x1a' | '\u{9c}') {
                                break;
                            }
                        }
                    }
                }
                ']' => loop {
                    let (_, ch) = chars.next()?;
                    if ch == '\x07'
                        || (ch == '\x1b' && chars.next_if(|(_, ch)| *ch == '\\').is_some())
                    {
                        break;
                    }
                },
                _ => {}
            }
        }
    })
}

pub(super) fn screen_view_with_sizes(bytes: &[u8], sizes: &[(usize, PtySize)]) -> String {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap()
        }
        Err(error) => panic!("invalid ConPTY UTF-8 at byte {}", error.valid_up_to()),
    };
    replay_view(text, sizes).0
}

fn replay_view(text: &str, sizes: &[(usize, PtySize)]) -> (String, (usize, usize)) {
    let mut ops = view_ops(text).peekable();
    let mut cells: Vec<Vec<char>> = Vec::new();
    let (mut row, mut col) = (0usize, 0usize);
    for (index, &(_, size)) in sizes.iter().enumerate() {
        let cols = usize::from(size.columns);
        let rows = usize::from(size.rows);
        if row >= rows {
            cells.drain(..row + 1 - rows);
            row = rows - 1;
        }
        col = col.min(cols - 1);
        cells.resize_with(rows, Vec::new);
        for line in &mut cells {
            line.resize(cols, ' ');
            if char_width(line[cols - 1]) == 2 {
                line[cols - 1] = ' ';
            }
        }
        let scroll_up = |cells: &mut Vec<Vec<char>>| {
            cells.remove(0);
            cells.push(vec![' '; cols]);
        };
        // Apply a glyph or escape sequence spanning a resize when its last byte arrives.
        let end = sizes
            .get(index + 1)
            .map_or(text.len(), |&(offset, _)| offset);
        while let Some((_, op)) = ops.next_if(|(offset, _)| *offset <= end) {
            match op {
                ViewOp::Csi(body, final_byte) => {
                    let params: Vec<usize> = body
                        .trim_start_matches('?')
                        .split(';')
                        .map(|part| part.parse::<usize>().unwrap_or(0))
                        .collect();
                    let first = |index: usize, default: usize| {
                        params
                            .get(index)
                            .copied()
                            .filter(|value| *value > 0)
                            .unwrap_or(default)
                    };
                    match final_byte {
                        'H' | 'f' => {
                            row = (first(0, 1) - 1).min(rows - 1);
                            col = (first(1, 1) - 1).min(cols - 1);
                        }
                        'A' => row = row.saturating_sub(first(0, 1)),
                        'B' => row = (row + first(0, 1)).min(rows - 1),
                        'C' => col = (col + first(0, 1)).min(cols - 1),
                        'D' => col = col.saturating_sub(first(0, 1)),
                        'G' => col = (first(0, 1) - 1).min(cols - 1),
                        'K' => match params[0] {
                            1 => cells[row][..=col.min(cols - 1)].fill(' '),
                            2 => cells[row].fill(' '),
                            _ => cells[row][col.min(cols - 1)..].fill(' '),
                        },
                        'J' => match params[0] {
                            0 => {
                                cells[row][col.min(cols - 1)..].fill(' ');
                                for line in &mut cells[row + 1..] {
                                    line.fill(' ');
                                }
                            }
                            1 => {
                                for line in &mut cells[..row] {
                                    line.fill(' ');
                                }
                                cells[row][..=col.min(cols - 1)].fill(' ');
                            }
                            2 => cells.iter_mut().for_each(|line| line.fill(' ')),
                            _ => {}
                        },
                        'X' => {
                            let x = col.min(cols - 1);
                            cells[row][x..(x + first(0, 1)).min(cols)].fill(' ');
                        }
                        'S' => {
                            for _ in 0..first(0, 1).min(rows) {
                                scroll_up(&mut cells);
                            }
                        }
                        'T' => {
                            for _ in 0..first(0, 1).min(rows) {
                                cells.pop();
                                cells.insert(0, vec![' '; cols]);
                            }
                        }
                        _ => {}
                    }
                }
                ViewOp::Char('\r') => col = 0,
                ViewOp::Char('\n') => {
                    if row + 1 >= rows {
                        scroll_up(&mut cells);
                    } else {
                        row += 1;
                    }
                }
                ViewOp::Char('\x08') => col = col.saturating_sub(1),
                ViewOp::Char(ch) if ch.is_control() => {}
                ViewOp::Char(ch) => {
                    let width = char_width(ch);
                    if width == 0 {
                        continue;
                    }
                    if col + width > cols {
                        col = 0;
                        if row + 1 >= rows {
                            scroll_up(&mut cells);
                        } else {
                            row += 1;
                        }
                    }
                    cells[row][col] = ch;
                    if width == 2 && col + 1 < cols {
                        cells[row][col + 1] = '\0';
                    }
                    col += width;
                }
            }
        }
    }
    let mut lines: Vec<String> = cells
        .into_iter()
        .map(|line| {
            line.into_iter()
                .filter(|&cell| cell != '\0')
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    (lines.join("\n"), (col, row))
}

pub(super) fn char_width(ch: char) -> usize {
    let code = ch as u32;
    if (0x0300..=0x036f).contains(&code) {
        return 0;
    }
    if (0x1100..=0x115f).contains(&code)
        || (0x2e80..=0xa4cf).contains(&code)
        || (0xac00..=0xd7a3).contains(&code)
        || (0xf900..=0xfaff).contains(&code)
        || (0xfe30..=0xfe4f).contains(&code)
        || (0xff00..=0xff60).contains(&code)
        || (0xffe0..=0xffe6).contains(&code)
        || (0x1f300..=0x1faff).contains(&code)
        || (0x20000..=0x3fffd).contains(&code)
    {
        return 2;
    }
    1
}
