//! AWS `application/vnd.amazon.eventstream` framing — the transport Bedrock
//! actually puts on the wire for a streaming `Converse`/`InvokeModelWithResponse
//! Stream` call.
//!
//! This is **not** a port of legacy code. Legacy reaches Bedrock through the
//! `@anthropic-ai/bedrock-sdk` client (`src/services/api/client.ts:170-206`),
//! which depends on `@aws-sdk/client-bedrock-runtime` (`package.json:64`), and
//! the Smithy event-stream decoder inside that SDK. There is no frame parser
//! anywhere in `src/services/api/` — a repo-wide search for `event-stream`
//! framing hits only `text/event-stream` (`src/cli/transports/SSETransport.ts:257`,
//! `src/services/mcp/client.ts:467`, `src/services/api/dumpPrompts.ts:180`),
//! which is a different thing entirely. So the spec here is the wire format the
//! SDK implements, restated from its published structure, and the tests are
//! byte-level round-trips against hand-encoded frames rather than against a
//! legacy run: there is nothing to run legacy against, because legacy has no
//! Rust-visible equivalent of this layer.
//!
//! Frame layout (big-endian throughout):
//!
//! ```text
//! [0..4]   total byte length of this frame, including this field
//! [4..8]   headers-bytes length, excluding the 12-byte preamble
//! [8..12]  prelude CRC32 over bytes [0..8] — the two lengths only, never itself
//! [12..]   headers: for each header, name-length u8, name, type u8, value
//! [..]     payload bytes
//! [len-4:] message CRC32 over every preceding byte of the frame
//! ```
//!
//! The checksum is **CRC-32 (IEEE 802.3, reflected polynomial `0xEDB88320`)**,
//! not CRC-32C: `@smithy/eventstream-codec`'s `splitMessage` checksums through
//! `@aws-crypto/crc32`, whose lookup table is the IEEE one
//! (`node_modules/@aws-crypto/crc32/build/main/index.js:39-40`).
//!
//! Header `:message-type` is what the AWS deserializer dispatches on first
//! (`@smithy/eventstream-serde-universal`'s `getUnmarshalledStream.js:17-45`):
//! `event` → the `:event-type` member, `exception` → the `:exception-type`
//! member, `error` → an unmodeled error carrying `:error-code`. For
//! `InvokeModelWithResponseStream` the happy-path member is **`chunk`**
//! (`PayloadPart`), not `response`.
//!
//! Header type codes: 0/1 are booleans, 2–5 are signed integers of increasing
//! width, 6/7 are length-prefixed bytes/text, 8 is a millisecond timestamp,
//! and 9 is a 16-byte UUID.
//!
//! Only the pieces the transport needs are typed: `:event-type`, `:content-type`,
//! `exception` and the payload. Everything else is preserved verbatim so a future
//! caller can correlate it, because dropping an unknown header is how a decoder
//! silently lies about what the server sent.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// The content type Bedrock uses for its event-stream responses. Checked by the
/// transport before it hands bytes to [`EventStreamDecoder`], because AWS also
/// answers a non-streaming request with plain JSON on the same endpoint.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const EVENT_STREAM_CONTENT_TYPE: &str = "application/vnd.amazon.eventstream";

/// Smithy event-stream header type codes.
mod header_type {
    pub const BOOL_TRUE: u8 = 0;
    pub const BOOL_FALSE: u8 = 1;
    pub const BYTE: u8 = 2;
    pub const SHORT: u8 = 3;
    pub const INT: u8 = 4;
    pub const LONG: u8 = 5;
    pub const BYTE_BUF: u8 = 6;
    pub const STRING: u8 = 7;
    pub const TIMESTAMP: u8 = 8;
    pub const UUID: u8 = 9;
}

/// One decoded frame header.
#[derive(Clone, Debug, PartialEq)]
pub enum EventHeader {
    Bool(bool),
    Int(i32),
    Long(i64),
    Bytes(Vec<u8>),
    /// UTF-8 where the sender meant text; raw lossy text otherwise.
    String(String),
    /// Milliseconds since the unix epoch.
    Timestamp(i64),
    Uuid([u8; 16]),
}

/// One complete event-stream frame.
#[derive(Clone, Debug, PartialEq)]
pub struct EventStreamFrame {
    /// The decoded `:event-type`. For `InvokeModelWithResponseStream` the
    /// happy-path value is **`chunk`** (`PayloadPart` in
    /// `@aws-sdk/client-bedrock-runtime`'s `ResponseStream` union); older
    /// encodings spell the same member `response`, so both are accepted
    /// downstream.
    pub event_type: Option<String>,
    /// The decoded `:message-type`: `event`, `exception` or `error`. This is the
    /// SDK's first-level discriminant (`getUnmarshalledStream.js:17`), and it is
    /// what distinguishes a modeled exception from model output when
    /// `:event-type` happens to be present too.
    pub message_type: Option<String>,
    pub content_type: Option<String>,
    /// True when this frame is an error, not model output: `:message-type:
    /// exception`, an `:exception-type` header, or the legacy `exception: true`
    /// boolean. Its payload is JSON with `message` (and usually `errorCode`).
    pub exception: bool,
    pub headers: Vec<(String, EventHeader)>,
    pub payload: Vec<u8>,
}

impl EventStreamFrame {
    pub fn header(&self, name: &str) -> Option<&EventHeader> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    /// Payload as UTF-8 text. An error frame's payload is JSON, and a `chunk`
    /// frame's payload is the Anthropic SSE-shaped JSON body, so both are text
    /// in practice.
    pub fn payload_text(&self) -> Result<&str> {
        std::str::from_utf8(&self.payload).context("event-stream payload is not UTF-8")
    }
}

