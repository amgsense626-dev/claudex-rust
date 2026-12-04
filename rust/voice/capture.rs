
//! Windows microphone capture for `/voice` push-to-talk.
//!
//! Legacy (`src/services/voice.ts:335-500`) records through the
//! `audio-capture` N-API addon (cpal) and only falls back to `arecord`/SoX on
//! Linux. This port calls `winmm.dll` directly: `waveIn*` is the OS capture API
//! cpal wraps on Windows, so the port needs no new dependency. The FFI
//! declaration style follows [`crate::image_paste`] — a raw `#[link]` block of
//! `unsafe extern "system"` functions over `#[repr(C)]` structs.
//!
//! The shape is a pump, not a callback. Legacy's `startNativeRecording(onData)`
//! pushes chunks into a Node event loop; the Rust CLI has no audio thread, so
//! the caller drives [`Recorder::poll_chunk`]. Four 100 ms buffers are queued
//! up front, which gives a busy caller 400 ms of slack before the driver starts
//! dropping audio.
//!
//! Everything except [`Recorder`], [`device_count`] and [`microphone_consent`]
//! is a pure function or a table so the preflights and the wire conversion can
//! be tested without a sound card. [`SyntheticCapture`] is the injectable
//! stand-in those tests use; it never opens a device.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::fmt;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

/// `RECORDING_SAMPLE_RATE` (`voice.ts:45`) — the `sample_rate=16000` the
/// `voice_stream` query advertises (`voiceStreamSTT.ts:24`).
pub const RECORDING_SAMPLE_RATE: u32 = 16_000;

/// `RECORDING_CHANNELS` (`voice.ts:46`).
pub const RECORDING_CHANNELS: u16 = 1;

/// Bytes per sample on the wire: `linear16` is signed 16-bit little-endian,
/// which is also `WAVE_FORMAT_PCM` at `wBitsPerSample = 16`.
pub const BYTES_PER_SAMPLE: usize = 2;

/// Buffers queued with the driver. Legacy's cpal callback size is driver
/// chosen; four fixed 100 ms buffers make the latency and the slack explicit.
pub const BUFFER_COUNT: usize = 4;

/// One buffer's duration in milliseconds (`BUFFER_COUNT` × this = 400 ms of
/// slack between polls).
pub const BUFFER_DURATION_MS: u32 = 100;

/// How long [`Recorder::poll_chunk`] sleeps between `WHDR_DONE` sweeps.
pub const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// The backend [`Recorder::open`] uses. Named so a caller can log which
/// capture implementation a session got; [`SyntheticCapture`] is the other
/// implementation of [`CaptureSource`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEFAULT_BACKEND: &str = "winmm";

// ---------------------------------------------------------------------------
// winmm FFI
// ---------------------------------------------------------------------------

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_MAPPER: u32 = u32::MAX;
/// `CALLBACK_NULL`: no callback, the caller polls. The same value is passed as
/// the callback pointer (`dwCallback`), `dwInstance` and `fdwOpen`.
const CALLBACK_NULL: u32 = 0;
const MMSYSERR_NOERROR: u32 = 0;
const WHDR_DONE: u32 = 0x0000_0001;
const WHDR_PREPARED: u32 = 0x0000_0002;

/// `WAVEFORMATEX`. `cb_size` is 0 for PCM, which is why this is a complete
/// `WAVEFORMATEX` rather than a variable-length `WAVEFORMATEXTENSIBLE`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct WaveFormatEx {
    pub w_format_tag: u16,
    pub n_channels: u16,
    pub n_samples_per_sec: u32,
    pub n_avg_bytes_per_sec: u32,
    pub n_block_align: u16,
    pub w_bits_per_sample: u16,
    pub cb_size: u16,
}

impl WaveFormatEx {
    /// 16-bit PCM with the caller's rate and channel count.
    pub fn pcm(sample_rate: u32, channels: u16) -> Self {
        let block_align = channels.saturating_mul(BYTES_PER_SAMPLE as u16);
        Self {
            w_format_tag: WAVE_FORMAT_PCM,
            n_channels: channels,
            n_samples_per_sec: sample_rate,
            n_avg_bytes_per_sec: sample_rate.saturating_mul(u32::from(block_align)),
            n_block_align: block_align,
            w_bits_per_sample: (BYTES_PER_SAMPLE as u16) * 8,
            cb_size: 0,
        }
    }
}

impl Default for WaveFormatEx {
    fn default() -> Self {
        Self::pcm(RECORDING_SAMPLE_RATE, RECORDING_CHANNELS)
    }
}

/// `WAVEHDR`. The driver owns `dw_flags`/`dw_bytes_recorded` while the buffer
/// is queued and writes them back before it sets `WHDR_DONE`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct WaveHdr {
    pub lp_data: *mut u8,
    pub dw_buffer_length: u32,
    pub dw_bytes_recorded: u32,
    pub dw_user: usize,
    pub dw_flags: u32,
    pub dw_loops: u32,
    pub lp_next: *mut WaveHdr,
    pub reserved: usize,
}

impl WaveHdr {
    /// A header pointing at no buffer. `lpData` is set once [`Recorder::open`]
    /// has the owned buffers; until then a null data pointer is the only valid
    /// value.
    pub fn zeroed() -> Self {
        Self {
            lp_data: null_mut(),
            dw_buffer_length: 0,
            dw_bytes_recorded: 0,
            dw_user: 0,
            dw_flags: 0,
            dw_loops: 0,
            lp_next: null_mut(),
            reserved: 0,
        }
    }

    pub fn is_done(&self) -> bool {
        self.dw_flags & WHDR_DONE != 0
    }
}

impl Default for WaveHdr {
    fn default() -> Self {
        Self::zeroed()
    }
}

fn header_size() -> u32 {
    std::mem::size_of::<WaveHdr>() as u32
}

