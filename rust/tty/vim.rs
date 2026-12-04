use super::InteractiveOutcome;

/// `MAX_VIM_COUNT` from `types.ts`.
pub const MAX_VIM_COUNT: usize = 10_000;

// -----------------------------------------------------------------------
// Character classification (`Cursor.ts`)
// -----------------------------------------------------------------------

/// `isVimWordChar`: `[\p{L}\p{N}\p{M}_]`
/// (`src/utils/Cursor.ts:134-139`).
///
/// Rust's `is_alphanumeric` is exactly `L | N`
/// (see `kill_ring::is_selection_word_char`), so it covers the
/// `\p{L}\p{N}` arms but NOT the combining marks (`\p{M}`): a mark
/// such as U+0301 is a word char here, yet `is_alphanumeric() ==
/// false` for it. The `\p{M}` check therefore goes through the
/// `regex` crate case the measured word-break classes already use
/// (`word_breaks::is("mark", …)`), a single anchored `\p{M}` pattern
/// compiled once — exactly the class already battle-tested in this
/// file. The selection char class in `kill_ring` is a deliberate
/// subset that excludes marks; do not merge the two.
pub fn is_vim_word_char(character: char) -> bool {
    if character.is_alphanumeric() || character == '_' {
        return true;
    }
    is_combining_mark(character)
}

/// `\p{M}` (Unicode general category M: Mn/Mc/Me), via the
/// regex crate's measured pattern — the same `^\p{M}$` class
/// `word_breaks` seeds for `Extend`.
fn is_combining_mark(character: char) -> bool {
    static MARK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let mark = MARK.get_or_init(|| {
        regex::Regex::new(r"^\p{M}$").expect("static \\p{M} vim word-char pattern")
    });
    let mut buffer = [0u8; 4];
    mark.is_match(character.encode_utf8(&mut buffer))
}

pub fn is_vim_whitespace(character: char) -> bool {
    character.is_whitespace()
}

pub fn is_vim_punctuation(character: char) -> bool {
    !character.is_whitespace() && !is_vim_word_char(character)
}

fn char_at(text: &[char], offset: usize) -> char {
    text.get(offset).copied().unwrap_or('\0')
}

// -----------------------------------------------------------------------
// Types (`types.ts`)
// -----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    Delete,
    Change,
    Yank,
}

impl Operator {
    pub fn key(self) -> char {
        match self {
            Self::Delete => 'd',
            Self::Change => 'c',
            Self::Yank => 'y',
        }
    }
}