/// Streaming frame decoder: frames are boundaries in the byte stream, not
/// network reads, so `push` returns zero or more complete frames and keeps the
/// remainder until it has the next one.
///
/// `max_frame_bytes` bounds buffered input the same way the SSE decoder bounds a
/// frame: a length field is attacker- or bug-controlled, and honouring it
/// unconditionally is an out-of-memory abort instead of an error.
pub struct EventStreamDecoder {
    pending: Vec<u8>,
    max_frame_bytes: usize,
    /// Set once a frame fails validation. Every later call returns the same
    /// error: a desynchronized byte stream cannot be re-aligned by guessing, so
    /// the transport must stop rather than emit a partial transcript.
    failed: Option<String>,
}

impl Default for EventStreamDecoder {
    fn default() -> Self {
        Self::new()
    }
}

/// The preamble includes the length fields and the prelude CRC.
const PREAMBLE_BYTES: usize = 12;
/// The prelude CRC covers the two length fields only — bytes `[0..8]` — and not
/// itself. This is the value at offset 8, so it must be validated against the
/// 8-byte window, not the 12-byte prelude.
const PRELUDE_CHECKED_BYTES: usize = 8;
/// A frame's own total-length field must cover its preamble, its headers, its
/// payload and its 4-byte message CRC, so `total >= PRE + header_len + 4`.
const MIN_TRAILER_BYTES: usize = 4;
/// 16 MiB is far above any Bedrock chunk (they are per-event, typically
/// hundreds of bytes) and far below an allocation that would take the process
/// down, so a bogus length field surfaces as this error instead.
pub const MAX_EVENT_STREAM_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl EventStreamDecoder {
    pub fn new() -> Self {
        Self {
            pending: Vec::new(),
            max_frame_bytes: MAX_EVENT_STREAM_FRAME_BYTES,
            failed: None,
        }
    }

    /// Lower the frame ceiling (tests, or a caller that knows its model's
    /// maximum event size).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn with_max_frame_bytes(mut self, max_frame_bytes: usize) -> Self {
        self.max_frame_bytes = max_frame_bytes.max(PREAMBLE_BYTES + MIN_TRAILER_BYTES);
        self
    }

    /// True when the stream ended on an exact frame boundary with nothing
    /// half-decoded left over. A false here means the connection closed
    /// mid-frame, which the transport must not report as a completed answer —
    /// the same rule the SSE decoder (`SseDecoder::is_clean`, `rust/api.rs`)
    /// enforces for SSE.
    pub fn is_clean(&self) -> bool {
        self.pending.is_empty() && self.failed.is_none()
    }

    /// Whether the decoder has poisoned itself (see `failed`).
    pub fn failed(&self) -> bool {
        self.failed.is_some()
    }

    /// Feed bytes; get back every frame they complete.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<EventStreamFrame>> {
        if let Some(reason) = &self.failed {
            bail!("event-stream decode failed: {reason}");
        }
        self.push_frames(bytes).map_err(|error| {
            let reason = format!("{error:#}");
            self.failed = Some(reason.clone());
            anyhow::anyhow!("event-stream decode failed: {reason}")
        })
    }

    fn push_frames(&mut self, mut bytes: &[u8]) -> Result<Vec<EventStreamFrame>> {
        let mut frames = Vec::new();
        while !bytes.is_empty() {
            let needed = PREAMBLE_BYTES.saturating_sub(self.pending.len());
            let (prefix, rest) = bytes.split_at(needed.min(bytes.len()));
            self.pending.extend_from_slice(prefix);
            if self.pending.len() < PREAMBLE_BYTES {
                break;
            }
            let total = frame_length(&self.pending, self.max_frame_bytes)?;
            let needed = total - self.pending.len();
            let (body, rest) = rest.split_at(needed.min(rest.len()));
            self.pending.extend_from_slice(body);
            if self.pending.len() < total {
                break;
            }
            let body_end = total - MIN_TRAILER_BYTES;
            let message_crc = read_u32(&self.pending, body_end)?;
            let computed = crc32(&self.pending[..body_end]);
            if message_crc != computed {
                bail!(
                    "message CRC mismatch (frame claims {message_crc:#010x}, computed {computed:#010x})"
                );
            }
            frames.push(decode_frame(&self.pending).context("cannot parse event-stream frame")?);
            self.pending.clear();
            bytes = rest;
        }
        Ok(frames)
    }
}

fn frame_length(prelude: &[u8], limit: usize) -> Result<usize> {
    let total = read_u32(prelude, 0)? as usize;
    let header_len = read_u32(prelude, 4)? as usize;
    if total
        .checked_sub(PREAMBLE_BYTES + MIN_TRAILER_BYTES)
        .is_none_or(|room| header_len > room)
    {
        bail!("frame length {total} does not cover its own headers ({header_len} bytes)");
    }
    if total > limit {
        bail!("event-stream frame of {total} bytes exceeds the {limit} limit");
    }
    let prelude_crc = read_u32(prelude, 8)?;
    let computed = crc32(&prelude[..PRELUDE_CHECKED_BYTES]);
    if prelude_crc != computed {
        bail!("prelude CRC mismatch (frame claims {prelude_crc:#010x}, computed {computed:#010x})");
    }
    Ok(total)
}