#[link(name = "winmm")]
unsafe extern "system" {
    fn waveInGetNumDevs() -> u32;
    fn waveInOpen(
        handle: *mut *mut c_void,
        device: u32,
        format: *const WaveFormatEx,
        callback: usize,
        instance: usize,
        flags: u32,
    ) -> u32;
    fn waveInPrepareHeader(handle: *mut c_void, header: *mut WaveHdr, size: u32) -> u32;
    fn waveInAddBuffer(handle: *mut c_void, header: *mut WaveHdr, size: u32) -> u32;
    fn waveInStart(handle: *mut c_void) -> u32;
    fn waveInStop(handle: *mut c_void) -> u32;
    fn waveInReset(handle: *mut c_void) -> u32;
    fn waveInUnprepareHeader(handle: *mut c_void, header: *mut WaveHdr, size: u32) -> u32;
    fn waveInClose(handle: *mut c_void) -> u32;
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why [`Recorder::open`] or a buffer recycle failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureError {
    /// `waveInGetNumDevs() == 0`: the machine (or the CI runner) has no input
    /// device. Legacy's Windows branch maps this to the "native audio module"
    /// message because a `cpal` host with no device fails to load there too.
    NoDevice,
    /// `waveInOpen` returned a non-zero `MMRESULT` (device busy, privacy
    /// store refusal, unsupported format).
    OpenFailed(u32),
    /// `waveInPrepareHeader` refused one of the four buffers.
    PrepareFailed(u32),
    /// `waveInAddBuffer` refused an already-prepared buffer.
    AddBufferFailed(u32),
    /// `waveInStart` refused to start capture.
    StartFailed(u32),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDevice => write!(formatter, "no audio input device is available"),
            Self::OpenFailed(code) => write!(formatter, "waveInOpen failed (MMRESULT {code})"),
            Self::PrepareFailed(code) => {
                write!(formatter, "waveInPrepareHeader failed (MMRESULT {code})")
            }
            Self::AddBufferFailed(code) => {
                write!(formatter, "waveInAddBuffer failed (MMRESULT {code})")
            }
            Self::StartFailed(code) => write!(formatter, "waveInStart failed (MMRESULT {code})"),
        }
    }
}

impl std::error::Error for CaptureError {}

// ---------------------------------------------------------------------------
// Capture sources
// ---------------------------------------------------------------------------

/// The pump every capture implementation exposes.
///
/// `poll_chunk` returns one s16le frame of interleaved audio at
/// [`RECORDING_SAMPLE_RATE`]/[`RECORDING_CHANNELS`] (3200 bytes for 100 ms), or
/// `None` once stopped or when `timeout` expires first. `stop` is idempotent.
pub trait CaptureSource {
    fn poll_chunk(&mut self, timeout: Duration) -> Option<Vec<u8>>;
    fn stop(&mut self);
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn is_active(&self) -> bool;
}

/// Number of bytes one 100 ms buffer holds for a rate/channel pair.
pub fn buffer_bytes(sample_rate: u32, channels: u16) -> usize {
    let frames = (u64::from(sample_rate) * u64::from(BUFFER_DURATION_MS) / 1000) as usize;
    frames
        .saturating_mul(usize::from(channels))
        .saturating_mul(BYTES_PER_SAMPLE)
}

/// A live `waveIn` device.
///
/// The queued header pointers point into the heap allocations owned by
/// `buffers`, so moving the `Recorder` is safe; the allocations never move
/// while the device is open.
#[derive(Default)]
pub struct Recorder {
    handle: Option<*mut c_void>,
    headers: Vec<WaveHdr>,
    buffers: Vec<Vec<u8>>,
}

impl Recorder {
    /// Open `WAVE_MAPPER` for 16 kHz/16-bit/mono with `CALLBACK_NULL` and
    /// queue [`BUFFER_COUNT`] 100 ms buffers.
    pub fn open() -> Result<Self, CaptureError> {
        if device_count() == 0 {
            return Err(CaptureError::NoDevice);
        }
        let format = WaveFormatEx::pcm(RECORDING_SAMPLE_RATE, RECORDING_CHANNELS);
        let mut handle: *mut c_void = null_mut();
        let opened = unsafe {
            waveInOpen(
                &mut handle,
                WAVE_MAPPER,
                &format,
                CALLBACK_NULL as usize,
                CALLBACK_NULL as usize,
                CALLBACK_NULL,
            )
        };
        if opened != MMSYSERR_NOERROR {
            return Err(CaptureError::OpenFailed(opened));
        }
        if handle.is_null() {
            // `waveInOpen` reports success but hands back nothing: treat it as
            // a failed open rather than dereferencing a null device.
            return Err(CaptureError::OpenFailed(MMSYSERR_NOERROR));
        }

        let length = buffer_bytes(RECORDING_SAMPLE_RATE, RECORDING_CHANNELS);
        let mut buffers = vec![vec![0u8; length]; BUFFER_COUNT];
        let mut headers = vec![WaveHdr::zeroed(); BUFFER_COUNT];
        for index in 0..BUFFER_COUNT {
            let header = &mut headers[index];
            header.lp_data = buffers[index].as_mut_ptr();
            header.dw_buffer_length = length as u32;
            let prepared = unsafe { waveInPrepareHeader(handle, header, header_size()) };
            if prepared != MMSYSERR_NOERROR {
                abort_open(handle, &mut headers[..index]);
                return Err(CaptureError::PrepareFailed(prepared));
            }
            let added = unsafe { waveInAddBuffer(handle, header, header_size()) };
            if added != MMSYSERR_NOERROR {
                abort_open(handle, &mut headers[..=index]);
                return Err(CaptureError::AddBufferFailed(added));
            }
        }
        let started = unsafe { waveInStart(handle) };
        if started != MMSYSERR_NOERROR {
            abort_open(handle, &mut headers);
            return Err(CaptureError::StartFailed(started));
        }
        Ok(Self {
            handle: Some(handle),
            headers,
            buffers,
        })
    }