/// `isOperatorKey`.
pub fn operator_for_key(key: char) -> Option<Operator> {
    match key {
        'd' => Some(Operator::Delete),
        'c' => Some(Operator::Change),
        'y' => Some(Operator::Yank),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindType {
    Forward,
    Backward,
    TillForward,
    TillBackward,
}

impl FindType {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn key(self) -> char {
        match self {
            Self::Forward => 'f',
            Self::Backward => 'F',
            Self::TillForward => 't',
            Self::TillBackward => 'T',
        }
    }

    pub fn parse(key: char) -> Option<Self> {
        match key {
            'f' => Some(Self::Forward),
            'F' => Some(Self::Backward),
            't' => Some(Self::TillForward),
            'T' => Some(Self::TillBackward),
            _ => None,
        }
    }

    /// `;`/`,` flip the direction of the last find.
    pub fn flipped(self) -> Self {
        match self {
            Self::Forward => Self::Backward,
            Self::Backward => Self::Forward,
            Self::TillForward => Self::TillBackward,
            Self::TillBackward => Self::TillForward,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextObjScope {
    Inner,
    Around,
}

/// `SIMPLE_MOTIONS`.
pub fn is_simple_motion(key: char) -> bool {
    matches!(
        key,
        'h' | 'l' | 'j' | 'k' | 'w' | 'b' | 'e' | 'W' | 'B' | 'E' | '0' | '^' | '$'
    )
}

/// `FIND_KEYS`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_find_key(key: char) -> bool {
    matches!(key, 'f' | 'F' | 't' | 'T')
}

/// `TEXT_OBJ_SCOPES`.
pub fn text_obj_scope_for_key(key: char) -> Option<TextObjScope> {
    match key {
        'i' => Some(TextObjScope::Inner),
        'a' => Some(TextObjScope::Around),
        _ => None,
    }
}

/// `TEXT_OBJ_TYPES`.
pub fn is_text_obj_type(key: char) -> bool {
    matches!(
        key,
        'w' | 'W' | '"' | '\'' | '`' | '(' | ')' | 'b' | '[' | ']' | '{' | '}' | 'B' | '<' | '>'
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndentDir {
    Indent,
    Outdent,
}

impl IndentDir {
    pub fn key(self) -> char {
        match self {
            Self::Indent => '>',
            Self::Outdent => '<',
        }
    }
}

/// `CommandState`: the NORMAL-mode parser state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandState {
    Idle,
    Count {
        digits: String,
    },
    Operator {
        op: Operator,
        count: usize,
    },
    OperatorCount {
        op: Operator,
        count: usize,
        digits: String,
    },
    OperatorFind {
        op: Operator,
        count: usize,
        find: FindType,
    },
    OperatorTextObj {
        op: Operator,
        count: usize,
        scope: TextObjScope,
    },
    Find {
        find: FindType,
        count: usize,
    },
    G {
        count: usize,
    },
    OperatorG {
        op: Operator,
        count: usize,
    },
    Replace {
        count: usize,
    },
    Indent {
        dir: IndentDir,
        count: usize,
    },
}

impl CommandState {
    /// Legacy maps arrows to motions in every motion-expecting state; only
    /// literal-character states (`replace`, `find`, `operatorFind`) and
    /// `count` skip the mapping.
    fn expects_motion(&self) -> bool {
        matches!(
            self,
            Self::Idle | Self::Count { .. } | Self::Operator { .. } | Self::OperatorCount { .. }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VimMode {
    Insert,
    Normal,
}

/// `RecordedChange`: everything needed to replay a command with `.`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordedChange {
    Insert {
        text: String,
    },
    Operator {
        op: Operator,
        motion: String,
        count: usize,
    },
    OperatorTextObj {
        op: Operator,
        obj_type: char,
        scope: TextObjScope,
        count: usize,
    },
    OperatorFind {
        op: Operator,
        find: FindType,
        character: char,
        count: usize,
    },
    Replace {
        character: char,
        count: usize,
    },
    X {
        count: usize,
    },
    ToggleCase {
        count: usize,
    },
    Indent {
        dir: IndentDir,
        count: usize,
    },
    OpenLine {
        below: bool,
    },
    Join {
        count: usize,
    },
}

// -----------------------------------------------------------------------
// Motions (`motions.ts`)
// -----------------------------------------------------------------------

pub fn left(offset: usize) -> usize {
    offset.saturating_sub(1)
}

pub fn right(text: &[char], offset: usize) -> usize {
    if offset >= text.len() {
        offset
    } else {
        offset + 1
    }
}

fn logical_line_bounds(text: &[char], offset: usize) -> (usize, usize) {
    let start = match text[..offset.min(text.len())]
        .iter()
        .rposition(|c| *c == '\n')
    {
        Some(index) => index + 1,
        None => 0,
    };
    let end = match text[offset.min(text.len())..]
        .iter()
        .position(|c| *c == '\n')
    {
        Some(index) => offset.min(text.len()) + index,
        None => text.len(),
    };
    (start, end)
}

pub fn start_of_logical_line(text: &[char], offset: usize) -> usize {
    logical_line_bounds(text, offset).0
}

pub fn end_of_logical_line(text: &[char], offset: usize) -> usize {
    logical_line_bounds(text, offset).1
}

pub fn first_non_blank_in_logical_line(text: &[char], offset: usize) -> usize {
    let (start, end) = logical_line_bounds(text, offset);
    text[start..end]
        .iter()
        .position(|character| !character.is_whitespace())
        .map(|index| start + index)
        .unwrap_or(start)
}

pub fn start_of_first_line() -> usize {
    0
}

pub fn start_of_last_line(text: &[char]) -> usize {
    match text.iter().rposition(|character| *character == '\n') {
        Some(index) => index + 1,
        None => start_of_logical_line(text, 0),
    }
}

/// `goToLine`: 1-indexed, clamped to the last logical line.
pub fn go_to_line(text: &[char], line_number: usize) -> usize {
    let lines: Vec<&[char]> = split_lines(text);
    let target = line_number
        .saturating_sub(1)
        .min(lines.len().saturating_sub(1));
    let mut offset = 0;
    for line in lines.iter().take(target) {
        offset += line.len() + 1;
    }
    offset
}

fn split_lines(text: &[char]) -> Vec<&[char]> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, character) in text.iter().enumerate() {
        if *character == '\n' {
            lines.push(&text[start..index]);
            start = index + 1;
        }
    }
    lines.push(&text[start..]);
    lines
}

pub fn up_logical_line(text: &[char], offset: usize) -> usize {
    let (current_start, _) = logical_line_bounds(text, offset);
    if current_start == 0 {
        return 0;
    }
    let column = offset - current_start;
    let prev_end = current_start - 1;
    let prev_start = start_of_logical_line(text, prev_end);
    let clamped = (prev_start + column).min(prev_end);
    clamped.min(text.len())
}

pub fn down_logical_line(text: &[char], offset: usize) -> usize {
    let (current_start, current_end) = logical_line_bounds(text, offset);
    if current_end >= text.len() {
        return text.len();
    }
    let column = offset - current_start;
    let next_start = current_end + 1;
    let next_end = end_of_logical_line(text, next_start);
    (next_start + column).min(next_end).min(text.len())
}

/// `nextVimWord`: word or punctuation run, then trailing whitespace.
pub fn next_vim_word(text: &[char], offset: usize) -> usize {
    if offset >= text.len() {
        return offset;
    }
    let mut position = offset;
    let current = char_at(text, position);
    if is_vim_word_char(current) {
        while position < text.len() && is_vim_word_char(char_at(text, position)) {
            position += 1;
        }
    } else if is_vim_punctuation(current) {
        while position < text.len() && is_vim_punctuation(char_at(text, position)) {
            position += 1;
        }
    }
    while position < text.len() && is_vim_whitespace(char_at(text, position)) {
        position += 1;
    }
    position
}

/// `endOfVimWord`.
pub fn end_of_vim_word(text: &[char], offset: usize) -> usize {
    if offset >= text.len() {
        return offset;
    }
    let mut position = offset;
    if char_at(text, position) == '\0' {
        return position;
    }
    position += 1;
    while position < text.len() && is_vim_whitespace(char_at(text, position)) {
        position += 1;
    }
    if position >= text.len() {
        return text.len();
    }
    let character = char_at(text, position);
    if is_vim_word_char(character) {
        while position < text.len() {
            let next = position + 1;
            if next >= text.len() || !is_vim_word_char(char_at(text, next)) {
                break;
            }
            position = next;
        }
    } else if is_vim_punctuation(character) {
        while position < text.len() {
            let next = position + 1;
            if next >= text.len() || !is_vim_punctuation(char_at(text, next)) {
                break;
            }
            position = next;
        }
    }
    position
}

/// `prevVimWord`.
pub fn prev_vim_word(text: &[char], offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    let mut position = offset - 1;
    while position > 0 && is_vim_whitespace(char_at(text, position)) {
        position -= 1;
    }
    if position == 0 && is_vim_whitespace(char_at(text, 0)) {
        return 0;
    }
    let character = char_at(text, position);
    if is_vim_word_char(character) {
        while position > 0 {
            let previous = position - 1;
            if !is_vim_word_char(char_at(text, previous)) {
                break;
            }
            position = previous;
        }
    } else if is_vim_punctuation(character) {
        while position > 0 {
            let previous = position - 1;
            if !is_vim_punctuation(char_at(text, previous)) {
                break;
            }
            position = previous;
        }
    }
    position
}

fn is_over_whitespace(text: &[char], offset: usize) -> bool {
    text.get(offset)
        .is_some_and(|character| character.is_whitespace())
}

/// `nextWORD`.
pub fn next_word(text: &[char], offset: usize) -> usize {
    let mut cursor = offset;
    while !is_over_whitespace(text, cursor) && cursor < text.len() {
        cursor += 1;
    }
    while is_over_whitespace(text, cursor) && cursor < text.len() {
        cursor += 1;
    }
    cursor.min(text.len())
}

/// `endOfWORD`.
pub fn end_of_word(text: &[char], offset: usize) -> usize {
    if offset >= text.len() {
        return offset;
    }
    let mut cursor = offset;
    let at_end_of_word = !is_over_whitespace(text, cursor)
        && (is_over_whitespace(text, right(text, cursor)) || right(text, cursor) >= text.len());
    if at_end_of_word {
        let moved = right(text, cursor);
        if moved >= text.len() {
            return text.len();
        }
        cursor = moved;
        return end_of_word(text, cursor);
    }
    if is_over_whitespace(text, cursor) {
        cursor = next_word(text, cursor);
    }
    while !is_over_whitespace(text, right(text, cursor)) && right(text, cursor) < text.len() {
        cursor = right(text, cursor);
    }
    cursor.min(text.len())
}

/// `prevWORD`.
pub fn prev_word(text: &[char], offset: usize) -> usize {
    let mut cursor = offset;
    if is_over_whitespace(text, left(cursor)) {
        cursor = left(cursor);
    }
    while is_over_whitespace(text, cursor) && cursor > 0 {
        cursor = left(cursor);
    }
    if !is_over_whitespace(text, cursor) {
        while !is_over_whitespace(text, left(cursor)) && cursor > 0 {
            cursor = left(cursor);
        }
    }
    cursor
}

/// `findCharacter`: vim `f`/`F`/`t`/`T` semantics.
pub fn find_character(
    text: &[char],
    offset: usize,
    character: char,
    find_type: FindType,
    count: usize,
) -> Option<usize> {
    let forward = matches!(find_type, FindType::Forward | FindType::TillForward);
    let till = matches!(find_type, FindType::TillForward | FindType::TillBackward);
    let mut found = 0usize;
    if forward {
        let mut position = offset + 1;
        while position < text.len() {
            if char_at(text, position) == character {
                found += 1;
                if found == count {
                    return Some(if till {
                        offset.max(position.saturating_sub(1))
                    } else {
                        position
                    });
                }
            }
            position += 1;
        }
    } else {
        if offset == 0 {
            return None;
        }
        let mut position = offset - 1;
        loop {
            if char_at(text, position) == character {
                found += 1;
                if found == count {
                    return Some(if till {
                        offset.min(position + 1)
                    } else {
                        position
                    });
                }
            }
            if position == 0 {
                break;
            }
            position -= 1;
        }
    }
    None
}

/// `applySingleMotion`; `gj`/`gk` collapse to `j`/`k` because the Rust
/// editor has no soft-wrapped display lines.
pub fn apply_single_motion(key: &str, text: &[char], offset: usize) -> usize {
    match key {
        "h" => left(offset),
        "l" => right(text, offset),
        "j" | "gj" => down_logical_line(text, offset),
        "k" | "gk" => up_logical_line(text, offset),
        "w" => next_vim_word(text, offset),
        "b" => prev_vim_word(text, offset),
        "e" => end_of_vim_word(text, offset),
        "W" => next_word(text, offset),
        "B" => prev_word(text, offset),
        "E" => end_of_word(text, offset),
        "0" => start_of_logical_line(text, offset),
        "^" => first_non_blank_in_logical_line(text, offset),
        "$" => end_of_logical_line(text, offset),
        "G" => start_of_last_line(text),
        _ => offset,
    }
}

/// `resolveMotion`: repeat the single step `count` times, stopping early
/// once the cursor stops moving.
pub fn resolve_motion(key: &str, text: &[char], offset: usize, count: usize) -> usize {
    let mut result = offset;
    for _ in 0..count {
        let next = apply_single_motion(key, text, result);
        if next == result {
            break;
        }
        result = next;
    }
    result
}

/// `isInclusiveMotion`.
pub fn is_inclusive_motion(key: &str) -> bool {
    matches!(key, "e" | "E" | "$")
}

/// `isLinewiseMotion`.
pub fn is_linewise_motion(key: &str) -> bool {
    matches!(key, "j" | "k" | "G" | "gg")
}

// -----------------------------------------------------------------------
// Text objects (`textObjects.ts`)
// -----------------------------------------------------------------------

fn bracket_pair(object_type: char) -> Option<(char, char)> {
    Some(match object_type {
        '(' | ')' | 'b' => ('(', ')'),
        '[' | ']' => ('[', ']'),
        '{' | '}' | 'B' => ('{', '}'),
        '<' | '>' => ('<', '>'),
        '"' => ('"', '"'),
        '\'' => ('\'', '\''),
        '`' => ('`', '`'),
        _ => return None,
    })
}

/// `findTextObject`; returns `(start, end)` character offsets.
pub fn find_text_object(
    text: &[char],
    offset: usize,
    object_type: char,
    is_inner: bool,
) -> Option<(usize, usize)> {
    if object_type == 'w' {
        return find_word_object(text, offset, is_inner, is_vim_word_char);
    }
    if object_type == 'W' {
        return find_word_object(text, offset, is_inner, |character| {
            !is_vim_whitespace(character)
        });
    }
    let (open, close) = bracket_pair(object_type)?;
    if open == close {
        find_quote_object(text, offset, open, is_inner)
    } else {
        find_bracket_object(text, offset, open, close, is_inner)
    }
}

fn find_word_object(
    text: &[char],
    offset: usize,
    is_inner: bool,
    is_word_char: impl Fn(char) -> bool,
) -> Option<(usize, usize)> {
    if text.is_empty() {
        return None;
    }
    let index = offset.min(text.len() - 1);
    let mut start = index;
    let mut end = index;
    let at = |position: usize| text.get(position).copied();
    let is_ws = |position: usize| at(position).is_some_and(is_vim_whitespace);
    let is_word = |position: usize| at(position).is_some_and(&is_word_char);
    let is_punct = |position: usize| at(position).is_some_and(is_vim_punctuation);

    if is_word(index) {
        while start > 0 && is_word(start - 1) {
            start -= 1;
        }
        while end < text.len() && is_word(end) {
            end += 1;
        }
    } else if is_ws(index) {
        while start > 0 && is_ws(start - 1) {
            start -= 1;
        }
        while end < text.len() && is_ws(end) {
            end += 1;
        }
        return Some((start, end));
    } else if is_punct(index) {
        while start > 0 && is_punct(start - 1) {
            start -= 1;
        }
        while end < text.len() && is_punct(end) {
            end += 1;
        }
    }

    if !is_inner {
        if end < text.len() && is_ws(end) {
            while end < text.len() && is_ws(end) {
                end += 1;
            }
        } else if start > 0 && is_ws(start - 1) {
            while start > 0 && is_ws(start - 1) {
                start -= 1;
            }
        }
    }

    Some((start, end))
}

fn find_quote_object(
    text: &[char],
    offset: usize,
    quote: char,
    is_inner: bool,
) -> Option<(usize, usize)> {
    let line_start = match text[..offset.min(text.len())]
        .iter()
        .rposition(|character| *character == '\n')
    {
        Some(index) => index + 1,
        None => 0,
    };
    let line_end = match text[offset.min(text.len())..]
        .iter()
        .position(|character| *character == '\n')
    {
        Some(index) => offset.min(text.len()) + index,
        None => text.len(),
    };
    let position_in_line = offset.saturating_sub(line_start);

    let mut positions = Vec::new();
    for (index, character) in text[line_start..line_end].iter().enumerate() {
        if *character == quote {
            positions.push(index);
        }
    }
    let mut index = 0;
    while index + 1 < positions.len() {
        let open = positions[index];
        let close = positions[index + 1];
        if open <= position_in_line && position_in_line <= close {
            return Some(if is_inner {
                (line_start + open + 1, line_start + close)
            } else {
                (line_start + open, line_start + close + 1)
            });
        }
        index += 2;
    }
    None
}

fn find_bracket_object(
    text: &[char],
    offset: usize,
    open: char,
    close: char,
    is_inner: bool,
) -> Option<(usize, usize)> {
    let mut depth = 0i32;
    let mut start = None;
    let mut index = offset.min(text.len());
    loop {
        if let Some(character) = text.get(index) {
            if *character == close && index != offset {
                depth += 1;
            } else if *character == open {
                if depth == 0 {
                    start = Some(index);
                    break;
                }
                depth -= 1;
            }
        }
        if index == 0 {
            break;
        }
        index -= 1;
    }
    let start = start?;

    depth = 0;
    let mut end = None;
    let mut index = start + 1;
    while index < text.len() {
        if text[index] == open {
            depth += 1;
        } else if text[index] == close {
            if depth == 0 {
                end = Some(index);
                break;
            }
            depth -= 1;
        }
        index += 1;
    }
    let end = end?;
    Some(if is_inner {
        (start + 1, end)
    } else {
        (start, end + 1)
    })
}

// -----------------------------------------------------------------------
// Operators (`operators.ts`)
// -----------------------------------------------------------------------

/// Mutable operator context: the Rust stand-in for legacy's
/// `OperatorContext` callbacks.
#[derive(Clone, Debug, Default)]
pub struct VimBuffer {
    pub text: Vec<char>,
    pub offset: usize,
    pub register: String,
    pub register_is_linewise: bool,
    pub last_find: Option<(FindType, char)>,
    pub last_change: Option<RecordedChange>,
    /// Set when the command switches to INSERT at `offset`.
    pub enter_insert: bool,
    /// Dot-repeat replays must not re-record themselves.
    pub replaying: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl VimBuffer {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(text: &str) -> Self {
        Self {
            text: text.chars().collect(),
            ..Default::default()
        }
    }

    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    fn record(&mut self, change: RecordedChange) {
        if !self.replaying {
            self.last_change = Some(change);
        }
    }

    fn set_register(&mut self, content: String, linewise: bool) {
        self.register = content;
        self.register_is_linewise = linewise;
    }
}

fn last_char_len(text: &[char]) -> usize {
    if text.is_empty() { 0 } else { 1 }
}

fn max_offset_for(text: &[char]) -> usize {
    text.len().saturating_sub(last_char_len(text))
}

fn line_start_offset(lines: &[&[char]], line_index: usize) -> usize {
    let mut offset = 0;
    for line in lines.iter().take(line_index) {
        offset += line.len() + 1;
    }
    offset
}

/// `executeOperatorMotion`.
pub fn execute_operator_motion(buffer: &mut VimBuffer, op: Operator, motion: &str, count: usize) {
    let target = resolve_motion(motion, &buffer.text, buffer.offset, count);
    if target == buffer.offset {
        return;
    }
    let (from, to, linewise) =
        operator_range(&buffer.text, buffer.offset, target, motion, op, count);
    apply_operator(buffer, op, from, to, linewise);
    buffer.record(RecordedChange::Operator {
        op,
        motion: motion.to_owned(),
        count,
    });
}

/// `executeOperatorFind`.
pub fn execute_operator_find(
    buffer: &mut VimBuffer,
    op: Operator,
    find_type: FindType,
    character: char,
    count: usize,
) {
    let Some(target) = find_character(&buffer.text, buffer.offset, character, find_type, count)
    else {
        return;
    };
    let (from, to) = operator_range_for_find(buffer.offset, target);
    apply_operator(buffer, op, from, to, false);
    buffer.last_find = Some((find_type, character));
    buffer.record(RecordedChange::OperatorFind {
        op,
        find: find_type,
        character,
        count,
    });
}

/// `executeOperatorTextObj`.
pub fn execute_operator_text_obj(
    buffer: &mut VimBuffer,
    op: Operator,
    scope: TextObjScope,
    object_type: char,
    count: usize,
) {
    let Some((start, end)) = find_text_object(
        &buffer.text,
        buffer.offset,
        object_type,
        scope == TextObjScope::Inner,
    ) else {
        return;
    };
    apply_operator(buffer, op, start, end, false);
    buffer.record(RecordedChange::OperatorTextObj {
        op,
        obj_type: object_type,
        scope,
        count,
    });
}

/// `executeLineOp` (`dd`, `cc`, `yy`).
pub fn execute_line_op(buffer: &mut VimBuffer, op: Operator, count: usize) {
    // Owned copies so the borrow checker lets the operator rewrite `text`.
    let lines: Vec<Vec<char>> = split_lines(&buffer.text)
        .iter()
        .map(|line| line.to_vec())
        .collect();
    let current_line = buffer.text[..buffer.offset.min(buffer.text.len())]
        .iter()
        .filter(|character| **character == '\n')
        .count();
    let lines_to_affect = count.min(lines.len().saturating_sub(current_line));
    let line_start = start_of_logical_line(&buffer.text, buffer.offset);
    let mut line_end = line_start;
    for _ in 0..lines_to_affect {
        match buffer.text[line_end.min(buffer.text.len())..]
            .iter()
            .position(|character| *character == '\n')
        {
            Some(index) => line_end = line_end + index + 1,
            None => line_end = buffer.text.len(),
        }
    }

    let mut content: String = buffer.text[line_start..line_end.min(buffer.text.len())]
        .iter()
        .collect();
    if !content.ends_with('\n') {
        content.push('\n');
    }
    buffer.set_register(content, true);

    match op {
        Operator::Yank => buffer.offset = line_start,
        Operator::Delete => {
            let mut delete_start = line_start;
            let delete_end = line_end;
            if delete_end == buffer.text.len()
                && delete_start > 0
                && buffer.text[delete_start - 1] == '\n'
            {
                delete_start -= 1;
            }
            let mut new_text = buffer.text[..delete_start].to_vec();
            new_text.extend_from_slice(&buffer.text[delete_end.min(buffer.text.len())..]);
            buffer.text = new_text;
            let max_offset = max_offset_for(&buffer.text);
            buffer.offset = delete_start.min(max_offset);
        }
        Operator::Change => {
            if lines.len() == 1 {
                buffer.text.clear();
                buffer.offset = 0;
                buffer.enter_insert = true;
            } else {
                let mut new_lines: Vec<Vec<char>> =
                    lines.iter().take(current_line).cloned().collect();
                new_lines.push(Vec::new());
                new_lines.extend(lines.iter().skip(current_line + lines_to_affect).cloned());
                buffer.text = new_lines
                    .iter()
                    .map(|line| line.iter().collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .chars()
                    .collect();
                buffer.offset = line_start;
                buffer.enter_insert = true;
            }
        }
    }

    let motion = op.key().to_string();
    buffer.record(RecordedChange::Operator { op, motion, count });
}

/// `executeX`.
pub fn execute_x(buffer: &mut VimBuffer, count: usize) {
    let from = buffer.offset;
    if from >= buffer.text.len() {
        return;
    }
    let mut to = from;
    for _ in 0..count {
        if to >= buffer.text.len() {
            break;
        }
        to += 1;
    }
    let deleted: String = buffer.text[from..to].iter().collect();
    let mut new_text = buffer.text[..from].to_vec();
    new_text.extend_from_slice(&buffer.text[to..]);
    buffer.text = new_text;
    buffer.set_register(deleted, false);
    let max_offset = max_offset_for(&buffer.text);
    buffer.offset = from.min(max_offset);
    buffer.record(RecordedChange::X { count });
}

/// `executeReplace`.
pub fn execute_replace(buffer: &mut VimBuffer, character: char, count: usize) {
    let mut offset = buffer.offset;
    for _ in 0..count {
        if offset >= buffer.text.len() {
            break;
        }
        buffer.text[offset] = character;
        offset += character.len_utf8().max(1).min(1);
    }
    buffer.offset = offset.saturating_sub(1);
    buffer.record(RecordedChange::Replace { character, count });
}

/// `executeToggleCase`.
pub fn execute_toggle_case(buffer: &mut VimBuffer, count: usize) {
    if buffer.offset >= buffer.text.len() {
        return;
    }
    let mut offset = buffer.offset;
    let mut toggled = 0usize;
    while offset < buffer.text.len() && toggled < count {
        let character = buffer.text[offset];
        let toggled_character = if character.is_uppercase() {
            character.to_lowercase().next().unwrap_or(character)
        } else {
            character.to_uppercase().next().unwrap_or(character)
        };
        buffer.text[offset] = toggled_character;
        offset += 1;
        toggled += 1;
    }
    buffer.offset = offset;
    buffer.record(RecordedChange::ToggleCase { count });
}

/// `executeJoin`.
pub fn execute_join(buffer: &mut VimBuffer, count: usize) {
    let lines = split_lines(&buffer.text);
    let current_line = buffer.text[..buffer.offset.min(buffer.text.len())]
        .iter()
        .filter(|character| **character == '\n')
        .count();
    if current_line >= lines.len().saturating_sub(1) {
        return;
    }
    let lines_to_join = count.min(lines.len().saturating_sub(current_line) - 1);
    let mut joined = lines[current_line].to_vec();
    let cursor_position = joined.len();
    for index in 1..=lines_to_join {
        let next_line: Vec<char> = lines
            .get(current_line + index)
            .map(|line| {
                let first_non_blank = line
                    .iter()
                    .position(|character| !character.is_whitespace())
                    .unwrap_or(line.len());
                line[first_non_blank..].to_vec()
            })
            .unwrap_or_default();
        if !next_line.is_empty() {
            if !joined.ends_with(&[' ']) && !joined.is_empty() {
                joined.push(' ');
            }
            joined.extend(next_line);
        }
    }
    let mut new_lines: Vec<Vec<char>> = lines
        .iter()
        .take(current_line)
        .map(|line| line.to_vec())
        .collect();
    new_lines.push(joined);
    new_lines.extend(
        lines
            .iter()
            .skip(current_line + lines_to_join + 1)
            .map(|line| line.to_vec()),
    );
    let new_text: String = new_lines
        .iter()
        .map(|line| line.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    buffer.text = new_text.chars().collect();
    buffer.offset = line_start_offset(
        &new_lines
            .iter()
            .map(|line| line.as_slice())
            .collect::<Vec<_>>(),
        current_line,
    ) + cursor_position;
    buffer.offset = buffer.offset.min(buffer.text.len());
    buffer.record(RecordedChange::Join { count });
}

/// `executePaste`.
pub fn execute_paste(buffer: &mut VimBuffer, after: bool, count: usize) {
    let register = buffer.register.clone();
    if register.is_empty() {
        return;
    }
    let is_linewise = register.ends_with('\n');
    let content = if is_linewise {
        register[..register.len() - 1].to_owned()
    } else {
        register.clone()
    };

    if is_linewise {
        let lines = split_lines(&buffer.text);
        let current_line = buffer.text[..buffer.offset.min(buffer.text.len())]
            .iter()
            .filter(|character| **character == '\n')
            .count();
        let insert_line = if after {
            current_line + 1
        } else {
            current_line
        };
        let content_lines: Vec<Vec<char>> = content
            .split('\n')
            .map(|line| line.chars().collect())
            .collect();
        let mut repeated: Vec<Vec<char>> = Vec::new();
        for _ in 0..count {
            repeated.extend(content_lines.iter().cloned());
        }
        let mut new_lines: Vec<Vec<char>> = lines
            .iter()
            .take(insert_line)
            .map(|line| line.to_vec())
            .collect();
        new_lines.extend(repeated);
        new_lines.extend(lines.iter().skip(insert_line).map(|line| line.to_vec()));
        let new_text: String = new_lines
            .iter()
            .map(|line| line.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        buffer.text = new_text.chars().collect();
        buffer.offset = line_start_offset(
            &new_lines
                .iter()
                .map(|line| line.as_slice())
                .collect::<Vec<_>>(),
            insert_line,
        );
    } else {
        let text_to_insert = content.repeat(count);
        let insert_point = if after && buffer.offset < buffer.text.len() {
            (buffer.offset + 1).min(buffer.text.len())
        } else {
            buffer.offset
        };
        let inserted: Vec<char> = text_to_insert.chars().collect();
        let mut new_text = buffer.text[..insert_point].to_vec();
        new_text.extend(inserted.iter().copied());
        new_text.extend_from_slice(&buffer.text[insert_point..]);
        buffer.text = new_text;
        buffer.offset = insert_point + inserted.len().saturating_sub(1);
    }
}

/// `executeIndent`: two-space indent, matching legacy.
pub fn execute_indent(buffer: &mut VimBuffer, dir: IndentDir, count: usize) {
    let mut lines: Vec<Vec<char>> = split_lines(&buffer.text)
        .iter()
        .map(|line| line.to_vec())
        .collect();
    let current_line = buffer.text[..buffer.offset.min(buffer.text.len())]
        .iter()
        .filter(|character| **character == '\n')
        .count();
    let lines_to_affect = count.min(lines.len().saturating_sub(current_line));
    for index in 0..lines_to_affect {
        let line_index = current_line + index;
        let line = lines[line_index].clone();
        match dir {
            IndentDir::Indent => {
                let mut indented = vec![' ', ' '];
                indented.extend(line);
                lines[line_index] = indented;
            }
            IndentDir::Outdent => {
                if line.starts_with(&[' ', ' ']) {
                    lines[line_index] = line[2..].to_vec();
                } else if line.starts_with(&['\t']) {
                    lines[line_index] = line[1..].to_vec();
                } else {
                    let mut removed = 0;
                    let mut index = 0;
                    while index < line.len() && removed < 2 && line[index].is_whitespace() {
                        removed += 1;
                        index += 1;
                    }
                    lines[line_index] = line[index..].to_vec();
                }
            }
        }
    }
    let new_text: String = lines
        .iter()
        .map(|line| line.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    buffer.text = new_text.chars().collect();
    let first_non_blank = lines
        .get(current_line)
        .and_then(|line| line.iter().position(|character| !character.is_whitespace()))
        .unwrap_or(0);
    let line_refs: Vec<&[char]> = lines.iter().map(|line| line.as_slice()).collect();
    buffer.offset =
        (line_start_offset(&line_refs, current_line) + first_non_blank).min(buffer.text.len());
    buffer.record(RecordedChange::Indent { dir, count });
}

/// `executeOpenLine`.
pub fn execute_open_line(buffer: &mut VimBuffer, below: bool) {
    let lines: Vec<Vec<char>> = split_lines(&buffer.text)
        .iter()
        .map(|line| line.to_vec())
        .collect();
    let current_line = buffer.text[..buffer.offset.min(buffer.text.len())]
        .iter()
        .filter(|character| **character == '\n')
        .count();
    let insert_line = if below {
        current_line + 1
    } else {
        current_line
    };
    let mut new_lines: Vec<Vec<char>> = lines.iter().take(insert_line).cloned().collect();
    new_lines.push(Vec::new());
    new_lines.extend(lines.iter().skip(insert_line).cloned());
    let new_text: String = new_lines
        .iter()
        .map(|line| line.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    buffer.text = new_text.chars().collect();
    let line_refs: Vec<&[char]> = new_lines.iter().map(|line| line.as_slice()).collect();
    buffer.offset = line_start_offset(&line_refs, insert_line).min(buffer.text.len());
    buffer.enter_insert = true;
    buffer.record(RecordedChange::OpenLine { below });
}

fn operator_range(
    text: &[char],
    cursor: usize,
    target: usize,
    motion: &str,
    op: Operator,
    count: usize,
) -> (usize, usize, bool) {
    let mut from = cursor.min(target);
    let mut to = cursor.max(target);
    let mut linewise = false;

    if op == Operator::Change && matches!(motion, "w" | "W") {
        // cw/cW change to the end of the word, not the start of the next one.
        let mut word_cursor = cursor;
        for _ in 0..count.saturating_sub(1) {
            word_cursor = if motion == "w" {
                next_vim_word(text, word_cursor)
            } else {
                next_word(text, word_cursor)
            };
        }
        let word_end = if motion == "w" {
            end_of_vim_word(text, word_cursor)
        } else {
            end_of_word(text, word_cursor)
        };
        to = (word_end + 1).min(text.len());
    } else if is_linewise_motion(motion) {
        linewise = true;
        match text[to.min(text.len())..]
            .iter()
            .position(|character| *character == '\n')
        {
            Some(index) => to = to.min(text.len()) + index + 1,
            None => {
                to = text.len();
                if from > 0 && text[from - 1] == '\n' {
                    from -= 1;
                }
            }
        }
    } else if is_inclusive_motion(motion) && cursor <= target {
        to = (to + 1).min(text.len());
    }

    (from, to, linewise)
}

fn operator_range_for_find(cursor: usize, target: usize) -> (usize, usize) {
    let from = cursor.min(target);
    let max_offset = cursor.max(target);
    (from, (max_offset + 1).min(usize::MAX))
}

fn apply_operator(buffer: &mut VimBuffer, op: Operator, from: usize, to: usize, linewise: bool) {
    let to = to.min(buffer.text.len());
    let from = from.min(to);
    let mut content: String = buffer.text[from..to].iter().collect();
    if linewise && !content.ends_with('\n') {
        content.push('\n');
    }
    buffer.set_register(content, linewise);

    match op {
        Operator::Yank => buffer.offset = from,
        Operator::Delete => {
            let mut new_text = buffer.text[..from].to_vec();
            new_text.extend_from_slice(&buffer.text[to..]);
            buffer.text = new_text;
            let max_offset = max_offset_for(&buffer.text);
            buffer.offset = from.min(max_offset);
        }
        Operator::Change => {
            let mut new_text = buffer.text[..from].to_vec();
            new_text.extend_from_slice(&buffer.text[to..]);
            buffer.text = new_text;
            buffer.offset = from;
            buffer.enter_insert = true;
        }
    }
}

/// `executeOperatorG`.
pub fn execute_operator_g(buffer: &mut VimBuffer, op: Operator, count: usize) {
    let target = if count == 1 {
        start_of_last_line(&buffer.text)
    } else {
        go_to_line(&buffer.text, count)
    };
    if target == buffer.offset {
        return;
    }
    let (from, to, linewise) = operator_range(&buffer.text, buffer.offset, target, "G", op, count);
    apply_operator(buffer, op, from, to, linewise);
    buffer.record(RecordedChange::Operator {
        op,
        motion: "G".to_owned(),
        count,
    });
}

/// `executeOperatorGg`.
pub fn execute_operator_gg(buffer: &mut VimBuffer, op: Operator, count: usize) {
    let target = if count == 1 {
        start_of_first_line()
    } else {
        go_to_line(&buffer.text, count)
    };
    if target == buffer.offset {
        return;
    }
    let (from, to, linewise) = operator_range(&buffer.text, buffer.offset, target, "gg", op, count);
    apply_operator(buffer, op, from, to, linewise);
    buffer.record(RecordedChange::Operator {
        op,
        motion: "gg".to_owned(),
        count,
    });
}

fn execute_repeat_find(buffer: &mut VimBuffer, reverse: bool, count: usize) {
    let Some((find_type, character)) = buffer.last_find else {
        return;
    };
    let find_type = if reverse {
        find_type.flipped()
    } else {
        find_type
    };
    if let Some(offset) = find_character(&buffer.text, buffer.offset, character, find_type, count) {
        buffer.offset = offset;
    }
}

// -----------------------------------------------------------------------
// Transitions (`transitions.ts`)
// -----------------------------------------------------------------------

/// Result of one transition: the next parser state plus whether the
/// command already ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitionOutcome {
    pub next: Option<CommandState>,
    pub executed: bool,
}

impl TransitionOutcome {
    fn state(next: CommandState) -> Self {
        Self {
            next: Some(next),
            executed: false,
        }
    }

    fn ran() -> Self {
        Self {
            next: None,
            executed: true,
        }
    }

    fn cancelled() -> Self {
        Self {
            next: Some(CommandState::Idle),
            executed: false,
        }
    }

    fn ignored() -> Self {
        Self {
            next: None,
            executed: false,
        }
    }
}

fn handle_normal_input(
    buffer: &mut VimBuffer,
    input: char,
    count: usize,
) -> Option<TransitionOutcome> {
    if let Some(op) = operator_for_key(input) {
        return Some(TransitionOutcome::state(CommandState::Operator {
            op,
            count,
        }));
    }
    if is_simple_motion(input) {
        let target = resolve_motion(&input.to_string(), &buffer.text, buffer.offset, count);
        buffer.offset = target;
        return Some(TransitionOutcome::ran());
    }
    if let Some(find) = FindType::parse(input) {
        return Some(TransitionOutcome::state(CommandState::Find { find, count }));
    }
    match input {
        'g' => return Some(TransitionOutcome::state(CommandState::G { count })),
        'r' => return Some(TransitionOutcome::state(CommandState::Replace { count })),
        '>' => {
            return Some(TransitionOutcome::state(CommandState::Indent {
                dir: IndentDir::Indent,
                count,
            }));
        }
        '<' => {
            return Some(TransitionOutcome::state(CommandState::Indent {
                dir: IndentDir::Outdent,
                count,
            }));
        }
        '~' => {
            execute_toggle_case(buffer, count);
            return Some(TransitionOutcome::ran());
        }
        'x' => {
            execute_x(buffer, count);
            return Some(TransitionOutcome::ran());
        }
        'J' => {
            execute_join(buffer, count);
            return Some(TransitionOutcome::ran());
        }
        'p' | 'P' => {
            execute_paste(buffer, input == 'p', count);
            return Some(TransitionOutcome::ran());
        }
        'D' => {
            execute_operator_motion(buffer, Operator::Delete, "$", 1);
            return Some(TransitionOutcome::ran());
        }
        'C' => {
            execute_operator_motion(buffer, Operator::Change, "$", 1);
            return Some(TransitionOutcome::ran());
        }
        'Y' => {
            execute_line_op(buffer, Operator::Yank, count);
            return Some(TransitionOutcome::ran());
        }
        'G' => {
            buffer.offset = if count == 1 {
                start_of_last_line(&buffer.text)
            } else {
                go_to_line(&buffer.text, count)
            };
            return Some(TransitionOutcome::ran());
        }
        '.' => {
            replay_last_change(buffer);
            return Some(TransitionOutcome::ran());
        }
        ';' | ',' => {
            execute_repeat_find(buffer, input == ',', count);
            return Some(TransitionOutcome::ran());
        }
        'u' => {
            // Undo is owned by the input buffer, not the vim state machine.
            return Some(TransitionOutcome::state(CommandState::Idle));
        }
        'i' => {
            buffer.enter_insert = true;
            return Some(TransitionOutcome::ran());
        }
        'I' => {
            buffer.offset = first_non_blank_in_logical_line(&buffer.text, buffer.offset);
            buffer.enter_insert = true;
            return Some(TransitionOutcome::ran());
        }
        'a' => {
            if buffer.offset < buffer.text.len() {
                buffer.offset = right(&buffer.text, buffer.offset);
            }
            buffer.enter_insert = true;
            return Some(TransitionOutcome::ran());
        }
        'A' => {
            buffer.offset = end_of_logical_line(&buffer.text, buffer.offset);
            buffer.enter_insert = true;
            return Some(TransitionOutcome::ran());
        }
        'o' => {
            execute_open_line(buffer, true);
            return Some(TransitionOutcome::ran());
        }
        'O' => {
            execute_open_line(buffer, false);
            return Some(TransitionOutcome::ran());
        }
        _ => {}
    }
    None
}

fn handle_operator_input(
    buffer: &mut VimBuffer,
    op: Operator,
    count: usize,
    input: char,
) -> Option<TransitionOutcome> {
    if let Some(scope) = text_obj_scope_for_key(input) {
        return Some(TransitionOutcome::state(CommandState::OperatorTextObj {
            op,
            count,
            scope,
        }));
    }
    if let Some(find) = FindType::parse(input) {
        return Some(TransitionOutcome::state(CommandState::OperatorFind {
            op,
            count,
            find,
        }));
    }
    if is_simple_motion(input) {
        execute_operator_motion(buffer, op, &input.to_string(), count);
        return Some(TransitionOutcome::ran());
    }
    if input == 'G' {
        execute_operator_g(buffer, op, count);
        return Some(TransitionOutcome::ran());
    }
    if input == 'g' {
        return Some(TransitionOutcome::state(CommandState::OperatorG {
            op,
            count,
        }));
    }
    None
}

/// `transition`: dispatch on the current parser state and apply the effect.
pub fn transition(buffer: &mut VimBuffer, state: &CommandState, input: char) -> TransitionOutcome {
    match state {
        CommandState::Idle => from_idle(buffer, input),
        CommandState::Count { digits } => from_count(buffer, digits, input),
        CommandState::Operator { op, count } => from_operator(buffer, *op, *count, input),
        CommandState::OperatorCount { op, count, digits } => {
            from_operator_count(buffer, *op, *count, digits, input)
        }
        CommandState::OperatorFind { op, count, find } => {
            execute_operator_find(buffer, *op, *find, input, *count);
            TransitionOutcome::ran()
        }
        CommandState::OperatorTextObj { op, count, scope } => {
            if is_text_obj_type(input) {
                execute_operator_text_obj(buffer, *op, *scope, input, *count);
                TransitionOutcome::ran()
            } else {
                TransitionOutcome::cancelled()
            }
        }
        CommandState::Find { find, count } => {
            if let Some(offset) = find_character(&buffer.text, buffer.offset, input, *find, *count)
            {
                buffer.offset = offset;
                buffer.last_find = Some((*find, input));
            }
            TransitionOutcome::ran()
        }
        CommandState::G { count } => {
            if input == 'j' || input == 'k' {
                let motion = format!("g{input}");
                buffer.offset = resolve_motion(&motion, &buffer.text, buffer.offset, *count);
                TransitionOutcome::ran()
            } else if input == 'g' {
                buffer.offset = if *count > 1 {
                    go_to_line(&buffer.text, *count)
                } else {
                    start_of_first_line()
                };
                TransitionOutcome::ran()
            } else {
                TransitionOutcome::cancelled()
            }
        }
        CommandState::OperatorG { op, count } => {
            if input == 'j' || input == 'k' {
                let motion = format!("g{input}");
                execute_operator_motion(buffer, *op, &motion, *count);
                TransitionOutcome::ran()
            } else if input == 'g' {
                execute_operator_gg(buffer, *op, *count);
                TransitionOutcome::ran()
            } else {
                TransitionOutcome::cancelled()
            }
        }
        CommandState::Replace { count } => {
            // Backspace/Delete arrive as an empty input in literal-char
            // states and cancel the replace.
            if input == '\0' {
                TransitionOutcome::cancelled()
            } else {
                execute_replace(buffer, input, *count);
                TransitionOutcome::ran()
            }
        }
        CommandState::Indent { dir, count } => {
            if input == dir.key() {
                execute_indent(buffer, *dir, *count);
                TransitionOutcome::ran()
            } else {
                TransitionOutcome::cancelled()
            }
        }
    }
}

fn from_idle(buffer: &mut VimBuffer, input: char) -> TransitionOutcome {
    if input.is_ascii_digit() && input != '0' {
        return TransitionOutcome::state(CommandState::Count {
            digits: input.to_string(),
        });
    }
    if input == '0' {
        buffer.offset = start_of_logical_line(&buffer.text, buffer.offset);
        return TransitionOutcome::ran();
    }
    handle_normal_input(buffer, input, 1).unwrap_or_else(TransitionOutcome::ignored)
}

fn from_count(buffer: &mut VimBuffer, digits: &str, input: char) -> TransitionOutcome {
    if input.is_ascii_digit() {
        let combined = format!("{digits}{input}");
        let count = combined
            .parse::<usize>()
            .unwrap_or(MAX_VIM_COUNT)
            .min(MAX_VIM_COUNT);
        return TransitionOutcome::state(CommandState::Count {
            digits: count.to_string(),
        });
    }
    let count = digits.parse::<usize>().unwrap_or(1);
    handle_normal_input(buffer, input, count).unwrap_or_else(TransitionOutcome::cancelled)
}

fn from_operator(
    buffer: &mut VimBuffer,
    op: Operator,
    count: usize,
    input: char,
) -> TransitionOutcome {
    if input == op.key() {
        execute_line_op(buffer, op, count);
        return TransitionOutcome::ran();
    }
    if input.is_ascii_digit() {
        return TransitionOutcome::state(CommandState::OperatorCount {
            op,
            count,
            digits: input.to_string(),
        });
    }
    handle_operator_input(buffer, op, count, input).unwrap_or_else(TransitionOutcome::cancelled)
}

fn from_operator_count(
    buffer: &mut VimBuffer,
    op: Operator,
    count: usize,
    digits: &str,
    input: char,
) -> TransitionOutcome {
    if input.is_ascii_digit() {
        let combined = format!("{digits}{input}");
        let parsed = combined
            .parse::<usize>()
            .unwrap_or(MAX_VIM_COUNT)
            .min(MAX_VIM_COUNT);
        return TransitionOutcome::state(CommandState::OperatorCount {
            op,
            count,
            digits: parsed.to_string(),
        });
    }
    let motion_count = digits.parse::<usize>().unwrap_or(1);
    let effective = count.saturating_mul(motion_count);
    handle_operator_input(buffer, op, effective, input).unwrap_or_else(TransitionOutcome::cancelled)
}

/// `replayLastChange`: the `.` command.
pub fn replay_last_change(buffer: &mut VimBuffer) {
    let Some(change) = buffer.last_change.clone() else {
        return;
    };
    let was_replaying = buffer.replaying;
    buffer.replaying = true;
    match change {
        RecordedChange::Insert { text } => {
            if !text.is_empty() {
                let offset = buffer.offset.min(buffer.text.len());
                let inserted: Vec<char> = text.chars().collect();
                let mut new_text = buffer.text[..offset].to_vec();
                new_text.extend(inserted.iter().copied());
                new_text.extend_from_slice(&buffer.text[offset..]);
                buffer.text = new_text;
                buffer.offset = offset + inserted.len().saturating_sub(1);
            }
        }
        RecordedChange::X { count } => execute_x(buffer, count),
        RecordedChange::Replace { character, count } => execute_replace(buffer, character, count),
        RecordedChange::ToggleCase { count } => execute_toggle_case(buffer, count),
        RecordedChange::Indent { dir, count } => execute_indent(buffer, dir, count),
        RecordedChange::Join { count } => execute_join(buffer, count),
        RecordedChange::OpenLine { below } => execute_open_line(buffer, below),
        RecordedChange::Operator { op, motion, count } => {
            execute_operator_motion(buffer, op, &motion, count)
        }
        RecordedChange::OperatorFind {
            op,
            find,
            character,
            count,
        } => execute_operator_find(buffer, op, find, character, count),
        RecordedChange::OperatorTextObj {
            op,
            obj_type,
            scope,
            count,
        } => execute_operator_text_obj(buffer, op, scope, obj_type, count),
    }
    buffer.replaying = was_replaying;
}

// -----------------------------------------------------------------------
// Input glue (`useVimInput.ts`)
// -----------------------------------------------------------------------

/// Persistent state that survives across commands (`PersistentState`).
#[derive(Clone, Debug, Default)]
pub struct PersistentState {
    pub last_change: Option<RecordedChange>,
    pub last_find: Option<(FindType, char)>,
    pub register: String,
    pub register_is_linewise: bool,
}

/// Vim input controller: owns INSERT/NORMAL mode and the NORMAL-mode
/// command parser, exactly like `useVimInput`.
#[derive(Clone, Debug)]
pub struct VimController {
    pub enabled: bool,
    pub mode: VimMode,
    command: CommandState,
    inserted_text: String,
    persistent: PersistentState,
}

impl Default for VimController {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: VimMode::Insert,
            command: CommandState::Idle,
            inserted_text: String::new(),
            persistent: PersistentState::default(),
        }
    }
}

/// What the caller should do after vim saw the key. `None` means "not
/// handled": the base editor still gets the event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VimResponse {
    /// Vim handled the key and the viewport should redraw.
    Handled,
    /// The `u` command: undo belongs to the input buffer.
    Undo,
    /// `?` in NORMAL mode opens the help menu (`onChange('?')`).
    ToggleHelp,
}

impl VimResponse {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn outcome(self) -> InteractiveOutcome {
        match self {
            Self::Handled => InteractiveOutcome::Redraw,
            Self::Undo => InteractiveOutcome::UndoInput,
            Self::ToggleHelp => InteractiveOutcome::ToggleHelp,
        }
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl VimController {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Default::default()
        }
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn command_state(&self) -> &CommandState {
        &self.command
    }

    /// `persistent.lastChange`: what the `.` command will replay.
    pub fn last_change(&self) -> Option<&RecordedChange> {
        self.persistent.last_change.as_ref()
    }

    /// The yank register, kept so the caller can render/inspect it.
    pub fn register(&self) -> &str {
        &self.persistent.register
    }

    /// The most recent `f`/`F`/`t`/`T` target, replayed by `;` and `,`.
    pub fn last_find(&self) -> Option<(FindType, char)> {
        self.persistent.last_find
    }

    pub fn set_mode(&mut self, mode: VimMode) {
        self.mode = mode;
        self.command = CommandState::Idle;
        self.inserted_text.clear();
    }

    /// `switchToInsertMode`: reset the INSERT-mode inserted-text tracker.
    pub fn enter_insert(&mut self) {
        self.mode = VimMode::Insert;
        self.inserted_text.clear();
    }

    /// `switchToNormalMode`: record the INSERT run for dot-repeat and step
    /// the caret one character left (vim behavior), unless that would land
    /// on the previous line's newline.
    pub fn enter_normal(&mut self, text: &[char], offset: usize) -> usize {
        if self.mode == VimMode::Insert && !self.inserted_text.is_empty() {
            self.persistent.last_change = Some(RecordedChange::Insert {
                text: self.inserted_text.clone(),
            });
        }
        self.mode = VimMode::Normal;
        self.command = CommandState::Idle;
        self.inserted_text.clear();
        if offset > 0
            && text
                .get(offset - 1)
                .is_some_and(|character| *character != '\n')
        {
            offset - 1
        } else {
            offset
        }
    }

    /// `handleVimInput`: returns `Some` when vim consumed the key.
    ///
    /// `input` is the flat editor buffer and `offset` its caret. When the
    /// key was handled, the caller writes `text`/`offset` back.
    pub fn handle(
        &mut self,
        event: &super::InputEvent,
        text: &mut Vec<char>,
        offset: &mut usize,
    ) -> Option<VimResponse> {
        use super::InputEvent;

        if !self.enabled {
            return None;
        }

        // Ctrl-modified keys always go to the base handler, so Ctrl-C,
        // Ctrl-D, Ctrl-R and the readline keys keep working in vim mode.
        let is_ctrl = matches!(
            event,
            InputEvent::Interrupt
                | InputEvent::Eof
                | InputEvent::Newline
                | InputEvent::ReverseSearch
        );
        if is_ctrl {
            return None;
        }

        match event {
            InputEvent::Cancel => {
                return Some(match self.mode {
                    VimMode::Insert => {
                        *offset = self.enter_normal(text, *offset);
                        VimResponse::Handled
                    }
                    VimMode::Normal => {
                        self.command = CommandState::Idle;
                        VimResponse::Handled
                    }
                });
            }
            InputEvent::Submit
            | InputEvent::Resize(..)
            | InputEvent::Tick
            | InputEvent::Paste(_)
            | InputEvent::Unhandled => return None,
            _ => {}
        }

        if self.mode == VimMode::Insert {
            // Track inserted text for dot-repeat.
            match event {
                InputEvent::Backspace | InputEvent::Delete => {
                    self.inserted_text.pop();
                }
                InputEvent::Char(character) => self.inserted_text.push(*character),
                _ => {}
            }
            return None;
        }

        // NORMAL mode: arrows in the idle state keep their base meaning
        // (cursor movement plus history fallback).
        if self.command == CommandState::Idle
            && matches!(
                event,
                InputEvent::Up | InputEvent::Down | InputEvent::Left | InputEvent::Right
            )
        {
            return None;
        }

        let expects_motion = self.command.expects_motion();
        let input = match event {
            InputEvent::Left => Some('h'),
            InputEvent::Right => Some('l'),
            InputEvent::Up => Some('k'),
            InputEvent::Down => Some('j'),
            InputEvent::Backspace if expects_motion => Some('h'),
            InputEvent::Delete
                if expects_motion && !matches!(self.command, CommandState::Count { .. }) =>
            {
                Some('x')
            }
            InputEvent::Char(character) => Some(*character),
            // Literal-character states treat Backspace/Delete as a cancel.
            InputEvent::Backspace | InputEvent::Delete
                if matches!(
                    self.command,
                    CommandState::Replace { .. }
                        | CommandState::Find { .. }
                        | CommandState::OperatorFind { .. }
                ) =>
            {
                Some('\0')
            }
            _ => None,
        };
        let Some(input) = input else {
            return None;
        };

        let was_idle = self.command == CommandState::Idle;
        let mut buffer = VimBuffer {
            text: std::mem::take(text),
            offset: *offset,
            register: self.persistent.register.clone(),
            register_is_linewise: self.persistent.register_is_linewise,
            last_find: self.persistent.last_find,
            last_change: self.persistent.last_change.clone(),
            enter_insert: false,
            replaying: false,
        };
        let outcome = transition(&mut buffer, &self.command, input);
        self.persistent.register = buffer.register.clone();
        self.persistent.register_is_linewise = buffer.register_is_linewise;
        self.persistent.last_find = buffer.last_find;
        self.persistent.last_change = buffer.last_change.clone();
        *text = buffer.text;
        *offset = buffer.offset.min(text.len());

        if buffer.enter_insert {
            self.enter_insert();
        } else if outcome.executed {
            self.command = CommandState::Idle;
        } else if let Some(next) = outcome.next {
            self.command = next;
        }

        if input == 'u' {
            return Some(VimResponse::Undo);
        }
        if input == '?' && was_idle {
            return Some(VimResponse::ToggleHelp);
        }
        Some(VimResponse::Handled)
    }
}
