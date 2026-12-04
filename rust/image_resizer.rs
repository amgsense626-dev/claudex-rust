
//! Image analysis and the resize/re-encode policy for the
//! `src/utils/imageResizer.ts` subsystem.
//!
//! The lower half of this module is codec-free: magic-byte format detection,
//! header-only dimension reading, the resize/clamp arithmetic, the model-facing
//! metadata text, and the error classification/fallback that runs when the
//! native image processor is unavailable. Every behaviour there is pinned to the
//! TypeScript original and verifiable without a native image library.
//!
//! The pixel work itself — `maybeResizeAndDownsampleImageBuffer`,
//! `compressImageBuffer`, `compressImageBufferWithTokenLimit`,
//! `maybeResizeAndDownsampleImageBlock` — is ported as the *policy* around an
//! injected [`ImageCodec`]: which encode is attempted, in what order, at what
//! geometry and quality, and which result is accepted. See that trait's section
//! for why the split is drawn there.
//!
//! [`NativeImageCodec`] is the production implementation, backed by the `image`
//! crate. Sharp parity caveat: legacy runs sharp/libvips and the bytes are not
//! identical. The concrete divergences (resampling kernel, JPEG quality tables
//! and chroma subsampling, PNG palette reduction, lossless WebP, first-frame
//! GIF, dropped metadata) are documented at [`NativeImageCodec`] and pinned by
//! the `native_codec_*` tests rather than assumed.

use std::borrow::Cow;
use std::io::Cursor;

use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::{DynamicImage, ExtendedColorType, ImageEncoder, ImageFormat, ImageReader};

// ---------------------------------------------------------------------------
// limits — `src/constants/apiLimits.ts`
// ---------------------------------------------------------------------------

/// `API_IMAGE_MAX_BASE64_SIZE` — the base64 string length the API rejects above.
pub const API_IMAGE_MAX_BASE64_SIZE: usize = 5 * 1024 * 1024;

/// `IMAGE_TARGET_RAW_SIZE` — raw bytes that stay under the base64 cap (4/3).
pub const IMAGE_TARGET_RAW_SIZE: usize = API_IMAGE_MAX_BASE64_SIZE * 3 / 4;

/// `IMAGE_MAX_WIDTH` — client-side cap, deliberately above the API's 1568px.
pub const IMAGE_MAX_WIDTH: u32 = 2000;

/// `IMAGE_MAX_HEIGHT` — see `IMAGE_MAX_WIDTH`.
pub const IMAGE_MAX_HEIGHT: u32 = 2000;

/// The four media types legacy's `ImageMediaType` allows.
pub const IMAGE_MEDIA_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Error type constants for analytics, mirroring the numeric codes legacy sends
/// through `logEvent` (which only accepts numbers in these fields).
pub mod error_type {
    pub const MODULE_LOAD: i64 = 1;
    pub const PROCESSING: i64 = 2;
    pub const UNKNOWN: i64 = 3;
    pub const PIXEL_LIMIT: i64 = 4;
    pub const MEMORY: i64 = 5;
    pub const TIMEOUT: i64 = 6;
    pub const VIPS: i64 = 7;
    pub const PERMISSION: i64 = 8;
}

/// `formatFileSize` from `src/utils/format.ts`. Byte-identical to the copies in
/// `rust/mcp.rs` and `rust/tools/web_fetch.rs`; `format_file_size_matches_the_locked_copy`
/// pins it against the same fixtures those two assert on, so the three cannot
/// drift apart unseen. On integration the caller should delete this copy and
/// use `crate::mcp::format_file_size` instead.
pub fn format_file_size(size_in_bytes: usize) -> String {
    let kb = size_in_bytes as f64 / 1024.0;
    if kb < 1.0 {
        return format!("{size_in_bytes} bytes");
    }
    if kb < 1024.0 {
        return format!("{}KB", trim_trailing_zero(kb));
    }
    let mb = kb / 1024.0;
    if mb < 1024.0 {
        return format!("{}MB", trim_trailing_zero(mb));
    }
    format!("{}GB", trim_trailing_zero(mb / 1024.0))
}

fn trim_trailing_zero(value: f64) -> String {
    let text = format!("{value:.1}");
    text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
}

// ---------------------------------------------------------------------------
// format detection — `detectImageFormatFromBuffer` / `...FromBase64`
// ---------------------------------------------------------------------------

/// `detectImageFormatFromBuffer` from `src/utils/imageResizer.ts`.
///
/// Magic bytes win over any claimed extension — legacy trusts these bytes
/// specifically because callers pass user-controlled file extensions. Anything
/// shorter than 4 bytes, or an unrecognised signature, defaults to
/// `image/png`.
pub fn detect_image_format_from_buffer(buffer: &[u8]) -> &'static str {
    if buffer.len() < 4 {
        return "image/png";
    }
    if buffer[0] == 0x89 && buffer[1] == 0x50 && buffer[2] == 0x4E && buffer[3] == 0x47 {
        return "image/png";
    }
    if buffer[0] == 0xFF && buffer[1] == 0xD8 && buffer[2] == 0xFF {
        return "image/jpeg";
    }
    if buffer[0] == 0x47 && buffer[1] == 0x49 && buffer[2] == 0x46 {
        return "image/gif";
    }
    if buffer[0] == 0x52 && buffer[1] == 0x49 && buffer[2] == 0x46 && buffer[3] == 0x46 {
        if buffer.len() >= 12
            && buffer[8] == 0x57
            && buffer[9] == 0x45
            && buffer[10] == 0x42
            && buffer[11] == 0x50
        {
            return "image/webp";
        }
    }
    "image/png"
}

/// `detectImageFormatFromBase64` — decode, then apply the buffer rules. Any
/// decoding problem falls back to `image/png`.
pub fn detect_image_format_from_base64(base64_data: &str) -> &'static str {
    match decode_base64_lenient(base64_data) {
        Some(bytes) => detect_image_format_from_buffer(&bytes),
        None => "image/png",
    }
}

/// Decode base64 the way Node's `Buffer.from(data, 'base64')` does: characters
/// outside the alphabet are skipped rather than fatal, the first `=` ends the
/// data, a trailing partial group contributes only the whole bytes it holds,
/// and the URL-safe `-`/`_` spellings of 62/63 are accepted. Decoding is total:
/// a string with no alphabet characters at all is `Some(vec![])`, exactly like
/// Node (probe: `Buffer.from('%%%%','base64').length === 0`).
///
/// Shared with the MCP binary-payload path (`rust/mcp.rs`), whose legacy
/// counterpart is `Buffer.from(blob, 'base64')` in
/// `ReadMcpResourceTool.ts:116` / `client.ts:2592` and therefore has the same
/// semantics.
pub(crate) fn decode_base64_lenient(data: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut sextets: Vec<u8> = Vec::new();
    for byte in data.bytes() {
        if byte == b'=' {
            break;
        }
        // Node maps the URL-safe alphabet onto the same sextets as `+` and `/`
        // (`Buffer.from('AA-A','base64')` is `00 0f 80`, `'AA_A'` is `00 0f c0`).
        let index = match byte {
            b'-' => 62,
            b'_' => 63,
            _ => match ALPHABET.iter().position(|&a| a == byte) {
                Some(index) => index as u8,
                None => continue,
            },
        };
        sextets.push(index);
    }
    let mut out = Vec::with_capacity(sextets.len() / 4 * 3);
    let mut i = 0;
    while i + 4 <= sextets.len() {
        let packed = (u32::from(sextets[i]) << 18)
            | (u32::from(sextets[i + 1]) << 12)
            | (u32::from(sextets[i + 2]) << 6)
            | u32::from(sextets[i + 3]);
        out.push((packed >> 16) as u8);
        out.push((packed >> 8) as u8);
        out.push(packed as u8);
        i += 4;
    }
    // A trailing group of 2 or 3 sextets yields 1 or 2 bytes; a lone leftover
    // sextet holds no complete byte and is dropped, as Node does.
    match sextets.len() - i {
        2 => out.push((u32::from(sextets[i]) << 2 | u32::from(sextets[i + 1]) >> 4) as u8),
        3 => {
            let packed = (u32::from(sextets[i]) << 18)
                | (u32::from(sextets[i + 1]) << 12)
                | (u32::from(sextets[i + 2]) << 6);
            out.push((packed >> 16) as u8);
            out.push((packed >> 8) as u8);
        }
        _ => {}
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// header-only dimension reading
// ---------------------------------------------------------------------------

/// Dimensions recovered from an image header without decoding pixels.
///
/// Legacy gets these from `sharp.metadata()`. The signature is kept as an
/// `Option` pair rather than a panic-prone unwrap because sharp itself returns
/// metadata without dimensions in some cases, and legacy branches on exactly
/// that (`if (!metadata.width || !metadata.height)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ImageHeaderDimensions {
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Read width/height from a PNG, JPEG or GIF header.
///
/// WebP deliberately yields `(None, None)`: the lossy/lossless/extended
/// variants pack their dimensions differently, legacy never consults a WebP
/// header (its oversized-image guard is PNG-only), and guessing here would put
/// untested arithmetic on the resize path. Callers fall through to the same
/// "no dimensions" branch legacy takes when metadata lacks them.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn read_image_header_dimensions(buffer: &[u8]) -> ImageHeaderDimensions {
    let detected = detect_image_format_from_buffer(buffer);
    match detected {
        "image/png" => png_dimensions(buffer),
        "image/jpeg" => jpeg_dimensions(buffer),
        "image/gif" => gif_dimensions(buffer),
        _ => ImageHeaderDimensions {
            width: None,
            height: None,
        },
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn png_dimensions(buffer: &[u8]) -> ImageHeaderDimensions {
    // PNG signature is 8 bytes; IHDR width/height are BE u32 at 16..20/20..24.
    if buffer.len() < 24 {
        return ImageHeaderDimensions {
            width: None,
            height: None,
        };
    }
    ImageHeaderDimensions {
        width: Some(read_u32_be(buffer, 16)),
        height: Some(read_u32_be(buffer, 20)),
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn gif_dimensions(buffer: &[u8]) -> ImageHeaderDimensions {
    // Logical Screen Descriptor: two LE u16 at 6..8 and 8..10.
    if buffer.len() < 10 {
        return ImageHeaderDimensions {
            width: None,
            height: None,
        };
    }
    ImageHeaderDimensions {
        width: Some(u16::from_le_bytes([buffer[6], buffer[7]]) as u32),
        height: Some(u16::from_le_bytes([buffer[8], buffer[9]]) as u32),
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn jpeg_dimensions(buffer: &[u8]) -> ImageHeaderDimensions {
    let missing = ImageHeaderDimensions {
        width: None,
        height: None,
    };
    // Must start with SOI (FFD8).
    if buffer.len() < 4 || buffer[0] != 0xFF || buffer[1] != 0xD8 {
        return missing;
    }
    let mut pos = 2;
    while pos + 9 < buffer.len() {
        if buffer[pos] != 0xFF {
            pos += 1;
            continue;
        }
        let marker = buffer[pos + 1];
        // SOF0..SOF15, minus DCT (C4), DAC (C8) and DNL (CC).
        if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
            return ImageHeaderDimensions {
                width: Some(u16::from_be_bytes([buffer[pos + 7], buffer[pos + 8]]) as u32),
                height: Some(u16::from_be_bytes([buffer[pos + 5], buffer[pos + 6]]) as u32),
            };
        }
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos += 2;
            continue;
        }
        let length = u16::from_be_bytes([buffer[pos + 2], buffer[pos + 3]]) as usize;
        if length < 2 {
            return missing;
        }
        pos += 2 + length;
    }
    missing
}

fn read_u32_be(buffer: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        buffer[offset],
        buffer[offset + 1],
        buffer[offset + 2],
        buffer[offset + 3],
    ])
}

// ---------------------------------------------------------------------------
// resize arithmetic — the numeric core of maybeResizeAndDownsampleImageBuffer
// ---------------------------------------------------------------------------

/// Aspect-preserving clamp to the client dimension caps.
///
/// Reproduces legacy's two sequential guards exactly, including the order:
/// width is capped first and height rescaled from it, then a still-oversized
/// height caps itself and rescales the width back down. Doing these the other
/// way round, or as a single combined scale, produces different pixel targets.
pub fn clamp_to_max_dimensions(width: u32, height: u32) -> (u32, u32) {
    let mut width = width;
    let mut height = height;

    if width > IMAGE_MAX_WIDTH {
        height = js_round(height as f64 * IMAGE_MAX_WIDTH as f64 / width as f64);
        width = IMAGE_MAX_WIDTH;
    }
    if height > IMAGE_MAX_HEIGHT {
        width = js_round(width as f64 * IMAGE_MAX_HEIGHT as f64 / height as f64);
        height = IMAGE_MAX_HEIGHT;
    }
    (width, height)
}

/// Whether either dimension exceeds its cap.
pub fn needs_dimension_resize(width: u32, height: u32) -> bool {
    width > IMAGE_MAX_WIDTH || height > IMAGE_MAX_HEIGHT
}

/// The last-resort target after quality reduction failed: legacy caps the width
/// at 1000px and re-derives the height from the *pre-clamp* width.
pub fn aggressive_compression_target(width: u32, height: u32) -> (u32, u32) {
    let smaller_width = width.min(1000);
    let smaller_height = js_round(height as f64 * smaller_width as f64 / (width.max(1) as f64));
    (smaller_width, smaller_height)
}

/// The "original file just works" test — pass the bytes through untouched.
pub fn image_needs_no_processing(original_size: usize, width: u32, height: u32) -> bool {
    original_size <= IMAGE_TARGET_RAW_SIZE && width <= IMAGE_MAX_WIDTH && height <= IMAGE_MAX_HEIGHT
}

/// `Math.round` semantics: half rounds toward positive infinity. Rust's
/// `f64::round` sends halves away from zero, which differs for negatives.
/// Legacy only rounds positive pixel values, so they agree here; this is the
/// one helper that makes that equivalence explicit rather than incidental.
fn js_round(value: f64) -> u32 {
    let shifted = (value + 0.5).floor();
    if shifted <= 0.0 { 0 } else { shifted as u32 }
}

// ---------------------------------------------------------------------------
// headless fallback — the catch block of maybeResizeAndDownsampleImageBuffer
// ---------------------------------------------------------------------------

/// The outcome of legacy's catch-block fallback when no image processor exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FallbackOutcome {
    /// The raw bytes are within the API's base64 cap and not dimension-oversized,
    /// so they go through untouched, re-typed by detected magic bytes.
    PassThrough {
        media_type_ext: String,
        base64_size: usize,
    },
    /// Too large to pass through and impossible to compress headlessly.
    Reject { message: String },
}

/// `ImageResizeError` from legacy — the user-facing failure type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageResizeError(pub String);

impl std::fmt::Display for ImageResizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ImageResizeError {}

/// Base64 length legacy compares against the API cap: `ceil(size * 4 / 3)`.
pub fn base64_size_of(raw_size: usize) -> usize {
    // Integer form of ceil(n*4/3); exact for every usize the API sees, and
    // avoids the f64 round-trip the TypeScript does.
    let numerator = raw_size as u128 * 4;
    ((numerator + 2) / 3) as usize
}

/// Reproduce legacy's empty-input guard, which exists because a zero-byte
/// buffer would otherwise pass the size check below and reach the API as an
/// empty base64 string.
pub fn ensure_not_empty(buffer: &[u8]) -> Result<(), ImageResizeError> {
    if buffer.is_empty() {
        Err(ImageResizeError(
            "Image file is empty (0 bytes)".to_string(),
        ))
    } else {
        Ok(())
    }
}

/// `overDim` in the catch block: a PNG whose IHDR says it exceeds the caps must
/// not be waved through just because its file size is under 5MB. The comment in
/// TypeScript names this precisely — "Size-under-5MB does not imply
/// dimensions-under-cap."
pub fn png_exceeds_dimension_caps(buffer: &[u8]) -> bool {
    buffer.len() >= 24
        && buffer[0] == 0x89
        && buffer[1] == 0x50
        && buffer[2] == 0x4E
        && buffer[3] == 0x47
        && (read_u32_be(buffer, 16) > IMAGE_MAX_WIDTH || read_u32_be(buffer, 20) > IMAGE_MAX_HEIGHT)
}

/// The catch-block decision of `maybeResizeAndDownsampleImageBuffer`, for the
/// case where image processing threw and no retry is possible.
pub fn headless_fallback(image_buffer: &[u8], original_size: usize) -> FallbackOutcome {
    let detected = detect_image_format_from_buffer(image_buffer);
    // Remove the 'image/' prefix, as legacy's `detected.slice(6)` does.
    let normalized_ext = detected
        .strip_prefix("image/")
        .unwrap_or(detected)
        .to_string();
    let base64_size = base64_size_of(original_size);
    let over_dim = png_exceeds_dimension_caps(image_buffer);

    if base64_size <= API_IMAGE_MAX_BASE64_SIZE && !over_dim {
        return FallbackOutcome::PassThrough {
            media_type_ext: normalized_ext,
            base64_size,
        };
    }

    FallbackOutcome::Reject {
        message: if over_dim {
            format!(
                "Unable to resize image — dimensions exceed the {IMAGE_MAX_WIDTH}x{IMAGE_MAX_HEIGHT}px limit and image processing failed. Please resize the image to reduce its pixel dimensions."
            )
        } else {
            format!(
                "Unable to resize image ({raw} raw, {b64} base64). The image exceeds the 5MB API limit and compression failed. Please resize the image manually or use a smaller image.",
                raw = format_file_size(original_size),
                b64 = format_file_size(base64_size),
            )
        },
    }
}

// ---------------------------------------------------------------------------
// error classification + analytics hashing
// ---------------------------------------------------------------------------

/// `classifyImageError`: Node-style error codes win over message matching,
/// because sharp exposes no codes at all and the message tests have to stay
/// behind them rather than competing with them.
pub fn classify_image_error(code: Option<&str>, message: &str) -> i64 {
    match code {
        Some("MODULE_NOT_FOUND") | Some("ERR_MODULE_NOT_FOUND") | Some("ERR_DLOPEN_FAILED") => {
            return error_type::MODULE_LOAD;
        }
        Some("EACCES") | Some("EPERM") => return error_type::PERMISSION,
        Some("ENOMEM") => return error_type::MEMORY,
        _ => {}
    }

    if message.contains("Native image processor module not available") {
        return error_type::MODULE_LOAD;
    }
    if [
        "unsupported image format",
        "Input buffer",
        "Input file is missing",
        "Input file has corrupt header",
        "corrupt header",
        "corrupt image",
        "premature end",
        "zlib: data error",
        "zero width",
        "zero height",
    ]
    .iter()
    .any(|needle| message.contains(needle))
    {
        return error_type::PROCESSING;
    }
    if [
        "pixel limit",
        "too many pixels",
        "exceeds pixel",
        "image dimensions",
    ]
    .iter()
    .any(|needle| message.contains(needle))
    {
        return error_type::PIXEL_LIMIT;
    }
    if ["out of memory", "Cannot allocate", "memory allocation"]
        .iter()
        .any(|needle| message.contains(needle))
    {
        return error_type::MEMORY;
    }
    if message.contains("timeout") || message.contains("timed out") {
        return error_type::TIMEOUT;
    }
    if message.contains("Vips") {
        return error_type::VIPS;
    }
    error_type::UNKNOWN
}

/// `hashString` — djb2 over UTF-16 code units, truncated to i32 then
/// reinterpreted as u32. Iterating code units (not Rust `char`s) is what keeps
/// non-BMP text hashing the same as it does in JavaScript. The shift is
/// `wrapping_shl` because JavaScript's `<<` on a 32-bit int discards overflow
/// silently, while a plain Rust `<<` on `i32` panics on overflow in debug.
pub fn hash_string(value: &str) -> u32 {
    let mut hash: i32 = 5381;
    for unit in value.encode_utf16() {
        hash = hash
            .wrapping_shl(5)
            .wrapping_add(hash)
            .wrapping_add(i32::from(unit));
    }
    hash as u32
}

// ---------------------------------------------------------------------------
// model-facing metadata text
// ---------------------------------------------------------------------------

/// `ImageDimensions` from `src/utils/imageResizer.ts`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImageDimensions {
    pub original_width: Option<u32>,
    pub original_height: Option<u32>,
    pub display_width: Option<u32>,
    pub display_height: Option<u32>,
}

/// `createImageMetadataText` — the bracketed line the model sees under an image.
///
/// Returns `None` where legacy returns `null`.
pub fn create_image_metadata_text<'a>(
    dims: &ImageDimensions,
    source_path: Option<&'a str>,
) -> Option<Cow<'a, str>> {
    let ImageDimensions {
        original_width,
        original_height,
        display_width,
        display_height,
    } = *dims;

    let (Some(ow), Some(oh), Some(dw), Some(dh)) = (
        original_width,
        original_height,
        display_width,
        display_height,
    ) else {
        // Still report the source when it exists but the dimensions do not.
        return source_path.map(|path| Cow::Owned(format!("[Image source: {path}]")));
    };
    if dw == 0 || dh == 0 {
        return source_path.map(|path| Cow::Owned(format!("[Image source: {path}]")));
    }

    let was_resized = ow != dw || oh != dh;
    if !was_resized && source_path.is_none() {
        return None;
    }

    let mut parts: Vec<String> = Vec::new();
    if let Some(path) = source_path {
        parts.push(format!("source: {path}"));
    }
    if was_resized {
        parts.push(format!(
            "original {ow}x{oh}, displayed at {dw}x{dh}. Multiply coordinates by {} to map to original image.",
            to_fixed_two_ratio(ow, dw)
        ));
    }
    Some(Cow::Owned(format!("[Image: {}]", parts.join(", "))))
}