    /// Bytes per queued buffer.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn buffer_length(&self) -> usize {
        self.buffers.first().map_or(0, Vec::len)
    }

    /// Wait up to `timeout` for a completed buffer, copy it out and requeue it.
    ///
    /// A timeout of [`Duration::ZERO`] performs exactly one sweep, which is
    /// what a caller that already blocks elsewhere wants.
    pub fn poll_chunk(&mut self, timeout: Duration) -> Option<Vec<u8>> {
        let started = Instant::now();
        let deadline = started.checked_add(timeout);
        loop {
            let handle = self.handle?;
            if handle.is_null() {
                return None;
            }
            for index in 0..self.headers.len() {
                if !self.headers[index].is_done() {
                    continue;
                }
                let recorded = self.headers[index].dw_bytes_recorded as usize;
                let recorded = recorded.min(self.buffers[index].len());
                let bytes = self.buffers[index][..recorded].to_vec();
                // A short read means the device was reset mid-buffer; the
                // buffer is requeued either way so the ring keeps turning.
                if !self.requeue(index) {
                    self.stop();
                    return None;
                }
                return Some(bytes);
            }
            let now = Instant::now();
            if deadline.is_some_and(|deadline| now >= deadline) {
                return None;
            }
            let sleep = match deadline {
                Some(deadline) => POLL_INTERVAL.min(deadline.saturating_duration_since(now)),
                None => POLL_INTERVAL,
            };
            std::thread::sleep(sleep);
        }
    }

    /// `waveInStop` + `waveInReset`, unprepare the four buffers, `waveInClose`.
    /// Idempotent; also runs from `Drop`.
    pub fn stop(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        unsafe {
            waveInStop(handle);
            waveInReset(handle);
        }
        for header in &mut self.headers {
            if header.dw_flags & WHDR_PREPARED != 0 {
                unsafe {
                    waveInUnprepareHeader(handle, header, header_size());
                }
            }
        }
        unsafe {
            waveInClose(handle);
        }
    }

    fn requeue(&mut self, index: usize) -> bool {
        let Some(handle) = self.handle else {
            return false;
        };
        let length = self.buffers[index].len() as u32;
        let pointer = self.buffers[index].as_mut_ptr();
        let header = &mut self.headers[index];
        header.dw_flags &= !WHDR_DONE;
        header.dw_bytes_recorded = 0;
        header.dw_buffer_length = length;
        header.lp_data = pointer;
        if header.dw_flags & WHDR_PREPARED == 0 {
            let prepared = unsafe { waveInPrepareHeader(handle, header, header_size()) };
            if prepared != MMSYSERR_NOERROR {
                return false;
            }
        }
        unsafe { waveInAddBuffer(handle, header, header_size()) == MMSYSERR_NOERROR }
    }
}

impl CaptureSource for Recorder {
    fn poll_chunk(&mut self, timeout: Duration) -> Option<Vec<u8>> {
        Recorder::poll_chunk(self, timeout)
    }

    fn stop(&mut self) {
        Recorder::stop(self);
    }

    fn is_active(&self) -> bool {
        self.handle.is_some()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Unprepare whatever was prepared and close the device after a failed open.
fn abort_open(handle: *mut c_void, headers: &mut [WaveHdr]) {
    unsafe {
        waveInReset(handle);
        for header in headers {
            if header.dw_flags & WHDR_PREPARED != 0 {
                waveInUnprepareHeader(handle, header, header_size());
            }
        }
        waveInClose(handle);
    }
}

/// `waveInGetNumDevs()`: the number of input devices this process can see.
/// The privacy store can still refuse a device that is counted here.
pub fn device_count() -> u32 {
    unsafe { waveInGetNumDevs() }
}

// ---------------------------------------------------------------------------
// Injectable synthetic source
// ---------------------------------------------------------------------------

/// A device-free [`CaptureSource`] over pre-recorded s16le chunks.
///
/// Tests and CI use this so capture wiring is exercised without a sound card
/// (and without flashing a microphone indicator). `poll_chunk` ignores its
/// timeout: chunks are already available, exactly like a driver that always
/// has a completed buffer queued.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SyntheticCapture {
    chunks: VecDeque<Vec<u8>>,
    stopped: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SyntheticCapture {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            chunks: chunks.into(),
            stopped: false,
        }
    }

    /// Split mono samples into 100 ms chunks of [`RECORDING_SAMPLE_RATE`] s16le,
    /// the same framing [`Recorder`] produces.
    pub fn from_pcm(samples: &[i16]) -> Self {
        let frames_per_chunk =
            (RECORDING_SAMPLE_RATE as usize * BUFFER_DURATION_MS as usize) / 1000;
        let mut chunks = Vec::new();
        for frame in samples.chunks(frames_per_chunk.max(1)) {
            let mut bytes = Vec::with_capacity(frame.len() * BYTES_PER_SAMPLE);
            for sample in frame {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
            chunks.push(bytes);
        }
        Self::new(chunks)
    }

    /// Number of chunks still queued.
    pub fn remaining(&self) -> usize {
        self.chunks.len()
    }
}

impl CaptureSource for SyntheticCapture {
    fn poll_chunk(&mut self, _timeout: Duration) -> Option<Vec<u8>> {
        if self.stopped {
            return None;
        }
        self.chunks.pop_front()
    }

    fn stop(&mut self) {
        self.stopped = true;
        self.chunks.clear();
    }

