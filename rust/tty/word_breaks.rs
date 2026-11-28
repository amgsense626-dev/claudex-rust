//! Word segmentation for readline word motions (alt+b/alt+f/ctrl+w/alt+d).
//!
//! UAX#29 word-boundary rules ported from `Intl.Segmenter`. ICU dictionary-based
//! CJK segmentation is not reproduced - each Han/Hiragana character is its own word.

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

/// The UAX#29 property this port cares about, one per character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// `ALetter` (WB5).
    Alpha,
    /// `Katakana` (WB13).
    Katakana,
    /// `Numeric` (WB8/WB9).
    Numeric,
    /// Han and Hiragana: word-like, but each character stands alone.
    Ideographic,
    /// `Extend` (WB4).
    Extend,
    /// `ExtendNumLet` (WB13a/WB13b).
    ExtendNumLet,
    /// `MidLetter` (WB6/WB7).
    MidLetter,
    /// `MidNum` (WB11/WB12).
    MidNum,
    /// `MidNumLet` (WB6/WB7 and WB11/WB12).
    MidNumLet,
    /// `Newline` (WB3a/WB3b).
    Newline,
    /// `WSegSpace` (WB3d).
    Whitespace,
    /// Everything else: WB999 breaks on both sides.
    Other,
}

impl Class {
    /// The classes WB5/WB8-WB13 chain into word bodies.
    fn is_core(self) -> bool {
        matches!(self, Self::Alpha | Self::Numeric | Self::Katakana)
    }
}

/// The measured property regexes, each anchored and tested one char at a
/// time.
fn classes() -> &'static HashMap<&'static str, Regex> {
    static CLASSES: OnceLock<HashMap<&'static str, Regex>> = OnceLock::new();
    CLASSES.get_or_init(|| {
        let mut map = HashMap::new();
        for (name, pattern) in [
            ("mark", r"^\p{M}$"),
            ("connector", r"^\p{Pc}$"),
            ("han", r"^\p{Script=Han}$"),
            ("hiragana", r"^\p{Script=Hiragana}$"),
            ("katakana", r"^\p{Script=Katakana}$"),
            ("word", r"^[\p{L}\p{Nl}]$"),
            ("numeric", r"^\p{Nd}$"),
        ] {
            map.insert(
                name,
                Regex::new(pattern).expect("static word-break pattern"),
            );
        }
        map
    })
}

fn is(name: &'static str, character: char) -> bool {
    let mut buffer = [0u8; 4];
    classes()
        .get(name)
        .expect("seeded word-break class")
        .is_match(character.encode_utf8(&mut buffer))
}

/// Katakana as ICU words see it: `Script=Katakana` plus the sound marks
/// that `Script` reports as Common but ICU joins into Katakana runs
/// (measured: `アーア` and `ア゛ア` are single ICU words).
fn is_katakana(character: char) -> bool {
    matches!(
        character,
        '\u{30FC}'
            | '\u{FF70}'
            | '\u{309B}'
            | '\u{309C}'
            | '\u{30A0}'..='\u{30FF}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{32D0}'..='\u{32FE}'
            | '\u{3300}'..='\u{3357}'
            | '\u{FF66}'..='\u{FF9D}'
    ) || is("katakana", character)
}

/// `Extend` (WB4): `\p{M}` plus the halfwidth sound marks and the two
/// zero-width joiners. Measured: ICU keeps `a\u{FF9E}`, `a\u{200C}b` and
/// `a\u{200D}b` whole, while `a\u{200B}b` splits — U+200B is not Extend.
fn is_extend(character: char) -> bool {
    matches!(character, '\u{FF9E}' | '\u{FF9F}' | '\u{200C}' | '\u{200D}')
        || is("mark", character)
}

/// `MidLetter` as measured.
fn is_mid_letter(character: char) -> bool {
    matches!(
        character,
        '\u{003A}'
            | '\u{00B7}'
            | '\u{05F4}'
            | '\u{2027}'
            | '\u{FE13}'
            | '\u{FE55}'
            | '\u{FF1A}'
    )
}

/// `MidNum` as measured: comma and semicolon, in the widths ICU joins.
fn is_mid_num(character: char) -> bool {
    matches!(character, '\u{002C}' | '\u{003B}' | '\u{FF0C}')
}

/// `MidNumLet` as measured.
fn is_mid_num_let(character: char) -> bool {
    matches!(
        character,
        '\u{002E}' | '\u{0027}' | '\u{2018}' | '\u{2019}' | '\u{05F3}'
    )
}

fn classify(character: char) -> Class {
    match character {
        '\r' | '\n' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}' => {
            Class::Newline
        }
        ' ' | '\t' => Class::Whitespace,
        // U+30FB (・) is Script_Extensions=Katakana but ICU always breaks
        // on it, so the Katakana test must not claim it.
        '\u{30FB}' => Class::Other,
        _ if is_extend(character) => Class::Extend,
        _ if is("connector", character) => Class::ExtendNumLet,
        _ if is("han", character) || is("hiragana", character) => Class::Ideographic,
        _ if is_katakana(character) => Class::Katakana,
        _ if is("word", character) => Class::Alpha,
        _ if is("numeric", character) => Class::Numeric,
        _ if is_mid_letter(character) => Class::MidLetter,
        _ if is_mid_num(character) => Class::MidNum,
        _ if is_mid_num_let(character) => Class::MidNumLet,
        _ => Class::Other,
    }
}