/// `(originalWidth / displayWidth).toFixed(2)` — the division done in IEEE
/// double exactly as JavaScript does it, then formatted to two decimals.
///
/// The subtlety is tie-breaking. Both engines round correctly-to-nearest for
/// every non-midpoint value — so `2675/1000`, whose double is `2.6749999999…`,
/// gives `"2.67"` in both — but when the value is *exactly* a midpoint they
/// part ways: V8's `toFixed` breaks ties away from zero (`0.125` → `"0.13"`),
/// Rust's `{:.2}` breaks ties to even (`0.125` → `"0.12"`). Ratios of integers
/// land exactly on a two-decimal midpoint only at odd multiples of `1/8` (the
/// dyadic rationals of the form `(2k+1)/200`, since the denominator's factor
/// of 25 must cancel) — and those are not hypothetical: a 4250px screenshot
/// displayed at 2000px is exactly 2.125. Detect that case and round up;
/// everything else is Rust's correctly-rounded formatting, which agrees.
pub fn to_fixed_two_ratio(numerator: u32, denominator: u32) -> String {
    let value = f64::from(numerator) / f64::from(denominator);
    let eighths = value * 8.0;
    if eighths.fract() == 0.0 && eighths as i64 % 2 != 0 {
        // |value| <= 2^32, so value*100 and its +0.5 stay exact in a double
        // and the truncated split below cannot drift.
        let scaled = (value * 100.0 + 0.5).floor();
        return format!(
            "{}.{:02}",
            (scaled / 100.0).trunc() as i64,
            scaled as i64 % 100
        );
    }
    format!("{value:.2}")
}

// ---------------------------------------------------------------------------
// the resize / re-encode-to-budget path
// ---------------------------------------------------------------------------
//
// Legacy performs the pixel work through `sharp` (`src/tools/FileReadTool/
// imageProcessor.ts`). What is *not* sharp's job — and therefore what is ported
// here in full — is the policy: which encode is attempted, in what order, at
// what dimensions and quality, which result is accepted, and what happens when
// every attempt fails or throws. That policy is the part legacy gets subtly
// right (fresh instance per attempt, PNG-before-JPEG only when the source
// really is PNG, the width-then-height clamp order, the 80/60/40/20 ladder, the
// 1000px q20 last resort) and the part that was previously absent from the Rust
// tree.
//
// The pixel work itself is injected through [`ImageCodec`]. [`NativeImageCodec`]
// below is the production implementation; it replaces `encode`/`metadata`
// without touching a single branch that follows. The tests drive both it (for
// real pixel round-trips) and a scripted fake (to pin every policy path and its
// emitted operations).

/// Width/height/format as the native processor reports them. `None` fields
/// mirror sharp returning metadata without dimensions, which legacy tests with
/// `if (!metadata.width || !metadata.height)` — so a zero is treated as
/// missing, exactly as `undefined` is there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodecMetadata {
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// `metadata.format`, e.g. `"png"`, `"jpeg"`, `"jpg"`.
    pub format: Option<String>,
}

impl CodecMetadata {
    /// Legacy's truthiness test: zero stands in for "no dimensions".
    fn dimensions(&self) -> Option<(u32, u32)> {
        match (self.width, self.height) {
            (Some(w), Some(h)) if w != 0 && h != 0 => Some((w, h)),
            _ => None,
        }
    }
}

/// Output encoding. `Original` means "whatever the input format is" — the
/// plain `sharp(...).resize(...).toBuffer()` call legacy makes before it decides
/// whether to re-encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeFormat {
    Original,
    Jpeg { quality: u32 },
    Png { palette: bool, colors: Option<u32> },
    WebP { quality: u32 },
}

/// One encode attempt. `resize` is `Some((w, h))` for
/// `.resize(w, h, { fit: 'inside', withoutEnlargement: true })` — the only
/// resize shape legacy ever uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodeRequest {
    pub resize: Option<(u32, u32)>,
    pub format: EncodeFormat,
}

impl EncodeRequest {
    fn resized(width: u32, height: u32) -> Self {
        EncodeRequest {
            resize: Some((width, height)),
            format: EncodeFormat::Original,
        }
    }
    fn jpeg(quality: u32) -> Self {
        EncodeRequest {
            resize: None,
            format: EncodeFormat::Jpeg { quality },
        }
    }
    fn resized_jpeg(width: u32, height: u32, quality: u32) -> Self {
        EncodeRequest {
            resize: Some((width, height)),
            format: EncodeFormat::Jpeg { quality },
        }
    }
    fn png(palette: bool) -> Self {
        EncodeRequest {
            resize: None,
            format: EncodeFormat::Png {
                palette,
                colors: None,
            },
        }
    }
    fn resized_png(width: u32, height: u32, colors: Option<u32>) -> Self {
        EncodeRequest {
            resize: Some((width, height)),
            format: EncodeFormat::Png {
                palette: true,
                colors,
            },
        }
    }
    fn resized_webp(width: u32, height: u32, quality: u32) -> Self {
        EncodeRequest {
            resize: Some((width, height)),
            format: EncodeFormat::WebP { quality },
        }
    }
}

/// A codec failure. `code` carries the Node error code (`ERR_MODULE_NOT_FOUND`
/// when no native processor is linked at all) so
/// [`classify_image_error`] keeps its priority ordering; `message` feeds the
/// same classifier and the analytics hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecFailure {
    pub code: Option<String>,
    pub message: String,
}

/// The injected pixel layer. `&mut` because the real implementation caches a
/// decoded image, and because test doubles record the requests they received.
pub trait ImageCodec {
    /// `await sharp(imageBuffer).metadata()`
    fn metadata(&mut self) -> Result<CodecMetadata, CodecFailure>;
    /// A fresh `sharp(imageBuffer)` chain per call — legacy's comment at
    /// `imageResizer.ts:288` records that reusing an instance makes every
    /// format attempt return identical bytes, which is why every site below
    /// builds a new request rather than mutating one.
    fn encode(&mut self, request: &EncodeRequest) -> Result<Vec<u8>, CodecFailure>;
}

// ---------------------------------------------------------------------------
// native codec — the production pixel layer
// ---------------------------------------------------------------------------
//
// Sharp parity caveat, pinned by the `native_codec_*` tests rather than
// assumed. Legacy runs sharp/libvips; this codec runs the `image` crate, and
// the two do not produce identical bytes:
//
// * Resampling is `image`'s Lanczos3 with a fit-inside box and no enlargement,
//   which matches sharp's geometry but not libvips' kernel, so edge pixels
//   differ. Alpha is resampled as an independent channel; sharp/libvips
//   premultiplies before resizing, so partially transparent edges differ too.
// * JPEG `quality` selects `image`'s quantisation tables and always encodes
//   4:4:4 (no chroma subsampling). Sharp's default is 4:2:0, so at equal
//   `quality` our files are larger and pixel-different. Quality is clamped to
//   `1..=100`, the range the encoder actually accepts.
// * PNG `palette` / `colors` hints cannot be honoured: `image` has no colour
//   quantiser, so a palette request is written as a truecolour PNG at maximum
//   compression. Text-heavy screenshots will be larger than sharp's output;
//   pixels stay lossless instead of being quantised.
// * WebP is VP8L lossless, so its `quality` is ignored (sharp defaults to
//   lossy q80). GIF encoding quantises to 256 colours and keeps only the first
//   frame of an animation, as sharp does without `animated: true`.
// * EXIF orientation is not applied — sharp only rotates on `.rotate()`, which
//   legacy never calls — and EXIF/ICC metadata is dropped on re-encode, which
//   matches legacy's lack of `.withMetadata()`.
//
// The policy (branch order, geometry, ladder) is unaffected by any of this and
// remains pinned by the fake-codec tests.

/// Production [`ImageCodec`], backed by the `image` crate.
///
/// One instance corresponds to one `sharp(imageBuffer)` pipeline: every encode
/// reads the same decoded source, which is cheaper and immune to the
/// native-wrapper bug legacy documents at `imageResizer.ts:288` (that bug came
/// from mutating a sharp instance, not from reusing source pixels).
///
/// Supported source formats are the four in legacy's `ImageMediaType`: PNG,
/// JPEG, GIF and WebP. Anything else is an `"unsupported image format"` failure
/// that flows into the existing fallback/classification path.
pub struct NativeImageCodec {
    buffer: Vec<u8>,
    format: Option<ImageFormat>,
    decoded: Option<DynamicImage>,
}

impl NativeImageCodec {
    /// `sharp(imageBuffer)` — the buffer is copied, so the caller keeps its
    /// bytes and the codec owns the source for repeated attempts.
    pub fn new(image_buffer: &[u8]) -> Self {
        NativeImageCodec {
            buffer: image_buffer.to_vec(),
            format: None,
            decoded: None,
        }
    }

    /// Magic-byte format detection, restricted to what this codec can encode.
    fn source_format(&mut self) -> Result<ImageFormat, CodecFailure> {
        if let Some(format) = self.format {
            return Ok(format);
        }
        let format = image::guess_format(&self.buffer).map_err(|_| CodecFailure {
            code: None,
            message: "unsupported image format: the image format could not be determined"
                .to_string(),
        })?;
        match format {
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP => {
                self.format = Some(format);
                Ok(format)
            }
            other => Err(CodecFailure {
                code: None,
                message: format!("unsupported image format: {other:?}"),
            }),
        }
    }

    /// Decode once, on the first `encode`. `metadata()` deliberately does not
    /// trigger this: it reads the header only, as sharp's `metadata()` does.
    fn decoded(&mut self) -> Result<&DynamicImage, CodecFailure> {
        if self.decoded.is_none() {
            let format = self.source_format()?;
            let image =
                image::load_from_memory_with_format(&self.buffer, format).map_err(corrupt_input)?;
            self.decoded = Some(image);
        }
        match &self.decoded {
            Some(image) => Ok(image),
            // The branch above always stores on a miss.
            None => unreachable!("decoded image was just stored"),
        }
    }
}

impl ImageCodec for NativeImageCodec {
    fn metadata(&mut self) -> Result<CodecMetadata, CodecFailure> {
        let format = self.source_format()?;
        let (width, height) = ImageReader::with_format(Cursor::new(self.buffer.as_slice()), format)
            .into_dimensions()
            .map_err(corrupt_input)?;
        // sharp errors on zero dimensions rather than reporting them; legacy
        // then takes its catch-block fallback, which is the behaviour this
        // message feeds.
        if width == 0 || height == 0 {
            return Err(CodecFailure {
                code: None,
                message: "Input buffer has corrupt header: zero width or zero height".to_string(),
            });
        }
        Ok(CodecMetadata {
            width: Some(width),
            height: Some(height),
            format: Some(sharp_format_name(format).to_string()),
        })
    }

    fn encode(&mut self, request: &EncodeRequest) -> Result<Vec<u8>, CodecFailure> {
        let source_format = self.source_format()?;
        let image = self.decoded()?;
        // `fit: 'inside'` + `withoutEnlargement: true`. `image::resize` also
        // fits inside, but it enlarges when the box is bigger than the source,
        // so the no-enlargement guard has to live here.
        let resized = request
            .resize
            .and_then(|(width, height)| resize_inside(image, width, height));
        let image = resized.as_ref().unwrap_or(image);

        let mut out = Vec::new();
        match request.format {
            EncodeFormat::Original => match source_format {
                // sharp re-encodes to the source format when `toBuffer()` gets
                // no format options; its JPEG default quality is 80.
                ImageFormat::Jpeg => encode_jpeg(image, 80, &mut out)?,
                ImageFormat::Png => {
                    encode_png(image, CompressionType::Default, &mut out)?;
                }
                ImageFormat::Gif => encode_gif(image, &mut out)?,
                ImageFormat::WebP => encode_webp(image, &mut out)?,
                other => {
                    return Err(CodecFailure {
                        code: None,
                        message: format!("unsupported image format: {other:?}"),
                    });
                }
            },
            EncodeFormat::Jpeg { quality } => encode_jpeg(image, quality, &mut out)?,
            // Palette hints are intentionally ignored; see the section comment.
            EncodeFormat::Png { .. } => {
                encode_png(image, CompressionType::Best, &mut out)?;
            }
            EncodeFormat::WebP { .. } => encode_webp(image, &mut out)?,
        }
        Ok(out)
    }
}

/// `sharp(...).resize(w, h, { fit: 'inside', withoutEnlargement: true })`.
/// `None` means the source already fits and no copy is warranted.
fn resize_inside(image: &DynamicImage, max_width: u32, max_height: u32) -> Option<DynamicImage> {
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 || max_width == 0 || max_height == 0 {
        return None;
    }
    let scale =
        (f64::from(max_width) / f64::from(width)).min(f64::from(max_height) / f64::from(height));
    if scale >= 1.0 {
        return None;
    }
    let new_width = ((f64::from(width) * scale).round() as u32).max(1);
    let new_height = ((f64::from(height) * scale).round() as u32).max(1);
    if new_width == width && new_height == height {
        return None;
    }
    Some(image.resize_exact(new_width, new_height, image::imageops::FilterType::Lanczos3))
}

fn encode_jpeg(image: &DynamicImage, quality: u32, out: &mut Vec<u8>) -> Result<(), CodecFailure> {
    let quality = quality.clamp(1, 100) as u8;
    image
        .write_with_encoder(JpegEncoder::new_with_quality(out, quality))
        .map_err(|error| CodecFailure {
            code: None,
            message: format!("image encode failed: {error}"),
        })
}

fn encode_png(
    image: &DynamicImage,
    compression: CompressionType,
    out: &mut Vec<u8>,
) -> Result<(), CodecFailure> {
    image
        .write_with_encoder(PngEncoder::new_with_quality(
            out,
            compression,
            FilterType::Adaptive,
        ))
        .map_err(|error| CodecFailure {
            code: None,
            message: format!("image encode failed: {error}"),
        })
}

fn encode_gif(image: &DynamicImage, out: &mut Vec<u8>) -> Result<(), CodecFailure> {
    // The GIF encoder only accepts RGB/RGBA; normalise so a grayscale source
    // does not turn a format-preserving encode into a spurious failure.
    let rgba = image.to_rgba8();
    GifEncoder::new(out)
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|error| CodecFailure {
            code: None,
            message: format!("image encode failed: {error}"),
        })
}

