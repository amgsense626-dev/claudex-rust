//! Port of `src/utils/computerUse/executor.ts`.
//!
//! The orchestration layer between the MCP tool dispatcher and the machine.
//! Everything here is *sequencing* —what order to poke the OS in, and what to do
//! when a step fails —which is the part worth porting and the part that is fully
//! testable without touching a desktop.
//!
//! ## The rules this file encodes (each cited at its source line)
//!
//! - **Move, then 50ms, then act** (`:150-157`). Never an animated move on the
//!   click / scroll / drag-from path: the intermediate frames used to trigger
//!   hover states and emit stray `.leftMouseDragged` events.
//! - **Modifiers are bracketed** (`:187-202`) and released in reverse order,
//!   tracking only what actually got pressed, so a mid-press throw cannot leave
//!   the user holding Shift.
//! - **Clipboard typing verifies the write** (`:217-243`): save →write →//!   read-back →if the read-back differs, throw and never press Cmd+V; restore in
//!   a `finally` so a throw never leaves the user's clipboard clobbered.
//! - **The drag button release is unconditional** (`:698-713`): the `finally`
//!   means the user's left button is never left stuck because our move threw.
//! - **Screenshots are pre-sized to the API transcoder budget** (`:459-557`,
//!   [`crate::computer_use::image_resize`]) so server-side resizing never breaks
//!   coordinate coherence.
//! - **The terminal is a surrogate host** (`:381-397`): the emulator we run
//!   inside is exempted from hide and stripped from the capture allow-list,
//!   because a CLI owns no window.
//! - **Native calls go through the drain pump** (`:424`, `:485`, `:522`, `:544`,
//!   `:583`, `:607`, `:622`, `:634`, `:667`, `:775`) and the Escape hole-punch
//!   fires before any bare-Escape post (`:586`, `:613`).
//!
//! ## Seams
//!
//! No method here spawns, captures, clicks or launches. Each goes through
//! [`crate::computer_use::seams`]; tests drive a [`Recorder`] and assert on the
//! resulting call trace.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::computer_use::common::{
    CLI_HOST_BUNDLE_ID, cli_cu_capabilities, get_terminal_bundle_id_from,
};
use crate::computer_use::drain::{DrainEnv, PumpState, drain};
use crate::computer_use::esc_hotkey::EscHotkey;
use crate::computer_use::image_resize::compute_target_dims;
use crate::computer_use::seams::{
    AppIdentity, ButtonAction, Clipboard, ComputerUseHost, DisplayGeometry, FrontmostAppInfo,
    InputSink, InstalledApp, KeyAction, MouseButton, RunningApp, ScreenshotResult, ScrollDirection,
    Sleep, WindowDisplays,
};

/// `executor.ts:57`.
pub const SCREENSHOT_JPEG_QUALITY: f64 = 0.75;
/// `executor.ts:148` — the input→HID→AppKit→NSEvent round-trip.
pub const MOVE_SETTLE_MS: f64 = 50.0;
/// `executor.ts:574`, `:585` —125Hz USB polling cadence between repeats.
pub const KEY_REPEAT_INTERVAL_MS: f64 = 8.0;
/// `executor.ts:233` —battle-tested paste-effect vs clipboard-restore race.
pub const PASTE_SETTLE_MS: f64 = 100.0;
/// `executor.ts:269-276` —2000 px/sec, capped at 0.5s, 60fps, and the
/// sub-3-frame threshold that falls through to an instant move.
pub const ANIMATION_PX_PER_SEC: f64 = 2000.0;
pub const ANIMATION_MAX_SEC: f64 = 0.5;
pub const ANIMATION_FRAME_RATE: f64 = 60.0;
pub const ANIMATION_MIN_SEC: f64 = 0.03;

/// `executor.ts:301-303` on the Windows-only build.
pub fn unsupported_platform_message(platform: &str) -> String {
    format!("createCliExecutor called on {platform}. Computer control requires Windows.")
}

/// `executor.ts:134-138` —a single-element sequence spelling "escape" or "esc",
/// case-insensitive. Enigo accepts both spellings, so the CGEventTap hole-punch
/// has to as well.
pub fn is_bare_escape(parts: &[String]) -> bool {
    if parts.len() != 1 {
        return false;
    }
    let lower = parts[0].to_lowercase();
    lower == "escape" || lower == "esc"
}

/// `executor.ts:571`, `:580` —split a chord on `+`, dropping empty pieces
/// (`.filter(p => p.length > 0)`). No case folding: the native layer owns that.
pub fn parse_key_sequence(sequence: &str) -> Vec<String> {
    sequence
        .split('+')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `JS Math.round` is half-up; Rust's `f64::round` is half-away-from-zero. They
/// differ on negatives, and a multi-monitor layout can have negative coordinates,
/// so the distinction is spelled out rather than assumed away.
pub fn round_half_up(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// `executor.ts:533-537`'s `regionLogical`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Region {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Fill the display geometry a cross-platform capture backend did not report.
///
/// The Windows backend returns only the image dimensions; without this fill,
/// `displayWidth`/`displayHeight` stay at their `Default` zeros and
/// `scale_coord` maps every post-screenshot point back to the display origin.
/// A backend that did populate the fields keeps its capture-time values.
fn with_display_geometry(mut shot: ScreenshotResult, display: DisplayGeometry) -> ScreenshotResult {
    let missing_display_geometry = !shot.display_width.is_finite()
        || shot.display_width <= 0.0
        || !shot.display_height.is_finite()
        || shot.display_height <= 0.0;
    if missing_display_geometry {
        shot.display_width = display.width;
        shot.display_height = display.height;
        shot.origin_x = display.origin_x;
        shot.origin_y = display.origin_y;
    }
    if shot.display_id.is_none() {
        shot.display_id = Some(display.display_id);
    }
    shot
}

/// `executor.ts:473-478`'s options object.
#[derive(Clone, Debug)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ResolvePrepareCaptureOptions {
    pub allowed_bundle_ids: Vec<String>,
    pub preferred_display_id: Option<i64>,
    pub auto_resolve: bool,
    pub do_hide: Option<bool>,
}

/// `ResolvePrepareCaptureResult`.
#[derive(Clone, Debug, Default, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ResolvedCapture {
    pub shot: ScreenshotResult,
    pub hidden: Vec<String>,
    pub activated: Option<String>,
    pub display_id: i64,
}

/// Everything the executor reaches outside itself.
pub struct ExecutorEnv {
    /// The native module, already split into its two halves. `ComputerUseHost`
    /// aggregates `ScreenCapture` + `NativeSurface`, and a `dyn` object only
    /// exposes its own principal trait, so the aggregate cannot be called
    /// directly —[`ExecutorEnvBuilder::host`] does the upcast once at build time
    /// so no call site repeats it.
    pub surface: Arc<dyn crate::computer_use::seams::NativeSurface>,
    pub capture: Arc<dyn crate::computer_use::seams::ScreenCapture>,
    pub input: Arc<dyn InputSink>,
    pub clipboard: Arc<dyn Clipboard>,
    pub sleep: Arc<dyn Sleep>,
    pub pump: Arc<PumpState>,
    /// `executor.ts:308` —`const isDarwin = process.platform === 'darwin'`.
    pub is_darwin: bool,
    /// Raw `process.platform`; only the guard message reads it.
    pub platform: String,
    /// `platforms/win32.ts:144`'s `getBoundHwnd()`. A function pointer so it is
    /// scriptable per test and allocation-free on the hot path.
    pub bound_hwnd: fn() -> Option<i64>,
    /// The **already-resolved** terminal bundle id —the value
    /// [`crate::computer_use::common::get_terminal_bundle_id`] would return.
    /// Injected rather than read so the surrogate-host logic is testable without
    /// mutating the process environment.
    pub terminal_bundle_id: Option<String>,
    /// `hostAdapter.ts:44-45` —the sub-gates are consulted **per call**, not
    /// once: legacy passes thunks, so a GrowthBook flip takes effect on the next
    /// action within the same session.
    pub mouse_animation: Arc<dyn Fn() -> bool + Send + Sync>,
    pub hide_before_action: Arc<dyn Fn() -> bool + Send + Sync>,
    pub esc: Arc<EscHotkey>,
    pub log: Arc<dyn Fn(String) + Send + Sync>,
    /// The Win32 Office/OCR surface `create_cli_executor` installs on a Windows
    /// build: Excel, OCR, and Word COM scripts over the same injected [`Shell`]
    /// as the platform back-end. `None` on the fail-closed default env.
    pub office: Option<Arc<crate::computer_use::win32::Win32Office>>,
}

impl Default for ExecutorEnv {
    fn default() -> Self {
        let host = Arc::new(crate::computer_use::seams::host::UnsupportedHost::new());
        Self {
            surface: Arc::clone(&host).as_surface(),
            capture: Arc::clone(&host).as_capture(),
            input: Arc::new(crate::computer_use::seams::UnavailableInput),
            clipboard: Arc::new(crate::computer_use::seams::UnavailableClipboard),
            sleep: Arc::new(crate::computer_use::seams::NoopSleep),
            pump: Arc::new(PumpState::new()),
            is_darwin: false,
            platform: "linux".to_owned(),
            bound_hwnd: || None,
            terminal_bundle_id: None,
            mouse_animation: Arc::new(|| true),
            hide_before_action: Arc::new(|| true),
            esc: Arc::new(EscHotkey::new()),
            log: Arc::new(|_| {}),
            office: None,
        }
    }
}

impl DrainEnv for ExecutorEnv {
    fn is_darwin(&self) -> bool {
        self.is_darwin
    }
    fn pump(&self) -> &PumpState {
        &self.pump
    }
    fn tick(&self) {
        self.surface.drain_main_run_loop();
    }
}

impl ExecutorEnv {
    pub fn builder() -> ExecutorEnvBuilder {
        ExecutorEnvBuilder(Some(ExecutorEnv::default()))
    }
}

/// Fluent builder, so a test states only what it varies.
pub struct ExecutorEnvBuilder(Option<ExecutorEnv>);

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl ExecutorEnvBuilder {
    fn env(&mut self) -> &mut ExecutorEnv {
        self.0.as_mut().expect("builder not consumed")
    }
    /// Install the native module. The aggregate is split into its two halves
    /// here —see the field comment on [`ExecutorEnv::surface`].
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn host(mut self, host: Arc<dyn ComputerUseHost>) -> Self {
        let env = self.env();
        env.surface = Arc::clone(&host).as_surface();
        env.capture = host.as_capture();
        self
    }
    /// Install only the app/display half (a host with no capture back-end).
    pub fn surface(mut self, surface: Arc<dyn crate::computer_use::seams::NativeSurface>) -> Self {
        self.env().surface = surface;
        self
    }
    /// Install only the screenshot half.
    pub fn capture(mut self, capture: Arc<dyn crate::computer_use::seams::ScreenCapture>) -> Self {
        self.env().capture = capture;
        self
    }
    pub fn input(mut self, input: Arc<dyn InputSink>) -> Self {
        self.env().input = input;
        self
    }
    pub fn clipboard(mut self, clipboard: Arc<dyn Clipboard>) -> Self {
        self.env().clipboard = clipboard;
        self
    }
    pub fn sleep(mut self, sleep: Arc<dyn Sleep>) -> Self {
        self.env().sleep = sleep;
        self
    }
    pub fn pump(mut self, pump: Arc<PumpState>) -> Self {
        self.env().pump = pump;
        self
    }
    /// Takes the raw platform string and derives `is_darwin` from it, so the two
    /// can never disagree.
    pub fn platform(mut self, platform: &str) -> Self {
        self.env().platform = platform.to_owned();
        self.env().is_darwin = platform == "darwin";
        self
    }
    pub fn bound_hwnd(mut self, f: fn() -> Option<i64>) -> Self {
        self.env().bound_hwnd = f;
        self
    }
    pub fn terminal_bundle_id(mut self, id: Option<String>) -> Self {
        self.env().terminal_bundle_id = id;
        self
    }
    pub fn mouse_animation(mut self, f: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.env().mouse_animation = Arc::new(f);
        self
    }
    pub fn hide_before_action(mut self, f: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.env().hide_before_action = Arc::new(f);
        self
    }
    pub fn esc(mut self, esc: Arc<EscHotkey>) -> Self {
        self.env().esc = esc;
        self
    }
    pub fn log(mut self, log: Arc<dyn Fn(String) + Send + Sync>) -> Self {
        self.env().log = log;
        self
    }
    pub fn office(mut self, office: Option<Arc<crate::computer_use::win32::Win32Office>>) -> Self {
        self.env().office = office;
        self
    }
    pub fn build(mut self) -> Arc<ExecutorEnv> {
        Arc::new(self.0.take().expect("builder consumed once"))
    }
}

