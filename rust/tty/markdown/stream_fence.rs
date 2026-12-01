#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tty) struct Fence {
    pub(in crate::tty) marker: u8,
    pub(in crate::tty) len: usize,
    pub(in crate::tty) lang: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tty) enum FirstLine {
    Plain,
    Code(Fence),
    Delimiter,
}

/// At a line boundary `fence` is the incoming state. After a mid-line cut it is
/// the state *after* the first retained fragment, whose role is given by `first`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::tty) struct Lead {
    pub(in crate::tty) first: Option<FirstLine>,
    pub(in crate::tty) fence: Option<Fence>,
}

// CodeInk reads only the first whitespace-separated word, ASCII case-insensitively.
const LANGUAGES: &[&str] = &[
    "rust",
    "rs",
    "javascript",
    "js",
    "typescript",
    "ts",
    "tsx",
    "jsx",
    "python",
    "py",
    "json",
    "html",
    "htm",
    "svg",
    "xml",
];

#[derive(Clone, Copy, Debug, Default)]
struct Language {
    bytes: [u8; "typescript".len()],
    used: usize,
    done: bool,
}

impl Language {
    fn push(&mut self, ch: char) {
        if self.done {
            return;
        }
        if ch.is_whitespace() {
            self.done = self.used != 0;
        } else if ch.is_ascii() && self.used < self.bytes.len() {
            self.bytes[self.used] = ch.to_ascii_lowercase() as u8;
            self.used += 1;
        } else {
            self.used = 0;
            self.done = true;
        }
    }

    fn name(&self) -> &'static str {
        LANGUAGES
            .iter()
            .copied()
            .find(|lang| lang.as_bytes() == &self.bytes[..self.used])
            .unwrap_or("")
    }
}

#[derive(Clone, Copy, Debug)]
enum Line {
    Indent(u8),
    Run {
        marker: u8,
        len: usize,
    },
    Info {
        marker: u8,
        len: usize,
        word: Language,
    },
    ClosingSpace,
    Body,
}

impl Default for Line {
    fn default() -> Self {
        Self::Indent(0)
    }
}

impl Line {
    fn push(&mut self, ch: char, fence: Option<Fence>) {
        match self {
            Self::Indent(spaces) if ch == ' ' && *spaces < 3 => *spaces += 1,
            Self::Indent(_)
                if matches!(ch, '`' | '~') && fence.is_none_or(|f| ch == char::from(f.marker)) =>
            {
                *self = Self::Run {
                    marker: ch as u8,
                    len: 1,
                };
            }
            Self::Run { marker, len } if ch == char::from(*marker) => *len = len.saturating_add(1),
            Self::Run { marker, len } => {
                if let Some(active) = fence {
                    *self = if *len >= active.len && matches!(ch, ' ' | '\t') {
                        Self::ClosingSpace
                    } else {
                        Self::Body
                    };
                } else if *len >= 3 {
                    let mut word = Language::default();
                    word.push(ch);
                    *self = Self::Info {
                        marker: *marker,
                        len: *len,
                        word,
                    };
                } else {
                    *self = Self::Body;
                }
            }
            Self::Info { marker: b'`', .. } if ch == '`' => *self = Self::Body,
            Self::Info { word, .. } => word.push(ch),
            Self::ClosingSpace if matches!(ch, ' ' | '\t') => {}
            _ => *self = Self::Body,
        }
    }