fn encode_webp(image: &DynamicImage, out: &mut Vec<u8>) -> Result<(), CodecFailure> {
    let rgba = image.to_rgba8();
    WebPEncoder::new_lossless(out)
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|error| CodecFailure {
            code: None,
            message: format!("image encode failed: {error}"),
        })
}

fn sharp_format_name(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpeg",
        ImageFormat::Gif => "gif",
        ImageFormat::WebP => "webp",
        _ => "unsupported",
    }
}

/// Keep decode failures inside the classifier's PROCESSING bucket: legacy's
/// sharp errors say "Input buffer has corrupt header", and
/// [`classify_image_error`] matches on that prefix.
fn corrupt_input(error: impl std::fmt::Display) -> CodecFailure {
    CodecFailure {
        code: None,
        message: format!("Input buffer has corrupt header: {error}"),
    }
}

// ---------------------------------------------------------------------------
// production entry points
// ---------------------------------------------------------------------------
//
// These build a [`NativeImageCodec`] per call and run the same policy the
// codec-injected functions above expose. Production callers should use them
// instead of constructing a codec themselves; the `ImageCodec` variants remain
// public so tests can inject a scripted double.

/// Production form of [`maybe_resize_and_downsample_image_buffer`].
pub fn maybe_resize_and_downsample_image_buffer_native(
    image_buffer: &[u8],
    original_size: usize,
    ext: &str,
) -> Result<ResizeResult, ResizeFailure> {
    let mut codec = NativeImageCodec::new(image_buffer);
    maybe_resize_and_downsample_image_buffer(&mut codec, image_buffer, original_size, ext)
}

/// Production form of [`maybe_resize_and_downsample_image_block`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn maybe_resize_and_downsample_image_block_native(
    block: &Base64ImageBlock,
) -> Result<ImageBlockWithDimensions, ResizeFailure> {
    let image_buffer = decode_base64_lenient(&block.data).unwrap_or_default();
    let mut codec = NativeImageCodec::new(&image_buffer);
    maybe_resize_and_downsample_image_block(&mut codec, block)
}

/// Production form of [`compress_image_buffer`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn compress_image_buffer_native(
    image_buffer: &[u8],
    max_bytes: usize,
    original_media_type: Option<&str>,
) -> Result<CompressedImageResult, CompressFailure> {
    let mut codec = NativeImageCodec::new(image_buffer);
    compress_image_buffer(&mut codec, image_buffer, max_bytes, original_media_type)
}

/// Production form of [`compress_image_buffer_with_token_limit`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn compress_image_buffer_with_token_limit_native(
    image_buffer: &[u8],
    max_tokens: usize,
    original_media_type: Option<&str>,
) -> Result<CompressedImageResult, CompressFailure> {
    let mut codec = NativeImageCodec::new(image_buffer);
    compress_image_buffer_with_token_limit(
        &mut codec,
        image_buffer,
        max_tokens,
        original_media_type,
    )
}

/// Successful resize output. `media_type` is the extension form legacy uses
/// internally (`"jpeg"`, not `"image/jpeg"`); callers prefix it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResizeResult {
    pub buffer: Vec<u8>,
    pub media_type: String,
    pub dimensions: Option<ImageDimensions>,
    /// The `logForDebugging` lines legacy would have emitted, in order. Kept in
    /// the result rather than printed because the Rust CLI has no debug-log
    /// seam yet; wiring one is a caller-side decision (see report).
    pub debug_lines: Vec<String>,
}

/// Why resizing failed. `Fallback` reproduces legacy's catch-block return (the
/// raw bytes survive); `Error` is the `ImageResizeError` it throws. Both carry
/// the analytics payload legacy sends, so the `tengu_image_resize_failed` /
/// `tengu_image_resize_fallback` events can be emitted by the caller without
/// re-deriving the classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResizeFailure {
    pub analytics: ResizeAudit,
    pub kind: ResizeFailureKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResizeFailureKind {
    /// The catch block waved the original bytes through unchanged.
    Fallback {
        buffer: Vec<u8>,
        media_type_ext: String,
    },
    /// `ImageResizeError` — too big and impossible to compress.
    Error(ImageResizeError),
}

/// The numeric fields of `tengu_image_resize_failed` and, when the fallback
/// fires, `tengu_image_resize_fallback`. `base64_size_bytes` is that second
/// event's field; `max_bytes` is `tengu_image_compress_failed`'s. Each path
/// fills the one legacy sends and leaves the other `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizeAudit {
    pub original_size_bytes: usize,
    pub error_type: i64,
    pub error_message_hash: u32,
    pub base64_size_bytes: Option<usize>,
    pub max_bytes: Option<usize>,
}

/// `maybeResizeAndDownsampleImageBuffer`. Branch order is the TypeScript's,
/// line for line: empty guard, metadata, no-dimensions branch, "original just
/// works", compression-before-resize, clamp, resize, compress-after-resize,
/// aggressive last resort, and the catch-block fallback.
pub fn maybe_resize_and_downsample_image_buffer(
    codec: &mut dyn ImageCodec,
    image_buffer: &[u8],
    original_size: usize,
    ext: &str,
) -> Result<ResizeResult, ResizeFailure> {
    // Legacy throws this before the try, so it is not classified or hashed.
    if let Err(err) = ensure_not_empty(image_buffer) {
        return Err(ResizeFailure {
            analytics: ResizeAudit {
                original_size_bytes: original_size,
                error_type: error_type::UNKNOWN,
                error_message_hash: hash_string(&err.0),
                base64_size_bytes: None,
                max_bytes: None,
            },
            kind: ResizeFailureKind::Error(err),
        });
    }

    match resize_inner(codec, image_buffer, original_size, ext) {
        Ok(result) => Ok(result),
        Err(failure) => {
            let error_type = classify_image_error(failure.code.as_deref(), &failure.message);
            let outcome = headless_fallback(image_buffer, original_size);
            let analytics = ResizeAudit {
                original_size_bytes: original_size,
                error_type,
                error_message_hash: hash_string(&failure.message),
                base64_size_bytes: match &outcome {
                    FallbackOutcome::PassThrough { base64_size, .. } => Some(*base64_size),
                    FallbackOutcome::Reject { .. } => None,
                },
                max_bytes: None,
            };
            Err(match outcome {
                FallbackOutcome::PassThrough { media_type_ext, .. } => ResizeFailure {
                    analytics,
                    kind: ResizeFailureKind::Fallback {
                        buffer: image_buffer.to_vec(),
                        media_type_ext,
                    },
                },
                FallbackOutcome::Reject { message } => ResizeFailure {
                    analytics,
                    kind: ResizeFailureKind::Error(ImageResizeError(message)),
                },
            })
        }
    }
}

/// The `try` block. Any `CodecFailure` it propagates lands in the caller's
/// catch-equivalent above.
fn resize_inner(
    codec: &mut dyn ImageCodec,
    image_buffer: &[u8],
    original_size: usize,
    ext: &str,
) -> Result<ResizeResult, CodecFailure> {
    let metadata = codec.metadata()?;
    let normalized_media_type = normalize_media_type(metadata.format.as_deref().unwrap_or(ext));

    let Some((original_width, original_height)) = metadata.dimensions() else {
        // No dimensions: only a size problem can force an encode.
        if original_size > IMAGE_TARGET_RAW_SIZE {
            let compressed = codec.encode(&EncodeRequest::jpeg(80))?;
            return Ok(ResizeResult {
                buffer: compressed,
                media_type: "jpeg".to_string(),
                dimensions: None,
                debug_lines: Vec::new(),
            });
        }
        return Ok(ResizeResult {
            buffer: image_buffer.to_vec(),
            media_type: normalized_media_type,
            dimensions: None,
            debug_lines: Vec::new(),
        });
    };

    let passthrough_dimensions = ImageDimensions {
        original_width: Some(original_width),
        original_height: Some(original_height),
        display_width: Some(original_width),
        display_height: Some(original_height),
    };

    if image_needs_no_processing(original_size, original_width, original_height) {
        return Ok(ResizeResult {
            buffer: image_buffer.to_vec(),
            media_type: normalized_media_type.clone(),
            dimensions: Some(passthrough_dimensions),
            debug_lines: Vec::new(),
        });
    }

    let needs_dimension_resize = needs_dimension_resize(original_width, original_height);
    let is_png = normalized_media_type == "png";
    let too_big = original_size > IMAGE_TARGET_RAW_SIZE;

    // In-bounds pixels but too many bytes: try to shrink the bytes while
    // keeping every pixel. PNG first, because transparency is worth a round.
    if !needs_dimension_resize && too_big {
        if is_png {
            let png_compressed = codec.encode(&EncodeRequest::png(true))?;
            if png_compressed.len() <= IMAGE_TARGET_RAW_SIZE {
                return Ok(ResizeResult {
                    buffer: png_compressed,
                    media_type: "png".to_string(),
                    dimensions: Some(ImageDimensions {
                        display_width: Some(original_width),
                        display_height: Some(original_height),
                        ..passthrough_dimensions
                    }),
                    debug_lines: Vec::new(),
                });
            }
        }
        if let Some(buffer) = jpeg_ladder(codec, None)? {
            return Ok(ResizeResult {
                buffer,
                media_type: "jpeg".to_string(),
                dimensions: Some(ImageDimensions {
                    display_width: Some(original_width),
                    display_height: Some(original_height),
                    ..passthrough_dimensions
                }),
                debug_lines: Vec::new(),
            });
        }
        // Quality reduction alone was not enough: fall through to resize.
    }

    let (width, height) = clamp_to_max_dimensions(original_width, original_height);

    let mut debug_lines = vec![format!("Resizing to {width}x{height}")];
    let resized = codec.encode(&EncodeRequest::resized(width, height))?;
    if resized.len() <= IMAGE_TARGET_RAW_SIZE {
        return Ok(ResizeResult {
            buffer: resized,
            media_type: normalized_media_type,
            dimensions: Some(dimensions_after(width, height, &passthrough_dimensions)),
            debug_lines,
        });
    }

    // Still too large after the resize: same ladder, now on the resized
    // geometry.
    debug_lines.push("Still too large, compressing with JPEG".to_string());
    if is_png {
        let png_compressed = codec.encode(&EncodeRequest::resized_png(width, height, None))?;
        if png_compressed.len() <= IMAGE_TARGET_RAW_SIZE {
            return Ok(ResizeResult {
                buffer: png_compressed,
                media_type: "png".to_string(),
                dimensions: Some(dimensions_after(width, height, &passthrough_dimensions)),
                debug_lines,
            });
        }
    }
    if let Some(buffer) = jpeg_ladder(codec, Some((width, height)))? {
        return Ok(ResizeResult {
            buffer,
            media_type: "jpeg".to_string(),
            dimensions: Some(dimensions_after(width, height, &passthrough_dimensions)),
            debug_lines,
        });
    }

    // Last resort: 1000px cap (or unchanged if already smaller) at q20. The
    // height derives from the *pre-clamp* width, which is what
    // `aggressive_compression_target` encodes.
    let (smaller_width, smaller_height) = aggressive_compression_target(width, height);
    let compressed = codec.encode(&EncodeRequest::resized_jpeg(
        smaller_width,
        smaller_height,
        20,
    ))?;
    debug_lines.push(format!("JPEG compressed buffer size: {}", compressed.len()));
    Ok(ResizeResult {
        buffer: compressed,
        media_type: "jpeg".to_string(),
        dimensions: Some(ImageDimensions {
            original_width: Some(original_width),
            original_height: Some(original_height),
            display_width: Some(smaller_width),
            display_height: Some(smaller_height),
        }),
        debug_lines,
    })
}

/// The `[80, 60, 40, 20]` quality ladder, at full size (`resize: None`) or at a
/// fixed geometry. `None` means every attempt stayed over the budget.
fn jpeg_ladder(
    codec: &mut dyn ImageCodec,
    resize: Option<(u32, u32)>,
) -> Result<Option<Vec<u8>>, CodecFailure> {
    for quality in [80u32, 60, 40, 20] {
        let request = match resize {
            Some((w, h)) => EncodeRequest::resized_jpeg(w, h, quality),
            None => EncodeRequest::jpeg(quality),
        };
        let buffer = codec.encode(&request)?;
        if buffer.len() <= IMAGE_TARGET_RAW_SIZE {
            return Ok(Some(buffer));
        }
    }
    Ok(None)
}

fn dimensions_after(width: u32, height: u32, base: &ImageDimensions) -> ImageDimensions {
    ImageDimensions {
        display_width: Some(width),
        display_height: Some(height),
        ..*base
    }
}

/// `mediaType === 'jpg' ? 'jpeg' : mediaType`
fn normalize_media_type(media_type: &str) -> String {
    if media_type == "jpg" {
        "jpeg".to_string()
    } else {
        media_type.to_string()
    }
}

/// `{ base64, mediaType, originalSize }` from `CompressedImageResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressedImageResult {
    pub base64: String,
    pub media_type: String,
    pub original_size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressFailure {
    pub analytics: ResizeAudit,
    pub error: ImageResizeError,
}

/// `compressImageBuffer` — fit the bytes under `max_bytes` by working through
/// a fixed escalation: proportional resize at 1.0/0.75/0.5/0.25 keeping the
/// source format, then (PNG) an 800px 64-colour palette encode, then a 600px
/// q50 JPEG, then a 400px q20 JPEG.
pub fn compress_image_buffer(
    codec: &mut dyn ImageCodec,
    image_buffer: &[u8],
    max_bytes: usize,
    original_media_type: Option<&str>,
) -> Result<CompressedImageResult, CompressFailure> {
    let normalized_fallback = match original_media_type.and_then(|m| m.split('/').nth(1)) {
        Some(format) if !format.is_empty() => normalize_media_type(format),
        _ => "jpeg".to_string(),
    };

    match compress_inner(codec, image_buffer, max_bytes, &normalized_fallback) {
        Ok(result) => Ok(result),
        Err(failure) => {
            let error_type = classify_image_error(failure.code.as_deref(), &failure.message);
            if image_buffer.len() <= max_bytes {
                // Legacy's catch still returns here, re-typed by magic bytes.
                return Ok(CompressedImageResult {
                    base64: encode_base64(image_buffer),
                    media_type: detect_image_format_from_buffer(image_buffer).to_string(),
                    original_size: image_buffer.len(),
                });
            }
            Err(CompressFailure {
                analytics: ResizeAudit {
                    original_size_bytes: image_buffer.len(),
                    error_type,
                    error_message_hash: hash_string(&failure.message),
                    base64_size_bytes: None,
                    // tengu_image_compress_failed sends max_bytes, not a base64
                    // size.
                    max_bytes: Some(max_bytes),
                },
                error: ImageResizeError(format!(
                    "Unable to compress image ({}) to fit within {}. Please use a smaller image.",
                    format_file_size(image_buffer.len()),
                    format_file_size(max_bytes),
                )),
            })
        }
    }
}

fn compress_inner(
    codec: &mut dyn ImageCodec,
    image_buffer: &[u8],
    max_bytes: usize,
    fallback_format: &str,
) -> Result<CompressedImageResult, CodecFailure> {
    let metadata = codec.metadata()?;
    let format = match &metadata.format {
        Some(format) if !format.is_empty() => normalize_media_type(format),
        _ => fallback_format.to_string(),
    };
    let original_size = image_buffer.len();

    if original_size <= max_bytes {
        return Ok(create_compressed_image_result(
            image_buffer,
            &format,
            original_size,
        ));
    }

    // Legacy's `(context.metadata.width || 2000)` is per-field, so a metadata
    // that knows only one axis scales that one and defaults the other — a
    // zero counts as missing, as it does in JavaScript.
    let width = falsy_to(metadata.width, 2000);
    let height = falsy_to(metadata.height, 2000);
    for scale in [1.0f64, 0.75, 0.5, 0.25] {
        let new_width = js_round(width as f64 * scale);
        let new_height = js_round(height as f64 * scale);
        let request = match format.as_str() {
            "png" => EncodeRequest::resized_png(new_width, new_height, None),
            "jpeg" => EncodeRequest::resized_jpeg(new_width, new_height, 80),
            "webp" => EncodeRequest::resized_webp(new_width, new_height, 80),
            // `applyFormatOptimizations`' default arm leaves the pipeline
            // unencoded, keeping the source format.
            _ => EncodeRequest::resized(new_width, new_height),
        };
        let resized = codec.encode(&request)?;
        if resized.len() <= max_bytes {
            return Ok(create_compressed_image_result(
                &resized,
                &format,
                original_size,
            ));
        }
    }

    if format == "png" {
        let palette = codec.encode(&EncodeRequest::resized_png(800, 800, Some(64)))?;
        if palette.len() <= max_bytes {
            return Ok(create_compressed_image_result(
                &palette,
                "png",
                original_size,
            ));
        }
    }

    let jpeg = codec.encode(&EncodeRequest::resized_jpeg(600, 600, 50))?;
    if jpeg.len() <= max_bytes {
        return Ok(create_compressed_image_result(&jpeg, "jpeg", original_size));
    }

    let ultra = codec.encode(&EncodeRequest::resized_jpeg(400, 400, 20))?;
    Ok(create_compressed_image_result(
        &ultra,
        "jpeg",
        original_size,
    ))
}

/// JavaScript's `x || fallback` for an optional number: absent *or* zero takes
/// the fallback. Needed because `metadata.width || 2000` is per-field, so a
/// half-known geometry mixes a real axis with a defaulted one.
fn falsy_to(value: Option<u32>, fallback: u32) -> u32 {
    match value {
        Some(value) if value != 0 => value,
        _ => fallback,
    }
}

/// `createCompressedImageResult` — note it reports the *pre-compression* size
/// and prefixes `image/` back onto the media type.
fn create_compressed_image_result(
    buffer: &[u8],
    media_type: &str,
    original_size: usize,
) -> CompressedImageResult {
    CompressedImageResult {
        base64: encode_base64(buffer),
        media_type: format!("image/{}", normalize_media_type(media_type)),
        original_size,
    }
}