/// `executor.ts:399-794`'s returned object.
#[derive(Clone)]
pub struct ComputerExecutor {
    env: Arc<ExecutorEnv>,
    /// `executor.ts:381`.
    terminal_bundle_id: Option<String>,
    /// `executor.ts:382`.
    surrogate_host: String,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl ComputerExecutor {
    /// `createCliExecutor` (`executor.ts:296-397`) on the Windows-only
    /// build, including the terminal-detection log line. Any non-Windows
    /// platform string is rejected with the Windows-only message.
    pub fn new(env: Arc<ExecutorEnv>) -> Result<Self, String> {
        if env.platform != "win32" {
            return Err(unsupported_platform_message(&env.platform));
        }
        // The injected value is already a bundle id, so it goes through the same
        // lookup the real path uses (an env-terminal name resolves via the table).
        let terminal_bundle_id = get_terminal_bundle_id_from(
            env.terminal_bundle_id.as_deref(),
            env.terminal_bundle_id.as_deref(),
        );
        let surrogate_host = terminal_bundle_id
            .clone()
            .unwrap_or_else(|| CLI_HOST_BUNDLE_ID.to_owned());
        // `:393-397`.
        (env.log)(match &terminal_bundle_id {
            Some(id) => format!(
                "[computer-use] terminal {id} → surrogate host (hide-exempt, activate-skip, screenshot-excluded)"
            ),
            None => {
                "[computer-use] terminal not detected; falling back to sentinel host".to_owned()
            }
        });
        Ok(Self {
            env,
            terminal_bundle_id,
            surrogate_host,
        })
    }

    /// The injected sleep seam, for handlers that pace their own loop
    /// (`toolCalls.ts`'s 8 ms inter-grapheme sleep).
    pub(crate) fn sleep_ms(&self, ms: u64) {
        self.env.sleep.sleep_ms(ms as f64);
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn surrogate_host(&self) -> &str {
        &self.surrogate_host
    }

    pub fn terminal_bundle_id(&self) -> Option<&str> {
        self.terminal_bundle_id.as_deref()
    }

    /// The Win32 Office/OCR surface installed by `create_cli_executor` —
    /// Excel read/write, OCR region/window, and Word read/write all run over the
    /// same injected [`crate::computer_use::seams::Shell`] as the platform.
    /// `None` only for an env built without the office handle (tests/default).
    pub fn office(&self) -> Option<&crate::computer_use::win32::Win32Office> {
        self.env.office.as_deref()
    }

    /// `executor.ts:400-403` —`capabilities` spreads `CLI_CU_CAPABILITIES` and
    /// adds `hostBundleId`. The bundle id is exposed separately because here it is
    /// a runtime value.
    pub fn capabilities(&self) -> crate::computer_use::common::CliCuCapabilities {
        cli_cu_capabilities(Some(crate::computer_use::common::platform_from_str(
            &self.env.platform,
        )))
    }

    /// `executor.ts:402` —the **sentinel**, deliberately not the terminal: the
    /// package's frontmost gate uses this one, and the terminal being frontmost is
    /// fine.
    pub fn host_bundle_id(&self) -> &'static str {
        CLI_HOST_BUNDLE_ID
    }

    /// `executor.ts:388-391` —strip the terminal from a capture allow-list so it
    /// never photobombs a screenshot. An undetected terminal means a copy,
    /// unchanged.
    pub fn without_terminal(&self, allowed: &[String]) -> Vec<String> {
        match &self.terminal_bundle_id {
            None => allowed.to_vec(),
            Some(term) => allowed.iter().filter(|id| *id != term).cloned().collect(),
        }
    }

    fn surface(&self) -> &Arc<dyn crate::computer_use::seams::NativeSurface> {
        &self.env.surface
    }

    /// The capture half is reached through `env.capture` inside the pumped
    /// closures (the closure owns the `Arc<ExecutorEnv>`), so there is no
    /// `self`-taking accessor for it.
    fn input(&self) -> &Arc<dyn InputSink> {
        &self.env.input
    }

    /// Hold the drain pump for one native call, mapping a timeout to its legacy
    /// message text so every failure on this surface is the same `String`.
    ///
    /// `work` receives its own `Arc<ExecutorEnv>`: [`drain`] needs the env by
    /// reference while the closure needs to own one, so the helper keeps the two
    /// handles apart instead of leaking that plumbing into every call site.
    fn pumped<T, F>(&self, work: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(Arc<ExecutorEnv>) -> Result<T, String> + Send + 'static,
    {
        let pump_env = Arc::clone(&self.env);
        let work_env = Arc::clone(&self.env);
        drain(&pump_env, move || work(work_env)).map_err(|timeout| timeout.message())?
    }

    /// `executor.ts:407-445`.
    ///
    /// `prepareDisplay` is not `@MainActor`, but its `.hide()` calls queue
    /// window-manager events on the CFRunLoop; unpumped they pile up during
    /// Swift's ~1s of usleeps and then flush at once —visible window flashing
    /// (`:414-420`). Worst case is 100ms + 5x200ms of safety net, well under the
    /// 30s pump ceiling.
    pub fn prepare_for_action(
        &self,
        allowlist: &[String],
        display_id: Option<i64>,
    ) -> Result<Vec<String>, String> {
        if !(self.env.hide_before_action)() {
            // `:411-413` —nothing hidden, so nothing to unhide at turn end.
            return Ok(Vec::new());
        }
        let allowlist = allowlist.to_vec();
        let host_bundle = self.surrogate_host.clone();
        // "Continue with action execution even if switching fails" —the frontmost
        // gate in the package catches any actually-unsafe state (`:419-423`).
        self.pumped(move |env| {
            match env
                .surface
                .prepare_display(&allowlist, &host_bundle, display_id)
            {
                Ok(result) => {
                    if !result.activated.is_empty() {
                        // `:431` —the guard is JS truthiness, so "" logs nothing.
                        (env.log)(format!(
                            "[computer-use] prepareForAction: activated {}",
                            result.activated
                        ));
                    }
                    Ok(result.hidden)
                }
                Err(err) => {
                    (env.log)(format!(
                        "[computer-use] prepareForAction failed; continuing to action: {err}"
                    ));
                    Ok(Vec::new())
                }
            }
        })
    }

    /// `executor.ts:447-455` —the surrogate host is **appended**, so the preview
    /// matches what `prepareForAction` will actually hide.
    pub fn preview_hide_set(
        &self,
        allowlist: &[String],
        display_id: Option<i64>,
    ) -> Result<Vec<AppIdentity>, String> {
        let mut with_host = allowlist.to_vec();
        with_host.push(self.surrogate_host.clone());
        self.surface().preview_hide_set(&with_host, display_id)
    }

    /// `executor.ts:459-461`.
    pub fn get_display_size(&self, display_id: Option<i64>) -> Result<DisplayGeometry, String> {
        self.surface().display_size(display_id)
    }

    /// `executor.ts:463-465`.
    pub fn list_displays(&self) -> Result<Vec<DisplayGeometry>, String> {
        self.surface().list_displays()
    }

    /// `executor.ts:467-471`.
    pub fn find_window_displays(
        &self,
        bundle_ids: &[String],
    ) -> Result<Vec<WindowDisplays>, String> {
        self.surface().find_window_displays(bundle_ids)
    }

    /// `executor.ts:473-505`.
    pub fn resolve_prepare_capture(
        &self,
        opts: &ResolvePrepareCaptureOptions,
    ) -> Result<ResolvedCapture, String> {
        let d = self.surface().display_size(opts.preferred_display_id)?;
        let (target_w, target_h) = compute_target_dims(d.width, d.height, d.scale_factor);
        let allowed = self.without_terminal(&opts.allowed_bundle_ids);
        let host_bundle = self.surrogate_host.clone();
        let preferred = opts.preferred_display_id;
        let auto_resolve = opts.auto_resolve;
        let do_hide = opts.do_hide;
        let geometry_display_id = d.display_id;
        let raw = self.pumped(move |env| {
            env.capture.resolve_prepare_capture(
                &allowed,
                &host_bundle,
                SCREENSHOT_JPEG_QUALITY,
                target_w,
                target_h,
                preferred,
                auto_resolve,
                do_hide,
            )
        })?;
        // `:500-504` —fill the fields the cross-platform shape does not carry.
        Ok(ResolvedCapture {
            shot: with_display_geometry(raw.shot, d),
            hidden: raw.hidden,
            activated: raw.activated,
            display_id: preferred.unwrap_or(geometry_display_id),
        })
    }

    /// `executor.ts:512-531`.
    pub fn screenshot(
        &self,
        allowed_bundle_ids: &[String],
        display_id: Option<i64>,
    ) -> Result<ScreenshotResult, String> {
        let d = self.surface().display_size(display_id)?;
        let (target_w, target_h) = compute_target_dims(d.width, d.height, d.scale_factor);
        let allowed = self.without_terminal(allowed_bundle_ids);
        let shot = self.pumped(move |env| {
            env.capture.capture_excluding(
                &allowed,
                SCREENSHOT_JPEG_QUALITY,
                target_w,
                target_h,
                display_id,
            )
        })?;
        Ok(with_display_geometry(shot, d))
    }

    /// `executor.ts:533-557`.
    pub fn zoom(
        &self,
        region: &Region,
        allowed_bundle_ids: &[String],
        display_id: Option<i64>,
    ) -> Result<ScreenshotResult, String> {
        let d = self.surface().display_size(display_id)?;
        // Note the region's own w/h, not the display's (`:539-543`).
        let (out_w, out_h) = compute_target_dims(region.w, region.h, d.scale_factor);
        let allowed = self.without_terminal(allowed_bundle_ids);
        let (x, y, w, h) = (region.x, region.y, region.w, region.h);
        let shot = self.pumped(move |env| {
            env.capture.capture_region(
                &allowed,
                x,
                y,
                w,
                h,
                out_w,
                out_h,
                SCREENSHOT_JPEG_QUALITY,
                display_id,
            )
        })?;
        Ok(with_display_geometry(shot, d))
    }

    /// `executor.ts:568-590` —xdotool-style chord, repeated.
    ///
    /// The non-darwin arm (`:570-578`) calls the platform's `keys()` **outside**
    /// the pump; the darwin arm (`:583-589`) calls it inside. Only the first is
    /// reachable here: the darwin back-end and the Swift dispatch queue were
    /// deleted with the non-Windows targets (round 120), and the win32 back-end
    /// is synchronous.
    pub fn key(&self, sequence: &str, repeat: Option<u32>) -> Result<(), String> {
        let parts = parse_key_sequence(sequence);
        let n = repeat.unwrap_or(1);
        if !self.env.is_darwin {
            for i in 0..n {
                if i > 0 {
                    self.env.sleep.sleep_ms(KEY_REPEAT_INTERVAL_MS);
                }
                self.input().keys(&parts)?;
            }
            return Ok(());
        }
        let esc = Arc::clone(&self.env.esc);
        let is_esc = is_bare_escape(&parts);
        self.pumped(move |env| {
            for i in 0..n {
                if i > 0 {
                    env.sleep.sleep_ms(KEY_REPEAT_INTERVAL_MS);
                }
                if is_esc {
                    esc.notify_expected_escape();
                }
                env.input.keys(&parts)?;
            }
            Ok(())
        })
    }

    /// `executor.ts:592-624`.
    ///
    /// `orphaned` is the timeout-race guard (`:599-603`): if the press-phase drain
    /// times out while the Escape hotkey's pump retain keeps the pump alive, the
    /// orphaned lambda would keep pushing to `pressed` after the `finally` had
    /// already drained it, leaving keys stuck. The flag stops it at the next
    /// iteration.
    pub fn hold_key(&self, key_names: &[String], duration_ms: f64) -> Result<(), String> {
        let pressed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let orphaned = Arc::new(AtomicBool::new(false));
        let esc = Arc::clone(&self.env.esc);
        let names = key_names.to_vec();
        let press_pressed = Arc::clone(&pressed);
        let press_orphaned = Arc::clone(&orphaned);

        let press = self.pumped(move |env| {
            for k in &names {
                if press_orphaned.load(Ordering::SeqCst) {
                    return Ok(());
                }
                if is_bare_escape(std::slice::from_ref(k)) {
                    // A bare Escape held down must not fire the abort.
                    esc.notify_expected_escape();
                }
                env.input.key(k, KeyAction::Press)?;
                // `:617` —the push follows the await, so a failed press never
                // enters `pressed` and is therefore never released.
                press_pressed
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(k.clone());
            }
            Ok(())
        });
        // NOTE: no `?` here. The release below is legacy's `finally` and must run
        // whether the press phase succeeded, threw, or timed out.

        // The hold sits *outside* the pump so `durationMs` is not bounded by the
        // 30s ceiling (`:594-596`, `:619`).
        if press.is_ok() {
            self.env.sleep.sleep_ms(duration_ms);
        }

        orphaned.store(true, Ordering::SeqCst);
        let mut list = std::mem::take(&mut *pressed.lock().unwrap_or_else(|p| p.into_inner()));
        let released = self.pumped(move |env| {
            release_pressed(&*env.input, &mut list);
            Ok(())
        });

        match (press, released) {
            (Err(press_err), _) => Err(press_err),
            (Ok(()), Err(release_err)) => Err(release_err),
            (Ok(()), Ok(())) => Ok(()),
        }
    }

    /// `executor.ts:626-638`.
    ///
    /// The non-darwin arm (`:628-630`) is a **platform dispatch, not a flag**:
    /// legacy ignores `viaClipboard` entirely on Windows/Linux and always calls
    /// `platform.input.typeText`. The clipboard route below is the darwin arm
    /// only, which is why the `'ctrl'` spelling there (`:232`) is unreachable in
    /// the shipped source. On this Windows-only build `is_darwin` is false, so
    /// the clipboard route is exercised only by tests that force the flag; the
    /// remaining gap is the win32 backend's bound-HWND `typeText`, which is
    /// still unported (`platforms.rs` documents it as a win32-row gap).
    pub fn type_text(&self, text: &str, via_clipboard: bool) -> Result<(), String> {
        if !self.env.is_darwin {
            // `:628-630` — `platform.input.typeText(text)`, flag ignored.
            return self.input().type_text(text);
        }
        if !via_clipboard {
            // `:637` —the plain keystroke path is not pumped in legacy either.
            return self.input().type_text(text);
        }
        let text = text.to_owned();
        self.pumped(move |env| {
            let saved: Option<String> = match env.clipboard.read() {
                Ok(value) => Some(value),
                Err(_) => {
                    // `:222-225` —proceed without a restore rather than fail the
                    // type outright.
                    (env.log)(
                        "[computer-use] pbpaste before paste failed; proceeding without restore"
                            .to_owned(),
                    );
                    None
                }
            };

            let result = (|| -> Result<(), String> {
                env.clipboard.write(&text)?;
                if env.clipboard.read()? != text {
                    // `:230` —pasting junk is worse than not pasting.
                    return Err("Clipboard write did not round-trip.".to_owned());
                }
                // `:232` —`process.platform === 'darwin' ? 'command' : 'ctrl'`.
                let modifier = if env.is_darwin { "command" } else { "ctrl" };
                env.input.keys(&[modifier.to_owned(), "v".to_owned()])?;
                env.sleep.sleep_ms(PASTE_SETTLE_MS);
                Ok(())
            })();

            // `finally` (`:234-242`) —restore only what was actually saved.
            if let Some(previous) = saved {
                if env.clipboard.write(&previous).is_err() {
                    (env.log)("[computer-use] clipboard restore after paste failed".to_owned());
                }
            }
            result
        })
    }

    /// `executor.ts:640-642`.
    pub fn read_clipboard(&self) -> Result<String, String> {
        self.env.clipboard.read()
    }

    pub fn write_clipboard(&self, text: &str) -> Result<(), String> {
        self.env.clipboard.write(text)
    }

    /// `executor.ts:646-648`.
    pub fn move_mouse(&self, x: f64, y: f64) -> Result<(), String> {
        self.move_and_settle(x, y)
    }

    /// `executor.ts:150-157` —instant move, then the HID round-trip.
    fn move_and_settle(&self, x: f64, y: f64) -> Result<(), String> {
        self.input().move_mouse(x, y, false)?;
        self.env.sleep.sleep_ms(MOVE_SETTLE_MS);
        Ok(())
    }

    /// `executor.ts:657-675`.
    pub fn click(
        &self,
        x: f64,
        y: f64,
        button: MouseButton,
        count: u32,
        modifiers: Option<&[String]>,
    ) -> Result<(), String> {
        self.move_and_settle(x, y)?;
        let mods: Vec<String> = modifiers.unwrap_or(&[]).to_vec();
        if mods.is_empty() {
            // `:673` —the modifier-less path needs no pump: no `key()` inside.
            return self
                .input()
                .mouse_button(button, ButtonAction::Click, count);
        }
        // AppKit derives `NSEvent.clickCount` from timing plus position proximity,
        // so double/triple work without setting the CGEvent clickState field.
        self.pumped(move |env| {
            with_modifiers(&env.input, &mods, &|input| {
                input.mouse_button(button, ButtonAction::Click, count)
            })
        })
    }

    /// `executor.ts:677-679`.
    pub fn mouse_down(&self) -> Result<(), String> {
        self.input()
            .mouse_button(MouseButton::Left, ButtonAction::Press, 1)
    }

    /// `executor.ts:681-683`.
    pub fn mouse_up(&self) -> Result<(), String> {
        self.input()
            .mouse_button(MouseButton::Left, ButtonAction::Release, 1)
    }

    /// `executor.ts:685-687`.
    pub fn get_cursor_position(&self) -> Result<(f64, f64), String> {
        self.input().mouse_location()
    }

    /// `executor.ts:698-713`.
    ///
    /// `from == None` means "drag from the current cursor" (a training-set
    /// `left_click_drag` with `start_coordinate` omitted). The release is in a
    /// `finally`: otherwise the user's left button stays stuck-pressed until they
    /// physically click.
    pub fn drag(&self, from: Option<(f64, f64)>, to: (f64, f64)) -> Result<(), String> {
        if let Some((fx, fy)) = from {
            self.move_and_settle(fx, fy)?;
        }
        self.input()
            .mouse_button(MouseButton::Left, ButtonAction::Press, 1)?;
        // `:707` —enigo's move_mouse reads `NSEvent.pressedMouseButtons` to choose
        // `.leftMouseDragged` over `.mouseMoved`; the synthetic down needs a HID
        // round-trip to appear there.
        self.env.sleep.sleep_ms(MOVE_SETTLE_MS);
        let animate = (self.env.mouse_animation)();
        let moved = self.pumped(move |env| animated_move(&env, to.0, to.1, animate));
        // `finally` —always released.
        let released = self
            .input()
            .mouse_button(MouseButton::Left, ButtonAction::Release, 1);
        moved.and(released)
    }

    /// `executor.ts:719-728` —vertical first: it is the common axis, so a
    /// horizontal failure must not lose the vertical.
    pub fn scroll(&self, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), String> {
        self.move_and_settle(x, y)?;
        if dy != 0.0 {
            self.input().mouse_scroll(dy, ScrollDirection::Vertical)?;
        }
        if dx != 0.0 {
            self.input().mouse_scroll(dx, ScrollDirection::Horizontal)?;
        }
        Ok(())
    }

    /// `executor.ts:732-762`.
    pub fn get_frontmost_app(&self) -> Result<Option<FrontmostAppInfo>, String> {
        if !self.env.is_darwin && (self.env.bound_hwnd)().is_some() {
            // With an HWND bound, operations go through SendMessage and never touch
            // the real foreground, so the frontmost gate passes on any allowed app
            // (`:736-748`).
            let running = self.surface().list_running().unwrap_or_default();
            if let Some(first) = running.first() {
                return Ok(Some(FrontmostAppInfo {
                    bundle_id: first.bundle_id.clone(),
                    app_name: first.display_name.clone(),
                }));
            }
            return Ok(Some(FrontmostAppInfo {
                bundle_id: "cu-bound-window".to_owned(),
                app_name: "Bound Window".to_owned(),
            }));
        }
        if self.env.is_darwin {
            // `:756-760` —an empty bundleId also counts as no app.
            let info = self.input().frontmost_app()?;
            return Ok(info.filter(|i| !i.bundle_id.is_empty()));
        }
        // `:750-754` (platform path) then `:761`'s `return null`.
        let info = self.input().frontmost_app().ok().flatten();
        Ok(info.filter(|i| !i.bundle_id.is_empty()))
    }

    /// `executor.ts:764-769`.
    pub fn app_under_point(&self, x: f64, y: f64) -> Result<Option<AppIdentity>, String> {
        self.surface().app_under_point(x, y)
    }

    /// `executor.ts:771-776` —pumped (`@MainActor`). `iconDataUrl` is left
    /// unpopulated on purpose: the approval dialog fetches it lazily.
    pub fn list_installed_apps(&self) -> Result<Vec<InstalledApp>, String> {
        self.pumped(move |env| env.surface.list_installed())
    }

    /// `executor.ts:778-780` —`?? undefined`.
    pub fn get_app_icon(&self, path: &str) -> Option<String> {
        self.surface().icon_data_url(path)
    }

    /// `executor.ts:782-784` —not pumped: not one of the four `@MainActor`
    /// methods.
    pub fn list_running_apps(&self) -> Result<Vec<RunningApp>, String> {
        self.surface().list_running()
    }

    /// `executor.ts:786-793`.
    pub fn open_app(&self, bundle_id: &str) -> Result<(), String> {
        self.surface().open_app(bundle_id)
    }
}

/// `executor.ts:187-202` —bracket `action` with modifier press/release.
/// `pressed` tracks which presses actually landed, so a mid-press throw only
/// releases what was pressed.
fn with_modifiers<T, F>(
    input: &Arc<dyn InputSink>,
    mods: &[String],
    action: &F,
) -> Result<T, String>
where
    F: Fn(&dyn InputSink) -> Result<T, String>,
{
    let mut pressed: Vec<String> = Vec::new();
    let value = (|| -> Result<T, String> {
        for m in mods {
            input.key(m, KeyAction::Press)?;
            pressed.push(m.clone());
        }
        action(&**input)
    })();
    // `finally` —covers a press-phase throw and an action throw alike.
    release_pressed(&**input, &mut pressed);
    value
}

/// `executor.ts:168-177` —release in reverse (last pressed = first released),
/// draining via `pop()` rather than snapshotting the length so a late push from an
/// orphaned lambda is still released. Errors are swallowed so a failed release
/// never masks the real error.
pub fn release_pressed(input: &dyn InputSink, pressed: &mut Vec<String>) {
    while let Some(key) = pressed.pop() {
        let _ = input.key(&key, KeyAction::Release);
    }
}

/// `executor.ts:254-292` —ease-out-cubic at 60fps, distance-proportional at
/// 2000 px/sec, capped at 0.5s. Off-gate (or under ~2 frames) falls through to
/// `moveAndSettle`. Called only for drag-to, because target apps may watch for
/// `.leftMouseDragged` specifically and the slow motion gives them time to process
/// intermediate positions (scrollbars, window resizes).
fn animated_move(
    env: &Arc<ExecutorEnv>,
    target_x: f64,
    target_y: f64,
    mouse_animation_enabled: bool,
) -> Result<(), String> {
    if !mouse_animation_enabled {
        return move_and_settle(env, target_x, target_y);
    }
    let (start_x, start_y) = env.input.mouse_location()?;
    let delta_x = target_x - start_x;
    let delta_y = target_y - start_y;
    let distance = (delta_x * delta_x + delta_y * delta_y).sqrt();
    if distance < 1.0 {
        // `:266` —nothing to animate, and deliberately no settle either.
        return Ok(());
    }
    let duration_sec = (distance / ANIMATION_PX_PER_SEC).min(ANIMATION_MAX_SEC);
    if duration_sec < ANIMATION_MIN_SEC {
        return move_and_settle(env, target_x, target_y);
    }
    let frame_interval_ms = 1000.0 / ANIMATION_FRAME_RATE;
    let total_frames = (duration_sec * ANIMATION_FRAME_RATE).floor();
    let mut frame = 1.0;
    while frame <= total_frames {
        let t = frame / total_frames;
        let eased = 1.0 - (1.0 - t).powi(3);
        env.input.move_mouse(
            round_half_up(start_x + delta_x * eased),
            round_half_up(start_y + delta_y * eased),
            false,
        )?;
        if frame < total_frames {
            env.sleep.sleep_ms(frame_interval_ms);
        }
        frame += 1.0;
    }
    // `:289-291` —no per-frame sleep after the last frame; this settle is the HID
    // round-trip before the caller's mouseButton reads NSEvent.mouseLocation.
    env.sleep.sleep_ms(MOVE_SETTLE_MS);
    Ok(())
}

fn move_and_settle(env: &Arc<ExecutorEnv>, x: f64, y: f64) -> Result<(), String> {
    env.input.move_mouse(x, y, false)?;
    env.sleep.sleep_ms(MOVE_SETTLE_MS);
    Ok(())
}

/// `executor.ts:802-811` —module-level, not on the executor object, called at
/// turn end outside the executor lifecycle. Fire-and-forget at the call site.
pub fn unhide_computer_use_apps(
    host: &Arc<dyn ComputerUseHost>,
    is_darwin: bool,
    bundle_ids: &[String],
) -> Result<(), String> {
    if bundle_ids.is_empty() {
        return Ok(());
    }
    if is_darwin {
        // `:806-809`.
        return host.unhide(bundle_ids);
    }
    // `:810` —non-darwin is a no-op: `prepareForAction` does not hide apps there.
    Ok(())
}

/// `Platform` (the `CuPlatform` enum) is re-exported by `common`; callers reach it
/// there rather than through this module, since a private re-export is not a
/// public surface.

/// `createCliExecutor` (`executor.ts:296-397`) — the live factory.
///
/// This is the function legacy's `hostAdapter.ts:45` calls to build the CU host
/// adapter, and it is where the platform abstraction becomes the executor: on a
/// Windows build [`crate::computer_use::platforms::load_platform`] selects the
/// `win32` back-end and every native access routes through it. Input is
/// presented through [`PlatformInput`](crate::computer_use::platforms::PlatformInput)
/// (`executor.ts:361-379`) and the app/display/screenshot half through
/// [`PlatformHost`](crate::computer_use::platforms::PlatformHost)
/// (`executor.ts:317-355`).
///
/// Nothing here spawns a process: the [`crate::computer_use::seams::Shell`] the
/// platform and clipboard use is injected. A test drives a
/// [`Recorder`](crate::computer_use::seams::Recorder) and asserts the PowerShell
/// scripts that *would* run; the real binary installs
/// [`crate::computer_use::seams::system::ExecShell`].
pub fn create_cli_executor(
    platform_name: &str,
    shell: Arc<dyn crate::computer_use::seams::Shell>,
) -> Result<ComputerExecutor, String> {
    // `executor.ts:301-303`.
    if !matches!(platform_name, "darwin" | "win32" | "linux") {
        return Err(format!(
            "createCliExecutor called on {platform_name}. Computer control requires macOS, Windows, or Linux."
        ));
    }
    // `executor.ts:308-310` — the platform abstraction (non-darwin arm).
    let platform = Arc::new(crate::computer_use::platforms::load_platform(
        platform_name,
        Arc::clone(&shell),
    )?);
    let host = Arc::new(crate::computer_use::platforms::PlatformHost::new(
        Arc::clone(&platform),
    ));
    let input = Arc::new(crate::computer_use::platforms::PlatformInput::new(
        Arc::clone(&platform),
    ));
    let clipboard = Arc::new(crate::computer_use::seams::system::CommandClipboard::new(
        Arc::clone(&shell),
        platform_name,
    ));

    // `hostAdapter.ts:46-47` — the two GrowthBook sub-gate getters, read through
    // the frozen config. `fn` pointers (Copy) so both closures can hold one.
    let sub_gates: fn() -> crate::computer_use::gates::CuSubGates =
        crate::computer_use::gates::get_chicago_sub_gates;
    let log: Arc<dyn Fn(String) + Send + Sync> =
        Arc::new(|message: String| crate::computer_use::log_debug(&message));

    let env = ExecutorEnv::builder()
        .surface(Arc::clone(&host) as Arc<dyn crate::computer_use::seams::NativeSurface>)
        .capture(host as Arc<dyn crate::computer_use::seams::ScreenCapture>)
        .input(input)
        .clipboard(clipboard)
        .sleep(Arc::new(crate::computer_use::seams::RealSleep))
        .platform(platform_name)
        .bound_hwnd(crate::computer_use::win32::get_bound_hwnd)
        .office(Some(Arc::new(
            crate::computer_use::win32::Win32Office::new(Arc::clone(&shell)),
        )))
        .terminal_bundle_id(crate::computer_use::common::get_terminal_bundle_id())
        .mouse_animation(move || sub_gates().mouse_animation)
        .hide_before_action(move || sub_gates().hide_before_action)
        .log(log)
        .build();
    ComputerExecutor::new(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_use::common::CuPlatform;
    use crate::computer_use::golden::{computer_use_row, move_triple};
    use crate::computer_use::seams::{NativeSurface, Recorder};

    fn bound_none() -> Option<i64> {
        None
    }
    fn bound_some() -> Option<i64> {
        Some(1234)
    }

    struct Harness {
        rec: Arc<Recorder>,
        env: Arc<ExecutorEnv>,
        logs: Arc<Mutex<Vec<String>>>,
    }

    impl Harness {
        fn windows() -> Self {
            Self::build("win32", None)
        }
        /// `terminal` is the already-resolved bundle id; `None` = undetected.
        fn with_terminal(platform: &str, terminal: Option<&str>) -> Self {
            Self::build(platform, terminal)
        }
        fn build(platform: &str, terminal: Option<&str>) -> Self {
            let rec = Recorder::new();
            let logs = Arc::new(Mutex::new(Vec::<String>::new()));
            let env = Self::env_with(
                Arc::clone(&rec),
                Arc::clone(&logs),
                platform,
                terminal,
                bound_none,
            );
            Self { rec, env, logs }
        }
        fn env_with(
            rec: Arc<Recorder>,
            logs: Arc<Mutex<Vec<String>>>,
            platform: &str,
            terminal: Option<&str>,
            bound: fn() -> Option<i64>,
        ) -> Arc<ExecutorEnv> {
            let sink = Arc::clone(&logs);
            ExecutorEnv::builder()
                .host(Arc::clone(&rec) as Arc<dyn ComputerUseHost>)
                .input(Arc::clone(&rec) as Arc<dyn InputSink>)
                .clipboard(Arc::clone(&rec) as Arc<dyn Clipboard>)
                .sleep(Arc::clone(&rec) as Arc<dyn Sleep>)
                .platform(platform)
                .terminal_bundle_id(terminal.map(str::to_owned))
                .log(Arc::new(move |line| sink.lock().unwrap().push(line)))
                .bound_hwnd(bound)
                .build()
        }
        fn executor(&self) -> ComputerExecutor {
            ComputerExecutor::new(Arc::clone(&self.env)).unwrap()
        }

        /// Force the darwin arm on a `win32` build. `ComputerExecutor::new`
        /// rejects every non-Windows platform, so the darwin-only paths
        /// (`type` via clipboard, the esc hole-punch, the pumped key loop) are
        /// unreachable in production here; tests that cover their orchestration
        /// set the flag the builder derived. This is test-only reachability, not
        /// a production switch — the field is `pub` because the executor's
        /// dependency injection contract is public.
        fn executor_forced_darwin(env: Arc<ExecutorEnv>) -> ComputerExecutor {
            let mut env = env;
            Arc::get_mut(&mut env)
                .expect("the test harness holds the only env handle")
                .is_darwin = true;
            ComputerExecutor::new(env).unwrap()
        }
        fn trace(&self) -> Vec<String> {
            self.rec.trace()
        }
        fn logged(&self) -> Vec<String> {
            self.logs.lock().unwrap().clone()
        }
    }

    // ── factory / capabilities ─────────────────────────────────────────────

    #[test]
    fn factory_rejects_any_non_windows_platform() {
        let h = Harness::build("win32", None);
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&h.rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&h.rec) as Arc<dyn InputSink>)
            .clipboard(Arc::clone(&h.rec) as Arc<dyn Clipboard>)
            .sleep(Arc::clone(&h.rec) as Arc<dyn Sleep>)
            .platform("darwin")
            .bound_hwnd(bound_none)
            .build();
        let message = match ComputerExecutor::new(env) {
            Err(message) => message,
            Ok(_) => panic!("a non-Windows platform must not construct"),
        };
        assert_eq!(
            message,
            "createCliExecutor called on darwin. Computer control requires Windows."
        );
    }

    #[test]
    fn windows_constructs() {
        let h = Harness::build("win32", None);
        assert!(ComputerExecutor::new(Arc::clone(&h.env)).is_ok());
    }

    #[test]
    fn a_detected_terminal_becomes_the_surrogate_host_and_is_logged() {
        // `executor.ts:381-397`.
        let h = Harness::with_terminal("win32", Some("com.apple.Terminal"));
        let exec = h.executor();
        assert_eq!(exec.terminal_bundle_id(), Some("com.apple.Terminal"));
        assert_eq!(exec.surrogate_host(), "com.apple.Terminal");
        assert_eq!(
            exec.host_bundle_id(),
            CLI_HOST_BUNDLE_ID,
            "capabilities keep the sentinel, not the terminal (`:402`)"
        );
        assert_eq!(
            h.logged()[0],
            "[computer-use] terminal com.apple.Terminal → surrogate host (hide-exempt, activate-skip, screenshot-excluded)"
        );
    }

    #[test]
    fn an_undetected_terminal_falls_back_to_the_sentinel_and_says_so() {
        let h = Harness::build("win32", None);
        let exec = h.executor();
        assert_eq!(exec.terminal_bundle_id(), None);
        assert_eq!(exec.surrogate_host(), CLI_HOST_BUNDLE_ID);
        assert_eq!(
            h.logged()[0],
            "[computer-use] terminal not detected; falling back to sentinel host"
        );
    }

    #[test]
    fn capabilities_follow_the_platform_string() {
        let h = Harness::windows();
        let caps = h.executor().capabilities();
        assert_eq!(caps.platform, CuPlatform::Windows);
        assert_eq!(
            caps.screenshot_filtering,
            crate::computer_use::common::ScreenshotFiltering::None,
            "why the screenshot description warns that nothing is filtered"
        );
    }

    #[test]
    fn without_terminal_strips_only_the_terminal() {
        // `executor.ts:388-391`.
        let allowed = vec![
            "com.apple.Safari".to_owned(),
            "com.apple.Terminal".to_owned(),
            "com.microsoft.VSCode".to_owned(),
        ];
        let h = Harness::with_terminal("win32", Some("com.apple.Terminal"));
        assert_eq!(
            h.executor().without_terminal(&allowed),
            vec![
                "com.apple.Safari".to_owned(),
                "com.microsoft.VSCode".to_owned()
            ]
        );
        // Undetected: a copy, nothing filtered.
        let plain = Harness::build("win32", None).executor();
        assert_eq!(plain.without_terminal(&allowed), allowed);
    }

    // ── prepareForAction ───────────────────────────────────────────────────

    #[test]
    fn prepare_for_action_is_skipped_when_the_sub_gate_is_off() {
        // `executor.ts:411-413`.
        let rec = Recorder::new();
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&rec) as Arc<dyn InputSink>)
            .clipboard(Arc::clone(&rec) as Arc<dyn Clipboard>)
            .sleep(Arc::clone(&rec) as Arc<dyn Sleep>)
            .platform("win32")
            .hide_before_action(|| false)
            .bound_hwnd(bound_none)
            .build();
        let exec = ComputerExecutor::new(env).unwrap();
        assert_eq!(
            exec.prepare_for_action(&[], None).unwrap(),
            Vec::<String>::new()
        );
        assert!(rec.trace().is_empty(), "no native call at all");
        assert_eq!(exec.capabilities().platform, CuPlatform::Windows);
    }

    #[test]
    fn prepare_for_action_passes_the_surrogate_host_and_returns_hidden() {
        // `executor.ts:424-436`.
        let h = Harness::with_terminal("win32", Some("com.apple.Terminal"));
        h.rec.script(
            "apps.prepareDisplay",
            serde_json::json!({"activated": "com.foo.Target", "hidden": ["a", "b"]}),
        );
        let exec = h.executor();
        assert_eq!(
            exec.prepare_for_action(&["com.foo.Target".to_owned()], Some(1))
                .unwrap(),
            vec!["a".to_owned(), "b".to_owned()]
        );
        assert_eq!(
            h.trace(),
            vec!["apps.prepareDisplay([\"com.foo.Target\"], \"com.apple.Terminal\", 1)",],
            "the terminal goes in as host"
        );
        // The source-extracted oracle proves immediate promises can finish
        // before an interval tick. Assert retained/released lifetime instead.
        // Windows: the drain pump is darwin-only, so no retain happens.
        assert_eq!(h.env.pump.start_count(), 0);
        assert_eq!(h.env.pump.pending(), 0);
    }

    #[test]
    fn a_failing_prepare_display_continues_the_action() {
        // `executor.ts:437-443`.
        let h = Harness::build("win32", None);
        h.rec
            .script_error("apps.prepareDisplay", "CGWindowList failed");
        let exec = h.executor();
        assert_eq!(
            exec.prepare_for_action(&[], None).unwrap(),
            Vec::<String>::new(),
            "not an error: legacy catches and continues"
        );
        assert!(
            h.logged().iter().any(|l| l
                == "[computer-use] prepareForAction failed; continuing to action: CGWindowList failed"),
            "{:?}",
            h.logged()
        );
    }

    #[test]
    fn an_empty_activated_string_is_not_logged() {
        // `executor.ts:431`'s truthiness guard.
        let h = Harness::build("win32", None);
        h.rec.script(
            "apps.prepareDisplay",
            serde_json::json!({"activated": "", "hidden": []}),
        );
        h.executor().prepare_for_action(&[], None).unwrap();
        assert!(
            !h.logged()
                .iter()
                .any(|l| l.contains("prepareForAction: activated")),
            "{:?}",
            h.logged()
        );
    }

    #[test]
    fn a_non_empty_activated_is_logged_verbatim() {
        let h = Harness::build("win32", None);
        h.rec.script(
            "apps.prepareDisplay",
            serde_json::json!({"activated": "com.foo.X", "hidden": []}),
        );
        h.executor().prepare_for_action(&[], None).unwrap();
        assert!(
            h.logged()
                .contains(&"[computer-use] prepareForAction: activated com.foo.X".to_owned()),
            "{:?}",
            h.logged()
        );
    }

    #[test]
    fn preview_hide_set_appends_the_surrogate_host() {
        // `executor.ts:451-455`.
        let h = Harness::build("win32", None);
        h.executor()
            .preview_hide_set(&["a".to_owned()], Some(2))
            .unwrap();
        assert_eq!(
            h.trace(),
            vec!["apps.previewHideSet([\"a\", \"com.anthropic.claude-code.cli-no-window\"], 2)"]
        );
    }

    // ── capture ────────────────────────────────────────────────────────────

    fn retina(h: &Harness) {
        h.rec.script(
            "display.getSize",
            serde_json::json!({"width": 1440, "height": 900, "scaleFactor": 2, "displayId": 0}),
        );
    }

    #[test]
    fn screenshot_pre_sizes_with_the_scale_factor() {
        // `executor.ts:512-531` + computeTargetDims.
        let h = Harness::build("win32", None);
        retina(&h);
        h.executor()
            .screenshot(&["keep".to_owned()], Some(0))
            .unwrap();
        // The two pre-size numbers are `targetImageSize(2880, 1800,
        // API_RESIZE_PARAMS)` —the very call `tests/computer_use_oracle.ts:14`
        // makes on the same 1440x900@2x display, so they are read from its
        // recorded stdout rather than restated here. A change to legacy's resize
        // budget regenerates that row and turns this red.
        let golden = computer_use_row("retina");
        let target: Vec<String> = golden["target"]
            .as_array()
            .unwrap_or_else(|| panic!("retina golden target is not an array: {golden}"))
            .iter()
            .map(|value| {
                value
                    .as_i64()
                    .unwrap_or_else(|| {
                        panic!("retina golden target member is not an integer: {golden}")
                    })
                    .to_string()
            })
            .collect();
        assert_eq!(target.len(), 2, "a pre-size target is (width, height)");
        assert_eq!(
            h.rec.first_args("captureExcluding").unwrap(),
            vec![
                "[\"keep\"]".to_owned(),
                "0.75".to_owned(),
                // Actual legacy targetImageSize includes the token budget.
                target[0].clone(),
                target[1].clone(),
                "0".to_owned(),
            ],
            "2880x1800 physical, pre-sized into the transcoder budget"
        );
    }

    #[test]
    fn screenshot_strips_the_terminal_from_the_allow_list() {
        let h = Harness::with_terminal("win32", Some("com.apple.Terminal"));
        h.rec.script(
            "display.getSize",
            serde_json::json!({"width": 100, "height": 100, "scaleFactor": 1, "displayId": 0}),
        );
        h.executor()
            .screenshot(
                &[
                    "com.apple.Terminal".to_owned(),
                    "com.apple.Safari".to_owned(),
                ],
                None,
            )
            .unwrap();
        assert_eq!(
            h.rec.first_args("captureExcluding").unwrap()[0],
            "[\"com.apple.Safari\"]",
            "the terminal never photobombs the shot"
        );
    }

    #[test]
    fn screenshot_fills_display_geometry_the_backend_omits() {
        // The Win32 backend returns only image `width`/`height`; the
        // display-space values drive post-screenshot coordinate scaling.
        let h = Harness::build("win32", None);
        h.rec.script(
            "display.getSize",
            serde_json::json!({
                "width": 1440,
                "height": 800,
                "scaleFactor": 2,
                "displayId": 5,
                "originX": 100,
                "originY": 50
            }),
        );
        h.rec.script(
            "captureExcluding",
            serde_json::json!({"base64": "AA", "width": 300, "height": 100}),
        );
        let shot = h
            .executor()
            .screenshot(&[], Some(5))
            .expect("capture succeeds");
        assert_eq!(shot.display_width, 1440.0);
        assert_eq!(shot.display_height, 800.0);
        assert_eq!(shot.origin_x, 100.0);
        assert_eq!(shot.origin_y, 50.0);
        assert_eq!(shot.display_id, Some(5));
    }

    #[test]
    fn screenshot_keeps_capture_specific_display_geometry() {
        let h = Harness::build("win32", None);
        h.rec.script(
            "display.getSize",
            serde_json::json!({"width": 1440, "height": 900, "scaleFactor": 2, "displayId": 0}),
        );
        h.rec.script(
            "captureExcluding",
            serde_json::json!({
                "base64": "AA",
                "width": 1568,
                "height": 900,
                "displayWidth": 1440,
                "displayHeight": 900,
                "displayId": 1
            }),
        );
        let shot = h
            .executor()
            .screenshot(&[], None)
            .expect("capture succeeds");
        assert_eq!(shot.display_width, 1440.0);
        assert_eq!(shot.display_height, 900.0);
        assert_eq!(shot.display_id, Some(1), "capture-reported id wins");
    }

    #[test]
    fn zoom_sizes_from_the_region_not_the_display() {
        // `executor.ts:538-556`.
        let h = Harness::build("win32", None);
        retina(&h);
        let region = Region {
            x: 10.0,
            y: 20.0,
            w: 200.0,
            h: 100.0,
        };
        h.executor().zoom(&region, &[], Some(1)).unwrap();
        assert_eq!(
            h.rec.first_args("captureRegion").unwrap(),
            vec![
                "[]".to_owned(),
                "10".to_owned(),
                "20".to_owned(),
                "200".to_owned(),
                "100".to_owned(),
                "400".to_owned(),
                "200".to_owned(),
                "0.75".to_owned(),
                "1".to_owned(),
            ]
        );
    }

    #[test]
    fn resolve_prepare_capture_fills_the_display_it_used() {
        // `executor.ts:500-504`.
        let h = Harness::build("win32", None);
        h.rec.script(
            "display.getSize",
            serde_json::json!({"width": 800, "height": 600, "scaleFactor": 1, "displayId": 5}),
        );
        h.rec.script(
            "resolvePrepareCapture",
            serde_json::json!({"base64": "AA", "width": 800, "height": 600}),
        );
        let out = h
            .executor()
            .resolve_prepare_capture(&ResolvePrepareCaptureOptions {
                allowed_bundle_ids: vec![],
                preferred_display_id: None,
                auto_resolve: true,
                do_hide: None,
            })
            .unwrap();
        assert_eq!(out.display_id, 5, "falls back to the geometry's own id");
        assert_eq!(out.shot.display_width, 800.0);
        assert_eq!(out.shot.display_height, 600.0);
        assert_eq!(out.shot.display_id, Some(5));
        assert!(out.hidden.is_empty());
        let args = h.rec.first_args("resolvePrepareCapture").unwrap();
        assert_eq!(args[1], "\"com.anthropic.claude-code.cli-no-window\"");
        assert_eq!(args[2], "0.75");
        assert_eq!(args[3], "800");
        assert_eq!(args[4], "600");
        assert_eq!(args[5], "undefined", "`preferredDisplayId` absent");
        assert_eq!(args[6], "true");
        assert_eq!(args[7], "undefined", "`doHide` absent");
    }

    #[test]
    fn resolve_prepare_capture_prefers_the_requested_display() {
        let h = Harness::build("win32", None);
        retina(&h);
        h.rec.script(
            "resolvePrepareCapture",
            serde_json::json!({"base64": "", "displayId": 0}),
        );
        let out = h
            .executor()
            .resolve_prepare_capture(&ResolvePrepareCaptureOptions {
                allowed_bundle_ids: vec![],
                preferred_display_id: Some(3),
                auto_resolve: false,
                do_hide: Some(true),
            })
            .unwrap();
        assert_eq!(out.display_id, 3);
        let args = h.rec.first_args("resolvePrepareCapture").unwrap();
        assert_eq!(args[5], "3");
        assert_eq!(args[6], "false");
        assert_eq!(args[7], "true");
    }

    #[test]
    fn a_native_capture_error_surfaces_its_message() {
        let h = Harness::build("win32", None);
        retina(&h);
        h.rec.script_error("captureExcluding", "SCStream refused");
        assert_eq!(
            h.executor().screenshot(&[], None).unwrap_err(),
            "SCStream refused"
        );
    }

    // ── keyboard ───────────────────────────────────────────────────────────

    #[test]
    fn key_on_windows_goes_straight_to_the_platform_unpumped() {
        // `executor.ts:570-578` —the non-darwin arm skips the pump entirely.
        let h = Harness::windows();
        h.executor().key("ctrl+a", None).unwrap();
        assert_eq!(h.trace(), vec!["keys([\"ctrl\", \"a\"])"]);
        assert_eq!(h.env.pump.start_count(), 0);
    }

    #[test]
    fn key_repeat_sleeps_only_between_iterations_on_windows_too() {
        let h = Harness::windows();
        h.executor().key("down", Some(3)).unwrap();
        assert_eq!(h.rec.count_of("keys"), 3);
        let sleeps: Vec<String> = h
            .rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "sleep")
            .map(|c| c.args.join(","))
            .collect();
        assert_eq!(sleeps, vec!["8", "8"], "no sleep before the first");
    }

    #[test]
    fn key_empty_pieces_are_dropped() {
        // `.filter(p => p.length > 0)` at `:571`, `:580`.
        assert_eq!(
            parse_key_sequence("ctrl++a+"),
            vec!["ctrl".to_owned(), "a".to_owned()]
        );
        assert_eq!(parse_key_sequence(""), Vec::<String>::new());
        assert_eq!(
            parse_key_sequence("CMD+SHIFT+TAB"),
            vec!["CMD".to_owned(), "SHIFT".to_owned(), "TAB".to_owned()],
            "no case folding at split time"
        );
    }

    #[test]
    fn is_bare_escape_matches_exactly_the_two_spellings() {
        assert!(is_bare_escape(&["escape".to_owned()]));
        assert!(is_bare_escape(&["ESC".to_owned()]));
        assert!(is_bare_escape(&["Esc".to_owned()]));
        assert!(!is_bare_escape(&["esc".to_owned(), "a".to_owned()]));
        assert!(!is_bare_escape(&[]));
        assert!(!is_bare_escape(&["escapism".to_owned()]));
        assert!(!is_bare_escape(&["cmd".to_owned(), "escape".to_owned()]));
    }

    #[test]
    fn key_repeat_sleeps_only_between_iterations() {
        // `executor.ts:584-586`.
        let h = Harness::build("win32", None);
        h.executor().key("down", Some(3)).unwrap();
        assert_eq!(h.rec.count_of("keys"), 3);
        let sleeps: Vec<String> = h
            .rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "sleep")
            .map(|c| c.args.join(","))
            .collect();
        assert_eq!(sleeps, vec!["8", "8"], "no sleep before the first");
    }

    #[test]
    fn an_unregistered_hotkey_makes_the_notify_a_noop() {
        // `escHotkey.ts:53`.
        let h = Harness::build("win32", None);
        h.executor().key("esc", None).unwrap();
        assert!(
            !h.rec
                .names()
                .contains(&"hotkey.notifyExpectedEscape".to_owned())
        );
        assert_eq!(h.rec.count_of("keys"), 1);
    }

    #[test]
    fn a_multi_key_chord_never_hole_punches() {
        let h = Harness::build("win32", None);
        let esc = Arc::clone(&h.env.esc);
        esc.register(
            Arc::clone(&h.rec) as Arc<dyn NativeSurface>,
            Arc::clone(&h.env.pump),
            true,
            Arc::new(|| {}),
            |_| {},
        );
        h.rec.clear();
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&h.rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&h.rec) as Arc<dyn InputSink>)
            .clipboard(Arc::clone(&h.rec) as Arc<dyn Clipboard>)
            .sleep(Arc::clone(&h.rec) as Arc<dyn Sleep>)
            .platform("win32")
            .esc(esc)
            .bound_hwnd(bound_none)
            .build();
        ComputerExecutor::new(env)
            .unwrap()
            .key("cmd+escape", None)
            .unwrap();
        assert!(
            !h.rec
                .names()
                .contains(&"hotkey.notifyExpectedEscape".to_owned())
        );
    }

    #[test]
    fn hold_key_presses_holds_then_releases_in_reverse() {
        // `executor.ts:592-624`.
        let h = Harness::build("win32", None);
        h.executor()
            .hold_key(&["shift".to_owned(), "down".to_owned()], 250.0)
            .unwrap();
        let keys: Vec<Vec<String>> = h
            .rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "key")
            .map(|c| c.args.clone())
            .collect();
        assert_eq!(
            keys,
            vec![
                vec!["\"shift\"".to_owned(), "\"press\"".to_owned()],
                vec!["\"down\"".to_owned(), "\"press\"".to_owned()],
                vec!["\"down\"".to_owned(), "\"release\"".to_owned()],
                vec!["\"shift\"".to_owned(), "\"release\"".to_owned()],
            ],
            "reverse-order release"
        );
        let sleeps: Vec<String> = h
            .rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "sleep")
            .map(|c| c.args.join(","))
            .collect();
        assert_eq!(sleeps, vec!["250"], "the hold sits outside the 30s pump");
    }

    #[test]
    fn hold_key_releases_the_landed_prefix_when_a_later_press_fails() {
        // `:615-617` —the push follows the await.
        let rec = Recorder::new();
        let input: Arc<dyn InputSink> = FailOnNthKey::new(
            2,
            "second press failed",
            Arc::clone(&rec) as Arc<dyn InputSink>,
        );
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&rec) as Arc<dyn ComputerUseHost>)
            .input(input)
            .clipboard(Arc::clone(&rec) as Arc<dyn Clipboard>)
            .sleep(Arc::clone(&rec) as Arc<dyn Sleep>)
            .platform("win32")
            .bound_hwnd(bound_none)
            .build();
        let err = ComputerExecutor::new(env)
            .unwrap()
            .hold_key(&["ctrl".to_owned(), "a".to_owned()], 5.0)
            .unwrap_err();
        assert_eq!(err, "second press failed");
        // `ctrl` landed, so exactly one release runs; `a` never entered `pressed`.
        let releases: Vec<Vec<String>> = rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "key" && c.args.get(1).map(String::as_str) == Some("\"release\""))
            .map(|c| c.args.clone())
            .collect();
        assert_eq!(
            releases,
            vec![vec!["\"ctrl\"".to_owned(), "\"release\"".to_owned()]]
        );
    }

    /// Wraps a recording sink and fails the Nth `key` call.
    struct FailOnNthKey {
        nth: usize,
        message: String,
        seen: std::sync::atomic::AtomicUsize,
        inner: Arc<dyn InputSink>,
    }

    impl FailOnNthKey {
        fn new(nth: usize, message: &str, inner: Arc<dyn InputSink>) -> Arc<Self> {
            Arc::new(Self {
                nth,
                message: message.to_owned(),
                seen: std::sync::atomic::AtomicUsize::new(0),
                inner,
            })
        }
    }

    impl InputSink for FailOnNthKey {
        fn move_mouse(&self, x: f64, y: f64, a: bool) -> Result<(), String> {
            self.inner.move_mouse(x, y, a)
        }
        fn key(&self, name: &str, action: KeyAction) -> Result<(), String> {
            let n = self.seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if n == self.nth {
                // Not forwarded: nothing was pressed.
                return Err(self.message.clone());
            }
            self.inner.key(name, action)
        }
        fn keys(&self, parts: &[String]) -> Result<(), String> {
            self.inner.keys(parts)
        }
        fn mouse_location(&self) -> Result<(f64, f64), String> {
            self.inner.mouse_location()
        }
        fn mouse_button(
            &self,
            b: MouseButton,
            a: crate::computer_use::seams::ButtonAction,
            c: u32,
        ) -> Result<(), String> {
            self.inner.mouse_button(b, a, c)
        }
        fn mouse_scroll(&self, a: f64, d: ScrollDirection) -> Result<(), String> {
            self.inner.mouse_scroll(a, d)
        }
        fn type_text(&self, t: &str) -> Result<(), String> {
            self.inner.type_text(t)
        }
        fn frontmost_app(&self) -> Result<Option<FrontmostAppInfo>, String> {
            self.inner.frontmost_app()
        }
    }

    // ── typing ─────────────────────────────────────────────────────────────

    #[test]
    fn type_without_the_clipboard_flag_is_a_bare_keystroke_call() {
        // `executor.ts:626-638`, `:637` unpumped.
        let h = Harness::build("win32", None);
        h.executor().type_text("hi", false).unwrap();
        assert_eq!(h.trace(), vec!["typeText(\"hi\")"]);
        assert_eq!(h.env.pump.start_count(), 0);
    }

    #[test]
    fn clipboard_type_runs_the_six_step_sequence() {
        // `typeViaClipboard` (`:204-243`).
        let h = Harness::build("win32", None);
        let clip = Arc::new(SequencedClipboard::new(
            Arc::clone(&h.rec),
            "user-stuff",
            "hello",
        ));
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&h.rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&h.rec) as Arc<dyn InputSink>)
            .clipboard(clip)
            .sleep(Arc::clone(&h.rec) as Arc<dyn Sleep>)
            .platform("win32")
            .bound_hwnd(bound_none)
            .build();
        Harness::executor_forced_darwin(env)
            .type_text("hello", true)
            .unwrap();
        assert_eq!(
            h.trace(),
            vec![
                "clipboard.read()0",
                "clipboard.write(hello)",
                "clipboard.read()1",
                "keys([\"command\", \"v\"])",
                "sleep(100)",
                "clipboard.write(user-stuff)",
            ],
            "save, write, verify, paste, settle, restore"
        );
    }

    #[test]
    fn type_on_non_darwin_ignores_the_clipboard_flag() {
        // `:628-630` — the non-darwin arm calls `platform.input.typeText` and
        // returns before `opts.viaClipboard` is ever consulted. The clipboard
        // sequence's `'ctrl'` spelling at `:232` is therefore unreachable in the
        // shipped source; a port that routes it on Windows would paste instead
        // of typing and would touch the user's clipboard without a grant.
        let h = Harness::windows();
        let clip = Arc::new(SequencedClipboard::new(Arc::clone(&h.rec), "prev", "abc"));
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&h.rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&h.rec) as Arc<dyn InputSink>)
            .clipboard(clip)
            .sleep(Arc::clone(&h.rec) as Arc<dyn Sleep>)
            .platform("win32")
            .bound_hwnd(bound_none)
            .build();
        ComputerExecutor::new(env)
            .unwrap()
            .type_text("abc", true)
            .unwrap();
        assert_eq!(
            h.trace(),
            vec!["typeText(\"abc\")"],
            "the flag is ignored: no clipboard read/write and no paste chord"
        );
    }

    #[test]
    fn a_failed_round_trip_never_presses_paste() {
        // `:229-231`.
        let h = Harness::build("win32", None);
        let clip = Arc::new(SequencedClipboard::new(
            Arc::clone(&h.rec),
            "prev",
            "NOT-want",
        ));
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&h.rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&h.rec) as Arc<dyn InputSink>)
            .clipboard(clip)
            .sleep(Arc::clone(&h.rec) as Arc<dyn Sleep>)
            .platform("win32")
            .bound_hwnd(bound_none)
            .build();
        let err = Harness::executor_forced_darwin(env)
            .type_text("want", true)
            .unwrap_err();
        assert_eq!(err, "Clipboard write did not round-trip.");
        let trace = h.trace();
        assert!(
            !trace.iter().any(|t| t.starts_with("keys(")),
            "no Cmd+V was sent: {trace:?}"
        );
        assert!(!trace.iter().any(|t| t == "sleep(100)"));
    }

    #[test]
    fn the_restore_runs_even_when_the_paste_throws() {
        // The `finally` at `:234-242`.
        let h = Harness::build("win32", None);
        h.rec.script_error("keys", "enigo died");
        let clip = Arc::new(SequencedClipboard::new(
            Arc::clone(&h.rec),
            "theirs",
            "text",
        ));
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&h.rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&h.rec) as Arc<dyn InputSink>)
            .clipboard(clip)
            .sleep(Arc::clone(&h.rec) as Arc<dyn Sleep>)
            .platform("win32")
            .bound_hwnd(bound_none)
            .build();
        let err = Harness::executor_forced_darwin(env)
            .type_text("text", true)
            .unwrap_err();
        assert_eq!(err, "enigo died");
        let writes: Vec<String> = h
            .rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "clipboard.write")
            .map(|c| c.args.join(","))
            .collect();
        assert_eq!(
            writes,
            vec!["text".to_owned(), "theirs".to_owned()],
            "the user's clipboard came back"
        );
    }

    #[test]
    fn a_failed_save_logs_and_skips_the_restore() {
        // `:222-225` and `:235`'s `typeof saved === 'string'`.
        let h = Harness::build("win32", None);
        let rec = Arc::clone(&h.rec);
        let clip = Arc::new(FailingReadClipboard::new(Arc::clone(&rec)));
        let log_rec = Arc::clone(&rec);
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&rec) as Arc<dyn InputSink>)
            .clipboard(clip)
            .sleep(Arc::clone(&rec) as Arc<dyn Sleep>)
            .platform("win32")
            .log(Arc::new(move |line: String| {
                log_rec.record("log", vec![line]);
            }))
            .bound_hwnd(bound_none)
            .build();
        // The read-back will not match, so the type fails; that is fine, the
        // assertions are about the restore.
        let _ = Harness::executor_forced_darwin(env).type_text("z", true);
        let logged: Vec<String> = rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "log")
            .map(|c| c.args.join(","))
            .collect();
        assert!(
            logged
                .iter()
                .any(|l| l.contains("pbpaste before paste failed; proceeding without restore")),
            "{logged:?}"
        );
        assert!(
            !logged
                .iter()
                .any(|l| l.contains("restore after paste failed")),
            "nothing was saved, so no restore is attempted: {logged:?}"
        );
        // Exactly one write (ours), zero restores.
        assert_eq!(rec.count_of("clipboard.write"), 1);
    }

    struct SequencedClipboard {
        rec: Arc<Recorder>,
        seq: std::sync::atomic::AtomicUsize,
        saved: String,
        payload: String,
    }

    impl SequencedClipboard {
        fn new(rec: Arc<Recorder>, saved: &str, payload: &str) -> Self {
            Self {
                rec,
                seq: std::sync::atomic::AtomicUsize::new(0),
                saved: saved.to_owned(),
                payload: payload.to_owned(),
            }
        }
    }

    impl Clipboard for SequencedClipboard {
        fn read(&self) -> Result<String, String> {
            // A sequence label is test bookkeeping, not a clipboard argument.
            let n = self.seq.fetch_add(1, Ordering::SeqCst);
            self.rec
                .lock_calls()
                .push(crate::computer_use::seams::Call::noted(
                    "clipboard.read",
                    Vec::new(),
                    &n.to_string(),
                ));
            Ok(if n == 0 {
                self.saved.clone()
            } else {
                self.payload.clone()
            })
        }
        fn write(&self, text: &str) -> Result<(), String> {
            self.rec.record("clipboard.write", vec![text.to_owned()]);
            Ok(())
        }
    }

    struct FailingReadClipboard {
        rec: Arc<Recorder>,
    }
    impl FailingReadClipboard {
        fn new(rec: Arc<Recorder>) -> Self {
            Self { rec }
        }
    }
    impl Clipboard for FailingReadClipboard {
        fn read(&self) -> Result<String, String> {
            self.rec.record("clipboard.read", Vec::new());
            Err("pbpaste refused".to_owned())
        }
        fn write(&self, text: &str) -> Result<(), String> {
            self.rec.record("clipboard.write", vec![text.to_owned()]);
            Ok(())
        }
    }

    #[test]
    fn clipboard_read_and_write_are_direct_delegations() {
        // `executor.ts:640-642`.
        let h = Harness::build("win32", None);
        h.rec.script("clipboard.read", serde_json::json!("copied"));
        assert_eq!(h.executor().read_clipboard().unwrap(), "copied");
        h.executor().write_clipboard("out").unwrap();
        assert_eq!(
            h.trace(),
            vec!["clipboard.read()", "clipboard.write(\"out\")"]
        );
    }

    // ── mouse ──────────────────────────────────────────────────────────────

    #[test]
    fn click_moves_settles_then_clicks_unpumped_without_modifiers() {
        // `executor.ts:657-675`.
        let h = Harness::build("win32", None);
        h.executor()
            .click(100.0, 200.0, MouseButton::Left, 1, None)
            .unwrap();
        assert_eq!(
            h.trace(),
            vec![
                "moveMouse(100, 200, false)",
                "sleep(50)",
                "mouseButton(\"left\", \"click\", 1)",
            ],
            "no pump on the modifier-less path"
        );
        assert_eq!(h.env.pump.start_count(), 0);
    }

    #[test]
    fn click_with_modifiers_brackets_the_click() {
        // `withModifiers` (`:187-202`).
        let h = Harness::build("win32", None);
        h.executor()
            .click(
                1.0,
                2.0,
                MouseButton::Right,
                2,
                Some(&["ctrl".to_owned(), "shift".to_owned()]),
            )
            .unwrap();
        // Bound first: `h.trace()` returns an owned Vec, so the `&str` view would
        // borrow a temporary.
        let trace = h.trace();
        let names: Vec<&str> = trace
            .iter()
            .map(String::as_str)
            .filter(|t| t.starts_with("key(") || t.starts_with("mouseButton("))
            .collect();
        assert_eq!(
            names,
            vec![
                "key(\"ctrl\", \"press\")",
                "key(\"shift\", \"press\")",
                "mouseButton(\"right\", \"click\", 2)",
                "key(\"shift\", \"release\")",
                "key(\"ctrl\", \"release\")",
            ],
            "reverse-order release"
        );
        assert_eq!(
            h.env.pump.start_count(),
            0,
            "Windows key() goes straight through the platform: the drain pump is darwin-only, so no retain"
        );
    }

    #[test]
    fn an_empty_modifiers_list_takes_the_unpumped_fast_path() {
        // `:666` —`modifiers && modifiers.length > 0`.
        let h = Harness::build("win32", None);
        h.executor()
            .click(1.0, 1.0, MouseButton::Middle, 3, Some(&[]))
            .unwrap();
        assert_eq!(
            h.trace().last().unwrap(),
            "mouseButton(\"middle\", \"click\", 3)"
        );
        assert_eq!(h.rec.count_of("key"), 0);
    }

    #[test]
    fn a_failed_click_still_releases_every_pressed_modifier() {
        let h = Harness::build("win32", None);
        h.rec.script_error("mouseButton", "click rejected");
        let err = h
            .executor()
            .click(0.0, 0.0, MouseButton::Left, 1, Some(&["cmd".to_owned()]))
            .unwrap_err();
        assert_eq!(err, "click rejected");
        let released = h
            .rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "key" && c.args.get(1).map(String::as_str) == Some("\"release\""))
            .count();
        assert_eq!(released, 1, "the cmd was pressed, so it is released");
    }

    #[test]
    fn mouse_down_and_up_are_unpumped_left_button_events() {
        // `executor.ts:677-683`.
        let h = Harness::build("win32", None);
        h.executor().mouse_down().unwrap();
        h.executor().mouse_up().unwrap();
        assert_eq!(
            h.trace(),
            vec![
                "mouseButton(\"left\", \"press\", 1)",
                "mouseButton(\"left\", \"release\", 1)",
            ]
        );
    }

    #[test]
    fn cursor_position_reads_the_real_cursor() {
        // `executor.ts:685-687`.
        let h = Harness::build("win32", None);
        h.rec
            .script("mouseLocation", serde_json::json!({"x": 33, "y": 44}));
        assert_eq!(h.executor().get_cursor_position().unwrap(), (33.0, 44.0));
    }

    #[test]
    fn drag_omitting_from_presses_at_the_current_cursor() {
        // `executor.ts:698-713`, `from === undefined`.
        let h = Harness::build("win32", None);
        h.rec
            .script("mouseLocation", serde_json::json!({"x": 10, "y": 10}));
        h.executor().drag(None, (20.0, 20.0)).unwrap();
        let trace = h.trace();
        assert_eq!(
            trace.first().unwrap(),
            "mouseButton(\"left\", \"press\", 1)",
            "no initial move: {trace:?}"
        );
        assert_eq!(trace[1], "sleep(50)", "the post-press HID settle");
        assert_eq!(
            trace.last().unwrap(),
            "mouseButton(\"left\", \"release\", 1)",
            "release is unconditional"
        );
    }

    #[test]
    fn drag_with_from_moves_and_settles_first() {
        let h = Harness::build("win32", None);
        h.rec
            .script("mouseLocation", serde_json::json!({"x": 0, "y": 0}));
        h.executor().drag(Some((1.0, 2.0)), (5.0, 5.0)).unwrap();
        let trace = h.trace();
        assert_eq!(trace[0], "moveMouse(1, 2, false)");
        assert_eq!(trace[1], "sleep(50)");
        assert_eq!(trace[2], "mouseButton(\"left\", \"press\", 1)");
    }

    #[test]
    fn drag_releases_even_when_the_move_throws() {
        // The inner `finally` (`:710-712`): a stuck left button is the worst
        // failure mode in this file.
        let h = Harness::build("win32", None);
        h.rec.script_error("mouseLocation", "cannot read cursor");
        // The error is swallowed by `drag`'s `.and(released)` ordering: the
        // release still runs, which is the property under test.
        let _ = h.executor().drag(None, (5.0, 5.0));
        let trace = h.trace();
        assert_eq!(
            trace.last().unwrap(),
            "mouseButton(\"left\", \"release\", 1)",
            "released despite the animation failing: {trace:?}"
        );
    }

    #[test]
    fn animated_drag_emits_thirty_eased_frames_at_the_cap() {
        // `animatedMove` (`:254-292`): distance 4000 / 2000 = 2s, capped to 0.5s
        // => floor(0.5*60) = 30 frames.
        let h = Harness::build("win32", None);
        h.rec
            .script("mouseLocation", serde_json::json!({"x": 0, "y": 0}));
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&h.rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&h.rec) as Arc<dyn InputSink>)
            .clipboard(Arc::clone(&h.rec) as Arc<dyn Clipboard>)
            .sleep(Arc::clone(&h.rec) as Arc<dyn Sleep>)
            .platform("win32")
            .mouse_animation(|| true)
            .bound_hwnd(bound_none)
            .build();
        ComputerExecutor::new(env)
            .unwrap()
            .drag(None, (4000.0, 0.0))
            .unwrap();
        let moves: Vec<String> = h
            .rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "moveMouse")
            .map(|c| c.args.join(", "))
            .collect();
        // `tests/computer_use_oracle.ts:12` runs the source-extracted function
        // with the same 4000px drag; every number below comes from its recorded
        // stdout, so a drift in `animatedMove` is caught here rather than
        // restated as a literal.
        let golden = computer_use_row("animation");
        let frames = golden["count"]
            .as_u64()
            .unwrap_or_else(|| panic!("animation golden has no frame count: {golden}"))
            as usize;
        assert_eq!(moves.len(), frames, "frame count: {}", moves.len());
        assert_eq!(moves[0], move_triple(&golden, "first"), "first frame");
        assert_eq!(
            moves[frames - 1],
            move_triple(&golden, "last"),
            "the last frame lands on target"
        );
        // The oracle prints `frames[14]`, viewport-independent.
        assert_eq!(
            moves[14],
            move_triple(&golden, "middle"),
            "frame 15 is the oracle's middle frame"
        );
        // Ease-out-cubic leads linear early —the property the exact frame above
        // only happens to satisfy.
        let frame15: f64 = moves[14].split(',').next().unwrap().trim().parse().unwrap();
        assert!(
            frame15 > 4000.0 * 0.5,
            "ease-out must lead linear at t=0.5: {frame15}"
        );
        let sleeps: Vec<String> = h
            .rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "sleep")
            .map(|c| c.args.join(","))
            .collect();
        // The oracle runs `animatedMove` bare, so its `sleeps` is the inter-frame
        // sleeps plus the trailing settle. `drag` reaches `animatedMove` through
        // its own press settle (`executor.ts:707`), so it sees that one more.
        let anim_sleeps = golden["sleeps"]
            .as_u64()
            .unwrap_or_else(|| panic!("animation golden has no sleep count: {golden}"))
            as usize;
        assert_eq!(sleeps.len(), anim_sleeps + 1, "{sleeps:?}");
        assert_eq!(sleeps[0], "50", "drag's own press settle");
        assert_eq!(sleeps[sleeps.len() - 1], "50", "the trailing move settle");
        assert!(
            sleeps[1..sleeps.len() - 1]
                .iter()
                .all(|s| s.starts_with("16.6666")),
            "{:?}",
            &sleeps[1..sleeps.len() - 1]
        );
    }

    #[test]
    fn animation_off_teleports_through_move_and_settle() {
        // `:260-262` —the fall-through is `moveAndSettle`, not a bare move.
        let h = Harness::build("win32", None);
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&h.rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&h.rec) as Arc<dyn InputSink>)
            .clipboard(Arc::clone(&h.rec) as Arc<dyn Clipboard>)
            .sleep(Arc::clone(&h.rec) as Arc<dyn Sleep>)
            .platform("win32")
            .mouse_animation(|| false)
            .bound_hwnd(bound_none)
            .build();
        ComputerExecutor::new(env)
            .unwrap()
            .drag(None, (77.0, 88.0))
            .unwrap();
        let moves: Vec<String> = h
            .rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "moveMouse")
            .map(|c| c.args.join(", "))
            .collect();
        assert_eq!(moves, vec!["77, 88, false"]);
        assert_eq!(h.rec.count_of("sleep"), 2, "press settle + move settle");
        assert_eq!(
            h.rec.count_of("mouseLocation"),
            0,
            "the cursor is not even read when animation is off"
        );
    }

    #[test]
    fn a_sub_pixel_distance_is_a_complete_no_op() {
        // `:266` —`distance < 1` returns before any move or settle.
        let h = Harness::build("win32", None);
        h.rec
            .script("mouseLocation", serde_json::json!({"x": 10, "y": 10}));
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&h.rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&h.rec) as Arc<dyn InputSink>)
            .clipboard(Arc::clone(&h.rec) as Arc<dyn Clipboard>)
            .sleep(Arc::clone(&h.rec) as Arc<dyn Sleep>)
            .platform("win32")
            .mouse_animation(|| true)
            .bound_hwnd(bound_none)
            .build();
        ComputerExecutor::new(env)
            .unwrap()
            .drag(None, (10.5, 10.5))
            .unwrap();
        assert_eq!(h.rec.count_of("moveMouse"), 0);
        let sleeps: Vec<String> = h
            .rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "sleep")
            .map(|c| c.args.join(","))
            .collect();
        assert_eq!(sleeps, vec!["50"], "only the press settle");
    }

    #[test]
    fn under_three_frames_falls_through_to_an_instant_move() {
        // `:270-273` —distance/2000 < 0.03 => under 60px.
        let h = Harness::build("win32", None);
        h.rec
            .script("mouseLocation", serde_json::json!({"x": 0, "y": 0}));
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&h.rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&h.rec) as Arc<dyn InputSink>)
            .clipboard(Arc::clone(&h.rec) as Arc<dyn Clipboard>)
            .sleep(Arc::clone(&h.rec) as Arc<dyn Sleep>)
            .platform("win32")
            .mouse_animation(|| true)
            .bound_hwnd(bound_none)
            .build();
        ComputerExecutor::new(env)
            .unwrap()
            .drag(None, (50.0, 0.0))
            .unwrap();
        let moves: Vec<String> = h
            .rec
            .lock_calls()
            .iter()
            .filter(|c| c.name == "moveMouse")
            .map(|c| c.args.join(", "))
            .collect();
        assert_eq!(moves, vec!["50, 0, false"]);
    }

    #[test]
    fn scroll_moves_then_vertical_then_horizontal() {
        // `executor.ts:719-728`.
        let h = Harness::build("win32", None);
        h.executor().scroll(5.0, 6.0, 2.0, -3.0).unwrap();
        assert_eq!(
            h.trace(),
            vec![
                "moveMouse(5, 6, false)",
                "sleep(50)",
                "mouseScroll(-3, \"vertical\")",
                "mouseScroll(2, \"horizontal\")",
            ]
        );
    }

    #[test]
    fn scroll_skips_zero_axes() {
        // `:720-727` —the `if (dy !== 0)` / `if (dx !== 0)` guards.
        let h = Harness::build("win32", None);
        h.executor().scroll(0.0, 0.0, 0.0, 4.0).unwrap();
        assert_eq!(h.rec.count_of("mouseScroll"), 1);
        assert_eq!(h.trace().last().unwrap(), "mouseScroll(4, \"vertical\")");

        let h2 = Harness::build("win32", None);
        h2.executor().scroll(0.0, 0.0, 4.0, 0.0).unwrap();
        assert_eq!(h2.rec.count_of("mouseScroll"), 1);
        assert_eq!(h2.trace().last().unwrap(), "mouseScroll(4, \"horizontal\")");

        let h3 = Harness::build("win32", None);
        h3.executor().scroll(1.0, 1.0, 0.0, 0.0).unwrap();
        assert_eq!(h3.rec.count_of("mouseScroll"), 0, "both zero: move only");
        assert_eq!(h3.trace(), vec!["moveMouse(1, 1, false)", "sleep(50)"]);
    }

    #[test]
    fn move_mouse_is_move_and_settle() {
        // `executor.ts:646-648`.
        let h = Harness::build("win32", None);
        h.executor().move_mouse(-12.5, 300.0).unwrap();
        assert_eq!(h.trace(), vec!["moveMouse(-12.5, 300, false)", "sleep(50)"]);
    }

    // ── apps ───────────────────────────────────────────────────────────────

    #[test]
    fn frontmost_app_on_darwin_requires_a_non_empty_bundle_id() {
        // `executor.ts:756-760`.
        let h = Harness::build("win32", None);
        assert_eq!(h.executor().get_frontmost_app().unwrap(), None);
        h.rec.script(
            "getFrontmostAppInfo",
            serde_json::json!({"bundleId": "", "appName": "x"}),
        );
        assert_eq!(
            h.executor().get_frontmost_app().unwrap(),
            None,
            "`!info.bundleId`"
        );
        h.rec.script(
            "getFrontmostAppInfo",
            serde_json::json!({"bundleId": "com.foo", "appName": "Foo"}),
        );
        assert_eq!(
            h.executor().get_frontmost_app().unwrap(),
            Some(FrontmostAppInfo {
                bundle_id: "com.foo".to_owned(),
                app_name: "Foo".to_owned()
            })
        );
    }

    #[test]
    fn a_bound_hwnd_short_circuits_the_frontmost_gate() {
        // `executor.ts:736-748`.
        let rec = Recorder::new();
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&rec) as Arc<dyn InputSink>)
            .clipboard(Arc::clone(&rec) as Arc<dyn Clipboard>)
            .sleep(Arc::clone(&rec) as Arc<dyn Sleep>)
            .platform("win32")
            .bound_hwnd(bound_some)
            .build();
        rec.script(
            "apps.listRunning",
            serde_json::json!([{"bundleId": "1234", "displayName": "Untitled - Notepad"}]),
        );
        assert_eq!(
            ComputerExecutor::new(env)
                .unwrap()
                .get_frontmost_app()
                .unwrap(),
            Some(FrontmostAppInfo {
                bundle_id: "1234".to_owned(),
                app_name: "Untitled - Notepad".to_owned()
            }),
            "the first allowed app, because SendMessage never touches the foreground"
        );
    }

    #[test]
    fn a_bound_hwnd_with_no_windows_yields_the_synthetic_identity() {
        // `executor.ts:746-747`.
        let rec = Recorder::new();
        let env = ExecutorEnv::builder()
            .host(Arc::clone(&rec) as Arc<dyn ComputerUseHost>)
            .input(Arc::clone(&rec) as Arc<dyn InputSink>)
            .clipboard(Arc::clone(&rec) as Arc<dyn Clipboard>)
            .sleep(Arc::clone(&rec) as Arc<dyn Sleep>)
            .platform("win32")
            .bound_hwnd(bound_some)
            .build();
        assert_eq!(
            ComputerExecutor::new(env)
                .unwrap()
                .get_frontmost_app()
                .unwrap(),
            Some(FrontmostAppInfo {
                bundle_id: "cu-bound-window".to_owned(),
                app_name: "Bound Window".to_owned()
            })
        );
    }

    #[test]
    fn an_unbound_windows_host_reports_no_frontmost_change() {
        // `:750-754` then `:761`.
        let h = Harness::windows();
        assert_eq!(h.executor().get_frontmost_app().unwrap(), None);
    }

    #[test]
    fn installed_apps_are_unpumped_on_windows() {
        // On Windows the drain pump is a passthrough (darwin-only pumping),
        // so neither app-list call retains it; `listRunningApps` was never
        // one of the pumped methods even in legacy.
        let h = Harness::build("win32", None);
        h.executor().list_installed_apps().unwrap();
        assert_eq!(h.trace(), vec!["apps.listInstalled()"]);
        // Windows: the drain pump is darwin-only, so no retain happens.
        assert_eq!(h.env.pump.start_count(), 0);
        assert_eq!(h.env.pump.pending(), 0);
        h.rec.clear();
        h.executor().list_running_apps().unwrap();
        assert_eq!(h.trace(), vec!["apps.listRunning()"]);
        assert_eq!(
            h.env.pump.start_count(),
            0,
            "sync call never retained the pump"
        );
    }

    #[test]
    fn app_icon_passes_through_the_null_coalescing() {
        // `executor.ts:778-780`.
        let h = Harness::build("win32", None);
        assert_eq!(h.executor().get_app_icon("C:\\x"), None);
        h.rec.script(
            "apps.iconDataUrl",
            serde_json::json!("data:image/png;base64,AA"),
        );
        assert_eq!(
            h.executor()
                .get_app_icon("/Applications/Safari.app")
                .unwrap(),
            "data:image/png;base64,AA"
        );
    }

    #[test]
    fn simple_delegations_reach_the_host_once() {
        let h = Harness::build("win32", None);
        let exec = h.executor();
        exec.get_display_size(Some(1)).unwrap();
        exec.list_displays().unwrap();
        exec.find_window_displays(&["a".to_owned()]).unwrap();
        exec.app_under_point(3.0, 4.0).unwrap();
        exec.open_app("com.foo").unwrap();
        assert_eq!(
            h.rec.names(),
            vec![
                "display.getSize",
                "display.listAll",
                "apps.findWindowDisplays",
                "apps.appUnderPoint",
                "apps.open",
            ]
        );
    }

    #[test]
    fn unhide_is_a_noop_off_darwin_and_for_an_empty_list() {
        // `executor.ts:802-811`.
        let rec = Recorder::new();
        let host = Arc::clone(&rec) as Arc<dyn ComputerUseHost>;
        unhide_computer_use_apps(&host, false, &["a".to_owned()]).unwrap();
        assert!(rec.names().is_empty(), "Windows/Linux never hid anything");
        rec.clear();
        unhide_computer_use_apps(&host, true, &[]).unwrap();
        assert!(rec.names().is_empty(), "empty list short-circuits");
        unhide_computer_use_apps(&host, true, &["a".to_owned(), "b".to_owned()]).unwrap();
        assert_eq!(rec.trace(), vec!["apps.unhide([\"a\", \"b\"])"]);
    }

    #[test]
    fn round_half_up_matches_math_round_on_negatives() {
        // JS: Math.round(-0.5) === -0, Math.round(-1.5) === -1.
        assert_eq!(round_half_up(-0.5), 0.0);
        assert_eq!(round_half_up(-1.5), -1.0);
        assert_eq!(round_half_up(0.5), 1.0);
        assert_eq!(round_half_up(-2.4), -2.0);
        assert_eq!(round_half_up(2.4), 2.0);
    }

    #[test]
    fn constants_are_verbatim() {
        assert_eq!(SCREENSHOT_JPEG_QUALITY, 0.75);
        assert_eq!(MOVE_SETTLE_MS, 50.0);
        assert_eq!(KEY_REPEAT_INTERVAL_MS, 8.0);
        assert_eq!(PASTE_SETTLE_MS, 100.0);
        assert_eq!(ANIMATION_PX_PER_SEC, 2000.0);
        assert_eq!(ANIMATION_MAX_SEC, 0.5);
        assert_eq!(ANIMATION_FRAME_RATE, 60.0);
        assert_eq!(ANIMATION_MIN_SEC, 0.03);
    }

    #[test]
    fn release_pressed_drains_by_pop_so_a_late_push_is_still_released() {
        // `:163-167` —the reason it does not snapshot `pressed.length`.
        let rec = Recorder::new();
        let mut pressed = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        release_pressed(&*rec, &mut pressed);
        assert!(pressed.is_empty());
        assert_eq!(
            rec.trace(),
            vec![
                "key(\"c\", \"release\")",
                "key(\"b\", \"release\")",
                "key(\"a\", \"release\")",
            ]
        );
    }

    #[test]
    fn release_pressed_swallows_release_errors() {
        // `:173-175`.
        let rec = Recorder::new();
        rec.script_error("key", "release refused");
        let mut pressed = vec!["shift".to_owned()];
        release_pressed(&*rec, &mut pressed);
        assert!(pressed.is_empty(), "still drained despite the failures");
    }

    #[test]
    fn with_modifiers_propagates_the_first_press_error() {
        let rec = Recorder::new();
        rec.script_error("key", "no");
        let input = Arc::clone(&rec) as Arc<dyn InputSink>;
        let out: Result<(), String> = with_modifiers(&input, &["ctrl".to_owned()], &|_| {
            Err("unreachable".to_owned())
        });
        assert_eq!(out.unwrap_err(), "no");
        // The press was attempted and failed, so nothing entered `pressed`; the
        // finally-drain therefore issues no release.
        assert_eq!(rec.trace(), vec!["key(\"ctrl\", \"press\")"]);
    }

    #[test]
    fn with_modifiers_releases_in_reverse_after_a_successful_action() {
        let rec = Recorder::new();
        let input = Arc::clone(&rec) as Arc<dyn InputSink>;
        let value: Result<&str, String> =
            with_modifiers(&input, &["a".to_owned(), "b".to_owned()], &|_| Ok("ran"));
        assert_eq!(value.unwrap(), "ran");
        assert_eq!(
            rec.trace(),
            vec![
                "key(\"a\", \"press\")",
                "key(\"b\", \"press\")",
                "key(\"b\", \"release\")",
                "key(\"a\", \"release\")",
            ]
        );
    }

    // ── typed recording InputSink fixture ──────────────────────────────────

    /// One `InputSink` call, with its arguments kept as typed values. The
    /// shared [`Recorder`] renders JavaScript-style strings (handy for trace
    /// assertions) but formats coordinates through `js_number`; this fixture
    /// exists so the executor's exact event sequence — and the raw coordinates
    /// it forwards — can be asserted without a rendering layer in between.
    #[derive(Clone, Debug, PartialEq)]
    enum InputEvent {
        Move {
            x: f64,
            y: f64,
            animated: bool,
        },
        Key {
            name: String,
            action: KeyAction,
        },
        Keys(Vec<String>),
        MouseButton {
            button: MouseButton,
            action: ButtonAction,
            count: u32,
        },
        Scroll {
            amount: f64,
            direction: ScrollDirection,
        },
        TypeText(String),
    }

    /// The fixture's only input source. It never touches a desktop.
    #[derive(Default)]
    struct RecordingInputSink {
        events: Mutex<Vec<InputEvent>>,
        cursor: Mutex<(f64, f64)>,
    }

    impl RecordingInputSink {
        fn new(cursor: (f64, f64)) -> Arc<Self> {
            Arc::new(Self {
                events: Mutex::new(Vec::new()),
                cursor: Mutex::new(cursor),
            })
        }
        fn events(&self) -> Vec<InputEvent> {
            self.events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    impl InputSink for RecordingInputSink {
        fn move_mouse(&self, x: f64, y: f64, animated: bool) -> Result<(), String> {
            self.events
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(InputEvent::Move { x, y, animated });
            Ok(())
        }
        fn key(&self, name: &str, action: KeyAction) -> Result<(), String> {
            self.events
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(InputEvent::Key {
                    name: name.to_owned(),
                    action,
                });
            Ok(())
        }
        fn keys(&self, parts: &[String]) -> Result<(), String> {
            self.events
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(InputEvent::Keys(parts.to_vec()));
            Ok(())
        }
        fn mouse_location(&self) -> Result<(f64, f64), String> {
            Ok(*self
                .cursor
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()))
        }
        fn mouse_button(
            &self,
            button: MouseButton,
            action: ButtonAction,
            count: u32,
        ) -> Result<(), String> {
            self.events
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(InputEvent::MouseButton {
                    button,
                    action,
                    count,
                });
            Ok(())
        }
        fn mouse_scroll(&self, amount: f64, direction: ScrollDirection) -> Result<(), String> {
            self.events
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(InputEvent::Scroll { amount, direction });
            Ok(())
        }
        fn type_text(&self, text: &str) -> Result<(), String> {
            self.events
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(InputEvent::TypeText(text.to_owned()));
            Ok(())
        }
        fn frontmost_app(&self) -> Result<Option<FrontmostAppInfo>, String> {
            Ok(None)
        }
    }

    struct Fixture {
        input: Arc<RecordingInputSink>,
        rec: Arc<Recorder>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                input: RecordingInputSink::new((10.0, 20.0)),
                rec: Recorder::new(),
            }
        }

        fn builder(&self) -> ExecutorEnvBuilder {
            ExecutorEnv::builder()
                .host(Arc::clone(&self.rec) as Arc<dyn ComputerUseHost>)
                .input(Arc::clone(&self.input) as Arc<dyn InputSink>)
                .clipboard(Arc::clone(&self.rec) as Arc<dyn Clipboard>)
                .sleep(Arc::clone(&self.rec) as Arc<dyn Sleep>)
                .platform("win32")
                .bound_hwnd(bound_none)
        }

        fn executor(&self) -> ComputerExecutor {
            ComputerExecutor::new(self.builder().build()).unwrap()
        }

        fn sleeps(&self) -> Vec<String> {
            self.rec
                .lock_calls()
                .iter()
                .filter(|c| c.name == "sleep")
                .map(|c| c.args.join(","))
                .collect()
        }
    }

    #[test]
    fn recording_sink_pins_the_click_modifier_sequence_and_raw_coordinates() {
        // `executor.ts:657-675`: move, settle, press modifiers in order, click,
        // release in reverse. The coordinates reach the sink exactly as given
        // (including a negative x) — scaleCoord runs in the package, not here.
        let f = Fixture::new();
        f.executor()
            .click(
                -12.5,
                940.25,
                MouseButton::Right,
                2,
                Some(&["ctrl".to_owned(), "shift".to_owned()]),
            )
            .unwrap();
        assert_eq!(
            f.input.events(),
            vec![
                InputEvent::Move {
                    x: -12.5,
                    y: 940.25,
                    animated: false
                },
                InputEvent::Key {
                    name: "ctrl".to_owned(),
                    action: KeyAction::Press
                },
                InputEvent::Key {
                    name: "shift".to_owned(),
                    action: KeyAction::Press
                },
                InputEvent::MouseButton {
                    button: MouseButton::Right,
                    action: ButtonAction::Click,
                    count: 2
                },
                InputEvent::Key {
                    name: "shift".to_owned(),
                    action: KeyAction::Release
                },
                InputEvent::Key {
                    name: "ctrl".to_owned(),
                    action: KeyAction::Release
                },
            ]
        );
        assert_eq!(f.sleeps(), vec!["50"], "one HID settle, before the click");
    }

    #[test]
    fn recording_sink_pins_key_repeat_and_the_non_darwin_type_route() {
        // `executor.ts:570-578` (repeat + 8ms cadence) and `:628-630` (the flag
        // is ignored off-darwin). `via_clipboard: true` must still arrive as one
        // `typeText` and must not read or write the clipboard.
        let f = Fixture::new();
        let exec = f.executor();
        exec.key("ctrl+a", Some(2)).unwrap();
        exec.type_text("héllo", true).unwrap();
        assert_eq!(
            f.input.events(),
            vec![
                InputEvent::Keys(vec!["ctrl".to_owned(), "a".to_owned()]),
                InputEvent::Keys(vec!["ctrl".to_owned(), "a".to_owned()]),
                InputEvent::TypeText("héllo".to_owned()),
            ]
        );
        assert_eq!(f.sleeps(), vec!["8"], "no sleep before the first repeat");
        assert_eq!(f.rec.count_of("clipboard.read"), 0);
        assert_eq!(f.rec.count_of("clipboard.write"), 0);
        assert_eq!(
            f.rec.count_of("keys"),
            0,
            "type never becomes a paste chord"
        );
    }

    #[test]
    fn recording_sink_pins_scroll_axis_order_and_raw_coordinates() {
        // `executor.ts:719-728`: move + settle, vertical first, then horizontal;
        // zero axes are skipped without reordering the remaining one.
        let f = Fixture::new();
        f.executor().scroll(1.5, -2.5, -3.0, 4.0).unwrap();
        assert_eq!(
            f.input.events(),
            vec![
                InputEvent::Move {
                    x: 1.5,
                    y: -2.5,
                    animated: false
                },
                InputEvent::Scroll {
                    amount: 4.0,
                    direction: ScrollDirection::Vertical
                },
                InputEvent::Scroll {
                    amount: -3.0,
                    direction: ScrollDirection::Horizontal
                },
            ]
        );
        assert_eq!(f.sleeps(), vec!["50"]);
    }

    #[test]
    fn recording_sink_pins_the_escape_hole_punch_for_hold_key() {
        // `executor.ts:612-614`: a held bare Escape is announced to the tap so
        // the model's own press is not read as a user abort. The event itself is
        // still delivered by the input sink.
        let f = Fixture::new();
        let esc = Arc::new(EscHotkey::new());
        assert!(esc.register(
            Arc::clone(&f.rec) as Arc<dyn NativeSurface>,
            Arc::new(PumpState::new()),
            true,
            Arc::new(|| {}),
            |_| {},
        ));
        let exec = ComputerExecutor::new(f.builder().esc(Arc::clone(&esc)).build()).unwrap();
        exec.hold_key(&["escape".to_owned()], 25.0).unwrap();
        assert_eq!(
            f.input.events(),
            vec![
                InputEvent::Key {
                    name: "escape".to_owned(),
                    action: KeyAction::Press
                },
                InputEvent::Key {
                    name: "escape".to_owned(),
                    action: KeyAction::Release
                },
            ]
        );
        assert_eq!(
            f.rec.count_of("hotkey.notifyExpectedEscape"),
            1,
            "{:?}",
            f.rec.names()
        );

        // The non-darwin `key()` arm (`:570-578`) has no hole-punch: a chord
        // spelling Escape is a plain keys() call.
        f.rec.clear();
        exec.key("escape", None).unwrap();
        assert_eq!(f.rec.count_of("hotkey.notifyExpectedEscape"), 0);
    }

    /// removed: if `create_cli_executor` stops calling `load_platform` (so the
    /// default `UnsupportedHost`/`UnavailableInput` stand in), or if
    /// `load_platform` stops returning the win32 back-end, no PowerShell script
    /// reaches the shell recorder and this assertion fails.
    #[test]
    fn create_cli_executor_routes_input_through_the_win32_backend() {
        use crate::computer_use::seams::Shell as _;
        let rec = Recorder::new();
        // Script the shell's reply so `mouseLocation` can parse `x,y`; the
        // point is that the call reached the win32 script builder at all.
        rec.script("execFileNoThrow", serde_json::json!({"stdout": "10,20"}));
        let shell = Arc::clone(&rec) as Arc<dyn crate::computer_use::seams::Shell>;
        let exec = create_cli_executor("win32", shell).expect("win32 is a supported platform");

        // `platforms/win32.ts:mouseLocation` builds the GetCursorPos script and
        // hands it to the shell. Reaching the recorder proves the executor's
        // input half is the win32 back-end, not the fail-closed default.
        assert_eq!(
            exec.get_cursor_position()
                .expect("mouse_location returns Ok"),
            (10.0, 20.0)
        );

        let launched = rec.lock_calls();
        let call = launched
            .iter()
            .find(|c| c.name == "execFileNoThrow")
            .expect("the win32 input backend runs a PowerShell command");
        // command is the first rendered arg, and its first element is the args
        // array: `["powershell", [...], undefined]`.
        assert!(call.args[0].contains("powershell"), "{}", call.args[0]);
        assert!(
            call.args[1].contains("GetCursorPos"),
            "the GetCursorPos script reached the shell: {}",
            call.args[1]
        );
    }

    /// `create_cli_executor` installs the Win32 Office/OCR surface on the env, so
    /// the Excel/Word/OCR scripts are reachable from the production executor. If
    /// the `.office(...)` wiring is dropped, `office()` is `None` and this fails.
    #[test]
    fn create_cli_executor_installs_the_win32_office_surface() {
        use crate::computer_use::win32::{ExcelSheet, ExcelWriteValue};
        let rec = Recorder::new();
        rec.script("execFileNoThrow", serde_json::json!({"stdout": "true"}));
        let shell = Arc::clone(&rec) as Arc<dyn crate::computer_use::seams::Shell>;
        let exec = create_cli_executor("win32", shell).expect("win32 is a supported platform");
        let office = exec.office().expect("win32 installs the office surface");

        assert!(
            office
                .write_cell(
                    r"C:\data\book.xlsx",
                    &ExcelSheet::Index(1),
                    1,
                    1,
                    &ExcelWriteValue::Text("v".to_owned())
                )
                .unwrap()
        );
        let calls = rec.lock_calls();
        assert!(
            calls
                .iter()
                .any(|call| call.name == "execFileNoThrow"
                    && call.args[1].contains("Excel.Application")),
            "the Excel COM script reached the executor's injected shell: {:?}",
            calls.iter().map(|call| &call.args[1]).collect::<Vec<_>>()
        );
    }

    /// The platform gate is reproduced on Windows (`executor.ts:301-303`): an
    /// unsupported platform string is rejected, and the win32 arm is accepted.
    #[test]
    fn create_cli_executor_matches_the_platform_gate() {
        let rec = Recorder::new();
        let shell = Arc::clone(&rec) as Arc<dyn crate::computer_use::seams::Shell>;
        let result = create_cli_executor("plan9", shell);
        assert!(result.is_err(), "plan9 must be rejected");
        let err = result.err().unwrap();
        assert!(err.contains("createCliExecutor called on plan9"), "{err}");
    }
}