/// Decode one complete, CRC-validated frame.
fn decode_frame(bytes: &[u8]) -> Result<EventStreamFrame> {
    let total = read_u32(bytes, 0)? as usize;
    let header_len = read_u32(bytes, 4)? as usize;
    if bytes.len() < total {
        bail!(
            "event-stream frame truncated: {total} bytes claimed, {} present",
            bytes.len()
        );
    }
    let headers_end = PREAMBLE_BYTES + header_len;
    let payload_end = total
        .checked_sub(MIN_TRAILER_BYTES)
        .context("event-stream frame shorter than its CRC")?;
    if headers_end > payload_end {
        bail!(
            "event-stream header length {header_len} runs past the payload start at {payload_end}"
        );
    }
    let mut block = &bytes[PREAMBLE_BYTES..headers_end];
    let mut headers = Vec::new();
    while let Some((&name_len, rest)) = block.split_first() {
        let (name, rest) = rest
            .split_at_checked(usize::from(name_len))
            .context("event-stream header name runs past the header block")?;
        let name = String::from_utf8_lossy(name).into_owned();
        let (&kind, rest) = rest
            .split_first()
            .with_context(|| format!("event-stream header {name:?} has no type byte"))?;
        let (value, consumed) = read_header_value(kind, rest)
            .with_context(|| format!("event-stream header {name:?} value is malformed"))?;
        block = &rest[consumed..];
        headers.push((name, value));
    }
    let event_type = match headers.iter().find(|(name, _)| name == ":event-type") {
        Some((_, EventHeader::String(value))) => Some(value.clone()),
        // An exception frame carries its name in the `:exception-type` header
        // instead; the SDK treats both as the event discriminant.
        None => match headers.iter().find(|(name, _)| name == ":exception-type") {
            Some((_, EventHeader::String(value))) => Some(value.clone()),
            _ => None,
        },
        Some((_, other)) => bail!(
            "event-stream :event-type header is {:?}, not a string",
            other
        ),
    };
    let content_type = match headers.iter().find(|(name, _)| name == ":content-type") {
        Some((_, EventHeader::String(value))) => Some(value.clone()),
        _ => None,
    };
    // `:message-type` is what the AWS deserializer dispatches on first
    // (`@smithy/eventstream-serde-universal`'s `getUnmarshalledStream.js:17`);
    // every other header is only meaningful once that says `event` or
    // `exception`. Kept as its own field so [`frame_to_json_event`] can refuse a
    // frame whose discriminant is missing instead of guessing from a stray
    // header, and so an unmodeled `error` frame is not reported as model output.
    let message_type = match headers.iter().find(|(name, _)| name == ":message-type") {
        Some((_, EventHeader::String(value))) => Some(value.clone()),
        Some((_, other)) => bail!(
            "event-stream :message-type header is {:?}, not a string",
            other
        ),
        None => None,
    };
    // An exception frame is identified the way the SDK identifies it: by
    // `:message-type: exception`, with `:exception-type` naming which one. An
    // unmodeled `:message-type: error` frame is equally not model output. The
    // older `exception: true` boolean is also honoured because that is what the
    // header-less hand-encoded fixtures in this module use.
    let exception = matches!(message_type.as_deref(), Some("exception" | "error"))
        || matches!(
            headers.iter().find(|(name, _)| name == ":exception-type"),
            Some(_)
        )
        || matches!(
            headers.iter().find(|(name, _)| name == "exception"),
            Some((_, EventHeader::Bool(true)))
        );
    Ok(EventStreamFrame {
        event_type,
        content_type,
        message_type,
        exception,
        headers,
        payload: bytes[headers_end..payload_end].to_vec(),
    })
}

/// Decode a header value and report how many bytes it consumed.
fn read_header_value(kind: u8, bytes: &[u8]) -> Result<(EventHeader, usize)> {
    Ok(match kind {
        header_type::BOOL_TRUE => (EventHeader::Bool(true), 0),
        header_type::BOOL_FALSE => (EventHeader::Bool(false), 0),
        header_type::BYTE => {
            let value = *bytes.first().context("missing i8 header value")?;
            (EventHeader::Int(i32::from(value as i8)), 1)
        }
        header_type::SHORT => {
            if bytes.len() < 2 {
                bail!("missing i16 header value");
            }
            (
                EventHeader::Int(i32::from(i16::from_be_bytes([bytes[0], bytes[1]]))),
                2,
            )
        }
        header_type::INT => (EventHeader::Int(read_u32(bytes, 0)? as i32), 4),
        header_type::LONG => (EventHeader::Long(read_u64(bytes, 0)? as i64), 8),
        header_type::BYTE_BUF => {
            let len = read_u16(bytes, 0)? as usize;
            if bytes.len() < 2 + len {
                bail!("byte-array header runs past the header block");
            }
            (EventHeader::Bytes(bytes[2..2 + len].to_vec()), 2 + len)
        }
        header_type::STRING => {
            let len = read_u16(bytes, 0)? as usize;
            if bytes.len() < 2 + len {
                bail!("string header runs past the header block");
            }
            let value = String::from_utf8(bytes[2..2 + len].to_vec())
                .context("string header is not UTF-8")?;
            (EventHeader::String(value), 2 + len)
        }
        header_type::TIMESTAMP => (EventHeader::Timestamp(read_u64(bytes, 0)? as i64), 8),
        header_type::UUID => {
            if bytes.len() < 16 {
                bail!("uuid header is truncated");
            }
            let mut value = [0u8; 16];
            value.copy_from_slice(&bytes[..16]);
            (EventHeader::Uuid(value), 16)
        }
        other => bail!("unknown event-stream header type code {other}"),
    })
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    let slice = bytes
        .get(offset..offset + 2)
        .context("event-stream u16 runs past the frame")?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    let slice = bytes
        .get(offset..offset + 4)
        .context("event-stream u32 runs past the frame")?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64> {
    let slice = bytes
        .get(offset..offset + 8)
        .context("event-stream u64 runs past the frame")?;
    Ok(u64::from_be_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// CRC-32 (IEEE 802.3, reflected polynomial `0xEDB88320`), the checksum AWS
/// event-stream framing uses.
///
/// Named for what it is rather than for the AWS header it validates. The
/// previous implementation computed CRC-32**C** (Castagnoli, `0x82F63B78`),
/// and every test in this module still passed, because
/// [`encode_frame_with_headers`] shared the same wrong function: a matching
/// encoder and decoder agree with each other and disagree with every real
/// provider. Against real Bedrock bytes the prelude check fires as a CRC
/// mismatch, which is what that shared bug looks like from the outside.
///
/// The evidence is the vendor's own published vectors, not this module's
/// output: `crc32_matches_the_aws_event_stream_published_vectors` runs the
/// `empty_message` and `all_headers` frames from
/// `node_modules/@smithy/eventstream-codec/dist-es/TestVectors.fixture.js`
/// (the decoder `@aws-sdk/client-bedrock-runtime` uses, and therefore the one
/// behind legacy's `@anthropic-ai/bedrock-sdk` call at
/// `src/services/api/client.ts:170`). Those bytes decode only under IEEE;
/// under Castagnoli the first prelude mismatches immediately.
///
/// Implemented here rather than pulled in as a dependency: Cargo.toml is not
/// this lane's file, and the table-free bitwise form is a dozen lines and
/// constant-foldable.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Encode one frame, CRCs included. This is the encoder the tests round-trip
/// through; exposing it publicly is also what lets the session lane write a
/// captured transcript frame without re-implementing the format.
/// Encode one model-payload frame (`:event-type: chunk`, the real
/// `InvokeModelWithResponseStream` member name — see
/// [`frame_to_json_event`], which also accepts the older `response` spelling).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn encode_frame(event_type: &str, payload: &[u8]) -> Vec<u8> {
    let mut headers = Vec::new();
    write_string_header(&mut headers, ":message-type", "event");
    write_string_header(&mut headers, ":event-type", event_type);
    write_string_header(&mut headers, ":content-type", "application/json");
    encode_frame_with_headers(&headers, payload)
}

/// Encode one capture-faithful `chunk` frame, the shape
/// `InvokeModelWithResponseStream` actually puts on the wire: the Anthropic
/// event JSON is base64-wrapped in the `bytes` member of the `PayloadPart`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn encode_chunk_frame(event_json: &str) -> Vec<u8> {
    let payload = json!({ "bytes": base64_encode(event_json.as_bytes()) });
    encode_frame("chunk", payload.to_string().as_bytes())
}

/// Encode one shaped Bedrock exception frame (`:message-type: exception` plus
/// the `:exception-type` name), which is how Bedrock reports a model or
/// throttling error mid-stream.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn encode_exception_frame(exception_type: &str, payload: &[u8]) -> Vec<u8> {
    let mut headers = Vec::new();
    write_string_header(&mut headers, ":message-type", "exception");
    write_string_header(&mut headers, ":exception-type", exception_type);
    write_string_header(&mut headers, ":content-type", "application/json");
    encode_frame_with_headers(&headers, payload)
}