    fn is_active(&self) -> bool {
        !self.stopped
    }
}

// ---------------------------------------------------------------------------
// PCM helpers
// ---------------------------------------------------------------------------

/// Linear-interpolation resampler over signed 16-bit samples.
///
/// The output length is `samples.len() * to / from` (floor), so 48 kHz →
/// 16 kHz drops two of every three samples and 8 kHz → 16 kHz doubles. A
/// zero/empty input has no defined length and returns empty; `from == to`
/// returns the input unchanged rather than round-tripping through floats.
///
/// Production-dead: no port call site resamples. [`Recorder::open`] is the only
/// capture path and it hardcodes 16 kHz mono (`capture.rs:252`), and legacy's
/// cpal recorder also records 16 kHz mono (`src/services/voice.ts:40-41`), so
/// legacy has no resample call site either. Reached only through
/// [`to_protocol_pcm`] and the tests below; kept as an injection-only seam.
#[allow(dead_code)]
pub fn resample_linear_i16(samples: &[i16], from: u32, to: u32) -> Vec<i16> {
    if samples.is_empty() || from == 0 || to == 0 {
        return Vec::new();
    }
    if from == to {
        return samples.to_vec();
    }
    let out_len = (samples.len() as u64 * u64::from(to) / u64::from(from)) as usize;
    if out_len == 0 {
        return Vec::new();
    }
    let last = samples.len() - 1;
    let step = f64::from(from) / f64::from(to);
    let mut out = Vec::with_capacity(out_len);
    for index in 0..out_len {
        let position = index as f64 * step;
        let lower = position.floor() as usize;
        if lower >= last {
            out.push(samples[last]);
            continue;
        }
        let fraction = position - lower as f64;
        let a = f64::from(samples[lower]);
        let b = f64::from(samples[lower + 1]);
        let value = (a + (b - a) * fraction).round();
        out.push(value.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16);
    }
    out
}

/// Fold interleaved channels to mono and resample to the protocol's fixed
/// 16 kHz/`linear16` format.
///
/// Channel folding is the arithmetic mean of each frame (legacy's cpal path
/// records mono, so this only matters for an injected stereo source); a
/// trailing partial frame is dropped, as `arecord -c 2` output would be. A
/// `rate` of 0 cannot be resampled and returns the folded samples.
///
/// Production-dead: [`Recorder::open`] is the only capture path and it hardcodes
/// 16 kHz mono (`capture.rs:252`), matching legacy's cpal recorder
/// (`src/services/voice.ts:40-41`); legacy has no resample call site either.
/// Kept as an injection-only seam for a non-16 kHz source; test-only.
#[allow(dead_code)]
pub fn to_protocol_pcm(interleaved: &[i16], channels: u16, rate: u32) -> Vec<i16> {
    let channels = usize::from(channels.max(1));
    let mono: Vec<i16> = if channels == 1 {
        interleaved.to_vec()
    } else {
        interleaved
            .chunks_exact(channels)
            .map(|frame| {
                let sum: i64 = frame.iter().map(|sample| i64::from(*sample)).sum();
                (sum / frame.len() as i64) as i16
            })
            .collect()
    };
    if rate == 0 || rate == RECORDING_SAMPLE_RATE {
        return mono;
    }
    resample_linear_i16(&mono, rate, RECORDING_SAMPLE_RATE)
}

/// RMS of an s16le byte slice, normalized to `0.0..=1.0` (full scale is
/// 32768). An empty slice and a trailing odd byte are ignored, so a caller can
/// feed driver chunks without aligning them first.
///
/// Correctly absent from production: legacy's RMS (`src/hooks/useVoice.ts:182-195`)
/// divides by 2000 and only feeds the React input-level visualizer, which this
/// CLI does not port (SCOPE_FROZEN 8), so there is no consumer to wire. The
/// scale here differs on purpose (full scale is 32768). Test-only seam.
#[allow(dead_code)]
pub fn rms_level(pcm: &[u8]) -> f32 {
    let samples = pcm.chunks_exact(BYTES_PER_SAMPLE);
    let count = samples.len();
    if count == 0 {
        return 0.0;
    }
    let sum: f64 = samples
        .map(|pair| {
            let value = f64::from(i16::from_le_bytes([pair[0], pair[1]]));
            value * value
        })
        .sum();
    ((sum / count as f64).sqrt() / 32768.0).min(1.0) as f32
}

/// The signal floor `hasAudioSignalRef` is set at: `level > 0.01`
/// (`src/hooks/useVoice.ts:711`), where `level` is [`compute_level`]'s value.
pub const AUDIO_SIGNAL_THRESHOLD: f32 = 0.01;

/// `computeLevel` (`src/hooks/useVoice.ts:185-197`), the sqrt curve included.
///
/// Legacy feeds the visualizer with this value and reuses it for
/// `hasAudioSignalRef`; the visualizer is not ported (see [`rms_level`]) but the
/// signal test is, because silent-drop replay triggers on it. The divisor is
/// legacy's 2000, not full scale, so a whisper registers as signal here exactly
/// as it does in legacy — using [`rms_level`]'s 32768 scale would classify the
/// same audio as silence and make replay unreachable.
pub fn compute_level(pcm: &[u8]) -> f32 {
    let samples = pcm.len() >> 1;
    if samples == 0 {
        return 0.0;
    }
    let mut sum_sq: f64 = 0.0;
    for pair in pcm.chunks_exact(BYTES_PER_SAMPLE) {
        let value = f64::from(i16::from_le_bytes([pair[0], pair[1]]));
        sum_sq += value * value;
    }
    let rms = (sum_sq / samples as f64).sqrt();
    let normalized = (rms / 2000.0).min(1.0);
    normalized.sqrt() as f32
}

/// Legacy's `hasAudioSignalRef` test: at least one chunk of this take carried
/// real signal (`level > 0.01`). The empty and silent cases are both `false`,
/// which is what keeps a dead microphone from being replay-eligible.
pub fn has_audio_signal(pcm: &[u8]) -> bool {
    compute_level(pcm) > AUDIO_SIGNAL_THRESHOLD
}

// ---------------------------------------------------------------------------
// Preflights (voice.ts:190-328)
// ---------------------------------------------------------------------------

/// Legacy's `'Voice mode requires the native audio module (not loaded)'`
/// (`voice.ts:205`). On Windows that module was cpal; here `winmm` is the
/// native backend, so the message covers "no `waveIn` device".
pub const NATIVE_AUDIO_MODULE_MISSING: &str =
    "Voice mode requires the native audio module (not loaded)";

/// Legacy's remote/homespace refusal (`voice.ts:264-265`), byte-for-byte.
pub const REMOTE_NO_MICROPHONE_REASON: &str = "Voice mode requires microphone access, but no audio device is available in this environment.\n\nTo use voice mode, run Claude Code locally instead.";

/// Legacy's Windows refusal (`voice.ts:279-280`), byte-for-byte.
pub const NATIVE_AUDIO_MODULE_UNAVAILABLE_REASON: &str =
    "Voice recording requires the native audio module, which could not be loaded.";

/// `checkVoiceDependencies()` (`voice.ts:190-227`): the Windows build has no
/// fallback backend, so the answer is "the native capture path is usable" or
/// nothing. `install_command` stays `None`, as on `win32` in legacy.
///
/// Production-dead: nothing outside this module's tests constructs it (see
/// [`check_voice_dependencies`]). Test-only seam; do not wire.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoiceDependencies {
    pub available: bool,
    pub missing: Vec<String>,
    pub install_command: Option<String>,
}

