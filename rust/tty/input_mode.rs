//! Prompt input mode detection and bash sigil handling.

/// Prompt input mode, derived from the leading character. Mirrors
/// `getModeFromInput` in legacy `components/PromptInput/inputModes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputMode {
    Prompt,
    Bash,
}

pub fn input_mode(text: &str) -> InputMode {
    if text.starts_with('!') {
        InputMode::Bash
    } else {
        InputMode::Prompt
    }
}

/// Strip the bash-mode sigil. Mirrors `getValueFromInput`.
pub fn input_value(text: &str) -> &str {
    match input_mode(text) {
        InputMode::Bash => text.strip_prefix('!').unwrap_or(text),
        InputMode::Prompt => text,
    }
}

pub fn trailing_backslashes(text: &str) -> usize {
    text.bytes().rev().take_while(|byte| *byte == b'\\').count()
}