/// Encode one unmodeled `:message-type: error` frame, which is how Bedrock
/// reports a rejection that has no shaped member (a throttle at the edge, a
/// capacity error). The SDK turns this into an `Error` named by `:error-code`
/// and worded by `:error-message` (`getUnmarshalledStream.js:18-22`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn encode_error_frame(error_code: &str, error_message: &str) -> Vec<u8> {
    let mut headers = Vec::new();
    write_string_header(&mut headers, ":message-type", "error");
    write_string_header(&mut headers, ":error-code", error_code);
    write_string_header(&mut headers, ":error-message", error_message);
    encode_frame_with_headers(&headers, &[])
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn write_string_header(headers: &mut Vec<u8>, name: &str, value: &str) {
    headers.push(name.len() as u8);
    headers.extend_from_slice(name.as_bytes());
    headers.push(header_type::STRING);
    headers.extend_from_slice(&(value.len() as u16).to_be_bytes());
    headers.extend_from_slice(value.as_bytes());
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn encode_frame_with_headers(headers: &[u8], payload: &[u8]) -> Vec<u8> {
    let total = PREAMBLE_BYTES + headers.len() + payload.len() + MIN_TRAILER_BYTES;
    let mut frame = Vec::with_capacity(total);
    frame.extend_from_slice(&(total as u32).to_be_bytes());
    frame.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    frame.extend_from_slice(&[0u8; 4]); // prelude CRC placeholder
    frame.extend_from_slice(headers);
    frame.extend_from_slice(payload);
    // The prelude CRC covers the two length fields only — bytes [0..8] — and not
    // itself, which is why it is written back only now that the placeholder has
    // its final surroundings.
    let prelude = crc32(&frame[..PRELUDE_CHECKED_BYTES]);
    frame[8..PREAMBLE_BYTES].copy_from_slice(&prelude.to_be_bytes());
    // The message CRC covers every preceding byte of the frame. Nothing has been
    // appended after the payload yet, so `frame` is exactly that range.
    let message = crc32(&frame);
    frame.extend_from_slice(&message.to_be_bytes());
    frame
}

/// Turn one decoded `response` frame's payload into the JSON event a caller can
/// hand to the Anthropic SSE state machine.
///
/// Bedrock's `InvokeModelWithResponseStream` event payload is the JSON encoding
/// of the *event struct*, not of the model output: for the Anthropic models the
/// event has one member, `bytes`, a blob that arrives base64-encoded in JSON and
/// decodes to the same `{"type":"content_block_delta",...}` object the Messages
/// API puts after `data:`. Both shapes are accepted here — a payload that is
/// already a model event, and a `{"bytes": "<base64>"}` wrapper around one —
/// because which one the endpoint sends depends on whether the request went to
/// the JSON- or the binary-transcoded event stream, and guessing wrong must not
/// silently produce an empty answer.
///
/// An exception frame's payload is `{"message": "...", "errorCode": "..."}` (the
/// bedrock-runtime error shapes), which becomes an error string here because it
/// is not model output.
///
/// The frame's discriminant is `:message-type` first, exactly as the SDK reads
/// it: `error` frames are unmodeled errors carrying `:error-code` and
/// `:error-message` (`getUnmarshalledStream.js:18-22`) and are never model
/// output even if they also carry an `:event-type`; `exception` frames are the
/// shaped `*Exception` members. Only an `event` frame with a payload member is
/// translated.
///
/// Frames that carry no usable JSON — a missing `:event-type`, or a payload that
/// is not an object — are rejected rather than skipped, so a stream cannot end
/// "clean" while having silently dropped events.
pub fn frame_to_json_event(frame: &EventStreamFrame) -> Result<String> {
    // `:message-type: error` is the unmodeled-error arm: the SDK builds an Error
    // from `:error-message`, falling back to "UnknownError", and names it from
    // `:error-code`. A Bedrock throttle or capacity rejection arrives this way,
    // so classifying it as model output would turn a failure into a transcript.
    if frame.message_type.as_deref() == Some("error") {
        let detail = frame
            .header(":error-message")
            .and_then(|header| match header {
                EventHeader::String(value) => Some(value.clone()),
                _ => None,
            })
            .unwrap_or_else(|| String::from("UnknownError"));
        let code = frame
            .header(":error-code")
            .and_then(|header| match header {
                EventHeader::String(value) => Some(value.clone()),
                _ => None,
            })
            .unwrap_or_else(|| String::from("unknown_error"));
        bail!(
            "provider SSE error: {}",
            json!({"error": {"type": code, "message": detail}}).to_string()
        );
    }
    if frame.exception {
        let kind = match frame.header(":exception-type") {
            Some(EventHeader::String(name)) => name.as_str(),
            _ => frame.event_type.as_deref().unwrap_or("unknown_exception"),
        };
        let body = serde_json::from_slice::<Value>(&frame.payload).ok();
        let detail = body
            .as_ref()
            .and_then(|value| value.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("provider reported an event-stream exception");
        bail!(
            "provider SSE error: {}",
            json!({"error": {"type": kind, "message": detail}})
        );
    }
    match frame.event_type.as_deref() {
        None => bail!(
            "event-stream frame carries no :event-type header; cannot interpret it as a model event"
        ),
        Some("chunk" | "response") => {
            if frame.message_type.as_deref() != Some("event") {
                bail!("Bedrock chunk frame requires :message-type event");
            }
            let text = unwrap_response_payload(frame)?;
            let value: Value = serde_json::from_str(&text)
                .context("Bedrock chunk frame payload is not a JSON model event")?;
            if !value.is_object() {
                bail!("Bedrock chunk frame payload is not a JSON object");
            }
            Ok(text)
        }
        Some(kind) => bail!(
            "unsupported Bedrock event-stream frame type {kind}; only `chunk`/`response` carry model output"
        ),
    }
}

/// Resolve a model-payload frame's payload to event JSON text, decoding the
/// `{"bytes": base64}` wrapper when present.
///
/// A payload that is not JSON at all is passed through untouched so the caller
/// reports it once, with the canonical "not a JSON model event" message, rather
/// than this helper inventing a second wording for the same defect.
fn unwrap_response_payload(frame: &EventStreamFrame) -> Result<String> {
    let text = frame.payload_text()?.trim();
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        if let Some(encoded) = value.get("bytes").and_then(Value::as_str) {
            let decoded = base64_decode(encoded)
                .context("Bedrock response frame `bytes` is not valid base64")?;
            return String::from_utf8(decoded)
                .context("Bedrock response frame `bytes` does not decode to UTF-8 JSON");
        }
    }
    Ok(text.to_owned())
}

/// Minimal base64 decoder (standard alphabet, padding optional) for the
/// `bytes` blob. The `base64` crate is already a dependency of the crate, but
/// this module stays self-contained so the framing decoder has no dependency on
/// how a caller encodes other parts of a request.
fn base64_decode(text: &str) -> Result<Vec<u8>> {
    let mut bits = 0u32;
    let mut collected = 0u32;
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    for character in text.chars() {
        let value = match character {
            'A'..='Z' => character as u32 - 'A' as u32,
            'a'..='z' => character as u32 - 'a' as u32 + 26,
            '0'..='9' => character as u32 - '0' as u32 + 52,
            '+' => 62,
            '/' => 63,
            '=' => continue,
            whitespace if whitespace.is_ascii_whitespace() => continue,
            other => bail!("invalid base64 character {other:?}"),
        };
        bits = (bits << 6) | value;
        collected += 6;
        if collected >= 8 {
            collected -= 8;
            bytes.push((bits >> collected) as u8);
        }
    }
    Ok(bytes)
}

/// Minimal base64 encoder for the `bytes` blob, so a fixture can produce the
/// exact payload shape `PayloadPart` carries without a second dependency.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from).unwrap_or(0);
        let b2 = chunk.get(2).copied().map(u32::from).unwrap_or(0);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(triple >> 18) as usize & 0x3F] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 0x3F] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6) as usize & 0x3F] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[triple as usize & 0x3F] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_the_published_ieee_check_value() {
        // The CRC catalogue's CRC-32/ISO-HDLC check value: CRC-32 of
        // "123456789" is 0xCBF43926. (CRC-32C/Castagnoli would be 0xE3069283,
        // which is what this module used to compute and which no AWS frame
        // accepts.)
        assert_eq!(crc32(b""), 0x0000_0000);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b"a"), 0xE8B7_BE43);
    }

    /// The decisive CRC test: decode the AWS SDK's own published frames.
    ///
    /// These byte arrays are copied verbatim from
    /// `node_modules/@smithy/eventstream-codec/dist-es/TestVectors.fixture.js`
    /// (`empty_message` and `all_headers`), so they are the vendor's encoding of
    /// a valid message, not this module's. A decoder that agrees with the vendor
    /// here agrees with Bedrock; a self-consistent but wrong checksum fails at
    /// the prelude of the first frame, which is exactly how the CRC-32C bug
    /// surfaced.
    #[test]
    fn crc32_decodes_the_aws_event_stream_published_vectors() {
        // empty_message: total 16, header length 0, no payload.
        let empty_message: [u8; 16] =
            [0, 0, 0, 16, 0, 0, 0, 0, 5, 194, 72, 235, 125, 152, 200, 255];
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder.push(&empty_message).unwrap();
        assert_eq!(
            frames.len(),
            1,
            "the SDK's empty_message vector must decode"
        );
        assert!(frames[0].headers.is_empty(), "it carries no headers");
        assert!(frames[0].payload.is_empty(), "and no payload");
        assert!(decoder.is_clean());

        // all_headers: every header type code, with body {"'foo':'bar'"}.
        let all_headers: [u8; 204] = [
            0, 0, 0, 204, 0, 0, 0, 175, 15, 174, 100, 202, 10, 101, 118, 101, 110, 116, 45, 116,
            121, 112, 101, 4, 0, 0, 160, 12, 12, 99, 111, 110, 116, 101, 110, 116, 45, 116, 121,
            112, 101, 7, 0, 16, 97, 112, 112, 108, 105, 99, 97, 116, 105, 111, 110, 47, 106, 115,
            111, 110, 10, 98, 111, 111, 108, 32, 102, 97, 108, 115, 101, 1, 9, 98, 111, 111, 108,
            32, 116, 114, 117, 101, 0, 4, 98, 121, 116, 101, 2, 207, 8, 98, 121, 116, 101, 32, 98,
            117, 102, 6, 0, 20, 73, 39, 109, 32, 97, 32, 108, 105, 116, 116, 108, 101, 32, 116,
            101, 97, 112, 111, 116, 33, 9, 116, 105, 109, 101, 115, 116, 97, 109, 112, 8, 0, 0, 0,
            0, 0, 132, 95, 237, 5, 105, 110, 116, 49, 54, 3, 0, 42, 5, 105, 110, 116, 54, 52, 5, 0,
            0, 0, 0, 2, 135, 87, 178, 4, 117, 117, 105, 100, 9, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11,
            12, 13, 14, 15, 16, 123, 39, 102, 111, 111, 39, 58, 39, 98, 97, 114, 39, 125, 171, 165,
            241, 12,
        ];
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder.push(&all_headers).unwrap();
        assert_eq!(frames.len(), 1, "the SDK's all_headers vector must decode");
        let frame = &frames[0];
        assert_eq!(frame.payload, b"{'foo':'bar'}".to_vec());
        // Spot-check one value of each wire type against the fixture's own
        // `decoded` block, so a decoder that only validated CRCs would not pass.
        assert_eq!(
            frame.header("content-type"),
            Some(&EventHeader::String("application/json".into()))
        );
        assert_eq!(frame.header("bool true"), Some(&EventHeader::Bool(true)));
        assert_eq!(frame.header("bool false"), Some(&EventHeader::Bool(false)));
        assert_eq!(frame.header("byte"), Some(&EventHeader::Int(-49)));
        assert_eq!(frame.header("int16"), Some(&EventHeader::Int(42)));
        assert_eq!(frame.header("int64"), Some(&EventHeader::Long(42_424_242)));
        assert_eq!(frame.header("event-type"), Some(&EventHeader::Int(40972)));
        assert_eq!(
            frame.header("byte buf"),
            Some(&EventHeader::Bytes(b"I'm a little teapot!".to_vec()))
        );
        assert_eq!(
            frame.header("timestamp"),
            Some(&EventHeader::Timestamp(8_675_309))
        );
        assert_eq!(
            frame.header("uuid"),
            Some(&EventHeader::Uuid([
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16
            ]))
        );
        assert!(decoder.is_clean());
    }

    #[test]
    fn encodes_and_decodes_a_chunk_frame() {
        let payload =
            br#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}"#;
        let bytes = encode_frame("chunk", payload);
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder.push(&bytes).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].event_type.as_deref(), Some("chunk"));
        assert_eq!(frames[0].message_type.as_deref(), Some("event"));
        assert_eq!(frames[0].content_type.as_deref(), Some("application/json"));
        assert!(!frames[0].exception);
        assert_eq!(frames[0].payload, payload.to_vec());
        assert_eq!(
            frame_to_json_event(&frames[0]).unwrap(),
            String::from_utf8(payload.to_vec()).unwrap()
        );
        assert!(decoder.is_clean());
    }

    #[test]
    fn splits_frames_arriving_in_arbitrary_chunks() {
        let mut stream = Vec::new();
        stream.extend(encode_frame("chunk", br#"{"type":"message_start"}"#));
        stream.extend(encode_frame("chunk", br#"{"type":"message_stop"}"#));
        let mut decoder = EventStreamDecoder::new();
        let mut events = Vec::new();
        // One byte at a time: a decoder that assumes reads are frames dies here.
        for chunk in stream.chunks(1) {
            for frame in decoder.push(chunk).unwrap() {
                events.push(frame_to_json_event(&frame).unwrap());
            }
        }
        assert_eq!(events.len(), 2);
        assert!(events[0].contains("message_start"));
        assert!(events[1].contains("message_stop"));
        assert!(decoder.is_clean());
    }

    #[test]
    fn the_frame_limit_is_independent_of_network_read_boundaries() {
        let event = r#"{"type":"message_start"}"#;
        let frame = encode_chunk_frame(event);
        let stream = frame.repeat(5);
        for width in [
            1,
            frame.len() - 1,
            frame.len(),
            frame.len() + 1,
            stream.len(),
        ] {
            let mut decoder = EventStreamDecoder::new().with_max_frame_bytes(frame.len());
            let mut events = Vec::new();
            for chunk in stream.chunks(width) {
                for frame in decoder.push(chunk).unwrap() {
                    events.push(frame_to_json_event(&frame).unwrap());
                }
            }
            assert_eq!(events, [event; 5], "read size {width}");
            assert!(decoder.is_clean());
        }
    }

    #[test]
    fn reads_every_header_value_shape() {
        let mut headers = Vec::new();
        headers.push(1u8);
        headers.extend_from_slice(b"b");
        headers.push(header_type::BOOL_TRUE);
        headers.push(1);
        headers.extend_from_slice(b"c");
        headers.push(header_type::BOOL_FALSE);
        headers.push(1);
        headers.extend_from_slice(b"d");
        headers.push(header_type::BYTE);
        headers.push(0xFEu8); // -2
        headers.push(1);
        headers.extend_from_slice(b"e");
        headers.push(header_type::SHORT);
        headers.extend_from_slice(&(-3i16).to_be_bytes());
        headers.push(1);
        headers.extend_from_slice(b"f");
        headers.push(header_type::INT);
        headers.extend_from_slice(&(-4i32).to_be_bytes());
        headers.push(1);
        headers.extend_from_slice(b"g");
        headers.push(header_type::LONG);
        headers.extend_from_slice(&(-5i64).to_be_bytes());
        headers.push(1);
        headers.extend_from_slice(b"h");
        headers.push(header_type::TIMESTAMP);
        headers.extend_from_slice(&1_700_000_000_123i64.to_be_bytes());
        headers.push(1);
        headers.extend_from_slice(b"i");
        headers.push(header_type::BYTE_BUF);
        headers.extend_from_slice(&2u16.to_be_bytes());
        headers.extend_from_slice(&[0xAA, 0xBB]);
        headers.push(1);
        headers.extend_from_slice(b"j");
        headers.push(header_type::UUID);
        headers.extend_from_slice(&(0..16u8).collect::<Vec<u8>>());
        write_string_header(&mut headers, ":event-type", "chunk");
        let bytes = encode_frame_with_headers(&headers, b"{}");
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder.push(&bytes).unwrap();
        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert_eq!(frame.event_type.as_deref(), Some("chunk"));
        assert_eq!(frame.header("b"), Some(&EventHeader::Bool(true)));
        assert_eq!(frame.header("c"), Some(&EventHeader::Bool(false)));
        assert_eq!(frame.header("d"), Some(&EventHeader::Int(-2)));
        assert_eq!(frame.header("e"), Some(&EventHeader::Int(-3)));
        assert_eq!(frame.header("f"), Some(&EventHeader::Int(-4)));
        assert_eq!(frame.header("g"), Some(&EventHeader::Long(-5)));
        assert_eq!(
            frame.header("h"),
            Some(&EventHeader::Timestamp(1_700_000_000_123))
        );
        assert_eq!(
            frame.header("i"),
            Some(&EventHeader::Bytes(vec![0xAA, 0xBB]))
        );
        assert!(matches!(frame.header("j"), Some(EventHeader::Uuid(_))));
    }

    #[test]
    fn rejects_a_corrupt_prelude_crc_and_stays_poisoned() {
        let mut bytes = encode_frame("chunk", b"{}");
        bytes[3] ^= 0xFF;
        let mut decoder = EventStreamDecoder::new();
        let error = decoder.push(&bytes).unwrap_err().to_string();
        assert!(error.contains("prelude CRC"), "{error}");
        assert!(decoder.failed());
        assert!(!decoder.is_clean());
        // A poisoned decoder does not silently resume.
        assert!(
            decoder
                .push(&encode_frame("chunk", b"{}"))
                .unwrap_err()
                .to_string()
                .contains("prelude CRC")
        );
    }

    #[test]
    fn rejects_a_corrupt_message_crc() {
        let mut bytes = encode_frame("chunk", b"{\"type\":\"ping\"}");
        let last = bytes.len() - MIN_TRAILER_BYTES - 1;
        bytes[last] ^= 0x01; // flip one payload byte, CRC now disagrees
        let mut decoder = EventStreamDecoder::new();
        let error = decoder.push(&bytes).unwrap_err().to_string();
        assert!(error.contains("message CRC"), "{error}");
    }

    #[test]
    fn rejects_a_frame_length_that_underreports_its_headers() {
        // Valid prelude CRC (it covers only the first 12 bytes) but the total
        // length does not cover the declared header block.
        let mut frame = Vec::new();
        frame.extend_from_slice(&20u32.to_be_bytes());
        frame.extend_from_slice(&32u32.to_be_bytes());
        let prelude = crc32(&frame);
        frame.extend_from_slice(&prelude.to_be_bytes());
        let mut decoder = EventStreamDecoder::new();
        let error = decoder.push(&frame).unwrap_err().to_string();
        assert!(error.contains("does not cover its own headers"), "{error}");
    }

    #[test]
    fn rejects_an_oversized_frame_length() {
        let mut frame = Vec::new();
        frame.extend_from_slice(&(u32::MAX - 8).to_be_bytes());
        frame.extend_from_slice(&0u32.to_be_bytes());
        let prelude = crc32(&frame);
        frame.extend_from_slice(&prelude.to_be_bytes());
        let mut decoder = EventStreamDecoder::new();
        let error = decoder.push(&frame).unwrap_err().to_string();
        assert!(error.contains("exceeds"), "{error}");
    }

    #[test]
    fn a_trailing_partial_frame_is_not_clean() {
        let bytes = encode_frame("chunk", b"{\"type\":\"message_stop\"}");
        let mut decoder = EventStreamDecoder::new();
        // Everything but the last 4 bytes: the frame is incomplete, so no
        // output, and the stream cannot be called finished.
        let frames = decoder.push(&bytes[..bytes.len() - 4]).unwrap();
        assert!(frames.is_empty());
        assert!(!decoder.is_clean());
        let frames = decoder.push(&bytes[bytes.len() - 4..]).unwrap();
        assert_eq!(frames.len(), 1);
        assert!(decoder.is_clean());
    }

    #[test]
    fn decodes_an_exception_frame_as_an_error() {
        let bytes = encode_exception_frame(
            "modelStreamErrorException",
            br#"{"message":"model exploded","errorCode":"ModelStreamError"}"#,
        );
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder.push(&bytes).unwrap();
        assert_eq!(frames.len(), 1);
        assert!(frames[0].exception);
        assert_eq!(
            frames[0].event_type.as_deref(),
            Some("modelStreamErrorException")
        );
        let error = frame_to_json_event(&frames[0]).unwrap_err().to_string();
        assert!(error.contains("provider SSE error"), "{error}");
        assert!(error.contains("model exploded"), "{error}");
    }

    #[test]
    fn rejects_an_unknown_non_response_event_type() {
        let mut headers = Vec::new();
        write_string_header(&mut headers, ":event-type", "internalServerException");
        let bytes = encode_frame_with_headers(&headers, b"{}");
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder.push(&bytes).unwrap();
        let error = frame_to_json_event(&frames[0]).unwrap_err().to_string();
        assert!(
            error.contains("unsupported Bedrock event-stream frame"),
            "{error}"
        );
    }

    #[test]
    fn rejects_a_chunk_frame_whose_payload_is_not_json() {
        let bytes = encode_frame("chunk", b"not json");
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder.push(&bytes).unwrap();
        let error = frame_to_json_event(&frames[0]).unwrap_err().to_string();
        assert!(error.contains("not a JSON model event"), "{error}");
    }

    #[test]
    fn decodes_the_real_base64_wrapped_chunk_shape() {
        // What `InvokeModelWithResponseStream` actually sends: a `chunk`
        // (`PayloadPart`) whose `bytes` member is base64 of the Anthropic event
        // JSON. The previous port only ever fed itself unwrapped payloads under
        // the wrong member name, so neither half of this shape was exercised.
        let event = r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"h\u00e9llo"}}"#;
        let bytes = encode_chunk_frame(event);
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder.push(&bytes).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].message_type.as_deref(), Some("event"));
        assert_eq!(frames[0].event_type.as_deref(), Some("chunk"));
        // The base64 wrapper is decoded, so the caller sees the model event.
        assert_eq!(frame_to_json_event(&frames[0]).unwrap(), event);
        assert!(decoder.is_clean());
    }

    #[test]
    fn an_unmodeled_error_frame_is_an_error_not_model_output() {
        // `:message-type: error` (a Bedrock capacity/throttle rejection) carries
        // its reason in `:error-code`/`:error-message` and may have no body at
        // all. Treating it as model output would turn a failure into an empty
        // answer, which is the one outcome the transport must never invent.
        let bytes = encode_error_frame("ThrottlingException", "Too many requests");
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder.push(&bytes).unwrap();
        assert_eq!(frames.len(), 1);
        assert!(frames[0].exception, "an error frame is never model output");
        let error = frame_to_json_event(&frames[0]).unwrap_err().to_string();
        // The envelope shape is the one `is_retryable_stream_error`
        // (`rust/api.rs`) classifies, and a throttle must be retryable.
        assert!(error.contains("provider SSE error"), "{error}");
        assert!(error.contains("ThrottlingException"), "{error}");
        assert!(error.contains("Too many requests"), "{error}");
    }

    #[test]
    fn an_error_frame_outranks_a_present_event_type() {
        // A frame can carry both; the SDK checks `:message-type` first
        // (`getUnmarshalledStream.js:17`), so the error arm must win.
        let mut headers = Vec::new();
        write_string_header(&mut headers, ":message-type", "error");
        write_string_header(&mut headers, ":error-code", "InternalServerException");
        write_string_header(&mut headers, ":error-message", "edge exploded");
        write_string_header(&mut headers, ":event-type", "chunk");
        let bytes = encode_frame_with_headers(&headers, b"{}");
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder.push(&bytes).unwrap();
        let error = frame_to_json_event(&frames[0]).unwrap_err().to_string();
        assert!(error.contains("provider SSE error"), "{error}");
        assert!(error.contains("edge exploded"), "{error}");
    }

    #[test]
    fn only_event_messages_can_supply_chunk_output() {
        for kind in [None, Some("unknown"), Some("exception")] {
            let mut headers = Vec::new();
            if let Some(kind) = kind {
                write_string_header(&mut headers, ":message-type", kind);
            }
            write_string_header(&mut headers, ":event-type", "chunk");
            if kind == Some("exception") {
                write_string_header(&mut headers, ":exception-type", "ModelError");
            }
            let bytes = encode_frame_with_headers(&headers, br#"{"message":"not an answer"}"#);
            let frames = EventStreamDecoder::new().push(&bytes).unwrap();
            let error = frame_to_json_event(&frames[0]).unwrap_err().to_string();
            if kind == Some("exception") {
                assert!(error.contains("ModelError") && error.contains("not an answer"));
            } else {
                assert!(error.contains(":message-type event"), "{error}");
            }
        }
    }

    #[test]
    fn a_trailing_newline_after_the_final_frame_does_not_desynchronize_it() {
        // HTTP chunked bodies routinely end with a CRLF that is not part of any
        // frame. It must be tolerated as "nothing pending that is decodable",
        // not turned into a framing error.
        let mut stream = encode_frame("chunk", br#"{"type":"message_stop"}"#);
        stream.extend_from_slice(b"\r\n");
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder.push(&stream).unwrap();
        assert_eq!(frames.len(), 1, "the real frame still decodes");
        // The stray CRLF is left as pending bytes; the caller's completeness
        // check reports that honestly rather than guessing they are a frame.
        assert!(!decoder.is_clean());
    }

    #[test]
    fn rejects_a_truncated_header_block() {
        // Declares a 6-byte header name but the block holds 2 bytes and a type.
        let mut headers: Vec<u8> = vec![6u8, b'a', b'b', header_type::STRING];
        let mut frame = Vec::new();
        let total = (PREAMBLE_BYTES + headers.len() + MIN_TRAILER_BYTES) as u32;
        frame.extend_from_slice(&total.to_be_bytes());
        frame.extend_from_slice(&(headers.len() as u32).to_be_bytes());
        let prelude = crc32(&frame);
        frame.extend_from_slice(&prelude.to_be_bytes());
        frame.append(&mut headers);
        let message = crc32(&frame);
        frame.extend_from_slice(&message.to_be_bytes());
        let mut decoder = EventStreamDecoder::new();
        let error = decoder.push(&frame).unwrap_err().to_string();
        assert!(error.contains("header"), "{error}");
        assert!(decoder.failed());
        assert!(!decoder.is_clean());
        assert_eq!(decoder.push(&[]).unwrap_err().to_string(), error);
    }
}