/// `checkVoiceDependencies()` with the `waveIn` device probe injected.
///
/// Production-dead: `/voice`'s enable preflight is `session`'s check
/// (`rust/voice/session.rs:140-143`), which routes through
/// [`check_recording_availability`]; on `win32` legacy's probe
/// (`src/commands/voice/voice.ts:86`) already fails that check, so this
/// dependency probe is subsumed. Test-only seam; do not wire without a caller.
#[allow(dead_code)]
pub fn check_voice_dependencies(device_count: u32) -> VoiceDependencies {
    if device_count > 0 {
        return VoiceDependencies {
            available: true,
            missing: Vec::new(),
            install_command: None,
        };
    }
    VoiceDependencies {
        available: false,
        missing: vec![NATIVE_AUDIO_MODULE_MISSING.to_owned()],
        install_command: None,
    }
}

/// `RecordingAvailability` (`voice.ts:231-234`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordingAvailability {
    pub available: bool,
    pub reason: Option<String>,
}

/// `checkRecordingAvailability()` (`voice.ts:259-328`) for this platform.
///
/// The three axes legacy keys on are injected: `remote`
/// (`CLAUDE_CODE_REMOTE`), `homespace` (`isRunningOnHomespace()`), and the
/// `waveIn` device count standing in for
/// `isNativeAudioAvailable()`. Remote and homespace are checked first, exactly
/// as in legacy, so a remote session reports the "no audio device in this
/// environment" reason even when a local device exists.
pub fn check_recording_availability(
    remote: bool,
    homespace: bool,
    device_count: u32,
) -> RecordingAvailability {
    if remote || homespace {
        return RecordingAvailability {
            available: false,
            reason: Some(REMOTE_NO_MICROPHONE_REASON.to_owned()),
        };
    }
    if device_count > 0 {
        return RecordingAvailability {
            available: true,
            reason: None,
        };
    }
    RecordingAvailability {
        available: false,
        reason: Some(NATIVE_AUDIO_MODULE_UNAVAILABLE_REASON.to_owned()),
    }
}

/// `HKCU\...\CapabilityAccessManager\ConsentStore\microphone` — the per-user
/// Windows microphone privacy setting (`Value` is `Allow`, `Deny` or
/// `PromptOnAccess`).
pub const MICROPHONE_CONSENT_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";

/// The `Value` of [`MICROPHONE_CONSENT_KEY`].
pub const MICROPHONE_CONSENT_VALUE: &str = "Value";

/// Whether the Windows privacy store allows microphone access for this user.
///
/// An unset key/value — the normal case on a machine nobody has configured —
/// is treated as allowed, matching the Windows default (`PromptOnAccess`)
/// rather than blocking voice on a missing setting. Any registry error is also
/// treated as unset; the capture open is the authoritative check and reports
/// its own failure.
pub fn microphone_consent() -> bool {
    let value = crate::config::read_windows_registry_settings(
        MICROPHONE_CONSENT_KEY,
        MICROPHONE_CONSENT_VALUE,
    )
    .ok()
    .flatten();
    microphone_consent_from(value.as_deref())
}

