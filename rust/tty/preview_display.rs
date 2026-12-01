use std::borrow::Cow;

use super::{display_multiline_text, is_ansi_final};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Escape {
    #[default]
    Text,
    Esc,
    ShortIntro,
    ShortParams,
    Csi,
    Osc,
    OscEsc,
}

impl Escape {
    /// Return true if `ch` survives `strip_ansi_sequences`.
    fn visible(&mut self, ch: char) -> bool {
        use Escape::*;
        loop {
            *self = match (*self, ch) {
                (Text, '\x1b') => Esc,
                (Text, '\u{9b}') | (Esc, '[') => Csi,
                (Text, _) => return true,
                (Esc, ']') => Osc,
                (Esc, _) => {
                    *self = ShortIntro;
                    continue;
                }
                (ShortIntro, '[' | ']' | '(' | ')' | '#' | ';' | '?') => ShortIntro,
                (ShortIntro | ShortParams, '0'..='9' | ';') => ShortParams,
                (ShortIntro | ShortParams, c) if is_ansi_final(c) => Text,
                (Csi, ' '..='?') => Csi,
                (Csi, '@'..='~') => Text,
                (ShortIntro | ShortParams | Csi, _) => {
                    // The skip helpers peek: an invalid tail belongs to the outer parser.
                    *self = Text;
                    continue;
                }
                (Osc | OscEsc, '\x07') | (OscEsc, '\\') => Text,
                (Osc | OscEsc, '\x1b') => OscEsc,
                (Osc | OscEsc, _) => Osc,
            };
            return false;
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct DisplayCarry {
    escape: Escape,
    after_cr: bool,
}

impl DisplayCarry {
    pub(super) fn scan(&mut self, raw: &str, mut put: impl FnMut(char)) {
        for ch in raw.chars() {
            if !self.escape.visible(ch) {
                continue;
            }
            // CRLF pairing sees the stripped stream, before other controls are filtered.
            let after_cr = std::mem::replace(&mut self.after_cr, ch == '\r');
            match ch {
                '\n' if after_cr => {}
                '\r' | '\n' => put('\n'),
                '\t' => {
                    for _ in 0..4 {
                        put(' ');
                    }
                }
                c if !c.is_control() => put(c),
                _ => {}
            }
        }
    }

    pub(super) fn suffix<'a>(&self, raw: &'a str) -> Cow<'a, str> {
        if self.escape == Escape::Text && !self.after_cr {
            return display_multiline_text(raw);
        }
        let mut result = String::new();
        self.clone().scan(raw, |ch| result.push(ch));
        Cow::Owned(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_splits(raw: &str) {
        let expected = display_multiline_text(raw);
        let bounds: Vec<_> = raw
            .char_indices()
            .map(|(i, _)| i)
            .chain([raw.len()])
            .collect();
        for (i, &a) in bounds.iter().enumerate() {
            let mut carry = DisplayCarry::default();
            let mut prefix = String::new();
            carry.scan(&raw[..a], |c| prefix.push(c));
            // Take several snapshots of the same carry, interleaved with real discards.
            for pair in bounds[i..].windows(2) {
                assert_eq!(
                    format!("{prefix}{}", carry.suffix(&raw[pair[0]..])),
                    expected,
                    "{raw:?} at {a}, {pair:?}"
                );
                carry.scan(&raw[pair[0]..pair[1]], |c| prefix.push(c));
            }
            assert_eq!(prefix, expected, "{raw:?} at {a}");
        }
    }

    #[test]
    fn incremental_escape_states_agree_with_whole_display() {
        for raw in [
            "[普通]中文\t🙂\r\n```\n",
            "\x1b]0;```\n伪围栏\x1b\x1b\\真\t\x1b]```\x07文",
            "前\x1b]unterminated```\r\n\x1b",
            "\x1b[?25l\u{9b}31m红\x1b[12;\t[留]尾\u{9b}3;",
            "\x1b\x1b[1m甲\x1b(]?#(;12;A乙\x1b7Q[丙]\x1b8\x1b",
            "\x1b[\x1b];```\x07[普通]，\x1b(\u{9b}0mX",
            "\r\x1b[2m\x1b]```\x07\n甲\r\x00\n\r\r\n\t\x7f乙",
            "\r\u{9b}2\n甲\r\x1b(9\n\n",
        ] {
            check_splits(raw);
        }
    }

    #[test]
    fn neutral_suffix_borrows_plain_text_and_does_not_commit_state() {
        let mut carry = DisplayCarry::default();
        carry.scan("\x1b[31m甲", |_| {});
        assert!(matches!(carry.suffix("[中文]\n"), Cow::Borrowed(_)));
        carry.scan("\r\x1b]0;", |_| {});
        assert_eq!(carry.suffix("```\x07\n\t甲"), "    甲");
        assert_eq!(carry.suffix("另一片段\x1b\\\n乙"), "乙");
    }
}