    fn finish(self, active: Option<Fence>) -> Lead {
        let fence = match (active, self) {
            // While active, only a run of the opening marker can reach these states.
            (Some(f), Self::Run { len, .. }) if len >= f.len => None,
            (Some(_), Self::ClosingSpace) => None,
            (None, Self::Run { marker, len }) if len >= 3 => Some(Fence {
                marker,
                len,
                lang: "",
            }),
            (None, Self::Info { marker, len, word }) => Some(Fence {
                marker,
                len,
                lang: word.name(),
            }),
            _ => active,
        };
        let first = if fence != active {
            FirstLine::Delimiter
        } else {
            active.map_or(FirstLine::Plain, FirstLine::Code)
        };
        Lead {
            first: Some(first),
            fence,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(in crate::tty) struct FencePrefix {
    active: Option<Fence>,
    line: Line,
}

impl FencePrefix {
    pub(in crate::tty) fn scan_char(&mut self, ch: char) {
        if ch == '\n' {
            self.active = std::mem::take(&mut self.line).finish(self.active).fence;
        } else {
            self.line.push(ch, self.active);
        }
    }

    pub(in crate::tty) fn lead(&self, retained: &str) -> Lead {
        if matches!(self.line, Line::Indent(0)) {
            return Lead {
                first: None,
                fence: self.active,
            };
        }
        // A snapshot may end before the newline. Resolve this one line for display
        // without committing a delimiter that a later delta could invalidate.
        let mut line = self.line;
        for ch in retained.chars() {
            if ch == '\n' || matches!(line, Line::Body) {
                break;
            }
            line.push(ch, self.active);
        }
        line.finish(self.active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tty::{
        markdown::{closes_fence, code_ink::CodeInk, fence_marker},
        theme::Theme,
    };

    fn feed(prefix: &mut FencePrefix, text: &str) {
        for ch in text.chars() {
            prefix.scan_char(ch);
        }
    }

    fn start(fence: Option<Fence>) -> Lead {
        Lead { first: None, fence }
    }
    fn partial(first: FirstLine, fence: Option<Fence>) -> Lead {
        Lead {
            first: Some(first),
            fence,
        }
    }

    fn reference(line: &str, active: Option<Fence>, lang: &'static str) -> Lead {
        if let Some(f) = active {
            if closes_fence(line, f.marker, f.len) {
                partial(FirstLine::Delimiter, None)
            } else {
                partial(FirstLine::Code(f), active)
            }
        } else if let Some((marker, len)) = fence_marker(line) {
            partial(FirstLine::Delimiter, Some(Fence { marker, len, lang }))
        } else {
            partial(FirstLine::Plain, None)
        }
    }

    // Check every valid cut of this line both at EOF and with more lines in the
    // retained tail. Only feeding the actual newline may affect the next line.
    fn check_line(
        prefix: &mut FencePrefix,
        line: &str,
        active: Option<Fence>,
        lang: &'static str,
    ) -> Option<Fence> {
        let expected = reference(line, active, lang);
        let tail = format!("{line}\n```json\nunused");
        assert_eq!(prefix.lead(&tail), start(active));
        for (byte, ch) in line.char_indices() {
            prefix.scan_char(ch);
            let cut = byte + ch.len_utf8();
            for retained in [&line[cut..], &tail[cut..]] {
                assert_eq!(
                    prefix.lead(retained),
                    expected,
                    "line={line:?} cut={cut} active={active:?}"
                );
            }
        }
        prefix.scan_char('\n');
        assert_eq!(
            prefix.lead(""),
            start(expected.fence),
            "line={line:?} active={active:?}"
        );
        expected.fence
    }

    #[test]
    fn every_cut_of_openers_and_closers_agrees_with_the_full_line_parser() {
        for (opening, active) in [
            ("", None),
            (
                "````rS\n",
                Some(Fence {
                    marker: b'`',
                    len: 4,
                    lang: "rs",
                }),
            ),
            (
                "~~~PY\n",
                Some(Fence {
                    marker: b'~',
                    len: 3,
                    lang: "py",
                }),
            ),
        ] {
            let mut base = FencePrefix::default();
            feed(&mut base, opening);
            for indent in [
                "", " ", "  ", "   ", "    ", "\t", "\u{a0}", "> ", "  > ", "- ", "1. ", "inline ",
            ] {
                for run in ["``", "```", "````", "`````", "~~", "~~~", "~~~~~"] {
                    for (tail, lang) in [
                        ("", ""),
                        ("  \t", ""),
                        ("\u{a0}", ""),
                        ("JS", "js"),
                        (" \u{2003}TSx more", "tsx"),
                        (" PY `bad`", "py"),
                        (" ~", ""),
                        (" `", ""),
                    ] {
                        check_line(
                            &mut base.clone(),
                            &format!("{indent}{run}{tail}"),
                            active,
                            lang,
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn empty_lines_and_multiple_fences_commit_only_on_their_own_newlines() {
        let mut prefix = FencePrefix::default();
        let mut active = None;
        for (line, lang) in [
            ("", ""),
            ("> ```rust", ""),
            ("    ```", ""),
            ("- ~~~", ""),
            ("   ````RS", "rs"),
            ("", ""),
            ("  ", ""),
            ("```", ""),
            ("~~~", ""),
            ("\u{754c}```", ""),
            ("````not closed", ""),
            (" `````\t", ""),
            ("", ""),
            ("~~~ PYthon  `args`", "python"),
            ("print('~~~')", ""),
            ("~~~~", ""),
            ("ordinary", ""),
        ] {
            active = check_line(&mut prefix, line, active, lang);
        }
        assert_eq!(prefix.lead(""), Lead::default());
    }

    #[test]
    fn eof_delimiters_are_tentative_until_the_next_delta() {
        let rust = Fence {
            marker: b'`',
            len: 3,
            lang: "rust",
        };
        let mut prefix = FencePrefix::default();
        feed(&mut prefix, "``");
        assert_eq!(prefix.lead(""), partial(FirstLine::Plain, None));
        assert_eq!(
            prefix.lead("`Rust"),
            partial(FirstLine::Delimiter, Some(rust))
        );
        assert_eq!(prefix.lead("`Rust`"), partial(FirstLine::Plain, None));
        feed(&mut prefix, "`Rust`");
        prefix.scan_char('\n');
        assert_eq!(prefix.lead("```"), start(None));

        feed(&mut prefix, "```rust\n ```");
        assert_eq!(prefix.lead(""), partial(FirstLine::Delimiter, None));
        assert_eq!(
            prefix.lead("  text"),
            partial(FirstLine::Code(rust), Some(rust))
        );
        feed(&mut prefix, "  text\n");
        assert_eq!(prefix.lead(""), start(Some(rust)));
    }

    #[test]
    fn aliases_keep_the_same_highlighting_as_the_original_code_ink_info() {
        let theme = Theme::from_name("dark-ansi");
        for (info, alias) in [
            ("rUst", "rust"),
            ("Rs", "rs"),
            ("JS", "js"),
            ("JavaScript", "javascript"),
            ("Ts", "ts"),
            ("\u{2003}TypeScript\u{a0}more", "typescript"),
            (" TsX", "tsx"),
            ("\tJSx flags", "jsx"),
            ("Py", "py"),
            ("pYTHon", "python"),
            ("jSon", "json"),
            ("", ""),
            ("typescriptX", ""),
            ("rust\u{754c}", ""),
            (".rust", ""),
            ("unknown rs", ""),
        ] {
            let fence = check_line(
                &mut FencePrefix::default(),
                &format!("~~~{info}"),
                None,
                alias,
            )
            .unwrap();
            let sample = "let def interface true // #";
            assert_eq!(
                CodeInk::new(fence.lang, &theme).map(|ink| ink.line(sample)),
                CodeInk::new(info, &theme).map(|ink| ink.line(sample)),
                "{info:?}",
            );
        }
    }

    #[test]
    fn unbounded_lines_need_only_a_marker_count_and_a_bounded_word() {
        const N: usize = 1_000_000;
        assert!(!std::mem::needs_drop::<FencePrefix>());
        assert!(std::mem::size_of::<FencePrefix>() <= 128);
        let mut prefix = FencePrefix::default();
        for _ in 0..N {
            prefix.scan_char('~');
        }
        let long = Fence {
            marker: b'~',
            len: N,
            lang: "js",
        };
        assert_eq!(prefix.lead("Js"), partial(FirstLine::Delimiter, Some(long)));
        feed(&mut prefix, "Js\n");
        for _ in 0..N - 1 {
            prefix.scan_char('~');
        }
        assert_eq!(prefix.lead(""), partial(FirstLine::Code(long), Some(long)));
        assert_eq!(prefix.lead("~ \t"), partial(FirstLine::Delimiter, None));
        feed(&mut prefix, "~\n");
        feed(&mut prefix, "```typescript");
        for _ in 0..N {
            prefix.scan_char('x');
        }
        let unknown = Fence {
            marker: b'`',
            len: 3,
            lang: "",
        };
        assert_eq!(
            prefix.lead(" py"),
            partial(FirstLine::Delimiter, Some(unknown))
        );
        assert_eq!(prefix.lead(" late`"), partial(FirstLine::Plain, None));
        feed(&mut prefix, "\n");
        for _ in 0..N {
            prefix.scan_char('a');
        }
        assert_eq!(
            prefix.lead("```\n"),
            partial(FirstLine::Code(unknown), Some(unknown))
        );
    }
}