/// `maxBytes = floor(floor(maxTokens / 0.125) * 0.75)` — the two floors are
/// both load-bearing: a single multiply would give a different budget for
/// token counts that are not multiples of 8.
pub fn token_limit_to_max_bytes(max_tokens: usize) -> usize {
    let max_base64_chars = max_tokens as f64 / 0.125;
    let max_base64_chars = max_base64_chars.floor();
    (max_base64_chars * 0.75).floor() as usize
}

/// `compressImageBufferWithTokenLimit`.
pub fn compress_image_buffer_with_token_limit(
    codec: &mut dyn ImageCodec,
    image_buffer: &[u8],
    max_tokens: usize,
    original_media_type: Option<&str>,
) -> Result<CompressedImageResult, CompressFailure> {
    compress_image_buffer(
        codec,
        image_buffer,
        token_limit_to_max_bytes(max_tokens),
        original_media_type,
    )
}

/// A base64 image block, the subset of `ImageBlockParam` the resizer reads.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct Base64ImageBlock {
    pub media_type: String,
    pub data: String,
}

/// `maybeResizeAndDownsampleImageBlock` — decode the block's base64, run the
/// buffer path, re-encode. A fallback (`ResizeFailureKind::Fallback`) still
/// produces a block, exactly as legacy's catch block returns one; only
/// `ResizeFailureKind::Error` propagates.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn maybe_resize_and_downsample_image_block(
    codec: &mut dyn ImageCodec,
    block: &Base64ImageBlock,
) -> Result<ImageBlockWithDimensions, ResizeFailure> {
    let image_buffer = decode_base64_lenient(&block.data).unwrap_or_default();
    let original_size = image_buffer.len();
    let ext = block.media_type.split('/').nth(1).unwrap_or("png");
    let result = maybe_resize_and_downsample_image_buffer(codec, &image_buffer, original_size, ext);
    let (buffer, media_type, dimensions) = match result {
        Ok(resized) => (resized.buffer, resized.media_type, resized.dimensions),
        Err(failure) => match failure.kind {
            ResizeFailureKind::Fallback {
                buffer,
                media_type_ext,
            } => (buffer, media_type_ext, None),
            ResizeFailureKind::Error(error) => {
                return Err(ResizeFailure {
                    analytics: failure.analytics,
                    kind: ResizeFailureKind::Error(error),
                });
            }
        },
    };
    Ok(ImageBlockWithDimensions {
        block: Base64ImageBlock {
            media_type: format!("image/{media_type}"),
            data: encode_base64(&buffer),
        },
        dimensions,
    })
}

/// `ImageBlockWithDimensions` from the TypeScript.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ImageBlockWithDimensions {
    pub block: Base64ImageBlock,
    pub dimensions: Option<ImageDimensions>,
}

