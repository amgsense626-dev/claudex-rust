//! `voice_stream` wire protocol (`src/services/voiceStreamSTT.ts:18-496`).
//!
//! The endpoint takes a fixed query (`linear16` / 16 kHz / mono), a normalized
//! language code, repeated `keyterms` and — when the Nova 3 rollout flag is on
//! — two conversation-engine parameters. Control frames are JSON text; audio
//! is binary. The server answers with `TranscriptText`, `TranscriptEndpoint`
//! and two error shapes.
//!
//! [`TranscriptAccumulator`] is the state machine behind legacy's
//! `lastTranscriptText`: a `TranscriptText` is an interim preview, an
//! `TranscriptEndpoint` commits the pending preview as final exactly once, and
//! a close/finalize promotes whatever interim is left so no text is lost.

/// `VOICE_STREAM_PATH` (`voiceStreamSTT.ts:24`).
pub const VOICE_STREAM_PATH: &str = "/api/ws/speech_to_text/voice_stream";

/// `KEEPALIVE_MSG` (`voiceStreamSTT.ts:20`).
pub const KEEPALIVE_MSG: &str = r#"{"type":"KeepAlive"}"#;

/// `CLOSE_STREAM_MSG` (`voiceStreamSTT.ts:21`).
pub const CLOSE_STREAM_MSG: &str = r#"{"type":"CloseStream"}"#;

/// The backend accepts at most 50 keyterms, and each generated term is at most
/// 50 UTF-16 units (the project-root cap in `voiceKeyterms.ts`). Keeping the
/// same bound here means a hand-built `StreamOptions` cannot create an
/// unbounded query or send control characters into the URL.
pub const MAX_KEYTERMS: usize = 50;
pub const MAX_KEYTERM_UTF16: usize = 50;
pub const MAX_LANGUAGE_CODE_CHARS: usize = 16;
/// Ceiling for the text retained by [`TranscriptAccumulator`]. A server can
/// send many individually valid `TranscriptText` frames, so the per-frame
/// bound in `stt` is not enough to keep the accumulated take bounded.
pub const MAX_TRANSCRIPT_BYTES: usize = 1024 * 1024;

/// The editable half of the query. `nova3` mirrors the GrowthBook
/// `tengu_cobalt_frost` feature value; this CLI has no GrowthBook reader, so
/// callers decide and the default is off.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamOptions<'a> {
    pub language: &'a str,
    pub keyterms: &'a [String],
    pub nova3: bool,
}

impl StreamOptions<'_> {
    /// Validate the caller-controlled query fields. [`crate::voice::session`]
    /// uses this for its environment-derived config; the raw
    /// [`query_string`]/[`stream_url`] helpers stay byte-compatible with
    /// legacy for callers that already normalized their inputs.
    pub fn validate(&self) -> Result<(), String> {
        let language = self.language.trim();
        if language.is_empty() {
            return Err("voice language must not be empty".to_owned());
        }
        if language.encode_utf16().count() > MAX_LANGUAGE_CODE_CHARS
            || !language
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        {
            return Err(format!("invalid voice language code: {:?}", self.language));
        }
        let primary = language
            .split('-')
            .next()
            .unwrap_or(language)
            .to_ascii_lowercase();
        if !crate::voice::language::SUPPORTED_LANGUAGE_CODES.contains(&primary.as_str()) {
            return Err(format!("unsupported voice language code: {language}"));
        }
        if self.keyterms.len() > MAX_KEYTERMS {
            return Err(format!(
                "voice stream accepts at most {MAX_KEYTERMS} keyterms"
            ));
        }
        for term in self.keyterms {
            let trimmed = term.trim();
            if trimmed.is_empty() {
                return Err("voice keyterms must not be empty".to_owned());
            }
            if trimmed.encode_utf16().count() > MAX_KEYTERM_UTF16 {
                return Err(format!(
                    "voice keyterm exceeds {MAX_KEYTERM_UTF16} UTF-16 units"
                ));
            }
            if trimmed.chars().any(|ch| ch.is_control() || ch == '\0') {
                return Err("voice keyterms must not contain control characters".to_owned());
            }
        }
        Ok(())
    }
}

