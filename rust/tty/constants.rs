//! UI text constants and timeouts.

pub const EXIT_HINT_CTRL_C: &str = "Press Ctrl-C again to exit";
pub const EXIT_HINT_CTRL_D: &str = "Press Ctrl+D again to exit";
/// `useTextInput`'s double-escape notification text.
pub const ESC_AGAIN_TO_CLEAR: &str = "Esc again to clear";
/// `TranscriptModeFooter` in `REPL.tsx`.
pub const TRANSCRIPT_FOOTER: &str = "Showing detailed transcript";
/// `chat:killAgents`'s first-press confirmation hint.
pub const KILL_AGENTS_CONFIRM: &str = "Press ctrl+x ctrl+k again to stop background agents";
/// `kill-agents-none` notification.
pub const KILL_AGENTS_NONE: &str = "No background agents running";
/// `CHORD_TIMEOUT_MS` in `KeybindingProviderSetup.tsx`: a pending chord is
/// cancelled when it is not completed within this window.
pub const CHORD_TIMEOUT_MS: u64 = 1000;

/// `isVimModeEnabled()`: `getGlobalConfig().editorMode === 'vim'`, read from
/// `<config_dir>/config.json` where `/vim` persists it.
pub fn editor_mode_is_vim() -> bool {
    let Ok(paths) = crate::bootstrap::LifecyclePaths::resolve() else {
        return false;
    };
    let Ok(contents) = std::fs::read_to_string(paths.config_dir.join("config.json")) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&contents)
        .ok()
        .and_then(|value| {
            value
                .get("editorMode")
                .and_then(serde_json::Value::as_str)
                .map(|mode| mode == "vim")
        })
        .unwrap_or(false)
}