/// The `isWordLike` segments of `text`, as character ranges — the subset
/// of `Intl.Segmenter` output the legacy cursor consumes.
pub fn segments(text: &[char]) -> Vec<(usize, usize)> {
    let classes: Vec<Class> = text.iter().copied().map(classify).collect();
    // WB4: Extend attaches to what precedes it, so every pair rule looks
    // through runs of them.
    let skip_left = |mut index: isize| -> Option<usize> {
        while index >= 0 && classes[index as usize] == Class::Extend {
            index -= 1;
        }
        (index >= 0).then_some(index as usize)
    };
    let skip_right = |mut index: usize| -> Option<usize> {
        while index < classes.len() && classes[index] == Class::Extend {
            index += 1;
        }
        (index < classes.len()).then_some(index)
    };

    // `true` when there is NO break between `index - 1` and `index`.
    let joined = |index: usize| -> bool {
        let previous = classes[index - 1];
        let next = classes[index];
        if previous == Class::Newline || next == Class::Newline {
            return false; // WB3a/WB3b
        }
        if previous == Class::Whitespace && next == Class::Whitespace {
            return true; // WB3d
        }
        if next == Class::Extend {
            return true; // WB4
        }
        if next == Class::Ideographic || previous == Class::Ideographic {
            return false; // no rule joins them: each stands alone
        }
        let Some(left) = skip_left(index as isize - 1) else {
            return false;
        };
        let before = classes[left];
        if before == Class::Alpha && next == Class::Alpha {
            return true; // WB5
        }
        if before == Class::ExtendNumLet || next == Class::ExtendNumLet {
            // WB13a/WB13b.
            if before == Class::ExtendNumLet && next == Class::ExtendNumLet {
                return true;
            }
            if before.is_core() || next.is_core() {
                return true;
            }
        }
        if before == Class::Katakana && next == Class::Katakana {
            return true; // WB13
        }
        if before == Class::Alpha && next == Class::Numeric {
            return true; // WB9
        }
        if before == Class::Numeric && matches!(next, Class::Alpha | Class::Numeric) {
            return true; // WB8 / WB10
        }
        // WB6/WB7 (letters around MidLetter|MidNumLet) and WB11/WB12
        // (numerics around MidNum|MidNumLet).
        if is_mid(next) {
            if let Some(after) = skip_right(index + 1) {
                let following = classes[after];
                if matches!(next, Class::MidLetter | Class::MidNumLet)
                    && before == Class::Alpha
                    && following == Class::Alpha
                {
                    return true; // WB6
                }
                if matches!(next, Class::MidNum | Class::MidNumLet)
                    && before == Class::Numeric
                    && following == Class::Numeric
                {
                    return true; // WB12
                }
            }
        }
        if is_mid(before) {
            if let Some(earlier) = skip_left(left as isize - 1) {
                let previous_core = classes[earlier];
                if matches!(before, Class::MidLetter | Class::MidNumLet)
                    && previous_core == Class::Alpha
                    && next == Class::Alpha
                {
                    return true; // WB7
                }
                if matches!(before, Class::MidNum | Class::MidNumLet)
                    && previous_core == Class::Numeric
                    && next == Class::Numeric
                {
                    return true; // WB11
                }
            }
        }
        false // WB999
    };

    fn is_mid(class: Class) -> bool {
        matches!(class, Class::MidLetter | Class::MidNum | Class::MidNumLet)
    }

    let mut out = Vec::new();
    let mut start = 0;
    for index in 1..=classes.len() {
        if index == classes.len() || !joined(index) {
            // Measured `isWordLike`: a core, or two or more ExtendNumLet,
            // or anything Ideographic.
            let body = &classes[start..index];
            let word_like = body.iter().any(|class| class.is_core())
                || body
                    .iter()
                    .filter(|class| **class == Class::ExtendNumLet)
                    .count()
                    >= 2
                || body.iter().any(|class| *class == Class::Ideographic);
            if word_like {
                out.push((start, index));
            }
            start = index;
        }
    }
    out
}

/// `Cursor.nextWord` (`src/utils/Cursor.ts:561-579`): the start of the
/// first word-like segment wholly after `offset`, else the end of the text.
pub fn next_word(text: &[char], offset: usize) -> usize {
    if offset >= text.len() {
        return text.len();
    }
    segments(text)
        .into_iter()
        .find(|(start, _)| *start > offset)
        .map(|(start, _)| start)
        .unwrap_or(text.len())
}

/// `Cursor.prevWord` (`src/utils/Cursor.ts:620-650`): the start of the
/// word the caret is inside, else the start of the last word entirely
/// before it, else 0.
pub fn prev_word(text: &[char], offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    let mut candidate = None;
    for (start, end) in segments(text) {
        if start >= offset {
            break;
        }
        if offset > start && offset <= end {
            return start;
        }
        candidate = Some(start);
    }
    candidate.unwrap_or(0)
}
