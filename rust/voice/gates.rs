//! Gates and endpoint resolution for `/voice`.
//!
//! * `voice_allowed()` reads `CODENESS_VOICE_ALLOWED`, the same presence-and-on
//!   rule `SlashGates::resolve` applies (`src/voice/voiceModeEnabled.ts:20-27`
//!   is the legacy build feature/kill switch this stands in for).
//! * `stream_base_url()` prefers `VOICE_STREAM_BASE_URL`, then
//!   `ANTHROPIC_BASE_URL`, then `api.anthropic.com`, and rewrites the scheme
//!   the way `voiceStreamSTT.ts:120-130` does (`http://` → `ws://`,
//!   `https://` → `wss://`).
//! * `access_token()` is the legacy `getClaudeAIOAuthTokens()?.accessToken`
//!   reduction: the caller's already-resolved bearer, then the persisted
//!   credential record through [`crate::auth::stored_access_token`].

use std::path::Path;

use anyhow::{Result, bail};

/// The login hint `voice.ts:25` returns for an OAuth-less session.
pub const LOGIN_HINT: &str =
    "Voice mode requires a Claude.ai account. Please run /login to sign in.";

/// `getOauthConfig().BASE_API_URL` fallback.
pub const DEFAULT_STREAM_BASE_URL: &str = "https://api.anthropic.com";

/// `CODENESS_VOICE_ALLOWED` with the presence-and-on rule used by
/// [`crate::commands::SlashGates`]: empty, `0`, `false`, `no` and `off` close
/// the surface; anything else opens it.
pub fn voice_allowed() -> bool {
    voice_allowed_value(std::env::var("CODENESS_VOICE_ALLOWED").ok().as_deref())
}

/// Whether the push-to-talk key may start a recording, which is legacy's
/// `useVoiceEnabled()` (`src/hooks/useVoiceEnabled.ts:24`):
///
/// ```text
/// userIntent && authed && isVoiceGrowthBookEnabled()
/// ```
///
/// The three terms map onto this port as:
///
/// * `userIntent` — the persisted `voiceEnabled` setting `/voice` writes
///   (`commands.rs:16027`/`:16073`). Before this gate the setting was **written
///   but never read**, so the key stayed live forever once the build switch was
///   on: a user who ran `/voice` to turn dictation *off* still got a microphone
///   that opened on the chord. That was a user-visible divergence, not a
///   cosmetic one.
/// * `authed` — `hasVoiceAuth()`, i.e. a usable claude.ai bearer. Reuses
///   [`access_token`], the same reduction `/voice`'s enable preflight uses, so
///   the key and the command cannot disagree about whether a session is
///   authenticated.
/// * `isVoiceGrowthBookEnabled()` — [`voice_allowed`], which stands in for the
///   build feature/kill switch (this crate has no GrowthBook client; the
///   documented default is what the port reads).
///
/// `None` for `config_home` means the caller has no config home to read the
/// persisted credential from, so only an in-memory token can satisfy `authed`.
pub fn push_to_talk_allowed(
    user_intent: bool,
    resolved_token: Option<&str>,
    config_home: Option<&Path>,
) -> bool {
    voice_allowed()
        && user_intent
        && match config_home {
            Some(home) => access_token(resolved_token, home).is_some(),
            None => resolved_token
                .map(str::trim)
                .is_some_and(|token| !token.is_empty()),
        }
}

/// The process-wide mirror of the persisted `voiceEnabled` setting.
///
/// `tty` must answer "is dictation on?" on every key event, but it deliberately
/// reads no settings (`tty.rs:191`: "The host owns provider/settings mutation").
/// `/voice` is a `slash::Action::Message` produced in `slash.rs`, so the host's
/// `handle_action` never sees the new setting value. This slot is the bridge,
/// and it is the same shape `api::set_process_session_id` uses for the same
/// reason: a process-scoped fact one layer learns and another must consult.
///
/// Seeded by the host at startup from the persisted setting and rewritten by
/// [`crate::commands::voice_text`] on every successful toggle, so the two can
/// never disagree after the first frame.
static VOICE_USER_INTENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Record the persisted `voiceEnabled` value. Called by the host at startup and
/// by `/voice` after its write succeeds — never before, so a refused toggle
/// leaves the mirror honest.
pub fn set_process_voice_user_intent(enabled: bool) {
    VOICE_USER_INTENT.store(enabled, std::sync::atomic::Ordering::SeqCst);
}

/// The mirrored value. [`push_to_talk_allowed`]'s callers in `tty` read this
/// rather than a settings file.
pub fn process_voice_user_intent() -> bool {
    VOICE_USER_INTENT.load(std::sync::atomic::Ordering::SeqCst)
}

pub(crate) fn voice_allowed_value(value: Option<&str>) -> bool {
    let Some(value) = value else {
        return false;
    };
    let value = value.trim();
    !value.is_empty()
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
}

/// `VOICE_STREAM_BASE_URL || getOauthConfig().BASE_API_URL` with the
/// `http→ws` / `https→wss` substitution. Validated so `/voice`'s preflight
/// cannot claim voice works against an unusable base.
pub fn stream_base_url() -> Result<String> {
    stream_base_url_from(|name| std::env::var(name).ok())
}

pub(crate) fn stream_base_url_from(lookup: impl Fn(&str) -> Option<String>) -> Result<String> {
    let raw = lookup("VOICE_STREAM_BASE_URL")
        .filter(|value| !value.is_empty())
        .or_else(|| lookup("ANTHROPIC_BASE_URL").filter(|value| !value.is_empty()))
        .unwrap_or_else(|| DEFAULT_STREAM_BASE_URL.to_owned());
    to_websocket_url(&raw)
}

fn to_websocket_url(raw: &str) -> Result<String> {
    let url = match raw.strip_prefix("https://") {
        Some(rest) => format!("wss://{rest}"),
        None => match raw.strip_prefix("http://") {
            Some(rest) => format!("ws://{rest}"),
            None => raw.to_owned(),
        },
    };
    let uri: tungstenite::http::Uri = match url.parse() {
        Ok(uri) => uri,
        Err(_) => bail!("VOICE_STREAM_BASE_URL is not a valid URL: {raw}"),
    };
    if !matches!(uri.scheme_str(), Some("ws" | "wss")) || uri.host().is_none() {
        bail!("VOICE_STREAM_BASE_URL must be an http(s) or ws(s) URL with a host: {raw}");
    }
    Ok(url)
}

/// The bearer voice_stream authenticates with.
///
/// `resolved` is `SlashState`'s already-resolved claude.ai token (environment
/// token or persisted record, expiry-checked by the caller's resolver). The
/// fallback is the same `oauth.json` reader the bridge uses, so a caller
/// without a `SlashState` can still preflight. An expired stored token is
/// returned as-is, matching legacy's `getClaudeAIOAuthTokens()`; the WebSocket
/// upgrade is where a stale token surfaces as 401.
pub fn access_token(resolved: Option<&str>, config_home: &Path) -> Option<String> {
    resolved
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .or_else(|| crate::auth::stored_access_token(config_home))
}
