use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::{InputEvent, MultiLineInput, display_multiline_text};

pub(super) const HINT: &str = "Multiline · Enter inserts a line · Esc to finish";

pub(super) fn hint(width: usize) -> &'static str {
    [
        HINT,
        "Multiline · Esc to finish",
        "Multiline · Esc",
        "Esc: finish",
        "Esc",
    ]
    .into_iter()
    .find(|hint| ratatui::text::Span::raw(*hint).width() <= width)
    .unwrap_or("M")
}

pub(super) fn shortcut_label(bindings: &[super::keybindings::Binding]) -> String {
    use super::keybindings::{
        ResolveResult, chord_to_display_string, current_platform, resolve_key,
    };
    let action = "chat:toggleMultiline";
    bindings.iter().rev().find_map(|binding| {
        let [stroke] = binding.chord.as_slice() else { return None };
        if binding.action.as_deref() != Some(action)
            || !matches!(binding.context.as_deref(), Some("Chat" | "Global"))
            || !matches!(resolve_key(stroke, &["Chat", "Global"], bindings), ResolveResult::Match(found) if found == action)
        {
            return None;
        }
        let key = chord_to_display_string(&binding.chord, current_platform());
        Some(format!("{key} for multiline drafts"))
    }).unwrap_or_default()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DraftMode {
    active: bool,
    after_enter: bool,
}

impl DraftMode {
    pub(super) fn active(&self) -> bool {
        self.active
    }

    pub(super) fn map_key(&self, key: &KeyEvent, mapped: InputEvent) -> InputEvent {
        if key.kind == KeyEventKind::Release
            || (mapped == InputEvent::ToggleMultiline && key.kind != KeyEventKind::Press)
        {
            return InputEvent::Unhandled;
        }
        if !self.active || mapped == InputEvent::ToggleMultiline {
            return mapped;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) => InputEvent::Cancel,
            (KeyCode::Enter, KeyModifiers::CONTROL)
            | (KeyCode::Char('j'), KeyModifiers::CONTROL) => InputEvent::DraftLineFeed,
            (KeyCode::Enter, KeyModifiers::NONE) => InputEvent::Submit,
            (KeyCode::Char(ch), mods)
                if !ch.is_control()
                    && (mods == KeyModifiers::NONE || mods == KeyModifiers::SHIFT) =>
            {
                InputEvent::Char(ch)
            }
            (KeyCode::Tab, KeyModifiers::NONE) => InputEvent::Tab,
            (KeyCode::BackTab, KeyModifiers::SHIFT | KeyModifiers::NONE)
            | (KeyCode::Tab, KeyModifiers::SHIFT) => InputEvent::BackTab,
            _ => mapped,
        }
    }

    pub(super) fn handle(&mut self, event: &InputEvent, input: &mut MultiLineInput) -> bool {
        if *event == InputEvent::ToggleMultiline {
            self.active = !self.active;
            self.after_enter = false;
            return true;
        }
        if !self.active {
            return false;
        }
        match event {
            InputEvent::Tick
            | InputEvent::Resize(..)
            | InputEvent::Redraw
            | InputEvent::CopySelection => return false,
            InputEvent::Unhandled => return true,
            InputEvent::Cancel => self.active = false,
            InputEvent::Interrupt | InputEvent::Eof => {
                self.active = false;
                self.after_enter = false;
                return false;
            }
            InputEvent::Submit => {
                input.newline();
                self.after_enter = true;
                return true;
            }
            InputEvent::DraftLineFeed if self.after_enter => {}
            InputEvent::Newline | InputEvent::DraftLineFeed => input.newline(),
            InputEvent::Char(ch) if !ch.is_control() => input.insert_char(*ch),
            InputEvent::Paste(text) => input.insert_str(&display_multiline_text(text)),
            InputEvent::Tab => input.insert_str("    "),
            InputEvent::BackTab => {
                let indent = input.rows[input.row]
                    .iter()
                    .take(4)
                    .take_while(|&&c| c == ' ')
                    .count();
                input.rows[input.row].drain(..indent);
                input.column = input.column.saturating_sub(indent);
                input.vertical_goal = None;
            }
            InputEvent::WordLeft => {
                input.word_left();
            }
            InputEvent::WordRight => {
                input.word_right();
            }
            InputEvent::Backspace | InputEvent::BackspaceToken => {
                input.backspace();
            }
            InputEvent::Delete => {
                input.delete();
            }
            InputEvent::Left => {
                input.move_left();
            }
            InputEvent::Right => {
                input.move_right();
            }
            InputEvent::Up => {
                input.move_up();
            }
            InputEvent::Down => {
                input.move_down();
            }
            InputEvent::Home => input.home(),
            InputEvent::End | InputEvent::CtrlE => input.end(),
            _ => {}
        }
        self.after_enter = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tty::{
        HistoryStore, InteractiveOutcome, InteractiveState, Screen, keybindings, map_key,
        refresh_suggestions, ui, vim,
    };
    use std::time::Instant;

    fn editor() -> InteractiveState {
        InteractiveState::with_history(HistoryStore::in_memory("multiline", None), (80, 16))
    }

    fn press(state: &mut InteractiveState, code: KeyCode) -> InteractiveOutcome {
        let event = state.map_key(&KeyEvent::new(code, KeyModifiers::NONE));
        state.apply(event, Instant::now())
    }

    #[test]
    fn draft_mode_respects_remap_unbind_and_the_focused_editor() {
        let mut state = editor();
        let binding = |key, action: Option<&str>| keybindings::Binding {
            context: Some("Chat".to_owned()),
            chord: keybindings::parse_chord(key),
            action: action.map(str::to_owned),
        };
        state.user_bindings = vec![
            binding("f6", None),
            binding("f8", Some("chat:toggleMultiline")),
        ];
        press(&mut state, KeyCode::F(6));
        assert!(!state.multiline.active());
        state.set_screen(Screen::Transcript);
        press(&mut state, KeyCode::F(8));
        assert!(!state.multiline.active());
        state.set_screen(Screen::Prompt);
        state.vim = vim::VimController::new(true);
        state.vim.set_mode(vim::VimMode::Normal);
        press(&mut state, KeyCode::F(8));
        assert!(!state.multiline.active());
        state.vim.set_mode(vim::VimMode::Insert);
        press(&mut state, KeyCode::F(8));
        assert!(state.multiline.active());
        for width in [3, 12, 19, 80] {
            state.resize(width, 12);
            let rendered = ui::render(&state, width, Instant::now());
            assert!(
                ui::plain_rows(&rendered.buffer)
                    .iter()
                    .any(|row| row.contains("Esc")),
                "width {width}"
            );
        }
        press(&mut state, KeyCode::Esc);
        assert!(!state.multiline.active());
        assert_eq!(state.vim.mode, vim::VimMode::Insert);
    }

    #[test]
    fn both_help_views_advertise_only_effective_multiline_bindings() {
        let mut state = editor();
        state.resize(120, 40);
        let binding = |key, action: Option<&str>| keybindings::Binding {
            context: Some("Chat".into()),
            chord: keybindings::parse_chord(key),
            action: action.map(str::to_owned),
        };
        let dialog = crate::tty::HelpDialogState::new(Vec::new(), Vec::new());
        let help_views = |state: &InteractiveState| {
            [
                ui::help_menu_lines(state, 0)
                    .iter()
                    .map(|row| row.to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
                ui::plain_rows(
                    &dialog
                        .render(120, "Esc", &state.theme, &state.bindings)
                        .buffer,
                )
                .join("\n"),
            ]
        };
        for view in help_views(&state) {
            assert!(view.contains("F6 for multiline drafts"), "{view}");
        }
        state.bindings.extend([
            binding("f6", None),
            binding("f8", Some("chat:toggleMultiline")),
        ]);
        for view in help_views(&state) {
            assert!(view.contains("F8 for multiline drafts"), "{view}");
            assert!(!view.contains("F6 for multiline drafts"), "{view}");
        }
        state.bindings.push(binding("f8", Some("chat:stash")));
        for view in help_views(&state) {
            assert!(!view.contains("for multiline drafts"), "{view}");
        }
    }

    #[test]
    fn draft_mode_keeps_content_literal_and_normal_submission_unchanged() {
        let mut state = editor();
        let now = Instant::now();
        press(&mut state, KeyCode::F(6));
        state.apply(InputEvent::Paste("/example".into()), now);
        refresh_suggestions(
            &mut state,
            &|_| panic!("draft triggered slash lookup"),
            |_| panic!("draft triggered file lookup"),
        )
        .unwrap();
        assert_eq!(
            press(&mut state, KeyCode::Enter),
            InteractiveOutcome::Redraw
        );
        state.apply(InputEvent::Paste("甲\r\n\r\n\t**乙**".into()), now);
        press(&mut state, KeyCode::Char('?'));
        let expected = "/example\n甲\n\n    **乙**?";
        assert_eq!(state.input.text(), expected);
        assert!(state.history.entries().is_empty());
        assert!(state.pasted_contents.is_empty());
        assert!(!state.help_open);
        press(&mut state, KeyCode::F(6));
        assert_eq!(
            press(&mut state, KeyCode::Enter),
            InteractiveOutcome::Submit(expected.to_owned())
        );
        for text in ["one", "two"] {
            state.apply(InputEvent::Paste(text.into()), now);
            assert_eq!(
                press(&mut state, KeyCode::Enter),
                InteractiveOutcome::Submit(text.to_owned())
            );
        }
        assert_eq!(state.history.entries().len(), 3);
    }

    #[test]
    fn draft_shortcuts_keep_the_cursor_on_content_and_leave_the_mode_intact() {
        let mut state = editor();
        press(&mut state, KeyCode::F(6));
        state.apply(
            InputEvent::Paste("one\n    two three".into()),
            Instant::now(),
        );
        let key = KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL);
        state.apply(state.map_key(&key), Instant::now());
        assert_eq!(state.input.cursor(), (1, 8));
        let backtab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
        state.apply(state.map_key(&backtab), Instant::now());
        assert_eq!(state.input.cursor(), (1, 4));
        assert_eq!(state.input.text(), "one\ntwo three");
        assert!(
            ui::plain_rows(&ui::render(&state, 80, Instant::now()).buffer)
                .iter()
                .any(|line| line.contains("Ln 2/2"))
        );
        assert_eq!(
            state.apply(InputEvent::CopySelection, Instant::now()),
            InteractiveOutcome::CopySelection
        );
        assert!(state.multiline.active());
        press(&mut state, KeyCode::Esc);
        assert_eq!(state.map_key(&backtab), InputEvent::CycleMode);
    }

    #[test]
    fn bulk_paste_preserves_suffix_and_caret_for_empty_and_unicode_lines() {
        for pasted in ["", "\r", "甲", "e\u{301}\r\n\n乙", "\n", "\n\n", "a\rb\n"] {
            let mut input = MultiLineInput::from_text("甲乙\nlast");
            input.set_offset(1);
            input.insert_str(pasted);
            let block = pasted.replace('\r', "");
            assert_eq!(input.text(), format!("甲{block}乙\nlast"));
            assert_eq!(input.offset(), 1 + block.chars().count());
        }
    }

    #[test]
    fn windows_paste_records_make_one_draft_without_timing_or_clipboard_access() {
        let mut mode = DraftMode::default();
        let mut input = MultiLineInput::new();
        let send = |mode: &mut DraftMode, input: &mut MultiLineInput, code, mods, kind| {
            let key = KeyEvent::new_with_kind(code, mods, kind);
            mode.handle(&mode.map_key(&key, map_key(&key)), input)
        };
        let plain = KeyModifiers::NONE;
        let press = KeyEventKind::Press;
        assert!(send(&mut mode, &mut input, KeyCode::F(6), plain, press));
        send(
            &mut mode,
            &mut input,
            KeyCode::F(6),
            plain,
            KeyEventKind::Repeat,
        );
        for (code, mods) in [
            (KeyCode::Char('?'), plain),
            (KeyCode::Enter, plain),
            (KeyCode::Enter, KeyModifiers::CONTROL),
            (KeyCode::Enter, plain),
            (KeyCode::Enter, KeyModifiers::CONTROL),
            (KeyCode::Tab, plain),
            (KeyCode::Char('甲'), plain),
            (KeyCode::Enter, KeyModifiers::CONTROL),
            (KeyCode::Char('乙'), plain),
        ] {
            assert!(send(&mut mode, &mut input, code, mods, press));
            assert!(send(
                &mut mode,
                &mut input,
                code,
                mods,
                KeyEventKind::Release
            ));
        }
        assert_eq!(input.text(), "?\n\n    甲\n乙");
        assert!(mode.active());
        assert!(send(&mut mode, &mut input, KeyCode::Esc, plain, press));
        assert!(!mode.active());
        assert!(!send(&mut mode, &mut input, KeyCode::Enter, plain, press));
    }
}