/// `new URLSearchParams(...).toString()` for the voice_stream endpoint.
///
/// Order is load-bearing for byte-for-byte parity with legacy: the six fixed
/// parameters first, then the Nova 3 pair, then one `keyterms` per term.
/// Encoding is the `application/x-www-form-urlencoded` serializer (space →
/// `+`, only `A-Za-z0-9*-._` left alone).
pub fn query_string(options: &StreamOptions<'_>) -> String {
    let mut parts = vec![
        "encoding=linear16".to_owned(),
        "sample_rate=16000".to_owned(),
        "channels=1".to_owned(),
        "endpointing_ms=300".to_owned(),
        "utterance_end_ms=1000".to_owned(),
        format!("language={}", encode_component(options.language)),
    ];
    if options.nova3 {
        parts.push("use_conversation_engine=true".to_owned());
        parts.push("stt_provider=deepgram-nova3".to_owned());
    }
    for term in options.keyterms {
        parts.push(format!("keyterms={}", encode_component(term)));
    }
    parts.join("&")
}

/// `${wsBaseUrl}${VOICE_STREAM_PATH}?${params}` (`voiceStreamSTT.ts:174`).
///
/// The base is concatenated verbatim, matching legacy: it does not trim a
/// trailing slash, because legacy does not either.
pub fn stream_url(base: &str, options: &StreamOptions<'_>) -> String {
    format!("{base}{VOICE_STREAM_PATH}?{}", query_string(options))
}

fn encode_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                encoded.push(char::from(byte));
            }
            b' ' => encoded.push('+'),
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                encoded.push('%');
                encoded.push(char::from(HEX[usize::from(byte >> 4)]));
                encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
            }
        }
    }
    encoded
}

/// One server message this client understands. `VoiceStreamMessage`'s default
/// arm is `break`; unknown JSON is ignored rather than surfaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerMessage {
    TranscriptText(String),
    TranscriptEndpoint,
    TranscriptError(String),
    Error(String),
}

/// Parse one text frame. `None` covers invalid JSON and unknown `type`s, both
/// of which legacy silently ignores (`voiceStreamSTT.ts:380-383, :477`).
pub fn parse_server_message(text: &str) -> Option<ServerMessage> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    match value.get("type").and_then(serde_json::Value::as_str)? {
        "TranscriptText" => Some(ServerMessage::TranscriptText(
            value
                .get("data")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned(),
        )),
        "TranscriptEndpoint" => Some(ServerMessage::TranscriptEndpoint),
        "TranscriptError" => {
            let description = value
                .get("description")
                .and_then(serde_json::Value::as_str)
                .or_else(|| value.get("error_code").and_then(serde_json::Value::as_str))
                .unwrap_or("unknown transcription error");
            Some(ServerMessage::TranscriptError(description.to_owned()))
        }
        "error" => {
            // Legacy falls back to `jsonStringify(msg)` when `message` is
            // absent; the raw frame is the closest stable equivalent.
            let message = value
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| text.to_owned());
            Some(ServerMessage::Error(message))
        }
        _ => None,
    }
}

/// One accumulator decision, shaped like the `onTranscript` callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscriptEvent {
    Interim(String),
    Final(String),
}