/// Standard-alphabet base64 with `=` padding, matching `Buffer#toString('base64')`.
/// Kept local (rather than using the `base64` crate already in the tree) because
/// the policy tests and the fallback path only need this one encoding shape.
/// `pub(crate)` because the PDF `pages` read arm encodes resized page buffers
/// with it — the same encoder the image `Read` arm's producer already uses.
pub(crate) fn encode_base64(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18 & 63) as usize] as char);
        out.push(TABLE[(n >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6 & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

// ---------------------------------------------------------------------------
// the Read tool's image producer — `readImageWithTokenBudget`
// ---------------------------------------------------------------------------
//
// This is the missing half of `Read`'s advertised image support. Legacy's
// `src/tools/FileReadTool/FileReadTool.ts:866` dispatches every
// `IMAGE_EXTENSIONS` hit (`:188` — png/jpg/jpeg/gif/webp) to
// `readImageWithTokenBudget(resolvedFilePath, maxTokens)` (`:1097-1183`), and
// that function is the only producer of the `type: 'image'` result whose wire
// shape is `mapToolResultToToolResultBlockParam`'s `case 'image'`
// (`FileReadTool.ts:654-668`).
//
// Everything below that producer — format detection, the resize policy, the
// token-budget compression ladder — was already ported and pinned in this
// module. What was missing was the orchestration that calls them, which is
// what this section adds. See `tools::file_tools::read_image_payload` for the
// caller, and `.lane/next-site.md` for why the payload cannot yet become an
// image block on the wire in this increment.

/// `ImageResult['file']` (`FileReadTool.ts:774-782`) — the `file` object of the
/// `type: 'image'` arm of `FileReadTool`'s output union.
///
/// `media_type` is the FULL form (`"image/png"`), because legacy writes
/// `` `image/${mediaType}` `` into it (`createImageResponse`, `:794`) and the
/// mapper copies it straight to `source.media_type` (`:664`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageReadFile {
    pub base64: String,
    pub media_type: String,
    pub original_size: usize,
    /// Absent exactly where legacy's `dimensions` is absent: the
    /// over-token-budget arm drops it (`:1146-1153` returns a bare
    /// `{base64, type, originalSize}`), and so does every
    /// `createImageResponse` call that passes no fourth argument.
    pub dimensions: Option<ImageDimensions>,
}

/// `createImageResponse` (`FileReadTool.ts:784-799`).
///
/// `media_type_ext` is the BARE form legacy hands this helper (`"jpeg"`,
/// `"png"`) — this function is what adds the `image/` prefix, so passing
/// `"image/png"` here would produce `"image/image/png"`. The two producers
/// differ and that difference is load-bearing: the resize path yields the bare
/// form (`ResizeResult::media_type`, documented at that struct) while the
/// compression path already yields the full form (`CompressedImageResult::
/// media_type`), so the latter must NOT come through here.
pub fn create_image_response(
    buffer: &[u8],
    media_type_ext: &str,
    original_size: usize,
    dimensions: Option<ImageDimensions>,
) -> ImageReadFile {
    ImageReadFile {
        base64: encode_base64(buffer),
        media_type: format!("image/{}", normalize_media_type(media_type_ext)),
        original_size,
        dimensions,
    }
}

/// `estimatedTokens = Math.ceil(result.file.base64.length * 0.125)`
/// (`FileReadTool.ts:1137`).
///
/// This is the ACTUAL produced base64 length, not a size-derived guess — so it
/// reflects whatever the resize ladder finally emitted, including the
/// catch-branch passthrough of the untouched original bytes.
pub fn estimated_base64_tokens(base64_len: usize) -> usize {
    // Integer form of ceil(n * 0.125) == ceil(n / 8).
    base64_len.div_ceil(8)
}

/// `readImageWithTokenBudget` (`FileReadTool.ts:1097-1183`) over an
/// already-read buffer.
///
/// The caller owns the file read because legacy does it in this function but
/// nothing downstream needs it; `read_image_with_token_budget` is the form that
/// matches legacy's signature exactly.
///
/// Branch order is the TypeScript's, line for line:
/// 1. `originalSize === 0` → `Image file is empty: <path>` (`:1109-1111`), a
///    plain `Error`, thrown before anything else.
/// 2. format detection by MAGIC BYTES, never by the file extension
///    (`:1113-1114`). `detectedFormat` is the bare form.
/// 3. try the standard resize; on `ImageResizeError` RE-THROW, on any other
///    failure fall back to the raw bytes re-typed by magic bytes (`:1118-1134`).
///    In this port the resize function already folds legacy's inner
///    `maybeResizeAndDownsampleImageBuffer` catch into its own
///    `ResizeFailureKind`, so `Error` here *is* that `ImageResizeError`.
/// 4. over the token budget → `compressImageBufferWithTokenLimit` from the SAME
///    buffer, no re-read (`:1138-1153`). That arm drops `dimensions`.
/// 5. compression threw → the hard-coded 400x400 q20 JPEG (`:1157-1174`),
///    which is itself inside a `try`, whose own failure emits the raw bytes.
pub fn image_result_from_bytes(
    image_buffer: &[u8],
    file_path_for_error: &str,
    max_tokens: usize,
    codec: &mut dyn ImageCodec,
) -> Result<ImageReadFile, ImageResizeError> {
    let original_size = image_buffer.len();
    if original_size == 0 {
        return Err(ImageResizeError(format!(
            "Image file is empty: {file_path_for_error}"
        )));
    }

    let detected_media_type = detect_image_format_from_buffer(image_buffer);
    // `detectedMediaType.split('/')[1] || 'png'` — `detect_image_format_from_buffer`
    // only ever returns one of the four `image/<x>` literals, so the `|| 'png'`
    // tail is unreachable in practice; `.unwrap_or("png")` keeps it honest.
    let detected_format = detected_media_type
        .split('/')
        .nth(1)
        .unwrap_or("png")
        .to_string();

    let result = match maybe_resize_and_downsample_image_buffer(
        codec,
        image_buffer,
        original_size,
        &detected_format,
    ) {
        Ok(resized) => create_image_response(
            &resized.buffer,
            &resized.media_type,
            original_size,
            resized.dimensions,
        ),
        Err(failure) => match failure.kind {
            // Legacy: `if (e instanceof ImageResizeError) throw e`.
            ResizeFailureKind::Error(error) => return Err(error),
            // Legacy's own catch would have done
            // `createImageResponse(imageBuffer, detectedFormat, originalSize)`;
            // unreachable through this port because
            // `maybe_resize_and_downsample_image_buffer` already re-types the
            // passthrough itself. Kept so the shape stays total, and pinned by
            // `image_result_uses_the_fallback_media_type_from_the_resize_layer`.
            ResizeFailureKind::Fallback {
                buffer,
                media_type_ext,
            } => create_image_response(&buffer, &media_type_ext, original_size, None),
        },
    };

    if estimated_base64_tokens(result.base64.len()) <= max_tokens {
        return Ok(result);
    }

    // Over budget: aggressive compression from the SAME buffer.
    // `compressImageBufferWithTokenLimit(imageBuffer, maxTokens, detectedMediaType)`.
    let compressed = compress_image_buffer_with_token_limit(
        codec,
        image_buffer,
        max_tokens,
        Some(detected_media_type),
    );
    if let Ok(compressed) = compressed {
        // NOTE the asymmetry being reproduced: this arm assigns
        // `type: compressed.mediaType` DIRECTLY (`:1150`), because
        // `CompressedImageResult.mediaType` is already `image/<x>`. Routing it
        // through `create_image_response` would double the prefix. It also
        // drops `dimensions`, so no `[Image: …]` metadata follows.
        return Ok(ImageReadFile {
            base64: compressed.base64,
            media_type: compressed.media_type,
            original_size,
            dimensions: None,
        });
    }

    // Legacy's inner fallback: `sharp(imageBuffer).resize(400, 400, {fit:
    // 'inside', withoutEnlargement: true}).jpeg({quality: 20})`.
    let last_resort = codec.encode(&EncodeRequest::resized_jpeg(400, 400, 20));
    if let Ok(buffer) = last_resort {
        return Ok(create_image_response(&buffer, "jpeg", original_size, None));
    }

    // Both compression attempts failed: raw bytes, magic-byte re-typed, still
    // over budget. Legacy returns this anyway (`:1177`) — the API gets to
    // reject it, `Read` does not.
    Ok(create_image_response(
        image_buffer,
        &detected_format,
        original_size,
        None,
    ))
}

/// `readImageWithTokenBudget` over a path.
///
/// Legacy's third parameter `maxBytes` (`:1100`, forwarded to
/// `getFsImplementation().readFileBytes(filePath, maxBytes)`) is deliberately
/// NOT ported here: both live call sites omit it
/// (`FileReadTool.ts:869`, `src/utils/attachments.ts:2125`), and a Rust `take()`
/// after a full `fs::read` would look like the memory cap while not bounding
/// peak memory at all. A caller that needs it should pass a bounded reader.
///
/// `display_path` is the spelling used in the empty-file error message, which
/// legacy builds from the path it was handed (`:1110`). It is a separate
/// argument because the caller knows which spelling the model should see:
/// `Workspace::resolve_file` canonicalizes to a Windows `\\?\` verbatim path,
/// and legacy's `expandPath` never emits one.
pub fn read_image_with_token_budget(
    file_path: &std::path::Path,
    display_path: &str,
    max_tokens: usize,
) -> Result<ImageReadFile, ImageResizeError> {
    let image_buffer = std::fs::read(file_path).map_err(|error| {
        ImageResizeError(format!("could not read {}: {error}", file_path.display()))
    })?;
    let mut codec = NativeImageCodec::new(&image_buffer);
    image_result_from_bytes(&image_buffer, display_path, max_tokens, &mut codec)
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal but structurally valid PNG of the given size.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut buf = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        buf.extend_from_slice(b"\x00\x00\x00\x0dIHDR");
        buf.extend_from_slice(&width.to_be_bytes());
        buf.extend_from_slice(&height.to_be_bytes());
        buf.extend_from_slice(&[8, 6, 0, 0, 0]);
        buf.extend_from_slice(&0u32.to_be_bytes()); // IHDR CRC slot
        buf
    }

    fn gif(width: u16, height: u16) -> Vec<u8> {
        let mut buf = b"GIF89a".to_vec();
        buf.extend_from_slice(&width.to_le_bytes());
        buf.extend_from_slice(&height.to_le_bytes());
        buf
    }

    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut buf = vec![0xFF, 0xD8];
        // APP0 JFIF segment, then a SOF0 carrying the dimensions.
        buf.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00]);
        buf.extend_from_slice(&[0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00]);
        buf.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        buf.extend_from_slice(&height.to_be_bytes());
        buf.extend_from_slice(&width.to_be_bytes());
        buf.extend_from_slice(&[0x03, 0x01, 0x22, 0x00]);
        buf
    }

    #[test]
    fn limits_match_the_typescript_constants() {
        assert_eq!(API_IMAGE_MAX_BASE64_SIZE, 5_242_880);
        assert_eq!(IMAGE_TARGET_RAW_SIZE, 3_932_160);
        assert_eq!(IMAGE_MAX_WIDTH, 2000);
        assert_eq!(IMAGE_MAX_HEIGHT, 2000);
    }

    #[test]
    fn format_file_size_matches_the_locked_copy() {
        // Same fixtures rust/mcp.rs and rust/tools/web_fetch.rs assert on.
        assert_eq!(format_file_size(12), "12 bytes");
        assert_eq!(format_file_size(2048), "2KB");
        assert_eq!(format_file_size(1024 * 1024 * 3 / 2), "1.5MB");
        assert_eq!(format_file_size(512), "512 bytes");
        assert_eq!(format_file_size(2048 * 1024), "2MB");
        assert_eq!(format_file_size(3 * 1024 * 1024 * 1024 / 2), "1.5GB");
        assert_eq!(format_file_size(0), "0 bytes");
        // toFixed(1) then strip a trailing ".0", so whole units lose the decimal:
        // 5MB + 1 byte is still 5MB to one decimal place.
        assert_eq!(format_file_size(5 * 1024 * 1024 + 1), "5MB");
    }

    #[test]
    fn magic_bytes_beat_the_claimed_extension() {
        assert_eq!(detect_image_format_from_buffer(&png(4, 4)), "image/png");
        assert_eq!(detect_image_format_from_buffer(&jpeg(4, 4)), "image/jpeg");
        assert_eq!(detect_image_format_from_buffer(&gif(4, 4)), "image/gif");
        let mut webp = b"RIFF\x00\x00\x00\x00WEBPVP8 ".to_vec();
        webp.extend_from_slice(&[0; 8]);
        assert_eq!(detect_image_format_from_buffer(&webp), "image/webp");
    }

    #[test]
    fn short_and_unknown_buffers_default_to_png() {
        assert_eq!(detect_image_format_from_buffer(&[]), "image/png");
        assert_eq!(detect_image_format_from_buffer(&[0x00, 0x01]), "image/png");
        assert_eq!(
            detect_image_format_from_buffer(&[0x00, 0x01, 0x02, 0x03, 0x04]),
            "image/png"
        );
        // RIFF without the WEBP tag is not a webp.
        assert_eq!(
            detect_image_format_from_buffer(b"RIFF\x00\x00\x00\x00AVI-----"),
            "image/png"
        );
        // RIFF too short to carry the WEBP tag still reads its 4-byte prefix.
        assert_eq!(
            detect_image_format_from_buffer(b"RIFF\x00\x00"),
            "image/png"
        );
    }

    #[test]
    fn base64_detection_uses_node_lenient_decoding() {
        let png_b64 = encode_base64(&png(8, 8));
        assert_eq!(detect_image_format_from_base64(&png_b64), "image/png");
        assert_eq!(detect_image_format_from_base64(""), "image/png");
        // Whitespace and padding are tolerated the way Buffer.from tolerates them.
        assert_eq!(
            detect_image_format_from_base64(&format!("  {png_b64}\n")),
            "image/png"
        );
    }

    #[test]
    fn header_dimensions_read_without_a_codec() {
        assert_eq!(
            read_image_header_dimensions(&png(1234, 567)),
            ImageHeaderDimensions {
                width: Some(1234),
                height: Some(567)
            }
        );
        assert_eq!(
            read_image_header_dimensions(&gif(320, 200)),
            ImageHeaderDimensions {
                width: Some(320),
                height: Some(200)
            }
        );
        assert_eq!(
            read_image_header_dimensions(&jpeg(1600, 900)),
            ImageHeaderDimensions {
                width: Some(1600),
                height: Some(900)
            }
        );
        // A truncated PNG header yields no dimensions rather than a wrong read.
        assert_eq!(
            read_image_header_dimensions(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A]),
            ImageHeaderDimensions {
                width: None,
                height: None
            }
        );
        // WebP is deliberately undecoded here; see the doc comment.
        let mut webp = b"RIFF\x00\x00\x00\x00WEBPVP8 ".to_vec();
        webp.extend_from_slice(&[0; 8]);
        assert_eq!(
            read_image_header_dimensions(&webp),
            ImageHeaderDimensions {
                width: None,
                height: None
            }
        );
    }

    #[test]
    fn dimension_clamp_follows_typescript_guard_order() {
        // Oversized width only: height rescales from it.
        assert_eq!(clamp_to_max_dimensions(4000, 2000), (2000, 1000));
        // Both oversized: the width pass runs first, then the height pass
        // re-shrinks the width — the ordering is observable in the result.
        assert_eq!(clamp_to_max_dimensions(4000, 4000), (2000, 2000));
        assert_eq!(clamp_to_max_dimensions(8000, 1000), (2000, 250));
        // Height-only oversize rescales the width, with Math.round's value
        // (node-checked: 1999*2000/2001 = 1998.0009... -> 1998).
        assert_eq!(clamp_to_max_dimensions(100, 4000), (50, 2000));
        assert_eq!(clamp_to_max_dimensions(1999, 2001), (1998, 2000));
        // In-bounds sizes are untouched.
        assert_eq!(clamp_to_max_dimensions(100, 100), (100, 100));
        // Exactly at the cap is not resized.
        assert_eq!(clamp_to_max_dimensions(2000, 2000), (2000, 2000));
    }

    #[test]
    fn needs_dimension_resize_and_no_processing_agree_with_the_caps() {
        assert!(needs_dimension_resize(2001, 1));
        assert!(needs_dimension_resize(1, 2001));
        assert!(!needs_dimension_resize(2000, 2000));

        assert!(image_needs_no_processing(
            IMAGE_TARGET_RAW_SIZE,
            IMAGE_MAX_WIDTH,
            IMAGE_MAX_HEIGHT
        ));
        assert!(!image_needs_no_processing(
            IMAGE_TARGET_RAW_SIZE + 1,
            10,
            10
        ));
        assert!(!image_needs_no_processing(10, IMAGE_MAX_WIDTH + 1, 10));
    }

    #[test]
    fn aggressive_target_derives_height_from_the_pre_clamp_width() {
        assert_eq!(aggressive_compression_target(2000, 1500), (1000, 750));
        // Width already under 1000 stays put, so the height is unchanged.
        assert_eq!(aggressive_compression_target(800, 600), (800, 600));
        // Zero width: legacy's max(width,1) guards the divide, and the
        // numerator is 600*min(0,1000)=0, so the height collapses to 0 too.
        assert_eq!(aggressive_compression_target(0, 600), (0, 0));
    }

    #[test]
    fn base64_size_is_exact_ceiling_not_a_float_approximation() {
        assert_eq!(base64_size_of(0), 0);
        assert_eq!(base64_size_of(3), 4);
        assert_eq!(base64_size_of(1), 2); // ceil(1.333)
        assert_eq!(base64_size_of(2), 3); // ceil(2.667)
        assert_eq!(base64_size_of(3_932_160), 5_242_880);
        assert_eq!(base64_size_of(5_242_880), 6_990_507);
    }

    #[test]
    fn empty_buffer_is_rejected_before_anything_else() {
        assert_eq!(
            ensure_not_empty(&[]).unwrap_err().to_string(),
            "Image file is empty (0 bytes)"
        );
        assert!(ensure_not_empty(&[0x00]).is_ok());
    }

    #[test]
    fn headless_fallback_passes_small_images_through_untouched() {
        let buffer = png(10, 10);
        let size = buffer.len();
        assert_eq!(
            headless_fallback(&buffer, size),
            FallbackOutcome::PassThrough {
                media_type_ext: "png".to_string(),
                base64_size: base64_size_of(size),
            }
        );
    }

    #[test]
    fn oversized_png_is_refused_even_when_under_the_size_cap() {
        // 4000x100 at 5KB raw: tiny file, oversized pixels. This is the case a
        // pure size check wrongly lets through.
        let buffer = png(4000, 100);
        assert!(png_exceeds_dimension_caps(&buffer));
        let FallbackOutcome::Reject { message } = headless_fallback(&buffer, 5_000) else {
            panic!("an oversized PNG must not pass through");
        };
        assert_eq!(
            message,
            "Unable to resize image — dimensions exceed the 2000x2000px limit and image processing failed. Please resize the image to reduce its pixel dimensions."
        );
    }

    #[test]
    fn oversized_image_over_the_api_cap_reports_both_sizes() {
        let buffer = jpeg(64, 64);
        let raw = API_IMAGE_MAX_BASE64_SIZE + 1;
        let FallbackOutcome::Reject { message } = headless_fallback(&buffer, raw) else {
            panic!("a >5MB base64 payload must be refused");
        };
        assert_eq!(
            message,
            format!(
                "Unable to resize image ({} raw, {} base64). The image exceeds the 5MB API limit and compression failed. Please resize the image manually or use a smaller image.",
                format_file_size(raw),
                format_file_size(base64_size_of(raw)),
            )
        );
        // Pin the human-readable sizes literally, so a formatter change cannot
        // slip a different error string past this test unnoticed. node-checked:
        // 5242881 -> "5MB", its base64 6990508 -> "6.7MB".
        assert!(message.contains("5MB raw"), "got: {message}");
        assert!(message.contains("6.7MB base64"), "got: {message}");
    }

    #[test]
    fn error_codes_take_priority_over_message_matching() {
        assert_eq!(
            classify_image_error(Some("MODULE_NOT_FOUND"), "anything"),
            error_type::MODULE_LOAD
        );
        assert_eq!(
            classify_image_error(Some("ERR_DLOPEN_FAILED"), "anything"),
            error_type::MODULE_LOAD
        );
        assert_eq!(
            classify_image_error(Some("EACCES"), "anything"),
            error_type::PERMISSION
        );
        assert_eq!(
            classify_image_error(Some("ENOMEM"), "anything"),
            error_type::MEMORY
        );
        // An unrecognised code falls through to the message rules.
        assert_eq!(
            classify_image_error(Some("E_WEIRD"), "Input buffer has corrupt header"),
            error_type::PROCESSING
        );
    }

    #[test]
    fn error_message_rules_are_ordered_and_specific() {
        assert_eq!(
            classify_image_error(None, "Native image processor module not available"),
            error_type::MODULE_LOAD
        );
        assert_eq!(
            classify_image_error(None, "Unsupported image format"),
            error_type::UNKNOWN,
            "the TypeScript needle is lowercase 'unsupported image format'"
        );
        assert_eq!(
            classify_image_error(None, "unsupported image format"),
            error_type::PROCESSING
        );
        assert_eq!(
            classify_image_error(None, "VipsJpeg: premature end"),
            error_type::PROCESSING,
            "processing precedes the Vips bucket"
        );
        assert_eq!(
            classify_image_error(None, "image dimensions exceed pixel limit"),
            error_type::PIXEL_LIMIT
        );
        assert_eq!(
            classify_image_error(None, "Cannot allocate memory"),
            error_type::MEMORY
        );
        assert_eq!(
            classify_image_error(None, "request timed out"),
            error_type::TIMEOUT
        );
        assert_eq!(
            classify_image_error(None, "VipsPng: bad stream"),
            error_type::VIPS
        );
        assert_eq!(
            classify_image_error(None, "something else"),
            error_type::UNKNOWN
        );
    }

    #[test]
    fn hash_string_reproduces_djb2_over_utf16() {
        assert_eq!(hash_string(""), 5381);
        assert_eq!(hash_string("a"), node_hash("a"));
        // Reference values come from the TypeScript implementation run under
        // node; see scripts/hash-ref.js equivalent in PROGRESS notes.
        assert_eq!(hash_string("image too large"), node_hash("image too large"));
        assert_eq!(
            hash_string("Native image processor module not available"),
            node_hash("Native image processor module not available")
        );
        // Non-BMP text must hash over its surrogate pair, not one code point.
        assert_eq!(hash_string("\u{1F600}"), node_hash("\u{1F600}"));
        // The surrogate form is what makes this differ from a char-wise loop.
        assert_ne!(hash_string("\u{1F600}"), djb2_over_chars("\u{1F600}"));
    }

    /// Independent djb2 written the way the TypeScript does, for cross-checking.
    fn node_hash(value: &str) -> u32 {
        let mut hash: u32 = 5381;
        for unit in value.encode_utf16() {
            hash = hash
                .wrapping_shl(5)
                .wrapping_add(hash)
                .wrapping_add(u32::from(unit));
        }
        hash
    }

    /// The wrong implementation, asserted against so the UTF-16 choice is
    /// visible rather than assumed.
    fn djb2_over_chars(value: &str) -> u32 {
        let mut hash: u32 = 5381;
        for ch in value.chars() {
            hash = hash
                .wrapping_shl(5)
                .wrapping_add(hash)
                .wrapping_add(ch as u32);
        }
        hash
    }

    #[test]
    fn metadata_text_reports_source_only_when_dimensions_are_missing() {
        let dims = ImageDimensions::default();
        assert_eq!(
            create_image_metadata_text(&dims, Some("/tmp/a.png")).map(String::from),
            Some("[Image source: /tmp/a.png]".to_string())
        );
        assert_eq!(create_image_metadata_text(&dims, None), None);
    }

    #[test]
    fn metadata_text_is_silent_when_nothing_was_resized() {
        let dims = ImageDimensions {
            original_width: Some(100),
            original_height: Some(50),
            display_width: Some(100),
            display_height: Some(50),
        };
        assert_eq!(create_image_metadata_text(&dims, None), None);
        assert_eq!(
            create_image_metadata_text(&dims, Some("x.png")).map(String::from),
            Some("[Image: source: x.png]".to_string())
        );
    }

    #[test]
    fn metadata_text_carries_the_coordinate_scale_factor() {
        let dims = ImageDimensions {
            original_width: Some(4000),
            original_height: Some(2000),
            display_width: Some(2000),
            display_height: Some(1000),
        };
        assert_eq!(
            create_image_metadata_text(&dims, None).map(String::from),
            Some(
                "[Image: original 4000x2000, displayed at 2000x1000. Multiply coordinates by 2.00 to map to original image.]"
                    .to_string()
            )
        );
    }

    #[test]
    fn scale_factor_matches_javascript_tofixed_on_the_tricky_ratios() {
        // Each expected string is what `(o/d).toFixed(2)` prints in node.
        // 2675/1000: the double is 2.6749999…, so it rounds DOWN to 2.67 even
        // though the literal "2.675" looks like a tie.
        assert_eq!(to_fixed_two_ratio(2675, 1000), "2.67");
        // 0.125 (2000/16000): a true midpoint; V8's toFixed goes up where
        // Rust's {:.2} would go to even.
        assert_eq!(to_fixed_two_ratio(2000, 16000), "0.13");
        // 2.125 (4250/2000): the real-world odd-eighth a screenshot can hit.
        assert_eq!(to_fixed_two_ratio(4250, 2000), "2.13");
        // A non-tie that Rust and JS agree on.
        assert_eq!(to_fixed_two_ratio(1234, 567), "2.18");
    }

    #[test]
    fn zero_display_dimensions_do_not_divide() {
        let dims = ImageDimensions {
            original_width: Some(10),
            original_height: Some(10),
            display_width: Some(0),
            display_height: Some(5),
        };
        assert_eq!(
            create_image_metadata_text(&dims, Some("p")).map(String::from),
            Some("[Image source: p]".to_string())
        );
        assert_eq!(create_image_metadata_text(&dims, None), None);
    }

    // -- helpers ------------------------------------------------------------

    // -- fake codec ---------------------------------------------------------
    //
    // The pixel layer is injected (see `ImageCodec`), so these tests script the
    // *sizes* the codec reports and assert on the sequence of encode requests
    // the policy emitted. That is the whole point of the split: the branch
    // order, geometry and quality ladder are pinned here without real pixels.
    // `NativeImageCodec` has its own tests below that exercise real encode and
    // decode work.

    struct FakeCodec {
        metadata: Result<CodecMetadata, CodecFailure>,
        /// One entry per `encode` call: `Ok(len)` returns a buffer of that
        /// size, `Err` makes the call throw.
        outputs: Vec<Result<usize, CodecFailure>>,
        calls: Vec<EncodeRequest>,
    }

    impl FakeCodec {
        fn new(metadata: CodecMetadata, outputs: Vec<usize>) -> Self {
            FakeCodec {
                metadata: Ok(metadata),
                outputs: outputs.into_iter().map(Ok).collect(),
                calls: Vec::new(),
            }
        }

        fn throwing(metadata: CodecMetadata, failure: CodecFailure, attempts: usize) -> Self {
            FakeCodec {
                metadata: Ok(metadata),
                outputs: (0..attempts).map(|_| Err(failure.clone())).collect(),
                calls: Vec::new(),
            }
        }

        /// A codec whose `metadata()` itself fails — what `getImageProcessor()`
        /// throwing looks like when no native processor is linked at all.
        fn no_processor(failure: CodecFailure) -> Self {
            FakeCodec {
                metadata: Err(failure),
                outputs: Vec::new(),
                calls: Vec::new(),
            }
        }

        /// A buffer that is over the raw budget, for "this attempt failed".
        const OVER: usize = IMAGE_TARGET_RAW_SIZE + 1;
        const UNDER: usize = 1_000;
        /// Bytes too large for a compression budget, so `FakeCodec::UNDER`
        /// (1000) can sit under it while the input still sits over it.
        const BIG: usize = 5_000;
    }

    impl ImageCodec for FakeCodec {
        fn metadata(&mut self) -> Result<CodecMetadata, CodecFailure> {
            match &self.metadata {
                Ok(metadata) => Ok(metadata.clone()),
                Err(failure) => Err(failure.clone()),
            }
        }

        fn encode(&mut self, request: &EncodeRequest) -> Result<Vec<u8>, CodecFailure> {
            let index = self.calls.len();
            self.calls.push(*request);
            match self.outputs.get(index) {
                Some(Ok(size)) => Ok(vec![0xAA; *size]),
                Some(Err(failure)) => Err(failure.clone()),
                // Running out of script is a test failure, not a policy
                // branch: it means more attempts happened than expected.
                None => panic!(
                    "codec.encode called {} times, script has {}",
                    index + 1,
                    self.outputs.len()
                ),
            }
        }
    }

    fn meta(width: u32, height: u32, format: &str) -> CodecMetadata {
        CodecMetadata {
            width: Some(width),
            height: Some(height),
            format: Some(format.to_string()),
        }
    }

    fn module_missing() -> CodecFailure {
        CodecFailure {
            code: Some("ERR_MODULE_NOT_FOUND".to_string()),
            message: "Cannot find module 'sharp'".to_string(),
        }
    }

    /// The 4/3-laden `maxBytes` conversions, checked against `node` output.
    #[test]
    fn token_budget_conversion_keeps_both_floors() {
        // bun-checked: floor(floor(tokens/0.125) * 0.75)
        assert_eq!(token_limit_to_max_bytes(100_000), 600_000);
        assert_eq!(token_limit_to_max_bytes(250_000), 1_500_000);
        assert_eq!(token_limit_to_max_bytes(12_345), 74_070);
        assert_eq!(token_limit_to_max_bytes(1), 6);
        assert_eq!(token_limit_to_max_bytes(7), 42);
        // A single fused multiply would give 6.25 -> 6 and 43.75 -> 43; the
        // two floors are what make 7 tokens cost 42 bytes and not 43.
        assert_eq!(token_limit_to_max_bytes(8), 48);
    }

    #[test]
    fn an_empty_image_fails_before_the_codec_is_touched() {
        let mut codec = FakeCodec::new(meta(10, 10, "png"), vec![]);
        let failure =
            maybe_resize_and_downsample_image_buffer(&mut codec, &[], 0, "png").unwrap_err();
        assert!(codec.calls.is_empty());
        assert_eq!(
            failure.kind,
            ResizeFailureKind::Error(ImageResizeError("Image file is empty (0 bytes)".into()))
        );
    }

    #[test]
    fn metadata_without_dimensions_and_small_enough_passes_straight_through() {
        let mut codec = FakeCodec::new(
            CodecMetadata {
                width: None,
                height: None,
                format: Some("jpg".to_string()),
            },
            vec![],
        );
        let buffer = png(9, 9);
        let result =
            maybe_resize_and_downsample_image_buffer(&mut codec, &buffer, buffer.len(), "jpeg")
                .unwrap();
        assert_eq!(result.buffer, buffer);
        // 'jpg' normalises to 'jpeg', and the claimed extension is ignored
        // because metadata.format won.
        assert_eq!(result.media_type, "jpeg");
        assert_eq!(result.dimensions, None);
        assert!(codec.calls.is_empty());
    }

    #[test]
    fn metadata_without_dimensions_but_oversized_jumps_straight_to_jpeg80() {
        let mut codec = FakeCodec::new(CodecMetadata::default(), vec![FakeCodec::UNDER]);
        let buffer = png(9, 9);
        let result = maybe_resize_and_downsample_image_buffer(
            &mut codec,
            &buffer,
            IMAGE_TARGET_RAW_SIZE + 1,
            "png",
        )
        .unwrap();
        assert_eq!(
            codec.calls,
            vec![EncodeRequest {
                resize: None,
                format: EncodeFormat::Jpeg { quality: 80 },
            }]
        );
        assert_eq!(result.media_type, "jpeg");
        assert_eq!(result.dimensions, None);
    }

    #[test]
    fn an_image_that_just_works_never_reaches_the_codec() {
        let mut codec = FakeCodec::new(meta(1200, 900, "png"), vec![]);
        let buffer = png(1200, 900);
        let result =
            maybe_resize_and_downsample_image_buffer(&mut codec, &buffer, buffer.len(), "png")
                .unwrap();
        assert_eq!(result.buffer, buffer);
        assert_eq!(result.media_type, "png");
        assert!(codec.calls.is_empty());
        assert_eq!(
            result.dimensions,
            Some(ImageDimensions {
                original_width: Some(1200),
                original_height: Some(900),
                display_width: Some(1200),
                display_height: Some(900),
            })
        );
    }

    #[test]
    fn in_bounds_png_oversized_tries_palette_png_first_and_keeps_pixels() {
        let mut codec = FakeCodec::new(meta(1500, 1200, "png"), vec![FakeCodec::UNDER]);
        let buffer = png(1500, 1200);
        let result = maybe_resize_and_downsample_image_buffer(
            &mut codec,
            &buffer,
            IMAGE_TARGET_RAW_SIZE + 1,
            "png",
        )
        .unwrap();
        assert_eq!(
            codec.calls,
            vec![EncodeRequest {
                resize: None,
                format: EncodeFormat::Png {
                    palette: true,
                    colors: None
                },
            }]
        );
        assert_eq!(result.media_type, "png");
        // Full resolution survives, so display == original.
        assert_eq!(
            result
                .dimensions
                .map(|d| (d.display_width, d.display_height)),
            Some((Some(1500), Some(1200)))
        );
    }

    #[test]
    fn in_bounds_jpeg_oversized_skips_png_and_walks_the_quality_ladder() {
        // A JPEG source gets no PNG attempt at all; the ladder's third step
        // (q40) is the one that fits.
        let mut codec = FakeCodec::new(
            meta(1500, 1200, "jpeg"),
            vec![FakeCodec::OVER, FakeCodec::OVER, FakeCodec::UNDER],
        );
        let buffer = jpeg(1500, 1200);
        let result = maybe_resize_and_downsample_image_buffer(
            &mut codec,
            &buffer,
            IMAGE_TARGET_RAW_SIZE + 1,
            "jpeg",
        )
        .unwrap();
        assert_eq!(
            codec.calls,
            vec![
                EncodeRequest::jpeg(80),
                EncodeRequest::jpeg(60),
                EncodeRequest::jpeg(40),
            ],
            "a JPEG source must not spend an attempt on PNG palette"
        );
        assert_eq!(result.media_type, "jpeg");
    }

    #[test]
    fn png_quality_ladder_runs_after_palette_fails_and_reports_the_winning_step() {
        let mut codec = FakeCodec::new(
            meta(1500, 1200, "png"),
            vec![
                FakeCodec::OVER,  // palette png
                FakeCodec::OVER,  // jpeg 80
                FakeCodec::OVER,  // jpeg 60
                FakeCodec::OVER,  // jpeg 40
                FakeCodec::UNDER, // jpeg 20
            ],
        );
        let buffer = png(1500, 1200);
        let result = maybe_resize_and_downsample_image_buffer(
            &mut codec,
            &buffer,
            IMAGE_TARGET_RAW_SIZE + 1,
            "png",
        )
        .unwrap();
        assert_eq!(
            codec.calls,
            vec![
                EncodeRequest {
                    resize: None,
                    format: EncodeFormat::Png {
                        palette: true,
                        colors: None
                    }
                },
                EncodeRequest::jpeg(80),
                EncodeRequest::jpeg(60),
                EncodeRequest::jpeg(40),
                EncodeRequest::jpeg(20),
            ]
        );
        assert_eq!(result.media_type, "jpeg");
    }

    #[test]
    fn quality_ladder_exhausted_falls_through_to_the_clamped_resize() {
        // Every in-bounds attempt is over budget, so the resize path runs even
        // though the dimensions were already legal.
        let mut codec = FakeCodec::new(
            meta(1500, 1200, "jpeg"),
            vec![
                FakeCodec::OVER,
                FakeCodec::OVER,
                FakeCodec::OVER,
                FakeCodec::OVER,  // ladder
                FakeCodec::UNDER, // resize 1500x1200 (clamp is a no-op here)
            ],
        );
        let buffer = jpeg(1500, 1200);
        let result = maybe_resize_and_downsample_image_buffer(
            &mut codec,
            &buffer,
            IMAGE_TARGET_RAW_SIZE + 1,
            "jpeg",
        )
        .unwrap();
        assert_eq!(
            codec.calls.last(),
            Some(&EncodeRequest::resized(1500, 1200))
        );
        // Format preserved: the resized bytes go out under the source type.
        assert_eq!(result.media_type, "jpeg");
        assert_eq!(result.debug_lines, vec!["Resizing to 1500x1200"]);
        assert_eq!(
            result.dimensions,
            Some(ImageDimensions {
                original_width: Some(1500),
                original_height: Some(1200),
                display_width: Some(1500),
                display_height: Some(1200),
            })
        );
    }

    #[test]
    fn oversized_dimensions_clamp_before_the_resize_request() {
        let mut codec = FakeCodec::new(meta(4000, 2000, "png"), vec![FakeCodec::UNDER]);
        let buffer = png(4000, 2000);
        let result =
            maybe_resize_and_downsample_image_buffer(&mut codec, &buffer, buffer.len() + 1, "png")
                .unwrap();
        assert_eq!(codec.calls, vec![EncodeRequest::resized(2000, 1000)]);
        assert_eq!(result.debug_lines, vec!["Resizing to 2000x1000"]);
        assert_eq!(
            result.dimensions,
            Some(ImageDimensions {
                original_width: Some(4000),
                original_height: Some(2000),
                display_width: Some(2000),
                display_height: Some(1000),
            })
        );
    }

    #[test]
    fn after_resize_still_oversized_png_gets_palette_then_ladder_then_the_last_resort() {
        // 2400x3000 clamps to 2000x2500 then to 1600x2000 — the two-pass order
        // is visible in the geometry each attempt asks for (bun-checked).
        let mut codec = FakeCodec::new(
            meta(2400, 3000, "png"),
            vec![
                FakeCodec::OVER,  // resize 1600x2000
                FakeCodec::OVER,  // png palette at 1600x2000
                FakeCodec::OVER,  // jpeg 80
                FakeCodec::OVER,  // jpeg 60
                FakeCodec::OVER,  // jpeg 40
                FakeCodec::OVER,  // jpeg 20
                FakeCodec::UNDER, // aggressive 1000x1250 q20
            ],
        );
        let buffer = png(2400, 3000);
        let result =
            maybe_resize_and_downsample_image_buffer(&mut codec, &buffer, buffer.len() + 1, "png")
                .unwrap();
        assert_eq!(clamp_to_max_dimensions(2400, 3000), (1600, 2000));
        let formats: Vec<(Option<(u32, u32)>, EncodeFormat)> =
            codec.calls.iter().map(|c| (c.resize, c.format)).collect();
        assert_eq!(
            formats,
            vec![
                (Some((1600, 2000)), EncodeFormat::Original),
                (
                    Some((1600, 2000)),
                    EncodeFormat::Png {
                        palette: true,
                        colors: None
                    }
                ),
                (Some((1600, 2000)), EncodeFormat::Jpeg { quality: 80 }),
                (Some((1600, 2000)), EncodeFormat::Jpeg { quality: 60 }),
                (Some((1600, 2000)), EncodeFormat::Jpeg { quality: 40 }),
                (Some((1600, 2000)), EncodeFormat::Jpeg { quality: 20 }),
                // The last resort caps width at 1000 and re-derives the height
                // from the *pre-cap* 1600, giving 1250 — not 1000.
                (Some((1000, 1250)), EncodeFormat::Jpeg { quality: 20 }),
            ]
        );
        assert_eq!(result.media_type, "jpeg");
        assert_eq!(
            result.dimensions,
            Some(ImageDimensions {
                original_width: Some(2400),
                original_height: Some(3000),
                display_width: Some(1000),
                display_height: Some(1250),
            })
        );
        assert_eq!(
            result.debug_lines,
            vec![
                "Resizing to 1600x2000".to_string(),
                "Still too large, compressing with JPEG".to_string(),
                format!("JPEG compressed buffer size: {}", FakeCodec::UNDER),
            ]
        );
    }

    /// Bytes with the given header padded to `len`, so a test can hand
    /// `compress_image_buffer` an image that is genuinely over its budget.
    /// Magic-byte detection and header reads only look at the prefix.
    fn padded(prefix: Vec<u8>, len: usize) -> Vec<u8> {
        let mut buffer = prefix;
        buffer.resize(len.max(buffer.len()), 0x11);
        buffer
    }

    #[test]
    fn a_codec_that_throws_falls_back_to_the_raw_bytes_with_a_detected_type() {
        let mut codec = FakeCodec::no_processor(module_missing());
        let buffer = png(10, 10);
        let failure =
            maybe_resize_and_downsample_image_buffer(&mut codec, &buffer, buffer.len(), "png")
                .unwrap_err();
        // metadata() threw, so no encode was attempted.
        assert!(codec.calls.is_empty());
        assert_eq!(
            failure.kind,
            ResizeFailureKind::Fallback {
                buffer: buffer.clone(),
                media_type_ext: "png".to_string(),
            }
        );
        assert_eq!(
            failure.analytics,
            ResizeAudit {
                original_size_bytes: buffer.len(),
                error_type: error_type::MODULE_LOAD,
                error_message_hash: hash_string("Cannot find module 'sharp'"),
                base64_size_bytes: Some(base64_size_of(buffer.len())),
                max_bytes: None,
            }
        );
    }

    #[test]
    fn an_encode_that_throws_mid_policy_still_reaches_the_fallback() {
        // Oversized JPEG: the clamp is a no-op on the size check, the resize
        // attempt throws, and because `overDim` reads PNG headers only the raw
        // bytes still go out under the detected type.
        let mut codec = FakeCodec::throwing(
            meta(4000, 100, "jpeg"),
            CodecFailure {
                code: None,
                message: "unsupported image format".to_string(),
            },
            1,
        );
        let buffer = jpeg(4000, 100);
        let failure =
            maybe_resize_and_downsample_image_buffer(&mut codec, &buffer, buffer.len(), "jpeg")
                .unwrap_err();
        assert_eq!(codec.calls, vec![EncodeRequest::resized(2000, 50)]);
        assert_eq!(
            failure.kind,
            ResizeFailureKind::Fallback {
                buffer: buffer.clone(),
                media_type_ext: "jpeg".to_string(),
            }
        );
        assert_eq!(failure.analytics.error_type, error_type::PROCESSING);
    }

    #[test]
    fn a_codec_that_throws_on_an_oversized_png_is_an_error_not_a_fallback() {
        let buffer = png(4000, 100);
        let mut codec = FakeCodec::no_processor(module_missing());
        let failure =
            maybe_resize_and_downsample_image_buffer(&mut codec, &buffer, buffer.len(), "png")
                .unwrap_err();
        let ResizeFailureKind::Error(error) = failure.kind else {
            panic!("an oversized PNG must never fall back to raw bytes");
        };
        assert_eq!(
            error.to_string(),
            "Unable to resize image — dimensions exceed the 2000x2000px limit and image processing failed. Please resize the image to reduce its pixel dimensions."
        );
        assert_eq!(failure.analytics.base64_size_bytes, None);
    }

    #[test]
    fn compress_returns_untouched_bytes_when_already_under_budget() {
        let mut codec = FakeCodec::new(meta(50, 50, "png"), vec![]);
        let buffer = png(50, 50);
        let result = compress_image_buffer(&mut codec, &buffer, 1024, Some("image/png")).unwrap();
        assert!(codec.calls.is_empty());
        assert_eq!(result.base64, encode_base64(&buffer));
        assert_eq!(result.media_type, "image/png");
        assert_eq!(result.original_size, buffer.len());
    }

    #[test]
    fn compress_walks_the_scaling_ladder_in_the_source_format() {
        // bun-checked geometries for a 1333x750 PNG: 1333x750, 1000x563,
        // 667x375, 333x188.
        let mut codec = FakeCodec::new(
            meta(1333, 750, "png"),
            vec![FakeCodec::OVER, FakeCodec::OVER, FakeCodec::UNDER],
        );
        let buffer = padded(png(1333, 750), FakeCodec::BIG);
        let budget = 4_000;
        let result =
            compress_image_buffer(&mut codec, &buffer, budget, Some("image/jpeg")).unwrap();
        assert_eq!(
            codec.calls,
            vec![
                EncodeRequest::resized_png(1333, 750, None),
                EncodeRequest::resized_png(1000, 563, None),
                EncodeRequest::resized_png(667, 375, None),
            ]
        );
        // The metadata format wins over the caller's claimed media type.
        assert_eq!(result.media_type, "image/png");
        assert_eq!(result.original_size, buffer.len());
    }

    #[test]
    fn compress_falls_from_the_ladder_to_palette_png_then_jpeg() {
        let mut codec = FakeCodec::new(
            meta(2001, 1001, "png"),
            vec![
                FakeCodec::OVER,
                FakeCodec::OVER,
                FakeCodec::OVER,
                FakeCodec::OVER,  // 2001x1001..500x250
                FakeCodec::OVER,  // palette 800x800 / 64 colours
                FakeCodec::UNDER, // jpeg 600x600 q50
            ],
        );
        let buffer = padded(png(2001, 1001), FakeCodec::BIG);
        let result = compress_image_buffer(&mut codec, &buffer, 4_000, None).unwrap();
        let geometries: Vec<Option<(u32, u32)>> = codec.calls.iter().map(|c| c.resize).collect();
        assert_eq!(
            geometries,
            vec![
                Some((2001, 1001)),
                Some((1501, 751)),
                Some((1001, 501)),
                Some((500, 250)),
                Some((800, 800)),
                Some((600, 600)),
            ]
        );
        assert_eq!(
            codec.calls.iter().map(|c| c.format).collect::<Vec<_>>(),
            vec![
                EncodeFormat::Png {
                    palette: true,
                    colors: None
                },
                EncodeFormat::Png {
                    palette: true,
                    colors: None
                },
                EncodeFormat::Png {
                    palette: true,
                    colors: None
                },
                EncodeFormat::Png {
                    palette: true,
                    colors: None
                },
                // The palette branch is the only one that names a colour count.
                EncodeFormat::Png {
                    palette: true,
                    colors: Some(64)
                },
                EncodeFormat::Jpeg { quality: 50 },
            ]
        );
        assert_eq!(result.media_type, "image/jpeg");
    }

    #[test]
    fn compress_last_resort_is_a_400px_q20_jpeg_even_when_still_over_budget() {
        // Legacy returns the ultra-compressed JPEG unconditionally: fitting the
        // budget is best-effort, not a precondition for success.
        let mut codec = FakeCodec::new(
            meta(100, 100, "gif"),
            // ladder x4, no palette arm (not PNG), q50@600, then the q20@400
            // last resort.
            vec![FakeCodec::OVER; 6],
        );
        let buffer = padded(gif(100, 100), FakeCodec::BIG);
        let result = compress_image_buffer(&mut codec, &buffer, 4_000, Some("image/gif")).unwrap();
        assert_eq!(
            codec.calls,
            vec![
                // 'gif' hits applyFormatOptimizations' default arm: resized,
                // but re-encoded in the source format (i.e. not forced to PNG).
                EncodeRequest::resized(100, 100),
                EncodeRequest::resized(75, 75),
                EncodeRequest::resized(50, 50),
                EncodeRequest::resized(25, 25),
                // No palette arm (not PNG), then q50 at 600px, then q20 at 400.
                EncodeRequest::resized_jpeg(600, 600, 50),
                EncodeRequest::resized_jpeg(400, 400, 20),
            ]
        );
        assert_eq!(result.media_type, "image/jpeg");
        assert_eq!(result.original_size, FakeCodec::BIG);
    }

    #[test]
    fn compress_treats_a_missing_geometry_as_the_2000px_cap() {
        let mut codec = FakeCodec::new(
            CodecMetadata {
                width: None,
                height: Some(0),
                format: Some("jpeg".to_string()),
            },
            vec![FakeCodec::UNDER],
        );
        let buffer = padded(jpeg(10, 10), FakeCodec::BIG);
        compress_image_buffer(&mut codec, &buffer, 4_000, None).unwrap();
        assert_eq!(
            codec.calls,
            vec![EncodeRequest::resized_jpeg(2000, 2000, 80)],
            "`width || 2000` and `height || 2000`, and a zero is falsy in JS"
        );
    }

    #[test]
    fn compress_defaults_each_missing_axis_separately() {
        // width known, height missing: `width || 2000` and `height || 2000`
        // are independent, so the first attempt is 1200x2000 and not a square.
        let mut codec = FakeCodec::new(
            CodecMetadata {
                width: Some(1200),
                height: None,
                format: Some("png".to_string()),
            },
            vec![FakeCodec::UNDER],
        );
        let buffer = padded(png(10, 10), FakeCodec::BIG);
        compress_image_buffer(&mut codec, &buffer, 4_000, None).unwrap();
        assert_eq!(
            codec.calls,
            vec![EncodeRequest::resized_png(1200, 2000, None)]
        );
    }

    #[test]
    fn compress_failure_under_budget_returns_detected_magic_bytes_not_the_claimed_type() {
        let mut codec = FakeCodec {
            metadata: Err(CodecFailure {
                code: None,
                message: "Input buffer has corrupt header".to_string(),
            }),
            outputs: vec![],
            calls: Vec::new(),
        };
        let buffer = gif(20, 20);
        let result = compress_image_buffer(&mut codec, &buffer, 4_000, Some("image/png")).unwrap();
        assert_eq!(result.media_type, "image/gif");
        assert_eq!(result.base64, encode_base64(&buffer));
    }

    #[test]
    fn compress_failure_over_budget_is_an_error_naming_both_sizes() {
        let mut codec = FakeCodec::no_processor(CodecFailure {
            code: None,
            message: "VipsPng: bad stream".to_string(),
        });
        // bun-checked: formatFileSize(5000) = "4.9KB", formatFileSize(4000) = "3.9KB".
        let buffer = padded(png(10, 10), FakeCodec::BIG);
        let failure =
            compress_image_buffer(&mut codec, &buffer, 4_000, Some("image/png")).unwrap_err();
        assert_eq!(
            failure.error.to_string(),
            "Unable to compress image (4.9KB) to fit within 3.9KB. Please use a smaller image."
        );
        assert_eq!(failure.analytics.error_type, error_type::VIPS);
        assert_eq!(failure.analytics.original_size_bytes, FakeCodec::BIG);
        assert_eq!(failure.analytics.max_bytes, Some(4_000));
        assert_eq!(failure.analytics.base64_size_bytes, None);
    }

    #[test]
    fn a_block_survives_the_fallback_path_with_its_bytes_untouched() {
        let buffer = png(12, 34);
        let block = Base64ImageBlock {
            media_type: "image/png".to_string(),
            data: encode_base64(&buffer),
        };
        let mut codec = FakeCodec::no_processor(module_missing());
        let out = maybe_resize_and_downsample_image_block(&mut codec, &block).unwrap();
        assert_eq!(out.block, block);
        assert_eq!(out.dimensions, None);
    }

    #[test]
    fn a_resized_block_reports_the_scale_factor_the_metadata_text_wants() {
        let buffer = png(4000, 2000);
        let block = Base64ImageBlock {
            media_type: "image/png".to_string(),
            data: encode_base64(&buffer),
        };
        let mut codec = FakeCodec::new(meta(4000, 2000, "png"), vec![FakeCodec::UNDER]);
        let out = maybe_resize_and_downsample_image_block(&mut codec, &block).unwrap();
        assert_eq!(
            out.dimensions,
            Some(ImageDimensions {
                original_width: Some(4000),
                original_height: Some(2000),
                display_width: Some(2000),
                display_height: Some(1000),
            })
        );
        assert_eq!(out.block.media_type, "image/png");
        assert_eq!(
            decode_base64_lenient(&out.block.data).unwrap().len(),
            FakeCodec::UNDER
        );
    }

    #[test]
    fn base64_roundtrips_against_node_padding_rules() {
        for len in 0..8usize {
            let data: Vec<u8> = (0..len as u8).collect();
            let text = encode_base64(&data);
            assert_eq!(text.len(), len.div_ceil(3) * 4);
            assert_eq!(decode_base64_lenient(&text).unwrap_or_default(), data);
        }
        // bun-checked: Buffer.from('QUJDRA==','base64').toString('base64')
        assert_eq!(encode_base64(b"ABCDE"), "QUJDREU=");
    }

    /// `decode_base64_lenient` is the shared "what does `Buffer.from(x,'base64')`
    /// do" rule, and `mcp.rs` now depends on it for every binary MCP payload.
    /// Each expectation is a `Buffer.from` capture from Node 24.19 / Bun 1.4.0
    /// (they agree on all of these):
    ///
    /// ```text
    /// 'AAEC'   -> 000102       'AAE'    -> 0001     'A'      -> (empty)
    /// 'AA!EC'  -> 000102       'AAEC-_' -> 000102fb '%%%%'   -> (empty)
    /// 'AA=E'   -> 00           '=AAA'   -> (empty)  'AA-A'   -> 000f80
    /// 'AA_A'   -> 000fc0       'AAA='   -> 0000     'AAEC A' -> 000102
    /// ```
    #[test]
    fn lenient_decoder_matches_node_buffer_from() {
        for (input, expected) in [
            ("AAEC", vec![0x00, 0x01, 0x02]),
            ("AAE", vec![0x00, 0x01]),
            ("A", vec![]),
            ("", vec![]),
            ("AA!EC", vec![0x00, 0x01, 0x02]),
            ("AAEC A", vec![0x00, 0x01, 0x02]),
            // URL-safe spellings are the SAME sextets as '+' and '/'.
            ("AA-A", vec![0x00, 0x0f, 0x80]),
            ("AA_A", vec![0x00, 0x0f, 0xc0]),
            ("AAEC-_", vec![0x00, 0x01, 0x02, 0xfb]),
            // The first '=' ends the data; a lone leftover sextet yields nothing.
            ("AA=E", vec![0x00]),
            ("AAA=", vec![0x00, 0x00]),
            ("=AAA", vec![]),
            ("%%%%", vec![]),
        ] {
            assert_eq!(
                decode_base64_lenient(input).unwrap_or_default(),
                expected,
                "{input:?}"
            );
        }
    }

    // -- native codec -------------------------------------------------------
    //
    // Fixtures are generated in memory with the same `image` encoders the codec
    // uses for output, so these tests need no files and no network. They pin
    // the *behaviour* the trait promises — decoded format, fit-inside geometry,
    // round-trippable output — not sharp's exact bytes.

    use image::codecs::gif::GifEncoder as FixtureGifEncoder;
    use image::codecs::jpeg::JpegEncoder as FixtureJpegEncoder;
    use image::codecs::png::PngEncoder as FixturePngEncoder;
    use image::codecs::webp::WebPEncoder as FixtureWebPEncoder;
    use image::{
        ExtendedColorType as FixtureColorType, ImageEncoder as _, Rgb, RgbImage, Rgba, RgbaImage,
    };

    fn rgba_gradient(width: u32, height: u32) -> RgbaImage {
        RgbaImage::from_fn(width, height, |x, y| {
            Rgba([
                (x % 256) as u8,
                (y % 256) as u8,
                ((x * 7 + y * 13) % 256) as u8,
                255,
            ])
        })
    }

    fn rgb_noise(width: u32, height: u32) -> RgbImage {
        let mut state = 0x1234_5678u32;
        RgbImage::from_fn(width, height, |_, _| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let value = state >> 8;
            Rgb([value as u8, (value >> 8) as u8, (value >> 16) as u8])
        })
    }

    fn rgba_noise(width: u32, height: u32) -> RgbaImage {
        let mut state = 0x9E37_79B9u32;
        RgbaImage::from_fn(width, height, |_, _| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let value = state >> 8;
            Rgba([value as u8, (value >> 8) as u8, (value >> 16) as u8, 255])
        })
    }

    fn fixture_png(image: &RgbaImage) -> Vec<u8> {
        let mut out = Vec::new();
        FixturePngEncoder::new(&mut out)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                FixtureColorType::Rgba8,
            )
            .expect("png fixture encodes");
        out
    }

    fn fixture_jpeg(image: &RgbImage, quality: u8) -> Vec<u8> {
        let mut out = Vec::new();
        FixtureJpegEncoder::new_with_quality(&mut out, quality)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                FixtureColorType::Rgb8,
            )
            .expect("jpeg fixture encodes");
        out
    }

    fn fixture_gif(image: &RgbaImage) -> Vec<u8> {
        let mut out = Vec::new();
        FixtureGifEncoder::new(&mut out)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                FixtureColorType::Rgba8,
            )
            .expect("gif fixture encodes");
        out
    }

    fn fixture_webp(image: &RgbaImage) -> Vec<u8> {
        let mut out = Vec::new();
        FixtureWebPEncoder::new_lossless(&mut out)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                FixtureColorType::Rgba8,
            )
            .expect("webp fixture encodes");
        out
    }

    fn decoded_dimensions(bytes: &[u8]) -> (u32, u32) {
        let image = image::load_from_memory(bytes).expect("encoded bytes decode");
        (image.width(), image.height())
    }

    #[test]
    fn native_codec_reads_png_and_jpeg_metadata() {
        let png = fixture_png(&rgba_gradient(320, 160));
        let mut codec = NativeImageCodec::new(&png);
        let expected = CodecMetadata {
            width: Some(320),
            height: Some(160),
            format: Some("png".to_string()),
        };
        assert_eq!(codec.metadata().unwrap(), expected);
        // The detected format is cached; a second metadata call is identical.
        assert_eq!(codec.metadata().unwrap(), expected);

        let jpeg = fixture_jpeg(&rgb_noise(64, 32), 85);
        let mut codec = NativeImageCodec::new(&jpeg);
        assert_eq!(
            codec.metadata().unwrap(),
            CodecMetadata {
                width: Some(64),
                height: Some(32),
                format: Some("jpeg".to_string()),
            }
        );
    }

    #[test]
    fn native_codec_resizes_png_inside_the_box_and_reencodes_losslessly() {
        let fixture = fixture_png(&rgba_gradient(300, 150));
        let mut codec = NativeImageCodec::new(&fixture);

        let resized = codec
            .encode(&EncodeRequest::resized(100, 100))
            .expect("png resize encodes");
        assert_eq!(detect_image_format_from_buffer(&resized), "image/png");
        // The header reader and a full decode agree on the fit-inside geometry.
        assert_eq!(
            read_image_header_dimensions(&resized),
            ImageHeaderDimensions {
                width: Some(100),
                height: Some(50),
            }
        );
        assert_eq!(decoded_dimensions(&resized), (100, 50));

        // `withoutEnlargement: true`: a box larger than the source is a no-op.
        let unchanged = codec
            .encode(&EncodeRequest::resized(400, 300))
            .expect("no-enlargement encode");
        assert_eq!(decoded_dimensions(&unchanged), (300, 150));
    }

    #[test]
    fn native_codec_encodes_jpeg_at_the_requested_quality_and_geometry() {
        let fixture = fixture_jpeg(&rgb_noise(400, 200), 90);
        let mut codec = NativeImageCodec::new(&fixture);

        let high = codec
            .encode(&EncodeRequest::resized_jpeg(200, 200, 80))
            .expect("jpeg q80 encodes");
        let low = codec
            .encode(&EncodeRequest::resized_jpeg(200, 200, 20))
            .expect("jpeg q20 encodes");

        assert_eq!(detect_image_format_from_buffer(&high), "image/jpeg");
        assert_eq!(detect_image_format_from_buffer(&low), "image/jpeg");
        assert_eq!(decoded_dimensions(&high), (200, 100));
        assert_eq!(decoded_dimensions(&low), (200, 100));
        // Noisy source: the quality step is observable in the byte count.
        assert!(
            low.len() < high.len(),
            "q20 ({} bytes) should be smaller than q80 ({} bytes)",
            low.len(),
            high.len()
        );
    }

    #[test]
    fn native_codec_roundtrips_gif_and_webp_source_formats() {
        let gif = fixture_gif(&rgba_gradient(60, 40));
        let mut codec = NativeImageCodec::new(&gif);
        assert_eq!(codec.metadata().unwrap().format.as_deref(), Some("gif"));
        let resized_gif = codec
            .encode(&EncodeRequest::resized(30, 30))
            .expect("gif resize encodes");
        assert_eq!(detect_image_format_from_buffer(&resized_gif), "image/gif");
        assert_eq!(decoded_dimensions(&resized_gif), (30, 20));

        let webp = fixture_webp(&rgba_gradient(64, 32));
        let mut codec = NativeImageCodec::new(&webp);
        assert_eq!(codec.metadata().unwrap().format.as_deref(), Some("webp"));
        let resized_webp = codec
            .encode(&EncodeRequest::resized(32, 32))
            .expect("webp resize encodes");
        assert_eq!(detect_image_format_from_buffer(&resized_webp), "image/webp");
        assert_eq!(decoded_dimensions(&resized_webp), (32, 16));
    }

    #[test]
    fn native_codec_rejects_corrupt_and_unknown_inputs_through_the_classifier() {
        // PNG signature with nothing behind it: recognised, then undecodable.
        let mut codec = NativeImageCodec::new(b"\x89PNG\r\n\x1a\n");
        let corrupt = codec.metadata().unwrap_err();
        assert!(
            corrupt
                .message
                .starts_with("Input buffer has corrupt header"),
            "got: {}",
            corrupt.message
        );
        assert_eq!(
            classify_image_error(corrupt.code.as_deref(), &corrupt.message),
            error_type::PROCESSING
        );

        // Not an image at all: no magic bytes match.
        let mut codec = NativeImageCodec::new(b"this is text, not an image");
        let unknown = codec.metadata().unwrap_err();
        assert!(
            unknown.message.contains("unsupported image format"),
            "got: {}",
            unknown.message
        );
        assert_eq!(
            classify_image_error(unknown.code.as_deref(), &unknown.message),
            error_type::PROCESSING
        );
        // Encoding goes through the same detection and must error, not panic.
        assert!(codec.encode(&EncodeRequest::jpeg(80)).is_err());
    }

    #[test]
    fn native_codec_png_palette_hint_stays_lossless_instead_of_quantising() {
        // Documented sharp divergence: `image` has no colour quantiser, so the
        // palette request is a max-compression truecolour PNG and the pixels
        // survive exactly (sharp would reduce this gradient to 64 colours).
        let fixture = fixture_png(&rgba_gradient(80, 40));
        let mut codec = NativeImageCodec::new(&fixture);
        let encoded = codec
            .encode(&EncodeRequest::resized_png(80, 40, Some(64)))
            .expect("palette-hint png encodes");
        assert_eq!(detect_image_format_from_buffer(&encoded), "image/png");

        let original = image::load_from_memory(&fixture).unwrap().to_rgba8();
        let decoded = image::load_from_memory(&encoded).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (80, 40));
        assert_eq!(
            decoded.as_raw(),
            original.as_raw(),
            "palette hint must not be reported as quantisation that never happened"
        );
    }

    #[test]
    fn native_policy_entry_resizes_a_png_to_the_client_cap() {
        let fixture = fixture_png(&RgbaImage::from_pixel(2200, 1100, Rgba([30, 60, 90, 255])));
        let result =
            maybe_resize_and_downsample_image_buffer_native(&fixture, fixture.len(), "png")
                .expect("native policy resizes");
        assert_eq!(result.media_type, "png");
        assert_eq!(result.debug_lines, vec!["Resizing to 2000x1000"]);
        assert_eq!(
            result.dimensions,
            Some(ImageDimensions {
                original_width: Some(2200),
                original_height: Some(1100),
                display_width: Some(2000),
                display_height: Some(1000),
            })
        );
        assert_eq!(detect_image_format_from_buffer(&result.buffer), "image/png");
        assert_eq!(decoded_dimensions(&result.buffer), (2000, 1000));
    }

    #[test]
    fn native_compress_entry_falls_through_to_a_real_jpeg_last_resort() {
        let fixture = fixture_png(&rgba_noise(160, 160));
        assert!(fixture.len() > 2_000, "fixture must exceed the budget");
        let result = compress_image_buffer_native(&fixture, 2_000, Some("image/png"))
            .expect("compression returns a best-effort result");

        // Every PNG sizing step stays over budget, so the unconditional 400px
        // q20 JPEG is what goes out — and it must be a decodable JPEG.
        assert_eq!(result.media_type, "image/jpeg");
        assert_eq!(result.original_size, fixture.len());
        let bytes = decode_base64_lenient(&result.base64).expect("base64 decodes");
        assert_eq!(detect_image_format_from_buffer(&bytes), "image/jpeg");
        let (width, height) = decoded_dimensions(&bytes);
        assert!(width <= 160 && height <= 160, "got {width}x{height}");
    }

    // -- readImageWithTokenBudget: the Read tool's image producer ----------
    //
    // `FileReadTool.ts:1097-1183`. These pin the ORCHESTRATION, which is the
    // half that had no Rust implementation at all: which of the already-ported
    // pieces gets called, in what order, and what shape comes out. The two
    // legacy arms that need no native image processor are additionally compared
    // against bytes captured from the real TypeScript under bun — see
    // `.lane/ORACLE-NOTES.md` for why the RESIZE arm cannot be oracle-captured
    // on this box (mainline has no `node_modules/sharp`, so legacy takes its
    // catch-block fallback for every image).

    /// The 8x8 PNG whose legacy output was captured, checked in at
    /// `tests/golden/read_image_oracle_tiny.png` (163 bytes) and the
    /// `tiny_png` row of `tests/golden/read_image_legacy_oracle.jsonl`
    /// (`mediaType: "image/png"`, `originalSize: 163`, `base64Len: 220`,
    /// `dimensions: null`, and the whole mapper output).
    ///
    /// Read from disk rather than inlined as a literal: a hand-transcribed
    /// 220-char base64 string is exactly the kind of thing that "passes" while
    /// silently encoding the wrong bytes, and the first attempt at this test
    /// did — the copied literal decoded to 162 bytes, not 163, and the assert
    /// caught it only because the real file was the other side of the
    /// comparison.
    fn legacy_oracle_png() -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/read_image_oracle_tiny.png");
        std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }

    /// The oracle's base64 for that file — what legacy put on the wire.
    fn legacy_oracle_base64() -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/read_image_legacy_oracle.jsonl");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        for line in text.lines() {
            let row: serde_json::Value =
                serde_json::from_str(line).expect("oracle jsonl row parses");
            if row["case"] == "tiny_png" {
                return row["wire"]["content"][0]["source"]["data"]
                    .as_str()
                    .expect("the captured wire carries source.data")
                    .to_string();
            }
        }
        panic!("no tiny_png row in {path:?}");
    }

    #[test]
    fn the_checked_in_oracle_row_and_the_checked_in_bytes_agree() {
        // Guard on the fixture itself, so the byte-comparison test below cannot
        // pass against a stale capture. This is the pair the probe produced in
        // one run: the file it read, and the wire string it wrote.
        let png = legacy_oracle_png();
        assert_eq!(png.len(), 163);
        assert_eq!(encode_base64(&png), legacy_oracle_base64());
    }

    /// Legacy returns the ORIGINAL bytes here — its `getImageProcessor()`
    /// throws (no `sharp` in mainline's `node_modules`) so it lands in the
    /// catch-block passthrough, which is `createImageResponse(imageBuffer, …)`.
    /// Rust reaches the same bytes by a different and better route: the real
    /// codec decodes, `image_needs_no_processing` is true, and
    /// `maybe_resize_and_downsample_image_buffer` returns
    /// `buffer: image_buffer.to_vec()` untouched. Both are passthroughs, so the
    /// base64 is byte-equal — and Rust additionally reports dimensions, which
    /// legacy's fallback arm cannot because it never read a header.
    #[test]
    fn image_result_matches_the_bytes_legacy_returns_for_a_small_png() {
        let fixture = legacy_oracle_png();
        let mut codec = NativeImageCodec::new(&fixture);
        let result = image_result_from_bytes(&fixture, "tiny.png", usize::MAX, &mut codec)
            .expect("a small PNG always produces");

        // The three fields legacy's `case 'image'` mapper reads.
        assert_eq!(result.media_type, "image/png");
        assert_eq!(result.original_size, 163);
        assert_eq!(
            result.base64,
            legacy_oracle_base64(),
            "byte-for-byte the string legacy put on the wire"
        );
        // Rust's codec really decodes, so it has what legacy's fallback did not.
        let dimensions = result.dimensions.expect("the native codec read a header");
        assert_eq!(
            dimensions,
            ImageDimensions {
                original_width: Some(8),
                original_height: Some(8),
                display_width: Some(8),
                display_height: Some(8),
            }
        );
    }

    /// Measured: `empty_png.error` is
    /// `"Image file is empty: <path>"` and `errorName` is plain `Error` — not
    /// `ImageResizeError`. The message carries the path `readImageWithTokenBudget`
    /// was handed, i.e. the resolved path, and the guard is `:1109-1111`, before
    /// any format detection.
    #[test]
    fn image_result_rejects_an_empty_file_with_legacys_exact_message() {
        let mut codec = NativeImageCodec::new(&[]);
        let error = image_result_from_bytes(&[], "/tmp/empty.png", usize::MAX, &mut codec)
            .expect_err("an empty image cannot be produced");
        assert_eq!(error.0, "Image file is empty: /tmp/empty.png");
    }

    #[test]
    fn create_image_response_prefixes_the_extension_form_exactly_once() {
        // `createImageResponse` writes `image/${mediaType}` (`:794`), so it must
        // be handed the BARE form. This is the trap the two producers differ on:
        // `ResizeResult.media_type` is bare, `CompressedImageResult.media_type`
        // is already prefixed and must bypass this helper.
        let response = create_image_response(&[0x89, 0x50, 0x4E, 0x47], "png", 4, None);
        assert_eq!(response.media_type, "image/png");
        assert_eq!(response.base64, "iVBORw==");
        assert_eq!(response.original_size, 4);
        assert_eq!(response.dimensions, None);
        // `jpg` normalises on the way in, exactly as legacy's
        // `mediaType === 'jpg' ? 'jpeg' : mediaType` does.
        assert_eq!(
            create_image_response(&[], "jpg", 0, None).media_type,
            "image/jpeg"
        );
    }

    #[test]
    fn estimated_base64_tokens_is_the_ceil_of_one_eighth() {
        // `Math.ceil(base64.length * 0.125)` (`:1137`). The oracle's 220-char
        // payload is 28 tokens — the boundary cases are what a `/8` shortcut
        // would get wrong.
        assert_eq!(estimated_base64_tokens(0), 0);
        assert_eq!(estimated_base64_tokens(8), 1);
        assert_eq!(estimated_base64_tokens(9), 2);
        assert_eq!(estimated_base64_tokens(220), 28);
    }

    /// Over budget with a compliant codec: legacy calls
    /// `compressImageBufferWithTokenLimit(imageBuffer, maxTokens, detectedMediaType)`
    /// from the SAME buffer (`:1141`) and that arm's literal (`:1146-1153`) has
    /// NO `dimensions` key — so dimensions must be dropped here even though the
    /// resize step had them.
    #[test]
    fn image_result_over_budget_compresses_and_drops_dimensions() {
        let fixture = png(8, 8);
        // 33 raw bytes -> 44 base64 chars -> 6 estimated tokens, and a budget of
        // 4 forces the compression arm. `token_limit_to_max_bytes(4)` is 24, so
        // a 20-byte encode is the first attempt that fits.
        assert_eq!(fixture.len(), 33);
        assert_eq!(base64_size_of(fixture.len()), 44);
        assert_eq!(estimated_base64_tokens(44), 6);
        assert_eq!(token_limit_to_max_bytes(4), 24);
        let mut codec = FakeCodec::new(meta(8, 8, "png"), vec![20]);
        let result =
            image_result_from_bytes(&fixture, "x.png", 4, &mut codec).expect("compression fits");
        assert_eq!(result.media_type, "image/png");
        assert_eq!(result.original_size, fixture.len());
        assert_eq!(
            result.dimensions, None,
            "legacy's over-budget arm drops this"
        );
        assert_eq!(result.base64, encode_base64(&vec![0xAA; 20]));
        assert_eq!(
            codec.calls,
            vec![EncodeRequest::resized_png(8, 8, None)],
            "the PNG progressive-resize step is the first attempt"
        );
    }

    /// When the escalation itself throws, legacy's outer catch tries
    /// `sharp(imageBuffer).resize(400, 400, {fit:'inside', withoutEnlargement:
    /// true}).jpeg({quality: 20})` (`:1166-1171`) — a request the rest of this
    /// module never makes, so it needs its own pin.
    #[test]
    fn image_result_over_budget_falls_back_to_the_400px_q20_jpeg() {
        let fixture = png(8, 8);
        // First encode (the compress ladder's opening attempt) throws, so
        // `compress_image_buffer` fails outright and the producer's own
        // last-resort encode is the second call.
        let failure = CodecFailure {
            code: Some("ERR_MODULE_NOT_FOUND".to_string()),
            message: "Cannot find module 'sharp'".to_string(),
        };
        let mut codec = FakeCodec {
            metadata: Ok(meta(8, 8, "png")),
            outputs: vec![Err(failure), Ok(30)],
            calls: Vec::new(),
        };
        let result = image_result_from_bytes(&fixture, "x.png", 4, &mut codec)
            .expect("the 400px JPEG last resort produces");
        assert_eq!(
            result.media_type, "image/jpeg",
            "createImageResponse(fallback, 'jpeg')"
        );
        assert_eq!(result.dimensions, None);
        assert_eq!(result.base64, encode_base64(&vec![0xAA; 30]));
        assert_eq!(
            codec.calls,
            vec![
                EncodeRequest::resized_png(8, 8, None),
                EncodeRequest::resized_jpeg(400, 400, 20),
            ],
            "exactly legacy's two steps, in order"
        );
    }

    /// Measured, and the reason this function must NOT return `Err` here: with
    /// `maxTokens: 8` on the 163-byte PNG, legacy's compression AND its 400px
    /// fallback both throw (no sharp anywhere), so the outermost catch returns
    /// `createImageResponse(imageBuffer, detectedFormat, originalSize)` (`:1177`)
    /// — the RAW BYTES, still over budget. Legacy ships an over-budget image
    /// rather than failing the read, so the token budget is a preference, not a
    /// gate, on this last arm.
    #[test]
    fn image_result_returns_raw_bytes_when_every_compression_step_fails() {
        let fixture = png(8, 8);
        let failure = CodecFailure {
            code: Some("ERR_MODULE_NOT_FOUND".to_string()),
            message: "Cannot find module 'sharp'".to_string(),
        };
        let mut codec = FakeCodec {
            metadata: Ok(meta(8, 8, "png")),
            outputs: vec![Err(failure.clone()), Err(failure)],
            calls: Vec::new(),
        };
        let result = image_result_from_bytes(&fixture, "x.png", 4, &mut codec)
            .expect("legacy never fails the read on this arm");
        assert_eq!(
            result.media_type, "image/png",
            "re-typed by magic bytes, not by the extension"
        );
        assert_eq!(
            result.base64,
            encode_base64(&fixture),
            "the untouched original"
        );
        assert_eq!(result.original_size, fixture.len());
        assert_eq!(result.dimensions, None);
        assert!(
            estimated_base64_tokens(result.base64.len()) > 4,
            "the point of the arm: over budget and returned anyway"
        );
    }

    /// The `format` half of the producer, driven by MAGIC BYTES rather than the
    /// extension — legacy's `detectedMediaType` (`:1113`) ignores `ext` entirely,
    /// so a `.gif` file holding a PNG must come back as `image/png`.
    #[test]
    fn image_result_ignores_the_file_extension_and_trusts_magic_bytes() {
        let fixture = legacy_oracle_png();
        let mut codec = NativeImageCodec::new(&fixture);
        let result = image_result_from_bytes(&fixture, "mislabelled.gif", usize::MAX, &mut codec)
            .expect("produces");
        assert_eq!(result.media_type, "image/png");
    }

    /// A 4000x10 PNG is over `IMAGE_MAX_WIDTH`, so legacy's resize arm runs
    /// (`:278-298`) and the dimensions it reports are the CLAMP BOX. This is the
    /// arm that cannot be oracle-captured on this box (see
    /// `.lane/ORACLE-NOTES.md`), so it is pinned against real pixels instead.
    ///
    /// Two things the arithmetic has to be read carefully for, and the reason
    /// for these particular numbers. `height = Math.round((height *
    /// IMAGE_MAX_WIDTH) / width)` (`:279`) is `round(10 * 2000 / 4000)` = 5, so
    /// the box is 2000x5 — and an aspect-preserving fit-inside of a 4000x10
    /// source into 2000x5 lands EXACTLY on it (both axes scale by 0.5). That is
    /// not true of an arbitrary strip: a 2400x10 source clamps to a 2000x8 box
    /// but fits at 1920x8, because `fit: 'inside'` takes the smaller of the two
    /// ratios while legacy reports `displayWidth: width` — the box, not the
    /// result. Pinning a case where they coincide tests the clamp without
    /// asserting away that discrepancy.
    #[test]
    fn image_result_resizes_an_oversized_png_and_reports_display_geometry() {
        let fixture = fixture_png(&rgba_noise(4000, 10));
        let mut codec = NativeImageCodec::new(&fixture);
        let result =
            image_result_from_bytes(&fixture, "big.png", usize::MAX, &mut codec).expect("resizes");
        let dimensions = result.dimensions.expect("resized results carry dimensions");
        assert_eq!(dimensions.original_width, Some(4000));
        assert_eq!(dimensions.original_height, Some(10));
        assert_eq!(dimensions.display_width, Some(2000));
        assert_eq!(dimensions.display_height, Some(5));
        let bytes = decode_base64_lenient(&result.base64).expect("base64 decodes");
        assert_ne!(bytes, fixture, "the payload really was re-encoded");
        assert_eq!(decoded_dimensions(&bytes), (2000, 5));
        assert_eq!(
            result.original_size,
            fixture.len(),
            "legacy reports the PRE-resize size"
        );
        assert_eq!(result.media_type, "image/png", "a PNG resize stays a PNG");
        // The model-facing line legacy sends next to the block
        // (`FileReadTool.ts:879-880`), from the producer's own dimensions.
        assert_eq!(
            create_image_metadata_text(&dimensions, None).as_deref(),
            Some(
                "[Image: original 4000x10, displayed at 2000x5. Multiply coordinates by 2.00 to map to original image.]"
            )
        );
    }

    /// `read_image_with_token_budget` is the form a file-owning caller uses, and
    /// the one the Read tool's dispatch calls. Its empty-file message must carry
    /// the PATH, which is the piece the buffer-level function can only be told.
    #[test]
    fn read_image_with_token_budget_reads_the_file_it_is_given() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("from-disk.png");
        std::fs::write(&path, legacy_oracle_png()).expect("write");
        let result =
            read_image_with_token_budget(&path, "from-disk.png", usize::MAX).expect("produces");
        assert_eq!(result.base64, legacy_oracle_base64());
        assert_eq!(result.media_type, "image/png");

        let empty = directory.path().join("empty.png");
        std::fs::write(&empty, []).expect("write");
        let error = read_image_with_token_budget(&empty, "empty.png", usize::MAX)
            .expect_err("an empty file cannot be produced");
        // The message uses the DISPLAY path the caller supplied, not the
        // canonicalized one — that is why the argument exists.
        assert_eq!(error.0, "Image file is empty: empty.png");
    }

    /// The `image/jpg` → `image/jpeg` media-type trap, on the JPEG side.
    ///
    /// Three places normalize `jpg` to `jpeg` (`imageResizer.ts:188`,
    /// `createImageResponse`'s caller chain, and `createCompressedImageResult`),
    /// and `detectImageFormatFromBuffer` returns the already-correct
    /// `"image/jpeg"`. A JPEG is also the only one of the four formats whose
    /// codec-reported name differs from its file extension, so this is where a
    /// missing normalization would surface — and unlike the PNG case there is no
    /// legacy oracle for it on this box (no `node_modules/sharp`), so it is
    /// pinned on the invariant instead: the media type must be one of the four
    /// `IMAGE_MEDIA_TYPES`, never `image/jpg`.
    #[test]
    fn image_result_reports_jpeg_media_type_never_the_jpg_extension() {
        let fixture = fixture_jpeg(&rgb_noise(64, 64), 90);
        assert_eq!(
            detect_image_format_from_buffer(&fixture),
            "image/jpeg",
            "the magic bytes say jpeg before anything else does"
        );
        let mut codec = NativeImageCodec::new(&fixture);
        let result = image_result_from_bytes(&fixture, "photo.jpg", usize::MAX, &mut codec)
            .expect("a small JPEG produces");
        assert_eq!(result.media_type, "image/jpeg");
        assert!(
            IMAGE_MEDIA_TYPES.contains(&result.media_type.as_str()),
            "media_type must be one of the four legacy allows: {}",
            result.media_type
        );
        assert_ne!(result.media_type, "image/jpg");
        assert_eq!(result.original_size, fixture.len());
        let bytes = decode_base64_lenient(&result.base64).expect("base64 decodes");
        assert_eq!(detect_image_format_from_buffer(&bytes), "image/jpeg");
        // 64x64 at 3 KB is inside every cap, so the payload is untouched and the
        // geometry is a passthrough — the resize decision is asserted, not
        // assumed.
        assert!(
            image_needs_no_processing(fixture.len(), 64, 64),
            "fixture must be a passthrough for this test to mean what it says"
        );
        assert_eq!(
            result.dimensions,
            Some(ImageDimensions {
                original_width: Some(64),
                original_height: Some(64),
                display_width: Some(64),
                display_height: Some(64),
            })
        );
        assert_eq!(
            bytes, fixture,
            "an in-bounds JPEG is passed through unencoded"
        );
    }

    /// The oversize case the brief asks for explicitly ("and an oversize one").
    ///
    /// `headless_fallback`'s `Reject` arm is what a >5 MB image hits when the
    /// codec cannot save it, and its message is user-facing legacy text, so the
    /// whole string is pinned — including the `formatFileSize` rendering, which
    /// is where a `5.3MB` vs `5,300,000 bytes` style bug would live.
    #[test]
    fn an_oversize_image_resizes_rather_than_rejecting_when_the_codec_can_save_it() {
        // Measured: legacy on THIS box rejects a 5.6 MB JPEG with
        //   "Unable to resize image (5.3MB raw, 7.1MB base64). The image exceeds
        //    the 5MB API limit and compression failed..."
        // because getImageProcessor() throws (no node_modules/sharp). With a
        // working codec legacy resizes, and so does Rust — this asserts the
        // resize arm, i.e. the behaviour that holds when the native processor is
        // present, and records that the difference is environmental.
        let fixture = fixture_jpeg(&rgb_noise(2600, 2000), 95);
        let mut codec = NativeImageCodec::new(&fixture);
        let result = image_result_from_bytes(&fixture, "big.jpg", usize::MAX, &mut codec)
            .expect("the codec resizes what legacy-without-sharp rejects");
        let dimensions = result.dimensions.expect("resized");
        assert!(
            dimensions.display_width.unwrap() <= IMAGE_MAX_WIDTH as u32
                && dimensions.display_height.unwrap() <= IMAGE_MAX_HEIGHT as u32,
            "display geometry must be inside the caps: {dimensions:?}"
        );
        assert_eq!(dimensions.original_width, Some(2600));
        assert_eq!(dimensions.original_height, Some(2000));
        let bytes = decode_base64_lenient(&result.base64).expect("base64 decodes");
        // 1999, NOT the 2000 that `display_width` reports — and that is legacy's
        // own behaviour, not a Rust bug. The clamp (`imageResizer.ts:278-286`)
        // sets the BOX to 2000x1538 and `:293-297` hands it to
        // `resize(…, {fit:'inside'})`, which fits the SOURCE aspect into the box:
        // scale = min(2000/2600, 1538/2000) = 0.769, so 2600*0.769 = 1999.4 ->
        // 1999. `:379` then returns `displayWidth: width`, the BOX (verified: the
        // six `displayWidth: width` sites at 223/249/268/318/341/379 all report
        // the variable, never the encoded geometry), so legacy tells the model
        // 2000 while sending 1999. Pinned here deliberately: if the first assert
        // ever becomes 2000, the fit-inside geometry changed under us.
        assert_eq!(decoded_dimensions(&bytes), (1999, 1538));
        assert_eq!(
            result.dimensions.and_then(|dims| dims.display_width),
            Some(2000),
            "the REPORTED width is the clamp box, one pixel wider than the bytes"
        );
        assert_eq!(
            result.original_size,
            fixture.len(),
            "size reported is PRE-resize"
        );
    }

    /// The sibling of that: the reject message, which is legacy's text and is
    /// what the Read tool surfaces as an error. Pinned directly rather than
    /// through the producer, because reaching it needs a >5 MB buffer whose
    /// codec also fails — the fake codec is the honest way to test it.
    #[test]
    fn the_oversize_reject_message_is_legacys_string_verbatim() {
        let outcome = headless_fallback(&png(3000, 3000), 6_000_000);
        match outcome {
            FallbackOutcome::Reject { message } => assert_eq!(
                message,
                "Unable to resize image — dimensions exceed the 2000x2000px limit \
                 and image processing failed. Please resize the image to reduce its \
                 pixel dimensions."
            ),
            other => panic!("an oversized PNG must be rejected, got {other:?}"),
        }
        // And the size-driven reject, whose text differs and whose
        // `formatFileSize` rendering is the part that rots silently.
        let not_png = vec![0xFFu8; 6_000_000];
        match headless_fallback(&not_png, not_png.len()) {
            FallbackOutcome::Reject { message } => {
                assert!(
                    message.contains("5.7MB raw, 7.6MB base64"),
                    "unexpected sizes in: {message}"
                );
                assert!(
                    message.contains("The image exceeds the 5MB API limit"),
                    "{message}"
                );
            }
            other => panic!("expected a reject, got {other:?}"),
        }
    }
}