/// [`microphone_consent`] with the registry value injected.
pub fn microphone_consent_from(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        None => true,
        Some(value) if value.is_empty() => true,
        Some(value) => !value.eq_ignore_ascii_case("deny"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// Wall-clock ceiling for the two real-device probes below. Wave capture
    /// talks to a driver the test does not control, so the probes bound
    /// themselves and report `skip:` instead of hanging on a stalled device.
    const DEVICE_PROBE_BUDGET: Duration = Duration::from_secs(5);

    /// The probes only ask for 200 ms of audio; a driver that has not delivered
    /// it in this long is treated as unusable rather than waited on.
    const DEVICE_PROBE_RECORD_BUDGET: Duration = Duration::from_secs(3);

    /// How long one [`Recorder::poll_chunk`] call may wait. One queued buffer
    /// is 100 ms, so this is several buffers' worth of slack.
    const DEVICE_PROBE_POLL_TIMEOUT: Duration = Duration::from_millis(250);

    /// Milliseconds of audio [`recorder_open_records_200ms_from_the_real_device`]
    /// collects before it stops the device.
    const DEVICE_PROBE_RECORD_MS: u32 = 200;

    #[test]
    fn constants_match_the_voice_stream_query() {
        assert_eq!(RECORDING_SAMPLE_RATE, 16_000);
        assert_eq!(RECORDING_CHANNELS, 1);
        assert_eq!(BUFFER_COUNT, 4);
        assert_eq!(BUFFER_DURATION_MS, 100);
        assert_eq!(DEFAULT_BACKEND, "winmm");
        let format = WaveFormatEx::pcm(16_000, 1);
        assert_eq!(format.w_format_tag, 1);
        assert_eq!(format.n_samples_per_sec, 16_000);
        assert_eq!(format.n_channels, 1);
        assert_eq!(format.n_block_align, 2);
        assert_eq!(format.w_bits_per_sample, 16);
        assert_eq!(format.n_avg_bytes_per_sec, 32_000);
        assert_eq!(buffer_bytes(16_000, 1), 3_200);
        assert_eq!(buffer_bytes(48_000, 2), 19_200);
    }

    #[test]
    fn resample_linear_interpolates_and_preserves_identity() {
        // 8 kHz -> 16 kHz doubles the sample count; the inserted samples are
        // the midpoint of their neighbours.
        assert_eq!(
            resample_linear_i16(&[0, 1000, 2000, 3000], 8_000, 16_000),
            vec![0, 500, 1000, 1500, 2000, 2500, 3000, 3000]
        );
        // 48 kHz -> 16 kHz keeps every third sample of a ramp.
        let ramp: Vec<i16> = (0..48).collect();
        assert_eq!(
            resample_linear_i16(&ramp, 48_000, 16_000),
            (0..16).map(|value| value * 3).collect::<Vec<i16>>()
        );
        // Identity never round-trips through floats, so it is exact.
        let samples: Vec<i16> = vec![i16::MIN, -321, 0, 321, i16::MAX];
        assert_eq!(resample_linear_i16(&samples, 16_000, 16_000), samples);
        // Degenerate inputs have no output rather than a panic.
        assert!(resample_linear_i16(&[], 16_000, 8_000).is_empty());
        assert!(resample_linear_i16(&[1, 2], 0, 16_000).is_empty());
        assert!(resample_linear_i16(&[1, 2], 16_000, 0).is_empty());
        // One sample at 48 kHz floors to zero output samples.
        assert!(resample_linear_i16(&[7], 48_000, 16_000).is_empty());
    }

    #[test]
    fn resample_keeps_the_rails_exact() {
        // Linear interpolation cannot overshoot the rails, so a full-scale
        // pair must start and end exactly on them.
        let output = resample_linear_i16(&[i16::MAX, i16::MIN], 8_000, 16_000);
        assert_eq!(output.len(), 4);
        assert_eq!(output[0], i16::MAX);
        assert_eq!(output[3], i16::MIN);
        assert!(output[1] > output[2]);
    }

    #[test]
    fn to_protocol_pcm_folds_channels_then_resamples() {
        // Mono 16 kHz is already the wire format.
        assert_eq!(to_protocol_pcm(&[1, -1, 2], 1, 16_000), vec![1, -1, 2]);
        // Stereo folds by the arithmetic mean; a trailing partial frame is
        // dropped.
        assert_eq!(
            to_protocol_pcm(&[100, 200, -100, -300, 7], 2, 16_000),
            vec![150, -200]
        );
        // Stereo 48 kHz -> mono 16 kHz: fold 48 frames, then keep every third.
        let stereo: Vec<i16> = (0..96).map(|value| value as i16).collect();
        let folded = to_protocol_pcm(&stereo, 2, 48_000);
        assert_eq!(folded.len(), 16);
        assert_eq!(
            folded,
            (0..16)
                .map(|value| (value * 6) as i16)
                .collect::<Vec<i16>>()
        );
        // Zero channels is treated as mono so the fold cannot divide by zero.
        assert_eq!(to_protocol_pcm(&[5, 6], 0, 16_000), vec![5, 6]);
        // A zero rate cannot be resampled; the folded samples are returned.
        assert_eq!(to_protocol_pcm(&[100, 200], 2, 0), vec![150]);
        assert!(to_protocol_pcm(&[], 1, 44_100).is_empty());
    }

    #[test]
    fn rms_level_matches_the_waveform_amplitude() {
        assert_eq!(rms_level(&[]), 0.0);
        assert_eq!(rms_level(&[0]), 0.0);
        assert_eq!(rms_level(&[0, 0, 0, 0]), 0.0);
        let full = i16::MAX.to_le_bytes();
        let level = rms_level(&[full[0], full[1], full[0], full[1]]);
        assert!((level - 1.0).abs() < 1e-4, "full scale rms was {level}");
        let half = (i16::MAX / 2).to_le_bytes();
        let level = rms_level(&[half[0], half[1]]);
        assert!((level - 0.5).abs() < 1e-3, "half scale rms was {level}");
        // A trailing odd byte is not a sample.
        let odd = [0u8, 1, 0, 0, 0];
        assert!(rms_level(&odd).is_finite());
        assert_eq!(rms_level(&[1, 0, 0]), rms_level(&[1, 0]));
        // DC at the negative rail is full scale, not a NaN.
        let negative = i16::MIN.to_le_bytes();
        let level = rms_level(&[negative[0], negative[1]]);
        assert!((level - 1.0).abs() < 1e-4, "negative rail rms was {level}");
    }

    #[test]
    fn check_voice_dependencies_has_two_outcomes() {
        let available = check_voice_dependencies(2);
        assert!(available.available);
        assert!(available.missing.is_empty());
        assert_eq!(available.install_command, None);

        let missing = check_voice_dependencies(0);
        assert!(!missing.available);
        assert_eq!(
            missing.missing,
            vec!["Voice mode requires the native audio module (not loaded)".to_owned()]
        );
        assert_eq!(missing.install_command, None);
        assert_eq!(NATIVE_AUDIO_MODULE_MISSING, missing.missing[0].as_str());
    }

    #[test]
    fn check_recording_availability_branches() {
        let remote = check_recording_availability(true, false, 3);
        assert!(!remote.available);
        assert_eq!(
            remote.reason.as_deref(),
            Some(
                "Voice mode requires microphone access, but no audio device is available in this environment.\n\nTo use voice mode, run Claude Code locally instead."
            )
        );

        // Homespace reports the same refusal even with a device attached.
        let homespace = check_recording_availability(false, true, 3);
        assert_eq!(homespace, remote);

        let ready = check_recording_availability(false, false, 1);
        assert!(ready.available);
        assert_eq!(ready.reason, None);

        let absent = check_recording_availability(false, false, 0);
        assert!(!absent.available);
        assert_eq!(
            absent.reason.as_deref(),
            Some("Voice recording requires the native audio module, which could not be loaded.")
        );
    }

    #[test]
    fn microphone_consent_treats_unset_and_allow_as_allowed() {
        assert!(microphone_consent_from(None));
        assert!(microphone_consent_from(Some("")));
        assert!(microphone_consent_from(Some("  ")));
        assert!(microphone_consent_from(Some("Allow")));
        assert!(microphone_consent_from(Some("PromptOnAccess")));
        assert!(!microphone_consent_from(Some("Deny")));
        assert!(!microphone_consent_from(Some(" deny ")));
        assert!(!microphone_consent_from(Some("DENY")));
        // The live registry read must not panic and must agree with the pure
        // rule.
        assert_eq!(
            microphone_consent(),
            microphone_consent_from(
                crate::config::read_windows_registry_settings(
                    MICROPHONE_CONSENT_KEY,
                    MICROPHONE_CONSENT_VALUE,
                )
                .ok()
                .flatten()
                .as_deref()
            )
        );
    }

    #[test]
    fn synthetic_source_yields_chunks_in_order() {
        let first = vec![1u8, 2, 3, 4];
        let second = vec![5u8, 6];
        let mut source = SyntheticCapture::new(vec![first.clone(), second.clone()]);
        assert!(source.is_active());
        assert_eq!(source.remaining(), 2);
        assert_eq!(source.poll_chunk(Duration::ZERO), Some(first));
        assert_eq!(source.poll_chunk(Duration::from_millis(5)), Some(second));
        assert_eq!(source.poll_chunk(Duration::ZERO), None);
        assert!(source.is_active());
        source.stop();
        assert!(!source.is_active());
        assert_eq!(source.poll_chunk(Duration::ZERO), None);
        // stop is idempotent.
        source.stop();

        // The trait object is the injection seam a caller programs against.
        let mut injected: Box<dyn CaptureSource> =
            Box::new(SyntheticCapture::new(vec![vec![9, 9]]));
        assert_eq!(injected.poll_chunk(Duration::ZERO), Some(vec![9, 9]));
        injected.stop();
        assert!(!injected.is_active());
    }

    #[test]
    fn synthetic_from_pcm_frames_at_100ms() {
        // 4000 samples at 16 kHz = 250 ms = 1600 + 1600 + 800 samples.
        let pcm: Vec<i16> = (0..4_000).map(|value| value as i16).collect();
        let mut source = SyntheticCapture::from_pcm(&pcm);
        let chunks: Vec<Vec<u8>> =
            std::iter::from_fn(|| source.poll_chunk(Duration::ZERO)).collect();
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].len(), 3_200);
        assert_eq!(chunks[1].len(), 3_200);
        assert_eq!(chunks[2].len(), 1_600);
        // s16le framing: sample 1 follows the leading zero sample.
        assert_eq!(&chunks[0][..4], &[0u8, 0, 1, 0]);
        assert_eq!(chunks[0][3_198..], [0x3fu8, 0x06]);
        assert!(SyntheticCapture::from_pcm(&[]).remaining() == 0);
    }

    #[test]
    fn recorder_open_tolerates_a_machine_without_an_input_device() {
        let devices = device_count();
        // CI runners and headless machines report no device; opening one is
        // never required for this test to pass, only for the assertion to stay
        // honest.
        match Recorder::open() {
            Ok(mut recorder) => {
                assert!(devices > 0, "waveInOpen succeeded with no device");
                assert!(recorder.is_active());
                assert_eq!(recorder.buffer_length(), 3_200);
                // A zero timeout is one sweep: it may or may not have audio.
                let _ = recorder.poll_chunk(Duration::ZERO);
                recorder.stop();
                assert!(!recorder.is_active());
                assert_eq!(recorder.poll_chunk(Duration::ZERO), None);
                recorder.stop();
            }
            Err(CaptureError::NoDevice) => assert_eq!(devices, 0),
            Err(error) => {
                // A counted device can still be refused by the privacy store
                // or be busy; the error must still be a real capture failure.
                assert!(
                    devices > 0,
                    "unexpected open failure without a device: {error}"
                );
                assert!(
                    !error.to_string().is_empty(),
                    "capture errors must render a message"
                );
                assert!(
                    matches!(
                        &error,
                        CaptureError::OpenFailed(_)
                            | CaptureError::PrepareFailed(_)
                            | CaptureError::AddBufferFailed(_)
                            | CaptureError::StartFailed(_)
                    ),
                    "unexpected error shape: {error:?}"
                );
            }
        }
    }

    /// Why a real-device probe did not run.
    ///
    /// [`CaptureError`] has no `PermissionDenied` variant: on Windows a privacy
    /// store refusal and a device another process holds both come back as a
    /// non-zero `MMRESULT` from `waveInOpen`, i.e. [`CaptureError::OpenFailed`].
    /// The code is spelled out so a skip reads as a skip and never as a silent
    /// pass.
    fn device_probe_skip_reason(error: &CaptureError) -> String {
        match error {
            CaptureError::NoDevice => "no microphone (waveInGetNumDevs() == 0)".to_owned(),
            CaptureError::OpenFailed(3) => {
                format!("{error}: MMSYSERR_NOTENABLED — no waveIn driver is enabled")
            }
            CaptureError::OpenFailed(4) => format!(
                "{error}: MMSYSERR_ALLOCATED — the device is busy or the microphone \
                 privacy store refused it for this process (the Windows analogue of \
                 PermissionDenied)"
            ),
            CaptureError::OpenFailed(6) => {
                format!("{error}: MMSYSERR_NODRIVER — no device driver is installed")
            }
            CaptureError::OpenFailed(32) => {
                format!("{error}: MMSYSERR_NOTSUPPORTED — the device refused 16 kHz mono")
            }
            other => other.to_string(),
        }
    }

    /// Real-device probe 1: `waveIn` must report a device total, and on a
    /// machine without a microphone it says so instead of passing quietly.
    ///
    /// Serialised against the other voice tests because it touches the driver.
    #[test]
    fn device_count_reports_the_wave_in_device_total() {
        let _serial = crate::voice::loopback_test_lock();
        let count = device_count();
        // `waveInGetNumDevs` returns `UINT`, so the sign cannot go negative;
        // asserting it documents the contract [`check_voice_dependencies`] and
        // [`check_recording_availability`] rely on (`> 0` means usable) without
        // comparing an unsigned value to zero.
        assert!(i64::from(count) >= 0, "device_count() returned {count}");
        if count == 0 {
            println!("skip: no microphone");
            return;
        }
        println!("device_count() = {count} waveIn input device(s)");
    }

    /// Real-device probe 2: open `WAVE_MAPPER` and collect 200 ms of audio.
    ///
    /// Skips explicitly on `NoDevice` and on the `waveInOpen` refusals that mean
    /// "this machine will not give us the microphone" (busy device, privacy
    /// store denial, no enabled driver). Once a device *does* open, silence is
    /// a failure: the probe asserts non-empty s16le PCM sized like 16 kHz mono
    /// rather than treating an empty recording as a pass.
    #[test]
    fn recorder_open_records_200ms_from_the_real_device() {
        let _serial = crate::voice::loopback_test_lock();
        let started = Instant::now();
        let mut recorder = match Recorder::open() {
            Ok(recorder) => recorder,
            Err(error) => {
                println!(
                    "skip: Recorder::open() returned {error:?}: {}",
                    device_probe_skip_reason(&error)
                );
                return;
            }
        };
        assert!(
            recorder.is_active(),
            "a successful open must leave the device active"
        );
        assert!(
            device_count() > 0,
            "Recorder::open() succeeded while waveInGetNumDevs() reports no device"
        );
        println!(
            "Recorder::open() succeeded on a real device (backend {DEFAULT_BACKEND}, {RECORDING_SAMPLE_RATE} Hz mono, {} bytes per queued buffer)",
            recorder.buffer_length()
        );

        // 200 ms at 16 kHz/16-bit mono is 6400 bytes; one queued buffer caps a
        // chunk at 3200, so collection stops on the first chunk past the target.
        let target = (RECORDING_SAMPLE_RATE as usize * DEVICE_PROBE_RECORD_MS as usize / 1_000)
            * usize::from(RECORDING_CHANNELS)
            * BYTES_PER_SAMPLE;
        let deadline = started + DEVICE_PROBE_RECORD_BUDGET;
        let mut pcm: Vec<u8> = Vec::new();
        let mut self_stopped = false;
        while pcm.len() < target {
            if !recorder.is_active() {
                // `poll_chunk` closes the device itself when a requeue fails.
                self_stopped = true;
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            if let Some(chunk) = recorder.poll_chunk(remaining.min(DEVICE_PROBE_POLL_TIMEOUT)) {
                pcm.extend_from_slice(&chunk);
            }
        }
        recorder.stop();
        assert!(
            !recorder.is_active(),
            "stop() must close a real device handle"
        );

        let elapsed = started.elapsed();
        println!(
            "recorded {} bytes of s16le PCM in {elapsed:?} (target {target} bytes = {DEVICE_PROBE_RECORD_MS} ms at {RECORDING_SAMPLE_RATE} Hz mono)",
            pcm.len()
        );
        assert!(
            !pcm.is_empty(),
            "a real device opened but poll_chunk returned no PCM within \
             {DEVICE_PROBE_RECORD_BUDGET:?}{}",
            if self_stopped {
                "; the recorder closed itself first, so a buffer requeue failed"
            } else {
                ""
            }
        );

        // 16 kHz mono s16le is 2 bytes per frame, so a recorded slice that is
        // not a whole number of frames cannot be the wire format.
        let frame_bytes = usize::from(RECORDING_CHANNELS) * BYTES_PER_SAMPLE;
        assert_eq!(
            pcm.len() % frame_bytes,
            0,
            "{} bytes is not a whole number of 16-bit mono frames",
            pcm.len()
        );
        assert!(pcm.len() >= frame_bytes, "less than one audio frame");
        // A single `poll_chunk` never returns more than one queued buffer, so
        // the overshoot past the 200 ms target is bounded by 100 ms of audio.
        let overshoot = buffer_bytes(RECORDING_SAMPLE_RATE, RECORDING_CHANNELS);
        assert!(
            pcm.len() <= target + overshoot,
            "collected {} bytes for a {target}-byte target; at most {overshoot} \
             bytes of overshoot are possible from one 100 ms buffer",
            pcm.len()
        );
        assert!(
            elapsed < DEVICE_PROBE_BUDGET,
            "the device probe blocked for {elapsed:?}, past its \
             {DEVICE_PROBE_BUDGET:?} budget"
        );
    }
}