/// Legacy's `lastTranscriptText` plus the finals `useVoice` accumulates.
///
/// Invariants mirror `voiceStreamSTT.ts:350-470`:
/// * an empty `TranscriptText` never changes state;
/// * non-Nova 3, non-cumulative text auto-finalizes the previous segment;
/// * `TranscriptEndpoint` commits the pending interim once and clears it;
/// * closing promotes a leftover interim so no text is lost.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TranscriptAccumulator {
    pending_interim: String,
    finals: String,
    nova3: bool,
    truncated: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl TranscriptAccumulator {
    /// `nova3` is intentionally never `true` in production: legacy reads it from
    /// GrowthBook's `tengu_cobalt_frost`, which this CLI cannot read, so every
    /// production caller passes `false` (SCOPE_FROZEN 4.1). The parameter stays
    /// because the accumulator's interim-vs-cumulative behaviour depends on it.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(nova3: bool) -> Self {
        Self {
            pending_interim: String::new(),
            finals: String::new(),
            nova3,
            truncated: false,
        }
    }

    pub fn pending_interim(&self) -> Option<&str> {
        (!self.pending_interim.is_empty()).then_some(self.pending_interim.as_str())
    }

    /// Whether a previous operation had to discard text. Draining this flag
    /// lets the socket layer surface one explicit truncation error.
    pub fn take_truncated(&mut self) -> bool {
        std::mem::take(&mut self.truncated)
    }

    /// Feed one `TranscriptText`. Returns the auto-finalized previous segment
    /// (when the server moved to a new one) followed by the new interim.
    pub fn push_text(&mut self, text: &str) -> Vec<TranscriptEvent> {
        if text.is_empty() {
            return Vec::new();
        }
        let mut events = Vec::new();
        if !self.nova3 && !self.pending_interim.is_empty() {
            let previous = self.pending_interim.trim_start();
            let next = text.trim_start();
            if !previous.is_empty()
                && !next.is_empty()
                && !next.starts_with(previous)
                && !previous.starts_with(next)
            {
                let previous = std::mem::take(&mut self.pending_interim);
                if let Some(final_text) = self.commit(&previous) {
                    events.push(TranscriptEvent::Final(final_text));
                }
            }
        }
        let interim = self.bound_pending(text);
        if !interim.is_empty() {
            self.pending_interim = interim.clone();
            events.push(TranscriptEvent::Interim(interim));
        }
        events
    }

    /// `TranscriptEndpoint`: commit the last `TranscriptText` once.
    pub fn endpoint(&mut self) -> Option<TranscriptEvent> {
        self.take_interim_as_final()
    }

    /// Promote an unreported interim on close/finalize.
    pub fn promote_pending(&mut self) -> Option<TranscriptEvent> {
        self.take_interim_as_final()
    }

    /// The accumulated final transcript, drained (`accumulatedRef.current`).
    /// Finals are trimmed and space-joined exactly like `useVoice.ts:410-415`.
    pub fn take_pending(&mut self) -> String {
        let text = self.finals.trim().to_owned();
        self.finals.clear();
        text
    }

    fn take_interim_as_final(&mut self) -> Option<TranscriptEvent> {
        let text = std::mem::take(&mut self.pending_interim);
        if text.is_empty() {
            return None;
        }
        self.commit(&text).map(TranscriptEvent::Final)
    }

    fn pending_room(&self) -> usize {
        let separator = usize::from(!self.finals.is_empty());
        MAX_TRANSCRIPT_BYTES.saturating_sub(self.finals.len() + separator)
    }

    fn bound_pending(&mut self, text: &str) -> String {
        truncate_utf8(text, self.pending_room(), &mut self.truncated).to_owned()
    }

    fn commit(&mut self, text: &str) -> Option<String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let separator = usize::from(!self.finals.is_empty());
        let room = MAX_TRANSCRIPT_BYTES.saturating_sub(self.finals.len() + separator);
        let bounded = truncate_utf8(trimmed, room, &mut self.truncated);
        if bounded.is_empty() {
            return None;
        }
        if separator != 0 {
            self.finals.push(' ');
        }
        self.finals.push_str(bounded);
        Some(bounded.to_owned())
    }
}

fn truncate_utf8<'a>(text: &'a str, limit: usize, truncated: &mut bool) -> &'a str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    *truncated = true;
    &text[..end]
}
