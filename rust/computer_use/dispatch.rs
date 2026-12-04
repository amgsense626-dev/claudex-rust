
//! Port of the `packages/@ant/computer-use-mcp/src/toolCalls.ts` dispatch table
//! (`dispatchAction`, `:3394-3475`) — the handler half of the in-process CU
//! server.
//!
//! ## What this module is, and is not
//!
//! Legacy's `handleToolCall` (`:3477`) runs three gates before `dispatchAction`:
//! the kill switch, TCC, and the cross-session lock. The first two live in the
//! host adapter and the third in [`crate::computer_use::wrapper`], which calls
//! the dispatch closure only after the gate passes. The handlers here therefore
//! start where `dispatchAction` starts: argument validation, the executor call,
//! and the result shape.
//!
//! The session inputs `dispatchAction` reads through `overrides` arrive here as
//! [`CuDispatchOverrides`], built fresh by
//! [`crate::computer_use::wrapper::WrapperDispatcher`] from the session state:
//!
//! - the app allowlist gates `screenshot` (`allowlist_empty`), narrows the
//!   capture filter, resolves `open_application` and answers
//!   `list_granted_applications`;
//! - the grant flags gate system key combos and clipboard read/write;
//! - `lastScreenshot` drives `zoom`, the pixels-mode transform and
//!   `cursor_position`'s inverse transform.
//!
//! Still named edges, not silent defaults: the frontmost / hit-test /
//! pixel-compare gates (all skipped by legacy on Windows, whose
//! `screenshotFiltering` is `none`), the permission dialog, teach mode, display
//! pinning, and batch abort. The permission surface that cannot run without a
//! host adapter returns the same explicit errors legacy returns when its
//! override is absent (`toolCalls.ts:852-858`, `:1381-1386`, `:1810-1815`,
//! `:2836-2843`).
//!
//! ## Result vocabulary
//!
//! [`CuCallResult`] and its `error_kind` values are
//! [`crate::computer_use::wrapper`]'s, because that is where a dispatch result
//! crosses back to the host.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::computer_use::executor::{ComputerExecutor, Region, round_half_up};
use crate::computer_use::gates::{CoordinateMode, get_chicago_coordinate_mode};
use crate::computer_use::seams::{
    DisplayGeometry, FrontmostAppInfo, InstalledApp, MouseButton, ScreenshotResult, js_number,
};
use crate::computer_use::wrapper::{
    CuAppPermTier, CuCallResult, CuContentBlock, CuDispatchOverrides, CuGrantFlags,
    CuPermissionRequest, CuRequestedApp, DeniedCategory, GrantedApp, get_default_tier_for_app,
    get_denied_category_for_app, normalize_grants,
};

/// `toolCalls.ts:651` — the implausibly-small capture threshold. Retried once.
const MIN_SCREENSHOT_BYTES: usize = 1024;
/// `toolCalls.ts:679` — 125 Hz USB polling cadence between graphemes.
const INTER_GRAPHEME_SLEEP_MS: u64 = 8;
/// `toolCalls.ts:3325` — a synthetic event needs a tick before the next step.
const BATCH_INTER_STEP_MS: u64 = 10;
/// A single `type` call should not turn into an unbounded input macro.
const MAX_TYPE_CHARS: usize = 16_384;
/// Bound one batch so a malformed request cannot hold the turn indefinitely.
const MAX_BATCH_ACTIONS: usize = 100;
/// `toolCalls.ts:340-343` — appended to every tier_insufficient error. The
/// model may try to route around the gate (osascript, System Events, cliclick
/// via Bash); this closes that door explicitly. Leading space so it
/// concatenates cleanly.
const TIER_ANTI_SUBVERSION: &str = " Do not attempt to work around this restriction — never use AppleScript, System Events, shell commands, or any other method to send clicks or keystrokes to this app.";

// ---------------------------------------------------------------------------
// Tier enforcement (`toolCalls.ts:305-549`)
// ---------------------------------------------------------------------------

/// `CuActionKind` (`toolCalls.ts:305-322`) — the tier an action class needs:
///
///   - `MousePosition` — `mouse_move` only. Passes at any tier including
///     `"read"`; pure cursor positioning, no app interaction.
///   - `Mouse` — plain left click, double/triple, scroll, drag-from. Requires
///     `"click"` or `"full"`.
///   - `MouseFull` — right/middle click, any click with modifiers, drag-drop
///     (the `to` endpoint). Requires `"full"`: right-click opens a context menu
///     with Paste, modifier chords fire as keystrokes before the click, and
///     drag-drop inserts text at the drop point.
///   - `Keyboard` — `type`, `key`, `hold_key`. Requires `"full"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CuActionKind {
    MousePosition,
    Mouse,
    MouseFull,
    Keyboard,
}

/// `tierSatisfies` (`toolCalls.ts:324-335`). `None` is legacy's back-compat
/// `"full"` (`:328`).
fn tier_satisfies(grant_tier: Option<CuAppPermTier>, action_kind: CuActionKind) -> bool {
    let tier = grant_tier.unwrap_or(CuAppPermTier::Full);
    match action_kind {
        CuActionKind::MousePosition => true,
        CuActionKind::Keyboard | CuActionKind::MouseFull => tier == CuAppPermTier::Full,
        CuActionKind::Mouse => matches!(tier, CuAppPermTier::Click | CuAppPermTier::Full),
    }
}

/// Does any grant in the session carry a restricted tier?
///
/// [`tier_gate`] can only reject when one does, so a session whose grants are
/// all `"full"` returns here before querying the frontmost app — no extra
/// executor call, no extra trace line, and no behaviour change for the
/// full-tier paths that predate this gate.
fn session_has_restricted_tier(overrides: &CuDispatchOverrides) -> bool {
    overrides.allowed_apps.iter().any(|app| {
        matches!(
            app.tier.unwrap_or(CuAppPermTier::Full),
            CuAppPermTier::Read | CuAppPermTier::Click
        )
    })
}

/// The tier half of `runInputActionGates` (`toolCalls.ts:446-522`): refuse an
/// input action when the app the input would reach is granted at a tier below
/// what the action needs. `None` passes; `Some` is legacy's `tier_insufficient`
/// result with its message text verbatim (`:489-521`).
///
/// Deliberately narrower than legacy's gate: the hide/defocus step (`:421-435`)
/// and the "frontmost app is not in the allowlist" / "our own window still has
/// focus" branches (`:523-548`) are separate, still-unported gates. A frontmost
/// app that is not in the allowlist therefore passes here; the tier rule is the
/// only thing this gate enforces.
fn tier_gate(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    name: &str,
    action_kind: CuActionKind,
) -> Option<CuCallResult> {
    if !session_has_restricted_tier(overrides) {
        return None;
    }
    // `:446-447` — check FRESH on every call.
    let frontmost = match executor.get_frontmost_app() {
        Ok(frontmost) => frontmost,
        Err(err) => return Some(executor_failed(name, err)),
    };
    // `:469-473` — no frontmost app: let it through.
    let frontmost = frontmost?;
    // `:453-457` + `:477` — after the grant normalization every grant carries a
    // concrete tier, so a miss means "not in the allowlist", which this gate
    // does not police.
    let tier = overrides
        .allowed_apps
        .iter()
        .find(|app| app.bundle_id == frontmost.bundle_id)
        .map(|app| app.tier.unwrap_or(CuAppPermTier::Full))?;
    if tier_satisfies(Some(tier), action_kind) {
        return None;
    }
    let display_name = frontmost.app_name.as_str();
    match tier {
        // `:483-501` — tier "read" is not category-unique (browser AND trading
        // map to it), so re-look-up the category for the Chrome-MCP hint.
        CuAppPermTier::Read => {
            let is_browser = get_denied_category_for_app(Some(&frontmost.bundle_id), display_name)
                == Some(DeniedCategory::Browser);
            let hint = if is_browser {
                " Use the Claude-in-Chrome MCP for browser interaction (tools named `mcp__Claude_in_Chrome__*`; load via ToolSearch if deferred)."
            } else {
                " No interaction is permitted; ask the user to take any actions in this app themselves."
            };
            Some(CuCallResult::error(
                format!(
                    "{display_name:?} is granted at tier \"read\" — visible in screenshots only, no clicks or typing.{hint}{TIER_ANTI_SUBVERSION}"
                ),
                "tier_insufficient",
            ))
        }
        // `:503-512` — tier "full" would have passed tierSatisfies, so this is
        // the keyboard branch of a click-tier grant.
        CuAppPermTier::Click if action_kind == CuActionKind::Keyboard => Some(CuCallResult::error(
            format!(
                "{display_name:?} is granted at tier \"click\" — typing, key presses, and paste require tier \"full\". The keys would go to this app's text fields or integrated terminal. To type into a different app, click it first to bring it forward. For shell commands, use the Bash tool.{TIER_ANTI_SUBVERSION}"
            ),
            "tier_insufficient",
        )),
        // `:513-521` — "mouse" and "mouse_position" pass at tier "click".
        CuAppPermTier::Click => Some(CuCallResult::error(
            format!(
                "{display_name:?} is granted at tier \"click\" — right-click, middle-click, and clicks with modifier keys require tier \"full\". Right-click opens a context menu with Paste/Cut, and modifier chords fire as keystrokes before the click. Plain left_click is allowed here.{TIER_ANTI_SUBVERSION}"
            ),
            "tier_insufficient",
        )),
        CuAppPermTier::Full => None,
    }
}

/// `toolCalls.ts:3226-3244` `BATCHABLE_ACTIONS`, in legacy's order.
const BATCHABLE_ACTIONS: [&str; 16] = [
    "key",
    "type",
    "mouse_move",
    "left_click",
    "left_click_drag",
    "right_click",
    "middle_click",
    "double_click",
    "triple_click",
    "scroll",
    "hold_key",
    "screenshot",
    "cursor_position",
    "left_mouse_down",
    "left_mouse_up",
    "wait",
];

/// `toolCalls.ts:708-711` — legacy's module-level `mouseButtonHeld`.
#[cfg(not(test))]
static MOUSE_BUTTON_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
std::thread_local! {
    static MOUSE_BUTTON_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn mouse_button_held() -> bool {
    #[cfg(not(test))]
    {
        MOUSE_BUTTON_HELD.load(Ordering::SeqCst)
    }
    #[cfg(test)]
    {
        MOUSE_BUTTON_HELD.with(std::cell::Cell::get)
    }
}

fn set_mouse_button_held(held: bool) {
    #[cfg(not(test))]
    {
        MOUSE_BUTTON_HELD.store(held, Ordering::SeqCst);
    }
    #[cfg(test)]
    {
        MOUSE_BUTTON_HELD.with(|slot| slot.set(held));
    }
}

/// `resetMouseButtonHeld` (`toolCalls.ts:728-731`) — the wrapper calls this on
/// a fresh lock acquire so a prior session's mid-drag state cannot leak.
pub fn reset_mouse_button_held() {
    set_mouse_button_held(false);
}

/// Dispatch one tool call by its MCP name.
pub fn dispatch_tool_call(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    name: &str,
    args: &Value,
) -> CuCallResult {
    dispatch_with_mode(
        executor,
        overrides,
        name,
        args,
        get_chicago_coordinate_mode(),
    )
}

fn dispatch_with_mode(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    name: &str,
    args: &Value,
    mode: CoordinateMode,
) -> CuCallResult {
    let a = as_record(args);
    // `toolCalls.ts:3505-3523` — normalize the allowlist before any gate runs:
    // strip user-denied and policy-denied grants, and backfill a legacy
    // `tier: None` grant from the category tables. `.some()`-guarded, so a
    // session with modern grants is passed through untouched (`:3503-3506`).
    let normalized = normalize_grants(&overrides.allowed_apps, &overrides.user_denied_bundle_ids);
    let patched = normalized.map(|allowed_apps| CuDispatchOverrides {
        allowed_apps,
        ..overrides.clone()
    });
    let overrides = patched.as_ref().unwrap_or(overrides);
    match name {
        "screenshot" => handle_screenshot(executor, overrides),
        "zoom" => handle_zoom(executor, overrides, &a),
        "left_click" => {
            handle_click_variant(executor, overrides, &a, mode, MouseButton::Left, 1, name)
        }
        "double_click" => {
            handle_click_variant(executor, overrides, &a, mode, MouseButton::Left, 2, name)
        }
        "triple_click" => {
            handle_click_variant(executor, overrides, &a, mode, MouseButton::Left, 3, name)
        }
        "right_click" => {
            handle_click_variant(executor, overrides, &a, mode, MouseButton::Right, 1, name)
        }
        "middle_click" => {
            handle_click_variant(executor, overrides, &a, mode, MouseButton::Middle, 1, name)
        }
        "type" => handle_type(executor, overrides, &a),
        "key" => handle_key(executor, overrides, &a),
        "scroll" => handle_scroll(executor, overrides, &a, mode),
        "left_click_drag" => handle_drag(executor, overrides, &a, mode),
        "mouse_move" => handle_move(executor, overrides, &a, mode),
        "wait" => handle_wait(&a),
        "cursor_position" => handle_cursor_position(executor, overrides),
        "hold_key" => handle_hold_key(executor, overrides, &a),
        "left_mouse_down" => handle_left_mouse_down(executor, overrides),
        "left_mouse_up" => handle_left_mouse_up(executor, overrides),
        "open_application" => handle_open_application(executor, overrides, &a),
        "switch_display" => handle_switch_display(&a),
        "list_granted_applications" => handle_list_granted_applications(overrides),
        "read_clipboard" => handle_read_clipboard(executor, overrides),
        "write_clipboard" => handle_write_clipboard(executor, overrides, &a),
        "computer_batch" => handle_computer_batch(executor, overrides, &a, mode),
        "request_access" => handle_request_access(executor, overrides, &a),
        "request_teach_access" => CuCallResult::error(
            "Teach mode is not available in this session.",
            "feature_unavailable",
        ),
        "teach_step" | "teach_batch" => CuCallResult::error(
            "Teach mode is not active. Call request_teach_access first.",
            "teach_mode_not_active",
        ),
        _ => CuCallResult::error(format!("Unknown tool \"{name}\"."), "bad_args"),
    }
}

// ---------------------------------------------------------------------------
// Arg helpers (`toolCalls.ts:151-200`)
// ---------------------------------------------------------------------------

fn as_record(args: &Value) -> Map<String, Value> {
    args.as_object().cloned().unwrap_or_default()
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn require_number(a: &Map<String, Value>, key: &str) -> Result<f64, String> {
    match a.get(key).and_then(Value::as_f64) {
        Some(value) if value.is_finite() => Ok(value),
        _ => Err(format!("\"{key}\" must be a finite number.")),
    }
}

fn require_string(a: &Map<String, Value>, key: &str) -> Result<String, String> {
    match a.get(key).and_then(Value::as_str) {
        Some(value) => Ok(value.to_owned()),
        None => Err(format!("\"{key}\" must be a string.")),
    }
}

fn extract_coordinate(a: &Map<String, Value>, param: &str) -> Result<(f64, f64), String> {
    let Some(value) = a.get(param) else {
        return Err(format!("{param} is required"));
    };
    let Some(pair) = value.as_array().filter(|pair| pair.len() == 2) else {
        return Err(format!("{param} must be an array of length 2"));
    };
    match (pair[0].as_f64(), pair[1].as_f64()) {
        (Some(x), Some(y)) if x >= 0.0 && y >= 0.0 => Ok((x, y)),
        _ => Err(format!("{param} must be a tuple of non-negative numbers")),
    }
}

fn parse_key_chord(text: &str) -> Vec<String> {
    text.split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `toolCalls.ts:220-264` `scaleCoord`. Pixels mode uses the geometry stashed
/// at capture time when the model has seen a screenshot; the cold-start arm
/// divides by the live display scale factor instead.
fn scale_coord(
    raw_x: f64,
    raw_y: f64,
    mode: CoordinateMode,
    display: DisplayGeometry,
    last_screenshot: Option<&ScreenshotResult>,
) -> (f64, f64) {
    match mode {
        CoordinateMode::Normalized0100 => (
            round_half_up(raw_x / 100.0 * display.width) + display.origin_x,
            round_half_up(raw_y / 100.0 * display.height) + display.origin_y,
        ),
        CoordinateMode::Pixels => match last_screenshot {
            Some(shot) => (
                round_half_up(raw_x * (shot.display_width / shot.width)) + shot.origin_x,
                round_half_up(raw_y * (shot.display_height / shot.height)) + shot.origin_y,
            ),
            None => (
                round_half_up(raw_x / display.scale_factor) + display.origin_x,
                round_half_up(raw_y / display.scale_factor) + display.origin_y,
            ),
        },
    }
}

/// Validate a model-supplied point against the coordinate space it names,
/// then against the selected display after scaling. Negative points were
/// already rejected by [`extract_coordinate`]; this also stops finite-but-huge
/// values that would overflow the scale and points that miss the monitor.
fn scale_coord_checked(
    raw_x: f64,
    raw_y: f64,
    mode: CoordinateMode,
    display: DisplayGeometry,
    last_screenshot: Option<&ScreenshotResult>,
) -> Result<(f64, f64), String> {
    if !(display.width.is_finite()
        && display.height.is_finite()
        && display.width > 0.0
        && display.height > 0.0
        && display.scale_factor.is_finite()
        && display.scale_factor > 0.0
        && display.origin_x.is_finite()
        && display.origin_y.is_finite())
    {
        return Err("Display geometry is invalid; take a fresh screenshot.".to_owned());
    }

    match mode {
        CoordinateMode::Normalized0100 => {
            if raw_x > 100.0 || raw_y > 100.0 {
                return Err("Normalized coordinates must be between 0 and 100.".to_owned());
            }
        }
        CoordinateMode::Pixels => match last_screenshot {
            Some(shot)
                if shot.width.is_finite()
                    && shot.height.is_finite()
                    && shot.width > 0.0
                    && shot.height > 0.0
                    && shot.display_width.is_finite()
                    && shot.display_height.is_finite()
                    && shot.display_width > 0.0
                    && shot.display_height > 0.0 =>
            {
                if raw_x > shot.width || raw_y > shot.height {
                    return Err(format!(
                        "Coordinate exceeds screenshot bounds ({}×{}).",
                        js_number(shot.width),
                        js_number(shot.height)
                    ));
                }
            }
            Some(_) => {
                return Err(
                    "The last screenshot has invalid bounds; take a fresh screenshot.".to_owned(),
                );
            }
            None => {
                let max_x = display.width * display.scale_factor;
                let max_y = display.height * display.scale_factor;
                if raw_x > max_x || raw_y > max_y {
                    return Err(format!(
                        "Coordinate exceeds display bounds ({}×{}).",
                        js_number(max_x),
                        js_number(max_y)
                    ));
                }
            }
        },
    }

    let (x, y) = scale_coord(raw_x, raw_y, mode, display, last_screenshot);
    if !x.is_finite() || !y.is_finite() {
        return Err("Coordinate scaling produced a non-finite point.".to_owned());
    }
    let left = display.origin_x;
    let top = display.origin_y;
    let right = left + display.width;
    let bottom = top + display.height;
    if x < left || x > right || y < top || y > bottom {
        return Err(format!(
            "Coordinate lies outside the selected display ({}×{} at {}, {}).",
            js_number(display.width),
            js_number(display.height),
            js_number(left),
            js_number(top)
        ));
    }
    Ok((x, y))
}

fn display_geometry(executor: &Arc<ComputerExecutor>) -> Result<DisplayGeometry, String> {
    executor.get_display_size(None)
}

fn executor_failed(name: &str, err: String) -> CuCallResult {
    CuCallResult::error(format!("Tool \"{name}\" failed: {err}"), "executor_threw")
}

fn ok_json(value: Value) -> CuCallResult {
    CuCallResult {
        is_error: false,
        content: vec![CuContentBlock::Text {
            text: crate::json::stringify_js(&value),
        }],
        error_kind: None,
        screenshot: None,
    }
}

fn image_result(data: String) -> CuCallResult {
    CuCallResult {
        is_error: false,
        content: vec![CuContentBlock::Image {
            mime_type: "image/jpeg".to_owned(),
            data,
        }],
        error_kind: None,
        screenshot: None,
    }
}

/// `handleScreenshot`'s success shape: the image plus the piggybacked blob the
/// binder stashes (`toolCalls.ts:2219-2231`).
fn screenshot_result(shot: ScreenshotResult) -> CuCallResult {
    CuCallResult {
        is_error: false,
        content: vec![CuContentBlock::Image {
            mime_type: "image/jpeg".to_owned(),
            data: shot.base64.clone(),
        }],
        error_kind: None,
        screenshot: Some(shot),
    }
}

// ---------------------------------------------------------------------------
// System key blocklist (`keyBlocklist.ts`)
// ---------------------------------------------------------------------------

/// `CANONICAL_MODIFIER` (`keyBlocklist.ts:22-46`) — every alias the executor
/// accepts collapses to one canonical name, so `command+q` / `meta+q` cannot
/// bypass the gate.
fn canonical_modifier(part: &str) -> Option<&'static str> {
    match part {
        "meta" | "super" | "command" | "cmd" | "windows" | "win" => Some("meta"),
        "ctrl" | "control" | "lctrl" | "lcontrol" | "rctrl" | "rcontrol" => Some("ctrl"),
        "shift" | "lshift" | "rshift" => Some("shift"),
        "alt" | "option" => Some("alt"),
        _ => None,
    }
}

/// `MODIFIER_ORDER` (`keyBlocklist.ts:49`) — ctrl < alt < shift < meta.
fn modifier_rank(modifier: &str) -> usize {
    match modifier {
        "ctrl" => 0,
        "alt" => 1,
        "shift" => 2,
        "meta" => 3,
        _ => 4,
    }
}

/// `BLOCKED_WIN32` (`keyBlocklist.ts:65-71`) plus Windows shell escapes that
/// can launch privileged UI or lock the session. This crate is Windows-only
/// (`rust/main.rs` rejects every other target), so the darwin table has no
/// reachable behaviour.
const BLOCKED_WIN32: [&str; 9] = [
    "ctrl+alt+delete",
    "ctrl+shift+esc",
    "alt+f4",
    "alt+tab",
    "alt+space",
    "ctrl+esc",
    "meta+l",
    "meta+d",
    "meta+r",
];

/// `isSystemKeyCombo` (`keyBlocklist.ts:124-146`) for the Windows table.
///
/// Checks `mods + each non-modifier key` individually so `ctrl+alt+delete+a`
/// still matches the prefix; a modifiers-only chord is checked as-is (no
/// entry is modifier-only, so it passes).
fn is_system_key_combo(seq: &str) -> bool {
    let mut mods: Vec<&'static str> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    for part in seq
        .to_lowercase()
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        match canonical_modifier(part) {
            Some(modifier) => mods.push(modifier),
            None => keys.push(part.to_owned()),
        }
    }
    mods.sort_by_key(|modifier| modifier_rank(modifier));
    mods.dedup();
    if keys.is_empty() {
        return BLOCKED_WIN32.contains(&mods.join("+").as_str());
    }
    let prefix = if mods.is_empty() {
        String::new()
    } else {
        format!("{}+", mods.join("+"))
    };
    keys.iter()
        .any(|key| BLOCKED_WIN32.contains(&format!("{prefix}{key}").as_str()))
}

fn system_key_grant_error(sequence: &str) -> CuCallResult {
    CuCallResult::error(
        format!(
            "\"{sequence}\" is a system-level shortcut. Request the `systemKeyCombos` grant via request_access to use it."
        ),
        "grant_flag_required",
    )
}

// ---------------------------------------------------------------------------
// Screenshot / zoom
// ---------------------------------------------------------------------------

fn handle_screenshot(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
) -> CuCallResult {
    // `toolCalls.ts:2052-2058` — empty allowlist → tool error, no screenshot.
    if overrides.allowed_apps.is_empty() {
        return CuCallResult::error(
            "No applications are granted for this session. Call request_access first.",
            "allowlist_empty",
        );
    }
    let allowed = overrides.allowed_bundle_ids();
    match take_screenshot_with_retry(executor, &allowed, overrides.selected_display_id) {
        Ok(shot) => screenshot_result(shot),
        Err(err) => executor_failed("screenshot", err),
    }
}

/// `toolCalls.ts:656-672` — capture, retry once on an implausibly small buffer.
fn take_screenshot_with_retry(
    executor: &Arc<ComputerExecutor>,
    allowed_bundle_ids: &[String],
    display_id: Option<i64>,
) -> Result<ScreenshotResult, String> {
    let mut shot = executor.screenshot(allowed_bundle_ids, display_id)?;
    if decoded_byte_length(&shot.base64) < MIN_SCREENSHOT_BYTES {
        shot = executor.screenshot(allowed_bundle_ids, display_id)?;
    }
    if shot.base64.is_empty()
        || !shot.width.is_finite()
        || !shot.height.is_finite()
        || shot.width <= 0.0
        || shot.height <= 0.0
        || !shot.display_width.is_finite()
        || !shot.display_height.is_finite()
        || shot.display_width <= 0.0
        || shot.display_height <= 0.0
    {
        return Err("Screenshot capture returned an empty or invalid image.".to_owned());
    }
    Ok(shot)
}

fn decoded_byte_length(base64: &str) -> usize {
    let padding = if base64.ends_with("==") {
        2
    } else if base64.ends_with('=') {
        1
    } else {
        0
    };
    (base64.len() * 3 / 4).saturating_sub(padding)
}

/// `toolCalls.ts:2243-2307` — the region is in image pixels of
/// `lastScreenshot`, mapped to logical points with the capture-time ratio.
fn handle_zoom(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
) -> CuCallResult {
    let Some(region) = a
        .get("region")
        .and_then(Value::as_array)
        .filter(|r| r.len() == 4)
    else {
        return CuCallResult::error(
            "region must be an array of length 4: [x0, y0, x1, y1]",
            "bad_args",
        );
    };
    let values: Option<Vec<f64>> = region
        .iter()
        .map(Value::as_f64)
        .map(|value| value.filter(|v| *v >= 0.0))
        .collect();
    let Some(values) = values else {
        return CuCallResult::error("region values must be non-negative numbers", "bad_args");
    };
    let (x0, y0, x1, y1) = (values[0], values[1], values[2], values[3]);
    if x1 <= x0 {
        return CuCallResult::error("region x1 must be greater than x0", "bad_args");
    }
    if y1 <= y0 {
        return CuCallResult::error("region y1 must be greater than y0", "bad_args");
    }
    let Some(last) = overrides.last_screenshot.as_ref() else {
        return CuCallResult::error(
            "take a screenshot before zooming (region coords are relative to it)",
            "state_conflict",
        );
    };
    if !(last.width.is_finite()
        && last.height.is_finite()
        && last.width > 0.0
        && last.height > 0.0
        && last.display_width.is_finite()
        && last.display_height.is_finite()
        && last.display_width > 0.0
        && last.display_height > 0.0)
    {
        return CuCallResult::error(
            "the last screenshot has invalid bounds; take a fresh screenshot",
            "state_conflict",
        );
    }
    if x1 > last.width || y1 > last.height {
        return CuCallResult::error(
            format!(
                "region exceeds screenshot bounds ({}×{})",
                js_number(last.width),
                js_number(last.height)
            ),
            "bad_args",
        );
    }
    let ratio_x = last.display_width / last.width;
    let ratio_y = last.display_height / last.height;
    let region = Region {
        x: x0 * ratio_x,
        y: y0 * ratio_y,
        w: (x1 - x0) * ratio_x,
        h: (y1 - y0) * ratio_y,
    };
    let allowed = overrides.allowed_bundle_ids();
    match executor.zoom(&region, &allowed, last.display_id) {
        Ok(zoomed) => image_result(zoomed.base64),
        Err(err) => executor_failed("zoom", err),
    }
}

// ---------------------------------------------------------------------------
// Pointer actions
// ---------------------------------------------------------------------------

fn release_held_mouse(executor: &Arc<ComputerExecutor>) -> Result<(), String> {
    if !mouse_button_held() {
        return Ok(());
    }
    executor.mouse_up()?;
    set_mouse_button_held(false);
    Ok(())
}

fn handle_click_variant(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
    mode: CoordinateMode,
    button: MouseButton,
    count: u32,
    name: &str,
) -> CuCallResult {
    if let Err(err) = release_held_mouse(executor) {
        return executor_failed(name, err);
    }
    let (raw_x, raw_y) = match extract_coordinate(a, "coordinate") {
        Ok(coord) => coord,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    let mut modifiers: Option<Vec<String>> = None;
    if let Some(value) = a.get("text") {
        let Some(text) = value.as_str() else {
            return CuCallResult::error("text must be a string", "bad_args");
        };
        // `toolCalls.ts:2346-2356` — a chord that would fire a system shortcut
        // needs the `systemKeyCombos` grant before the click.
        if is_system_key_combo(text) && !overrides.grant_flags.system_key_combos {
            return CuCallResult::error(
                format!(
                    "The modifier chord \"{text}\" would fire a system shortcut. Request the systemKeyCombos grant flag via request_access, or use only modifier keys (shift, ctrl, alt, cmd) in the text parameter."
                ),
                "grant_flag_required",
            );
        }
        modifiers = Some(parse_key_chord(text));
    }
    // `toolCalls.ts:2363-2373` — a non-left button or any modifier chord
    // escalates the click to "mouse_full" (context-menu Paste, chord keys);
    // a plain left click of any count is "mouse".
    let action_kind =
        if matches!(button, MouseButton::Left) && modifiers.as_ref().is_none_or(|m| m.is_empty()) {
            CuActionKind::Mouse
        } else {
            CuActionKind::MouseFull
        };
    if let Some(blocked) = tier_gate(executor, overrides, name, action_kind) {
        return blocked;
    }
    let display = match display_geometry(executor) {
        Ok(display) => display,
        Err(err) => return executor_failed(name, err),
    };
    let (x, y) = match scale_coord_checked(
        raw_x,
        raw_y,
        mode,
        display,
        overrides.last_screenshot.as_deref(),
    ) {
        Ok(point) => point,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    match executor.click(x, y, button, count, modifiers.as_deref()) {
        Ok(()) => CuCallResult::text("Clicked."),
        Err(err) => executor_failed(name, err),
    }
}

fn handle_scroll(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
    mode: CoordinateMode,
) -> CuCallResult {
    let (raw_x, raw_y) = match extract_coordinate(a, "coordinate") {
        Ok(coord) => coord,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    let Some(direction) = a
        .get("scroll_direction")
        .and_then(Value::as_str)
        .filter(|d| matches!(*d, "up" | "down" | "left" | "right"))
    else {
        return CuCallResult::error(
            "scroll_direction must be 'up', 'down', 'left', or 'right'",
            "bad_args",
        );
    };
    let Some(amount) = a
        .get("scroll_amount")
        .and_then(Value::as_f64)
        .filter(|amount| amount.is_finite() && amount.fract() == 0.0 && *amount >= 0.0)
    else {
        return CuCallResult::error("scroll_amount must be a non-negative int", "bad_args");
    };
    if amount > 100.0 {
        return CuCallResult::error("scroll_amount exceeds maximum of 100", "bad_args");
    }
    let dx = match direction {
        "left" => -amount,
        "right" => amount,
        _ => 0.0,
    };
    let dy = match direction {
        "up" => -amount,
        "down" => amount,
        _ => 0.0,
    };
    // `toolCalls.ts:2585-2586` — scrolling is a plain mouse action.
    if let Some(blocked) = tier_gate(executor, overrides, "scroll", CuActionKind::Mouse) {
        return blocked;
    }
    let display = match display_geometry(executor) {
        Ok(display) => display,
        Err(err) => return executor_failed("scroll", err),
    };
    let (x, y) = match scale_coord_checked(
        raw_x,
        raw_y,
        mode,
        display,
        overrides.last_screenshot.as_deref(),
    ) {
        Ok(point) => point,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    match executor.scroll(x, y, dx, dy) {
        Ok(()) => CuCallResult::text("Scrolled."),
        Err(err) => executor_failed("scroll", err),
    }
}

fn handle_drag(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
    mode: CoordinateMode,
) -> CuCallResult {
    if let Err(err) = release_held_mouse(executor) {
        return executor_failed("left_click_drag", err);
    }
    let (raw_to_x, raw_to_y) = match extract_coordinate(a, "coordinate") {
        Ok(coord) => coord,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    let raw_from = if a.get("start_coordinate").is_some() {
        match extract_coordinate(a, "start_coordinate") {
            Ok(coord) => Some(coord),
            Err(err) => return CuCallResult::error(err, "bad_args"),
        }
    } else {
        None
    };
    // `toolCalls.ts:2655-2656` — the drag is "mouse" (the `to` endpoint is the
    // separate "mouse_full" hit-test, `:2700-2708`).
    if let Some(blocked) = tier_gate(executor, overrides, "left_click_drag", CuActionKind::Mouse) {
        return blocked;
    }
    let display = match display_geometry(executor) {
        Ok(display) => display,
        Err(err) => return executor_failed("left_click_drag", err),
    };
    let last = overrides.last_screenshot.as_deref();
    let from = match raw_from {
        Some((x, y)) => match scale_coord_checked(x, y, mode, display, last) {
            Ok(point) => Some(point),
            Err(err) => return CuCallResult::error(err, "bad_args"),
        },
        None => None,
    };
    let to = match scale_coord_checked(raw_to_x, raw_to_y, mode, display, last) {
        Ok(point) => point,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    match executor.drag(from, to) {
        Ok(()) => CuCallResult::text("Dragged."),
        Err(err) => executor_failed("left_click_drag", err),
    }
}

fn handle_move(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
    mode: CoordinateMode,
) -> CuCallResult {
    let (raw_x, raw_y) = match extract_coordinate(a, "coordinate") {
        Ok(coord) => coord,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    // `toolCalls.ts:2726-2736` — with the button held, a move is a drag ("mouse");
    // otherwise it is pure positioning and passes at any tier.
    let action_kind = if mouse_button_held() {
        CuActionKind::Mouse
    } else {
        CuActionKind::MousePosition
    };
    if let Some(blocked) = tier_gate(executor, overrides, "mouse_move", action_kind) {
        return blocked;
    }
    let display = match display_geometry(executor) {
        Ok(display) => display,
        Err(err) => return executor_failed("mouse_move", err),
    };
    let (x, y) = match scale_coord_checked(
        raw_x,
        raw_y,
        mode,
        display,
        overrides.last_screenshot.as_deref(),
    ) {
        Ok(point) => point,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    match executor.move_mouse(x, y) {
        Ok(()) => CuCallResult::text("Moved."),
        Err(err) => executor_failed("mouse_move", err),
    }
}

fn handle_left_mouse_down(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
) -> CuCallResult {
    if mouse_button_held() {
        return CuCallResult::error(
            "mouse button already held, call left_mouse_up first",
            "state_conflict",
        );
    }
    // `toolCalls.ts:3130-3134` — picking up the button is a plain mouse action.
    if let Some(blocked) = tier_gate(executor, overrides, "left_mouse_down", CuActionKind::Mouse) {
        return blocked;
    }
    match executor.mouse_down() {
        Ok(()) => {
            set_mouse_button_held(true);
            CuCallResult::text("Mouse button pressed.")
        }
        Err(err) => executor_failed("left_mouse_down", err),
    }
}

fn handle_left_mouse_up(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
) -> CuCallResult {
    // `toolCalls.ts:3183-3187` — a release ends a drag, so it is "mouse" only.
    if let Some(blocked) = tier_gate(executor, overrides, "left_mouse_up", CuActionKind::Mouse) {
        return blocked;
    }
    match executor.mouse_up() {
        Ok(()) => {
            set_mouse_button_held(false);
            CuCallResult::text("Mouse button released.")
        }
        Err(err) => executor_failed("left_mouse_up", err),
    }
}

// ---------------------------------------------------------------------------
// Keyboard actions
// ---------------------------------------------------------------------------

fn handle_type(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
) -> CuCallResult {
    let text = match require_string(a, "text") {
        Ok(text) => text,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    if text.chars().count() > MAX_TYPE_CHARS {
        return CuCallResult::error(
            format!("text exceeds maximum of {MAX_TYPE_CHARS} characters"),
            "bad_args",
        );
    }
    // `toolCalls.ts:2450-2456` — typing requires tier "full" on the target app.
    if let Some(blocked) = tier_gate(executor, overrides, "type", CuActionKind::Keyboard) {
        return blocked;
    }
    let units = type_units(&text);
    for unit in &units {
        executor.sleep_ms(INTER_GRAPHEME_SLEEP_MS);
        let result = match unit.as_str() {
            "\n" | "\r" | "\r\n" => executor.key("return", None),
            "\t" => executor.key("tab", None),
            _ => executor.type_text(unit, false),
        };
        if let Err(err) = result {
            return executor_failed("type", err);
        }
    }
    CuCallResult::text(format!("Typed {} grapheme(s).", units.len()))
}

/// `toolCalls.ts:686-706` iterates grapheme clusters via `Intl.Segmenter`. This
/// build has no segmenter, so code points are the unit (CRLF kept together).
fn type_units(text: &str) -> Vec<String> {
    let mut units = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' && chars.peek() == Some(&'\n') {
            chars.next();
            units.push("\r\n".to_owned());
        } else {
            units.push(ch.to_string());
        }
    }
    units
}

fn handle_key(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
) -> CuCallResult {
    let sequence = match require_string(a, "text") {
        Ok(sequence) => sequence,
        Err(_) => return CuCallResult::error("text is required", "bad_args"),
    };
    let repeat = match a.get("repeat") {
        None => None,
        Some(value) => {
            let Some(repeat) = value
                .as_f64()
                .filter(|v| v.is_finite() && v.fract() == 0.0 && *v >= 1.0)
            else {
                return CuCallResult::error("repeat must be a positive integer", "bad_args");
            };
            if repeat > 100.0 {
                return CuCallResult::error("repeat exceeds maximum of 100", "bad_args");
            }
            Some(repeat as u32)
        }
    };
    // `toolCalls.ts:2530-2541` — blocklist check BEFORE the gates.
    if is_system_key_combo(&sequence) && !overrides.grant_flags.system_key_combos {
        return system_key_grant_error(&sequence);
    }
    // `toolCalls.ts:2543-2547` — key presses require tier "full".
    if let Some(blocked) = tier_gate(executor, overrides, "key", CuActionKind::Keyboard) {
        return blocked;
    }
    match executor.key(&sequence, repeat) {
        Ok(()) => CuCallResult::text("Key pressed."),
        Err(err) => executor_failed("key", err),
    }
}

fn handle_hold_key(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
) -> CuCallResult {
    let text = match require_string(a, "text") {
        Ok(text) => text,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    let duration = match a.get("duration").and_then(Value::as_f64) {
        Some(duration) if duration.is_finite() => duration,
        _ => return CuCallResult::error("duration must be a number", "bad_args"),
    };
    if duration < 0.0 {
        return CuCallResult::error("duration must be non-negative", "bad_args");
    }
    if duration > 100.0 {
        return CuCallResult::error("duration is too long. Duration is in seconds.", "bad_args");
    }
    // `toolCalls.ts:3089-3099` — holding a blocked combo is as dangerous as
    // tapping it.
    if is_system_key_combo(&text) && !overrides.grant_flags.system_key_combos {
        return system_key_grant_error(&text);
    }
    let key_names = parse_key_chord(&text);
    // `toolCalls.ts:3101-3106` — holding a key on a click-tier app is the same
    // keyboard escalation as typing.
    if let Some(blocked) = tier_gate(executor, overrides, "hold_key", CuActionKind::Keyboard) {
        return blocked;
    }
    match executor.hold_key(&key_names, duration * 1000.0) {
        Ok(()) => CuCallResult::text("Key held."),
        Err(err) => executor_failed("hold_key", err),
    }
}

// ---------------------------------------------------------------------------
// Read-only and application tools
// ---------------------------------------------------------------------------

fn handle_wait(a: &Map<String, Value>) -> CuCallResult {
    let duration = match a.get("duration").and_then(Value::as_f64) {
        Some(duration) if duration.is_finite() => duration,
        _ => return CuCallResult::error("duration must be a number", "bad_args"),
    };
    if duration < 0.0 {
        return CuCallResult::error("duration must be non-negative", "bad_args");
    }
    if duration > 100.0 {
        return CuCallResult::error("duration is too long. Duration is in seconds.", "bad_args");
    }
    std::thread::sleep(Duration::from_secs_f64(duration));
    CuCallResult::text(format!("Waited {}s.", js_number(duration)))
}

fn handle_cursor_position(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
) -> CuCallResult {
    let (x, y) = match executor.get_cursor_position() {
        Ok(position) => position,
        Err(err) => return executor_failed("cursor_position", err),
    };
    // `toolCalls.ts:3021-3058` — inverse of `scaleCoord` when the model has a
    // screenshot; a cursor outside the captured display keeps logical points.
    if let Some(shot) = overrides.last_screenshot.as_ref() {
        if !(shot.width.is_finite()
            && shot.height.is_finite()
            && shot.width > 0.0
            && shot.height > 0.0
            && shot.display_width.is_finite()
            && shot.display_height.is_finite()
            && shot.display_width > 0.0
            && shot.display_height > 0.0)
        {
            return CuCallResult::error(
                "the last screenshot has invalid bounds; take a fresh screenshot",
                "state_conflict",
            );
        }
        let local_x = x - shot.origin_x;
        let local_y = y - shot.origin_y;
        if local_x < 0.0
            || local_x > shot.display_width
            || local_y < 0.0
            || local_y > shot.display_height
        {
            return ok_json(json!({
                "x": x,
                "y": y,
                "coordinateSpace": "logical_points",
                "note": "cursor is on a different monitor than your last screenshot; take a fresh screenshot",
            }));
        }
        return ok_json(json!({
            "x": round_half_up(local_x * (shot.width / shot.display_width)),
            "y": round_half_up(local_y * (shot.height / shot.display_height)),
            "coordinateSpace": "image_pixels",
        }));
    }
    ok_json(json!({
        "x": x,
        "y": y,
        "coordinateSpace": "logical_points",
        "note": "take a screenshot first for image-pixel coordinates",
    }))
}

fn handle_open_application(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
) -> CuCallResult {
    let app = match require_string(a, "app") {
        Ok(app) => app,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    // `toolCalls.ts:2778-2800` — resolve against the session allowlist only.
    let target_bundle_id = if looks_like_bundle_id(&app) && overrides.is_allowed(&app) {
        Some(app.clone())
    } else {
        overrides
            .allowed_apps
            .iter()
            .find(|grant| grant.display_name.to_lowercase() == app.to_lowercase())
            .map(|grant| grant.bundle_id.clone())
    };
    let Some(target) = target_bundle_id.filter(|id| overrides.is_allowed(id)) else {
        return CuCallResult::error(
            format!("\"{app}\" is not granted for this session. Call request_access first."),
            "app_not_granted",
        );
    };
    match executor.open_app(&target) {
        Ok(()) => CuCallResult::text(format!("Opened \"{app}\".")),
        Err(err) => executor_failed("open_application", err),
    }
}

fn handle_list_granted_applications(overrides: &CuDispatchOverrides) -> CuCallResult {
    let allowed_apps: Vec<Value> = overrides
        .allowed_apps
        .iter()
        .map(|grant| {
            let mut value = json!({
                "bundleId": grant.bundle_id,
                "displayName": grant.display_name,
                "grantedAt": grant.granted_at,
            });
            if let Some(tier) = grant.tier {
                value["tier"] = json!(tier.as_str());
            }
            value
        })
        .collect();
    ok_json(json!({
        "allowedApps": allowed_apps,
        "grantFlags": {
            "clipboardRead": overrides.grant_flags.clipboard_read,
            "clipboardWrite": overrides.grant_flags.clipboard_write,
            "systemKeyCombos": overrides.grant_flags.system_key_combos,
        },
    }))
}

/// `toolCalls.ts:785-787` — reverse-DNS-ish, no spaces.
fn looks_like_bundle_id(value: &str) -> bool {
    if value.is_empty() || value.contains(' ') {
        return false;
    }
    let bytes = value.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return false;
    }
    bytes
        .windows(2)
        .any(|pair| pair[0] == b'.' && pair[1].is_ascii_alphanumeric())
}

/// `handleRequestAccess` (`toolCalls.ts:849-1040`). The permission-handler seam:
/// with no handler the legacy `feature_unavailable` error fires (`:855-860`);
/// with one, the requested apps are resolved against the installed list, the
/// already-granted ones skip the dialog (idempotent re-grant, `:1177-1216`), and
/// the handler's response is merged into the session allowlist by the wrapper's
/// `wrapPermission` closure. The tier/sentinel/policy-deny/user-deny/hide-preview
/// surfaces are unported edges (residual); grants carry `tier: None`.
fn handle_request_access(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
) -> CuCallResult {
    // `:855-860` — no handler → fail closed with the legacy error.
    let Some(handler) = overrides.on_permission_request.as_ref() else {
        return CuCallResult::error(
            "This session was not wired with a permission handler. Computer control is not available here.",
            "feature_unavailable",
        );
    };
    // `:873-874`
    let reason = match require_string(a, "reason") {
        Ok(reason) => reason,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    // `:920-924`
    let Some(raw_apps) = a
        .get("apps")
        .and_then(Value::as_array)
        .filter(|arr| arr.iter().all(Value::is_string))
    else {
        return CuCallResult::error("\"apps\" must be an array of strings.", "bad_args");
    };
    let apps: Vec<String> = raw_apps
        .iter()
        .map(|v| v.as_str().unwrap_or_default().to_owned())
        .collect();
    // `:926-935` — only boolean args become requested flags.
    let requested_flags = CuGrantFlags {
        clipboard_read: a
            .get("clipboardRead")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        clipboard_write: a
            .get("clipboardWrite")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        system_key_combos: a
            .get("systemKeyCombos")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    // `buildAccessRequest` `:1126` — a listInstalledApps throw is executor_threw
    // (`handleToolCall`'s fail-closed catch, `:3648-3656`).
    let installed = match executor.list_installed_apps() {
        Ok(installed) => installed,
        Err(err) => return executor_failed("request_access", err),
    };
    let already_granted: HashSet<String> = overrides
        .allowed_apps
        .iter()
        .map(|grant| grant.bundle_id.clone())
        .collect();
    let resolved = resolve_requested_apps(&apps, &installed, &already_granted);
    // `:1177-1216` — already-granted apps skip the dialog and reuse the existing
    // grant (preserving grantedAt + tier); the rest go to the handler.
    let mut skip_dialog_grants: Vec<GrantedApp> = Vec::new();
    let mut need_dialog: Vec<CuRequestedApp> = Vec::new();
    for app in resolved {
        if app.already_granted {
            if let Some(existing) = overrides
                .allowed_apps
                .iter()
                .find(|grant| Some(grant.bundle_id.as_str()) == app.bundle_id.as_deref())
            {
                skip_dialog_grants.push(existing.clone());
            }
        } else {
            need_dialog.push(app);
        }
    }
    // `:959-976` — the dialog fires only when there is something to ask.
    let mut dialog_granted: Vec<GrantedApp> = Vec::new();
    let mut dialog_denied: Vec<Value> = Vec::new();
    // `:1218-1228` — preview what will be hidden if the user approves exactly
    // the requested set plus what they already have. All tiers are visible, so
    // every resolved app goes into the exempt set.
    let mut exempt_for_preview = overrides.allowed_bundle_ids();
    exempt_for_preview.extend(need_dialog.iter().filter_map(|app| app.bundle_id.clone()));
    // `executor.ts:447-455` appends the surrogate host, so the preview matches
    // what `prepareForAction` will actually hide.
    let will_hide =
        match executor.preview_hide_set(&exempt_for_preview, overrides.selected_display_id) {
            Ok(will_hide) => will_hide,
            Err(err) => return executor_failed("request_access", err),
        };
    if !need_dialog.is_empty() || requested_flags != CuGrantFlags::DEFAULT {
        let req = CuPermissionRequest {
            request_id: next_request_id(),
            reason,
            apps: need_dialog.clone(),
            requested_flags,
            screenshot_filtering: executor.capabilities().screenshot_filtering.as_str(),
            will_hide: will_hide.clone(),
        };
        let response = handler(&req);
        for bundle_id in &response.granted {
            let display_name = need_dialog
                .iter()
                .find(|app| app.bundle_id.as_deref() == Some(bundle_id.as_str()))
                .map(|app| app.display_name.clone())
                .or_else(|| {
                    installed
                        .iter()
                        .find(|app| &app.bundle_id == bundle_id)
                        .map(|app| app.display_name.clone())
                })
                .unwrap_or_else(|| bundle_id.clone());
            // `:1213` — the grant's tier is `proposedTier`, which
            // `buildAccessRequest` fills with `getDefaultTierForApp` (`:837`).
            let tier = get_default_tier_for_app(Some(bundle_id.as_str()), &display_name);
            dialog_granted.push(GrantedApp {
                bundle_id: bundle_id.clone(),
                display_name,
                granted_at: crate::computer_use::now_ms(),
                tier: Some(tier),
            });
        }
        for denied in &response.denied {
            dialog_denied.push(json!({ "bundleId": denied.bundle_id, "reason": denied.reason }));
        }
    }
    // `:982-1039` — granted = skipDialogGrants + dialogGranted. policyDenied /
    // userDenied grants are stripped before the dialog (`normalize_grants`);
    // tierGuidance / windowLocations stay unported edges (residual).
    let granted: Vec<Value> = skip_dialog_grants
        .iter()
        .chain(dialog_granted.iter())
        .map(|grant| {
            let mut value = json!({
                "bundleId": grant.bundle_id,
                "displayName": grant.display_name,
                "grantedAt": grant.granted_at,
            });
            if let Some(tier) = grant.tier {
                value["tier"] = json!(tier.as_str());
            }
            value
        })
        .collect();
    ok_json(json!({
        "granted": granted,
        "denied": dialog_denied,
        "screenshotFiltering": executor.capabilities().screenshot_filtering.as_str(),
    }))
}

/// Legacy uses `randomUUID()` for `requestId`; this crate has no uuid dependency,
/// so a process-monotonic counter stands in (the id is opaque to the handler and
/// only correlates a request with its response).
fn next_request_id() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "cu-req-{}-{}",
        crate::computer_use::now_ms(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    )
}

/// `resolveRequestedApps` (`toolCalls.ts:791-843`): bundle-id lookup, then
/// case-insensitive display-name lookup, then the Windows fuzzy substring match
/// (strip `.exe`). The display-name map keeps JS `Map` semantics — last write
/// wins on collision, insertion order preserved for the fuzzy scan.
fn resolve_requested_apps(
    requested_names: &[String],
    installed: &[InstalledApp],
    already_granted: &HashSet<String>,
) -> Vec<CuRequestedApp> {
    let mut by_bundle_id: std::collections::HashMap<&str, &InstalledApp> =
        std::collections::HashMap::new();
    let mut by_lower_display_name: Vec<(String, &InstalledApp)> = Vec::new();
    for app in installed {
        by_bundle_id.insert(app.bundle_id.as_str(), app);
        let key = app.display_name.to_lowercase();
        if let Some(slot) = by_lower_display_name.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = app;
        } else {
            by_lower_display_name.push((key, app));
        }
    }
    requested_names
        .iter()
        .map(|requested| {
            let mut resolved: Option<&InstalledApp> = None;
            if looks_like_bundle_id(requested) {
                resolved = by_bundle_id.get(requested.as_str()).copied();
            }
            if resolved.is_none() {
                let lower = requested.to_lowercase();
                resolved = by_lower_display_name
                    .iter()
                    .find(|(k, _)| *k == lower)
                    .map(|(_, app)| *app);
            }
            if resolved.is_none() {
                let lower = requested.to_lowercase();
                let clean = lower.strip_suffix(".exe").unwrap_or(&lower).trim();
                for (name, app) in &by_lower_display_name {
                    if name.contains(clean) || clean.contains(name.as_str()) {
                        resolved = Some(app);
                        break;
                    }
                }
            }
            let bundle_id = resolved.map(|app| app.bundle_id.clone());
            CuRequestedApp {
                requested_name: requested.clone(),
                display_name: resolved
                    .map(|app| app.display_name.clone())
                    .unwrap_or_else(|| requested.clone()),
                already_granted: bundle_id
                    .as_ref()
                    .map(|id| already_granted.contains(id))
                    .unwrap_or(false),
                bundle_id,
            }
        })
        .collect()
}

fn handle_switch_display(a: &Map<String, Value>) -> CuCallResult {
    if let Err(err) = require_string(a, "display") {
        return CuCallResult::error(err, "bad_args");
    }
    CuCallResult::error(
        "Display switching is not available in this session.",
        "feature_unavailable",
    )
}

/// The frontmost app's allowlist tier with legacy's `?? "full"` backfill
/// (`toolCalls.ts:328`, `:2919-2924`). `None` = no frontmost app, or it is not
/// in the allowlist at all.
fn frontmost_tier(
    frontmost: Option<&FrontmostAppInfo>,
    overrides: &CuDispatchOverrides,
) -> Option<CuAppPermTier> {
    let frontmost = frontmost?;
    overrides
        .allowed_apps
        .iter()
        .find(|app| app.bundle_id == frontmost.bundle_id)
        .map(|app| app.tier.unwrap_or(CuAppPermTier::Full))
}

/// `syncClipboardStash` (`toolCalls.ts:369-410`) — stash+clear while a
/// tier-"click" app is frontmost; restore+clear the stash when it is not.
/// Best-effort in both directions, exactly legacy's try/catch arms. The state
/// lives on the session through the overrides seams, not module-level
/// (`toolCalls.ts:364-367`).
fn sync_clipboard_stash(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    frontmost_is_click_tier: bool,
) {
    let current = overrides.get_clipboard_stash.as_ref().and_then(|get| get());
    let set_stash = |value: Option<String>| {
        // Legacy `?.` — an absent callback is a legitimate no-op.
        if let Some(hook) = &overrides.on_clipboard_stash_changed {
            hook(value);
        }
    };
    if !frontmost_is_click_tier {
        // Restore + clear. Idempotent — nothing stashed, no-op (`:375-386`).
        let Some(current) = current else { return };
        // Clear only after a successful write — a transient pasteboard failure
        // must not irrecoverably drop the stash (`:380-384`).
        if executor.write_clipboard(&current).is_ok() {
            set_stash(None);
        }
        return;
    }
    // Stash the user's clipboard on FIRST entry to click-tier only
    // (`:388-398`). A failed read uses the empty sentinel so the next action
    // does not retry the stash; restore becomes a harmless write("").
    if current.is_none() {
        set_stash(Some(executor.read_clipboard().unwrap_or_default()));
    }
    // Re-clear on EVERY click-tier action, not just the first (`:399-409`) —
    // defeats the write_clipboard + left_click on a UI Paste button bypass.
    // A transient failure is a net, not a promise.
    let _ = executor.write_clipboard("");
}

fn handle_read_clipboard(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
) -> CuCallResult {
    // `toolCalls.ts:2902-2912`.
    if !overrides.grant_flags.clipboard_read {
        return CuCallResult::error(
            "Clipboard read is not granted. Request `clipboardRead` via request_access.",
            "grant_flag_required",
        );
    }
    // `toolCalls.ts:2914-2926` — read_clipboard doesn't route through
    // runInputActionGates; sync here so reading after clicking into a
    // click-tier app sees the cleared clipboard (what the app's Paste sees).
    // Runs on ALL platforms — the guard is not behind the macOS-only
    // frontmost gate.
    if overrides.sub_gates.clipboard_guard {
        let frontmost = match executor.get_frontmost_app() {
            Ok(frontmost) => frontmost,
            Err(err) => return executor_failed("read_clipboard", err),
        };
        let click_tier =
            frontmost_tier(frontmost.as_ref(), overrides) == Some(CuAppPermTier::Click);
        sync_clipboard_stash(executor, overrides, click_tier);
    }
    // The guard may have stashed+cleared — read the actual (possibly empty)
    // clipboard. The agent sees what the app would see (`:2928-2931`).
    match executor.read_clipboard() {
        Ok(text) => ok_json(json!({ "text": text })),
        Err(err) => executor_failed("read_clipboard", err),
    }
}

fn handle_write_clipboard(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
) -> CuCallResult {
    // `toolCalls.ts:2934-2947`.
    if !overrides.grant_flags.clipboard_write {
        return CuCallResult::error(
            "Clipboard write is not granted. Request `clipboardWrite` via request_access.",
            "grant_flag_required",
        );
    }
    let text = match require_string(a, "text") {
        Ok(text) => text,
        Err(err) => return CuCallResult::error(err, "bad_args"),
    };
    if overrides.sub_gates.clipboard_guard {
        let frontmost = match executor.get_frontmost_app() {
            Ok(frontmost) => frontmost,
            Err(err) => return executor_failed("write_clipboard", err),
        };
        let tier = frontmost_tier(frontmost.as_ref(), overrides);
        // `toolCalls.ts:2958-2973` — defense-in-depth for the clipboardGuard
        // bypass (write_clipboard + left_click on a click-tier app's UI Paste
        // button): reject with a clear signal instead of silently voiding the
        // write via the next action's re-clear.
        if let (Some(frontmost), Some(CuAppPermTier::Click)) = (frontmost.as_ref(), tier) {
            return CuCallResult::error(
                format!(
                    "\"{}\" is a tier-\"click\" app and currently frontmost. write_clipboard is blocked because the next action would clear the clipboard anyway — a UI Paste button in this app cannot be used to inject text. Bring a tier-\"full\" app forward before writing to the clipboard.{TIER_ANTI_SUBVERSION}",
                    frontmost.app_name
                ),
                "tier_insufficient",
            );
        }
        // `toolCalls.ts:2975-2978` — sync here so clicking away from a
        // click-tier app then writing restores the user's stash before the
        // agent's text lands.
        sync_clipboard_stash(executor, overrides, tier == Some(CuAppPermTier::Click));
    }
    match executor.write_clipboard(&text) {
        Ok(()) => CuCallResult::text("Clipboard written."),
        Err(err) => executor_failed("write_clipboard", err),
    }
}

// ---------------------------------------------------------------------------
// computer_batch (`toolCalls.ts:3274-3392`)
// ---------------------------------------------------------------------------

fn handle_computer_batch(
    executor: &Arc<ComputerExecutor>,
    overrides: &CuDispatchOverrides,
    a: &Map<String, Value>,
    mode: CoordinateMode,
) -> CuCallResult {
    let Some(actions) = a
        .get("actions")
        .and_then(Value::as_array)
        .filter(|actions| !actions.is_empty())
    else {
        return CuCallResult::error("actions must be a non-empty array", "bad_args");
    };
    if actions.len() > MAX_BATCH_ACTIONS {
        return CuCallResult::error(
            format!("actions exceeds maximum of {MAX_BATCH_ACTIONS}"),
            "bad_args",
        );
    }
    for (index, action) in actions.iter().enumerate() {
        let Some(object) = action.as_object() else {
            return CuCallResult::error(format!("actions[{index}] must be an object"), "bad_args");
        };
        let Some(name) = object.get("action").and_then(Value::as_str) else {
            return CuCallResult::error(
                format!("actions[{index}].action must be a string"),
                "bad_args",
            );
        };
        if !BATCHABLE_ACTIONS.contains(&name) {
            return CuCallResult::error(
                format!(
                    "actions[{index}].action=\"{name}\" is not allowed in a batch. Allowed: {}.",
                    BATCHABLE_ACTIONS.join(", ")
                ),
                "bad_args",
            );
        }
    }

    let mut completed: Vec<Value> = Vec::new();
    for (index, action) in actions.iter().enumerate() {
        if index > 0 {
            std::thread::sleep(Duration::from_millis(BATCH_INTER_STEP_MS));
        }
        let object = action.as_object().expect("validated action object");
        let name = object
            .get("action")
            .and_then(Value::as_str)
            .expect("validated action name");
        let inner = dispatch_with_mode(executor, overrides, name, action, mode);
        let result = json!({
            "action": name,
            "ok": !inner.is_error,
            "output": first_text_content(&inner),
        });
        completed.push(result.clone());
        if inner.is_error {
            let finished = completed[..completed.len() - 1].to_vec();
            return batch_json(
                json!({
                    "completed": finished,
                    "failed": result,
                    "remaining": actions.len() - completed.len(),
                }),
                inner.error_kind,
            );
        }
    }
    batch_json(json!({ "completed": completed }), None)
}

fn batch_json(value: Value, error_kind: Option<&'static str>) -> CuCallResult {
    CuCallResult {
        is_error: false,
        content: vec![CuContentBlock::Text {
            text: crate::json::stringify_js(&value),
        }],
        error_kind,
        screenshot: None,
    }
}

fn first_text_content(result: &CuCallResult) -> String {
    match result.content.first() {
        Some(CuContentBlock::Text { text }) => text.clone(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_use::executor::ExecutorEnv;
    use crate::computer_use::seams::{
        Clipboard, ComputerUseHost, InputSink, Recorder, ResolvePrepareCaptureResult,
        ScreenCapture, ScreenshotResult, Sleep,
    };
    use std::sync::atomic::AtomicUsize;

    fn bound_none() -> Option<i64> {
        None
    }

    fn display_json() -> Value {
        json!({
            "displayId": 0,
            "width": 1000.0,
            "height": 800.0,
            "scaleFactor": 1.0,
            "originX": 0.0,
            "originY": 0.0,
        })
    }

    struct Fixture {
        rec: Arc<Recorder>,
        executor: Arc<ComputerExecutor>,
        overrides: CuDispatchOverrides,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_capture(None)
        }

        fn with_capture(capture: Option<Arc<dyn ScreenCapture>>) -> Self {
            reset_mouse_button_held();
            let rec = Recorder::new();
            rec.script("display.getSize", display_json());
            rec.script("mouseLocation", json!({"x": 12.0, "y": 34.0}));
            let mut builder = ExecutorEnv::builder()
                .host(Arc::clone(&rec) as Arc<dyn ComputerUseHost>)
                .input(Arc::clone(&rec) as Arc<dyn InputSink>)
                .clipboard(Arc::clone(&rec) as Arc<dyn Clipboard>)
                .sleep(Arc::clone(&rec) as Arc<dyn Sleep>)
                .platform("win32")
                .bound_hwnd(bound_none)
                .mouse_animation(|| false);
            if let Some(capture) = capture {
                builder = builder.capture(capture);
            }
            let executor = Arc::new(ComputerExecutor::new(builder.build()).unwrap());
            // A session with one granted app and every flag on, so the
            // pre-existing handler tests keep exercising their subject rather
            // than the grant gates. The deny paths are their own tests below.
            // The tier is explicit `full`: a `tier: None` grant would be
            // backfilled to `read` (Safari is a browser, `deniedApps.ts:57`),
            // which would put the tier gate in front of every input action here.
            let overrides = CuDispatchOverrides {
                allowed_apps: vec![GrantedApp {
                    bundle_id: "com.apple.Safari".to_owned(),
                    display_name: "Safari".to_owned(),
                    granted_at: 0,
                    tier: Some(CuAppPermTier::Full),
                }],
                grant_flags: CuGrantFlags {
                    clipboard_read: true,
                    clipboard_write: true,
                    system_key_combos: true,
                },
                ..CuDispatchOverrides::default()
            };
            Self {
                rec,
                executor,
                overrides,
            }
        }

        fn call(&self, name: &str, args: Value) -> CuCallResult {
            self.call_with(&self.overrides, name, args)
        }

        fn call_with(
            &self,
            overrides: &CuDispatchOverrides,
            name: &str,
            args: Value,
        ) -> CuCallResult {
            dispatch_with_mode(
                &self.executor,
                overrides,
                name,
                &args,
                CoordinateMode::Pixels,
            )
        }

        fn trace(&self) -> Vec<String> {
            self.rec.trace()
        }
    }

    fn text_of(result: &CuCallResult) -> String {
        match result.content.first() {
            Some(CuContentBlock::Text { text }) => text.clone(),
            other => panic!("expected a text block, got {other:?}"),
        }
    }

    fn image_of(result: &CuCallResult) -> (&str, &str) {
        match result.content.first() {
            Some(CuContentBlock::Image { mime_type, data }) => (mime_type, data),
            other => panic!("expected an image block, got {other:?}"),
        }
    }

    fn jpeg_shot(base64: &str) -> Value {
        json!({
            "base64": base64,
            "width": 1000.0,
            "height": 800.0,
            "displayWidth": 1000.0,
            "displayHeight": 800.0,
            "displayId": 0,
        })
    }

    // ── screenshot / zoom ─────────────────────────────────────────────────

    #[test]
    fn screenshot_returns_the_captured_jpeg() {
        let f = Fixture::new();
        let data = "A".repeat(2048);
        f.rec.script("captureExcluding", jpeg_shot(&data));
        let result = f.call("screenshot", json!({}));
        assert!(!result.is_error);
        assert_eq!(result.error_kind, None);
        assert_eq!(result.content.len(), 1);
        assert_eq!(image_of(&result), ("image/jpeg", data.as_str()));
        let shot = result.screenshot.expect("the blob is piggybacked");
        assert_eq!(shot.base64, data);
        assert_eq!(shot.width, 1000.0);
        assert_eq!(
            f.trace(),
            vec![
                "display.getSize(undefined)",
                "captureExcluding([\"com.apple.Safari\"], 0.75, 1000, 800, undefined)",
            ]
        );
    }

    #[test]
    fn screenshot_requires_a_granted_app() {
        let f = Fixture::new();
        let overrides = CuDispatchOverrides::default();
        let result = f.call_with(&overrides, "screenshot", json!({}));
        assert!(result.is_error);
        assert_eq!(result.error_kind, Some("allowlist_empty"));
        assert_eq!(
            text_of(&result),
            "No applications are granted for this session. Call request_access first."
        );
        assert!(result.screenshot.is_none());
        assert!(f.trace().is_empty(), "no capture on an empty allowlist");
    }

    #[test]
    fn screenshot_retries_once_on_an_implausibly_small_buffer() {
        struct TwoShot {
            calls: AtomicUsize,
        }
        impl ScreenCapture for TwoShot {
            fn capture_excluding(
                &self,
                _allowed: &[String],
                _quality: f64,
                _width: f64,
                _height: f64,
                _display_id: Option<i64>,
            ) -> Result<ScreenshotResult, String> {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(ScreenshotResult {
                    base64: if call == 0 {
                        "A".repeat(8)
                    } else {
                        "B".repeat(2048)
                    },
                    width: 1000.0,
                    height: 800.0,
                    display_width: 1000.0,
                    display_height: 800.0,
                    origin_x: 0.0,
                    origin_y: 0.0,
                    display_id: Some(0),
                })
            }

            fn capture_region(
                &self,
                _allowed: &[String],
                _x: f64,
                _y: f64,
                _w: f64,
                _h: f64,
                _out_width: f64,
                _out_height: f64,
                _quality: f64,
                _display_id: Option<i64>,
            ) -> Result<ScreenshotResult, String> {
                unreachable!("screenshot never crops")
            }

            fn resolve_prepare_capture(
                &self,
                _allowed: &[String],
                _host: &str,
                _quality: f64,
                _width: f64,
                _height: f64,
                _display_id: Option<i64>,
                _auto_resolve: bool,
                _do_hide: Option<bool>,
            ) -> Result<ResolvePrepareCaptureResult, String> {
                unreachable!("screenshot does not use the resolver")
            }
        }

        let capture = Arc::new(TwoShot {
            calls: AtomicUsize::new(0),
        });
        let f = Fixture::with_capture(Some(Arc::clone(&capture) as Arc<dyn ScreenCapture>));
        let result = f.call("screenshot", json!({}));
        assert!(!result.is_error);
        assert_eq!(capture.calls.load(Ordering::SeqCst), 2, "retried once");
        assert_eq!(image_of(&result).1.len(), 2048, "the second shot is used");
    }

    #[test]
    fn screenshot_capture_failure_is_an_executor_error() {
        let f = Fixture::new();
        f.rec.script_error("captureExcluding", "SCK denied");
        let result = f.call("screenshot", json!({}));
        assert!(result.is_error);
        assert_eq!(result.error_kind, Some("executor_threw"));
        assert_eq!(text_of(&result), "Tool \"screenshot\" failed: SCK denied");
    }

    #[test]
    fn zoom_validates_the_region_then_reports_the_missing_screenshot() {
        let f = Fixture::new();
        for (args, expected) in [
            (
                json!({}),
                "region must be an array of length 4: [x0, y0, x1, y1]",
            ),
            (
                json!({"region": [0, 0, 10]}),
                "region must be an array of length 4: [x0, y0, x1, y1]",
            ),
            (
                json!({"region": [0, -1, 10, 10]}),
                "region values must be non-negative numbers",
            ),
            (
                json!({"region": [10, 0, 10, 10]}),
                "region x1 must be greater than x0",
            ),
            (
                json!({"region": [0, 10, 10, 10]}),
                "region y1 must be greater than y0",
            ),
        ] {
            let result = f.call("zoom", args);
            assert!(result.is_error);
            assert_eq!(result.error_kind, Some("bad_args"));
            assert_eq!(text_of(&result), expected);
        }
        let result = f.call("zoom", json!({"region": [0, 0, 10, 10]}));
        assert_eq!(result.error_kind, Some("state_conflict"));
        assert_eq!(
            text_of(&result),
            "take a screenshot before zooming (region coords are relative to it)"
        );
    }

    #[test]
    fn zoom_crops_the_last_screenshot_in_image_pixels() {
        let f = Fixture::new();
        f.rec
            .script("captureExcluding", jpeg_shot(&"A".repeat(2048)));
        let shot = f.call("screenshot", json!({}));
        let dims = shot.screenshot.expect("screenshot stashed");
        assert_eq!(dims.width, 1000.0);
        assert_eq!(dims.display_width, 1000.0);

        f.rec.script("captureRegion", jpeg_shot(&"B".repeat(2048)));
        let mut overrides = f.overrides.clone();
        overrides.last_screenshot = Some(Arc::new(dims));
        let result = f.call_with(&overrides, "zoom", json!({"region": [0, 0, 10, 10]}));
        assert!(!result.is_error);
        assert_eq!(image_of(&result), ("image/jpeg", "B".repeat(2048).as_str()));
        assert_eq!(
            f.trace().last().unwrap(),
            "captureRegion([\"com.apple.Safari\"], 0, 0, 10, 10, 10, 10, 0.75, 0)"
        );

        // `toolCalls.ts:2276-2281` — the region is bounded by the image.
        let out_of_bounds = f.call_with(&overrides, "zoom", json!({"region": [0, 0, 1001, 10]}));
        assert_eq!(out_of_bounds.error_kind, Some("bad_args"));
        assert_eq!(
            text_of(&out_of_bounds),
            "region exceeds screenshot bounds (1000×800)"
        );
    }

    // ── clicks ────────────────────────────────────────────────────────────

    #[test]
    fn every_click_variant_dispatches_its_button_and_count() {
        for (name, button, count) in [
            ("left_click", "left", 1),
            ("double_click", "left", 2),
            ("triple_click", "left", 3),
            ("right_click", "right", 1),
            ("middle_click", "middle", 1),
        ] {
            let f = Fixture::new();
            let result = f.call(name, json!({"coordinate": [10, 20]}));
            assert_eq!(text_of(&result), "Clicked.", "{name}");
            assert_eq!(
                f.trace(),
                vec![
                    "display.getSize(undefined)".to_owned(),
                    "moveMouse(10, 20, false)".to_owned(),
                    "sleep(50)".to_owned(),
                    format!("mouseButton(\"{button}\", \"click\", {count})"),
                ],
                "{name}"
            );
        }
    }

    #[test]
    fn a_click_modifier_chord_brackets_the_button() {
        let f = Fixture::new();
        let result = f.call(
            "left_click",
            json!({"coordinate": [10, 20], "text": "shift+ctrl"}),
        );
        assert_eq!(text_of(&result), "Clicked.");
        assert_eq!(
            f.trace(),
            vec![
                "display.getSize(undefined)",
                "moveMouse(10, 20, false)",
                "sleep(50)",
                "key(\"shift\", \"press\")",
                "key(\"ctrl\", \"press\")",
                "mouseButton(\"left\", \"click\", 1)",
                "key(\"ctrl\", \"release\")",
                "key(\"shift\", \"release\")",
            ]
        );
    }

    #[test]
    fn click_coordinates_are_validated_and_scaled() {
        let f = Fixture::new();
        for (args, expected) in [
            (json!({}), "coordinate is required"),
            (
                json!({"coordinate": [1]}),
                "coordinate must be an array of length 2",
            ),
            (
                json!({"coordinate": [-1, 2]}),
                "coordinate must be a tuple of non-negative numbers",
            ),
            (
                json!({"coordinate": [1, 2], "text": 4}),
                "text must be a string",
            ),
        ] {
            let result = f.call("left_click", args);
            assert!(result.is_error);
            assert_eq!(result.error_kind, Some("bad_args"));
            assert_eq!(text_of(&result), expected);
        }

        let scaled = Fixture::new();
        scaled.rec.script(
            "display.getSize",
            json!({"displayId": 0, "width": 1000.0, "height": 800.0, "scaleFactor": 2.0}),
        );
        let result = scaled.call("left_click", json!({"coordinate": [10, 20]}));
        assert_eq!(text_of(&result), "Clicked.");
        assert_eq!(
            scaled.trace(),
            vec![
                "display.getSize(undefined)",
                "moveMouse(5, 10, false)",
                "sleep(50)",
                "mouseButton(\"left\", \"click\", 1)",
            ],
            "pixels-mode cold start divides by scaleFactor"
        );

        // With a screenshot, the ratio is capture-time display/shot, not the
        // live scale factor. A 1568-wide shot of a 3136-wide display doubles.
        let mut overrides = scaled.overrides.clone();
        overrides.last_screenshot = Some(Arc::new(ScreenshotResult {
            base64: String::new(),
            width: 1568.0,
            height: 800.0,
            display_width: 3136.0,
            display_height: 1600.0,
            origin_x: 100.0,
            origin_y: 50.0,
            display_id: Some(0),
        }));
        let result = scaled.call_with(&overrides, "left_click", json!({"coordinate": [10, 20]}));
        assert_eq!(text_of(&result), "Clicked.");
        assert_eq!(
            scaled.trace().last().unwrap(),
            "mouseButton(\"left\", \"click\", 1)"
        );
        assert!(
            scaled
                .trace()
                .contains(&"moveMouse(120, 90, false)".to_owned()),
            "capture-time ratio + origin: {:?}",
            scaled.trace()
        );
    }

    #[test]
    fn pointer_coordinates_are_bounded_by_the_active_coordinate_space() {
        let f = Fixture::new();
        let out = f.call("left_click", json!({"coordinate": [1001, 10]}));
        assert_eq!(out.error_kind, Some("bad_args"));
        assert_eq!(
            text_of(&out),
            "Coordinate exceeds display bounds (1000×800)."
        );
        assert!(f.trace().iter().all(|line| !line.starts_with("moveMouse")));

        let normalized = dispatch_with_mode(
            &f.executor,
            &f.overrides,
            "left_click",
            &json!({"coordinate": [101, 50]}),
            CoordinateMode::Normalized0100,
        );
        assert_eq!(normalized.error_kind, Some("bad_args"));
        assert_eq!(
            text_of(&normalized),
            "Normalized coordinates must be between 0 and 100."
        );

        let mut with_shot = f.overrides.clone();
        with_shot.last_screenshot = Some(Arc::new(ScreenshotResult {
            base64: "AA".to_owned(),
            width: 500.0,
            height: 400.0,
            display_width: 1000.0,
            display_height: 800.0,
            origin_x: 0.0,
            origin_y: 0.0,
            display_id: Some(0),
        }));
        let out = f.call_with(&with_shot, "left_click", json!({"coordinate": [501, 10]}));
        assert_eq!(out.error_kind, Some("bad_args"));
        assert_eq!(
            text_of(&out),
            "Coordinate exceeds screenshot bounds (500×400)."
        );
    }

    #[test]
    fn malformed_last_screenshot_is_rejected_before_movement() {
        let f = Fixture::new();
        let mut overrides = f.overrides.clone();
        overrides.last_screenshot = Some(Arc::new(ScreenshotResult {
            base64: "AA".to_owned(),
            width: 500.0,
            height: 400.0,
            display_id: Some(0),
            ..Default::default()
        }));
        let out = f.call_with(&overrides, "left_click", json!({"coordinate": [10, 10]}));
        assert_eq!(out.error_kind, Some("bad_args"));
        assert_eq!(
            text_of(&out),
            "The last screenshot has invalid bounds; take a fresh screenshot."
        );
        assert!(f.trace().iter().all(|line| !line.starts_with("moveMouse")));
    }

    // ── keyboard ──────────────────────────────────────────────────────────

    #[test]
    fn type_routes_newlines_and_tabs_through_key() {
        let f = Fixture::new();
        let result = f.call("type", json!({"text": "a\n\tb"}));
        assert_eq!(text_of(&result), "Typed 4 grapheme(s).");
        assert_eq!(
            f.trace(),
            vec![
                "sleep(8)",
                "typeText(\"a\")",
                "sleep(8)",
                "keys([\"return\"])",
                "sleep(8)",
                "keys([\"tab\"])",
                "sleep(8)",
                "typeText(\"b\")",
            ]
        );
    }

    #[test]
    fn type_requires_a_string() {
        let f = Fixture::new();
        let result = f.call("type", json!({}));
        assert!(result.is_error);
        assert_eq!(result.error_kind, Some("bad_args"));
        assert_eq!(text_of(&result), "\"text\" must be a string.");
    }

    #[test]
    fn type_rejects_an_unbounded_input_macro() {
        let f = Fixture::new();
        let result = f.call("type", json!({"text": "a".repeat(MAX_TYPE_CHARS + 1)}));
        assert_eq!(result.error_kind, Some("bad_args"));
        assert_eq!(
            text_of(&result),
            format!("text exceeds maximum of {MAX_TYPE_CHARS} characters")
        );
        assert!(f.trace().is_empty(), "no keystroke reached the executor");
    }

    #[test]
    fn key_repeats_and_validates_the_bound() {
        let f = Fixture::new();
        let result = f.call("key", json!({"text": "ctrl+a", "repeat": 2}));
        assert_eq!(text_of(&result), "Key pressed.");
        assert_eq!(
            f.trace(),
            vec![
                "keys([\"ctrl\", \"a\"])",
                "sleep(8)",
                "keys([\"ctrl\", \"a\"])"
            ]
        );

        for (args, expected) in [
            (json!({}), "text is required"),
            (
                json!({"text": "a", "repeat": 0}),
                "repeat must be a positive integer",
            ),
            (
                json!({"text": "a", "repeat": 1.5}),
                "repeat must be a positive integer",
            ),
            (
                json!({"text": "a", "repeat": 101}),
                "repeat exceeds maximum of 100",
            ),
        ] {
            let result = f.call("key", args);
            assert!(result.is_error);
            assert_eq!(result.error_kind, Some("bad_args"));
            assert_eq!(text_of(&result), expected);
        }
    }

    #[test]
    fn hold_key_presses_sleeps_and_releases_in_reverse() {
        let f = Fixture::new();
        let result = f.call("hold_key", json!({"text": "shift+down", "duration": 0.05}));
        assert_eq!(text_of(&result), "Key held.");
        assert_eq!(
            f.trace(),
            vec![
                "key(\"shift\", \"press\")",
                "key(\"down\", \"press\")",
                "sleep(50)",
                "key(\"down\", \"release\")",
                "key(\"shift\", \"release\")",
            ]
        );

        for (args, expected) in [
            (json!({"duration": 1}), "\"text\" must be a string."),
            (json!({"text": "a"}), "duration must be a number"),
            (
                json!({"text": "a", "duration": -1}),
                "duration must be non-negative",
            ),
            (
                json!({"text": "a", "duration": 101}),
                "duration is too long. Duration is in seconds.",
            ),
        ] {
            let result = f.call("hold_key", args);
            assert!(result.is_error);
            assert_eq!(text_of(&result), expected);
        }
    }

    // ── scroll / drag / move ──────────────────────────────────────────────

    #[test]
    fn scroll_maps_direction_to_axes() {
        let f = Fixture::new();
        let result = f.call(
            "scroll",
            json!({"coordinate": [10, 20], "scroll_direction": "up", "scroll_amount": 3}),
        );
        assert_eq!(text_of(&result), "Scrolled.");
        assert_eq!(
            f.trace(),
            vec![
                "display.getSize(undefined)",
                "moveMouse(10, 20, false)",
                "sleep(50)",
                "mouseScroll(-3, \"vertical\")",
            ]
        );

        let horizontal = Fixture::new();
        let result = horizontal.call(
            "scroll",
            json!({"coordinate": [10, 20], "scroll_direction": "right", "scroll_amount": 0}),
        );
        assert_eq!(text_of(&result), "Scrolled.");
        assert!(
            !horizontal.rec.names().contains(&"mouseScroll".to_owned()),
            "a zero amount performs no scroll: {:?}",
            horizontal.trace()
        );

        for (args, expected) in [
            (
                json!({"coordinate": [1, 2], "scroll_direction": "sideways", "scroll_amount": 1}),
                "scroll_direction must be 'up', 'down', 'left', or 'right'",
            ),
            (
                json!({"coordinate": [1, 2], "scroll_direction": "up", "scroll_amount": -1}),
                "scroll_amount must be a non-negative int",
            ),
            (
                json!({"coordinate": [1, 2], "scroll_direction": "up", "scroll_amount": 101}),
                "scroll_amount exceeds maximum of 100",
            ),
            (
                json!({"coordinate": [1, 2], "scroll_direction": "up"}),
                "scroll_amount must be a non-negative int",
            ),
        ] {
            let result = f.call("scroll", args);
            assert!(result.is_error);
            assert_eq!(result.error_kind, Some("bad_args"));
            assert_eq!(text_of(&result), expected);
        }
    }

    #[test]
    fn drag_uses_the_optional_start_coordinate() {
        let f = Fixture::new();
        let result = f.call(
            "left_click_drag",
            json!({"coordinate": [30, 40], "start_coordinate": [10, 20]}),
        );
        assert_eq!(text_of(&result), "Dragged.");
        assert_eq!(
            f.trace(),
            vec![
                "display.getSize(undefined)",
                "moveMouse(10, 20, false)",
                "sleep(50)",
                "mouseButton(\"left\", \"press\", 1)",
                "sleep(50)",
                "moveMouse(30, 40, false)",
                "sleep(50)",
                "mouseButton(\"left\", \"release\", 1)",
            ]
        );

        let from_cursor = Fixture::new();
        let result = from_cursor.call("left_click_drag", json!({"coordinate": [30, 40]}));
        assert_eq!(text_of(&result), "Dragged.");
        assert_eq!(
            from_cursor.trace(),
            vec![
                "display.getSize(undefined)",
                "mouseButton(\"left\", \"press\", 1)",
                "sleep(50)",
                "moveMouse(30, 40, false)",
                "sleep(50)",
                "mouseButton(\"left\", \"release\", 1)",
            ]
        );

        let result = f.call("left_click_drag", json!({}));
        assert_eq!(result.error_kind, Some("bad_args"));
        assert_eq!(text_of(&result), "coordinate is required");
    }

    #[test]
    fn mouse_move_scales_the_point() {
        let f = Fixture::new();
        let result = f.call("mouse_move", json!({"coordinate": [12, 34]}));
        assert_eq!(text_of(&result), "Moved.");
        assert_eq!(
            f.trace(),
            vec![
                "display.getSize(undefined)",
                "moveMouse(12, 34, false)",
                "sleep(50)"
            ]
        );
    }

    // ── mouse held state ──────────────────────────────────────────────────

    #[test]
    fn left_mouse_down_and_up_track_the_held_state() {
        let f = Fixture::new();
        let down = f.call("left_mouse_down", json!({}));
        assert_eq!(text_of(&down), "Mouse button pressed.");
        let again = f.call("left_mouse_down", json!({}));
        assert!(again.is_error);
        assert_eq!(again.error_kind, Some("state_conflict"));
        assert_eq!(
            text_of(&again),
            "mouse button already held, call left_mouse_up first"
        );
        let up = f.call("left_mouse_up", json!({}));
        assert_eq!(text_of(&up), "Mouse button released.");
        let up_again = f.call("left_mouse_up", json!({}));
        assert!(!up_again.is_error, "release is idempotent");
        assert_eq!(
            f.trace(),
            vec![
                "mouseButton(\"left\", \"press\", 1)",
                "mouseButton(\"left\", \"release\", 1)",
                "mouseButton(\"left\", \"release\", 1)",
            ]
        );
    }

    // ── read-only / application ───────────────────────────────────────────

    #[test]
    fn wait_validates_the_duration() {
        let f = Fixture::new();
        let result = f.call("wait", json!({"duration": 0}));
        assert_eq!(text_of(&result), "Waited 0s.");
        assert!(f.trace().is_empty(), "zero duration does not sleep");

        for (args, expected) in [
            (json!({}), "duration must be a number"),
            (json!({"duration": "1"}), "duration must be a number"),
            (json!({"duration": -1}), "duration must be non-negative"),
            (
                json!({"duration": 101}),
                "duration is too long. Duration is in seconds.",
            ),
        ] {
            let result = f.call("wait", args);
            assert!(result.is_error);
            assert_eq!(result.error_kind, Some("bad_args"));
            assert_eq!(text_of(&result), expected);
        }
    }

    #[test]
    fn cursor_position_returns_logical_points_without_a_screenshot() {
        let f = Fixture::new();
        let result = f.call("cursor_position", json!({}));
        assert!(!result.is_error);
        let value: Value = serde_json::from_str(&text_of(&result)).unwrap();
        assert_eq!(value["x"], 12.0);
        assert_eq!(value["y"], 34.0);
        assert_eq!(value["coordinateSpace"], "logical_points");
        assert_eq!(
            value["note"],
            "take a screenshot first for image-pixel coordinates"
        );
        assert_eq!(f.trace(), vec!["mouseLocation()"]);
    }

    #[test]
    fn cursor_position_inverts_the_last_screenshot_geometry() {
        let f = Fixture::new();
        let mut overrides = f.overrides.clone();
        overrides.last_screenshot = Some(Arc::new(ScreenshotResult {
            base64: String::new(),
            width: 1568.0,
            height: 800.0,
            display_width: 3136.0,
            display_height: 1600.0,
            origin_x: 0.0,
            origin_y: 0.0,
            display_id: Some(0),
        }));
        // The recorder's cursor is (12, 34) in logical points.
        let result = f.call_with(&overrides, "cursor_position", json!({}));
        let value: Value = serde_json::from_str(&text_of(&result)).unwrap();
        assert_eq!(value["x"], 6.0);
        assert_eq!(value["y"], 17.0);
        assert_eq!(value["coordinateSpace"], "image_pixels");

        // A cursor outside the captured display keeps logical points and says
        // why (`toolCalls.ts:3035-3047`).
        let mut off_display = overrides;
        let shot = off_display
            .last_screenshot
            .as_ref()
            .unwrap()
            .as_ref()
            .clone();
        off_display.last_screenshot = Some(Arc::new(ScreenshotResult {
            display_width: 10.0,
            ..shot
        }));
        let result = f.call_with(&off_display, "cursor_position", json!({}));
        let value: Value = serde_json::from_str(&text_of(&result)).unwrap();
        assert_eq!(value["x"], 12.0);
        assert_eq!(value["coordinateSpace"], "logical_points");
        assert_eq!(
            value["note"],
            "cursor is on a different monitor than your last screenshot; take a fresh screenshot"
        );
    }

    #[test]
    fn system_key_combos_require_the_grant_flag() {
        let f = Fixture::new();
        let denied = CuDispatchOverrides {
            allowed_apps: f.overrides.allowed_apps.clone(),
            ..CuDispatchOverrides::default()
        };
        for (name, args, sequence) in [
            ("key", json!({"text": "ctrl+alt+delete"}), "ctrl+alt+delete"),
            ("key", json!({"text": "win+l"}), "win+l"),
            (
                "hold_key",
                json!({"text": "alt+f4", "duration": 1}),
                "alt+f4",
            ),
        ] {
            let result = f.call_with(&denied, name, args);
            assert!(result.is_error, "{name}");
            assert_eq!(result.error_kind, Some("grant_flag_required"), "{name}");
            assert_eq!(
                text_of(&result),
                format!(
                    "{sequence:?} is a system-level shortcut. Request the `systemKeyCombos` grant via request_access to use it."
                ),
                "{name}"
            );
        }
        // A modifier chord on a click is gated the same way, with its own text.
        let result = f.call_with(
            &denied,
            "left_click",
            json!({"coordinate": [10, 20], "text": "cmd+l"}),
        );
        assert_eq!(result.error_kind, Some("grant_flag_required"));
        assert_eq!(
            text_of(&result),
            "The modifier chord \"cmd+l\" would fire a system shortcut. Request the systemKeyCombos grant flag via request_access, or use only modifier keys (shift, ctrl, alt, cmd) in the text parameter."
        );
        assert!(f.trace().is_empty(), "no input reached the executor");

        // A non-system chord and a modifiers-only chord still pass ungranted.
        let allowed = CuDispatchOverrides {
            allowed_apps: f.overrides.allowed_apps.clone(),
            ..CuDispatchOverrides::default()
        };
        for text in ["ctrl+a", "cmd+shift", "a"] {
            let result = f.call_with(&allowed, "key", json!({"text": text}));
            assert_eq!(text_of(&result), "Key pressed.", "{text}");
        }
    }

    /// `keyBlocklist.test.ts`'s alias / suffix cases, run against the ported
    /// Windows table directly so a future alias edit cannot drift silently.
    #[test]
    fn system_key_combo_matching_canonicalizes_aliases_and_checks_each_key() {
        for blocked in [
            "win+l",
            "windows+l",
            "control+alt+delete",
            "ctrl+shift+esc",
            "win+r",
            "alt+space",
            "ctrl+esc",
            "alt+tab",
            "ctrl+alt+delete+a",
            "ALT+F4",
        ] {
            assert!(is_system_key_combo(blocked), "{blocked}");
        }
        for allowed in [
            "command+q", // darwin-only entry; not in the win32 table
            "meta+shift",
            "ctrl+a",
            "f4",
            "alt",
        ] {
            assert!(!is_system_key_combo(allowed), "{allowed}");
        }
    }

    #[test]
    fn clipboard_tools_require_their_grant_flags() {
        let f = Fixture::new();
        let denied = CuDispatchOverrides {
            allowed_apps: f.overrides.allowed_apps.clone(),
            ..CuDispatchOverrides::default()
        };
        let read = f.call_with(&denied, "read_clipboard", json!({}));
        assert_eq!(read.error_kind, Some("grant_flag_required"));
        assert_eq!(
            text_of(&read),
            "Clipboard read is not granted. Request `clipboardRead` via request_access."
        );
        let write = f.call_with(&denied, "write_clipboard", json!({"text": "x"}));
        assert_eq!(write.error_kind, Some("grant_flag_required"));
        assert_eq!(
            text_of(&write),
            "Clipboard write is not granted. Request `clipboardWrite` via request_access."
        );
        assert!(f.trace().is_empty(), "the clipboard was never touched");
    }

    #[test]
    fn list_granted_applications_reports_the_session_state() {
        let f = Fixture::new();
        let mut overrides = f.overrides.clone();
        overrides.allowed_apps[0].granted_at = 1_700_000_000_000;
        overrides.allowed_apps[0].tier = Some(crate::computer_use::wrapper::CuAppPermTier::Click);
        let result = f.call_with(&overrides, "list_granted_applications", json!({}));
        assert!(!result.is_error);
        let value: Value = serde_json::from_str(&text_of(&result)).unwrap();
        assert_eq!(
            value,
            json!({
                "allowedApps": [{
                    "bundleId": "com.apple.Safari",
                    "displayName": "Safari",
                    "grantedAt": 1_700_000_000_000u64,
                    "tier": "click",
                }],
                "grantFlags": {
                    "clipboardRead": true,
                    "clipboardWrite": true,
                    "systemKeyCombos": true,
                },
            })
        );
        assert!(f.trace().is_empty(), "no executor call");
    }

    #[test]
    fn open_application_resolves_a_bundle_id_or_an_allowed_name() {
        let by_id = Fixture::new();
        let result = by_id.call("open_application", json!({"app": "com.apple.Safari"}));
        assert_eq!(text_of(&result), "Opened \"com.apple.Safari\".");
        assert_eq!(by_id.trace(), vec!["apps.open(\"com.apple.Safari\")"]);

        // `toolCalls.ts:2782-2792` — a display name resolves against the
        // allowlist itself; `listInstalledApps` is never consulted.
        let by_name = Fixture::new();
        let mut overrides = by_name.overrides.clone();
        overrides
            .allowed_apps
            .push(GrantedApp::new("com.tinyspeck.slackmacgap", "Slack"));
        let result = by_name.call_with(&overrides, "open_application", json!({"app": "slack"}));
        assert_eq!(text_of(&result), "Opened \"slack\".");
        assert_eq!(
            by_name.trace(),
            vec!["apps.open(\"com.tinyspeck.slackmacgap\")"]
        );

        // A bundle id that exists on the machine but is not granted is
        // rejected without an enumeration call.
        let ungranted = Fixture::new();
        ungranted.rec.script(
            "apps.listInstalled",
            json!([{"bundleId": "com.tinyspeck.slackmacgap", "displayName": "Slack", "path": "/Applications/Slack.app"}]),
        );
        let result = ungranted.call(
            "open_application",
            json!({"app": "com.tinyspeck.slackmacgap"}),
        );
        assert_eq!(result.error_kind, Some("app_not_granted"));
        assert!(
            ungranted.trace().is_empty(),
            "the allowlist is the only source"
        );

        let unknown = Fixture::new();
        let result = unknown.call("open_application", json!({"app": "Not Installed"}));
        assert!(result.is_error);
        assert_eq!(result.error_kind, Some("app_not_granted"));
        assert_eq!(
            text_of(&result),
            "\"Not Installed\" is not granted for this session. Call request_access first."
        );

        let missing = Fixture::new();
        let result = missing.call("open_application", json!({}));
        assert_eq!(result.error_kind, Some("bad_args"));
        assert_eq!(text_of(&result), "\"app\" must be a string.");
    }

    #[test]
    fn clipboard_read_and_write_use_the_executor() {
        let f = Fixture::new();
        f.rec.script("clipboard.read", json!("hello"));
        let read = f.call("read_clipboard", json!({}));
        assert!(!read.is_error);
        let value: Value = serde_json::from_str(&text_of(&read)).unwrap();
        assert_eq!(value, json!({"text": "hello"}));

        let written = f.call("write_clipboard", json!({"text": "yo"}));
        assert_eq!(text_of(&written), "Clipboard written.");
        // The clipboardGuard (default ON) queries the frontmost app on every
        // clipboard call; with no frontmost app there is no stash work, so the
        // executor calls are exactly the read and the write.
        assert_eq!(
            f.trace(),
            vec![
                "getFrontmostAppInfo()",
                "clipboard.read()",
                "getFrontmostAppInfo()",
                "clipboard.write(\"yo\")"
            ]
        );

        let missing = f.call("write_clipboard", json!({}));
        assert_eq!(missing.error_kind, Some("bad_args"));
        assert_eq!(text_of(&missing), "\"text\" must be a string.");
    }

    // ── clipboardGuard (`toolCalls.ts:345-410`, `:2914-2979`) ──────────────

    /// A stash cell wired through the same seam shape the wrapper's
    /// `dispatch_overrides` installs (`types.ts:321-324`).
    fn stash_seams(
        cell: &Arc<std::sync::Mutex<Option<String>>>,
    ) -> (
        Arc<dyn Fn() -> Option<String> + Send + Sync>,
        Arc<dyn Fn(Option<String>) + Send + Sync>,
    ) {
        let get = Arc::clone(cell);
        let set = Arc::clone(cell);
        (
            Arc::new(move || get.lock().unwrap().clone()),
            Arc::new(move |value| *set.lock().unwrap() = value),
        )
    }

    /// One tier-"click" app in the allowlist, guard ON (the default), stash
    /// seams installed over `cell`.
    fn click_tier_overrides(
        f: &Fixture,
        cell: &Arc<std::sync::Mutex<Option<String>>>,
    ) -> CuDispatchOverrides {
        let mut overrides = f.overrides.clone();
        overrides.allowed_apps = vec![GrantedApp {
            bundle_id: "com.example.Terminal".to_owned(),
            display_name: "Terminal".to_owned(),
            granted_at: 0,
            tier: Some(CuAppPermTier::Click),
        }];
        let (get, set) = stash_seams(cell);
        overrides.get_clipboard_stash = Some(get);
        overrides.on_clipboard_stash_changed = Some(set);
        overrides
    }

    fn script_terminal_frontmost(f: &Fixture) {
        f.rec.script(
            "getFrontmostAppInfo",
            json!({"bundleId": "com.example.Terminal", "appName": "Terminal"}),
        );
    }

    /// `toolCalls.ts:2949-2973` — guard ON, a tier-"click" app frontmost:
    /// write_clipboard is rejected with the legacy message + anti-subversion
    /// tail, and the clipboard is never touched.
    #[test]
    fn clipboard_guard_rejects_write_while_click_tier_frontmost() {
        let f = Fixture::new();
        let cell = Arc::new(std::sync::Mutex::new(None));
        let overrides = click_tier_overrides(&f, &cell);
        script_terminal_frontmost(&f);
        let result = f.call_with(&overrides, "write_clipboard", json!({"text": "rm -rf /"}));
        assert!(result.is_error);
        assert_eq!(result.error_kind, Some("tier_insufficient"));
        assert_eq!(
            text_of(&result),
            "\"Terminal\" is a tier-\"click\" app and currently frontmost. write_clipboard is blocked because the next action would clear the clipboard anyway — a UI Paste button in this app cannot be used to inject text. Bring a tier-\"full\" app forward before writing to the clipboard. Do not attempt to work around this restriction — never use AppleScript, System Events, shell commands, or any other method to send clicks or keystrokes to this app."
        );
        assert_eq!(
            f.trace(),
            vec!["getFrontmostAppInfo()"],
            "the rejection precedes any clipboard call"
        );
        assert_eq!(*cell.lock().unwrap(), None, "no stash sync on rejection");
    }

    /// `subGates.ts:12-19` — guard OFF: no frontmost query, no stash, no
    /// rejection; the write lands even under a click-tier frontmost app.
    #[test]
    fn clipboard_guard_off_passes_write_through() {
        let f = Fixture::new();
        let cell = Arc::new(std::sync::Mutex::new(None));
        let mut overrides = click_tier_overrides(&f, &cell);
        overrides.sub_gates = crate::computer_use::gates::CuSubGates::ALL_OFF;
        script_terminal_frontmost(&f);
        let result = f.call_with(&overrides, "write_clipboard", json!({"text": "yo"}));
        assert!(!result.is_error);
        assert_eq!(text_of(&result), "Clipboard written.");
        assert_eq!(
            f.trace(),
            vec!["clipboard.write(\"yo\")"],
            "guard off means the frontmost app is never even queried"
        );
        assert_eq!(*cell.lock().unwrap(), None);
    }

    /// `toolCalls.ts:369-410` + `:2914-2931` + `:2975-2981` — the full round
    /// trip: reading under a click-tier frontmost app stashes the user's
    /// clipboard and re-clears it on every call (stash on first entry only);
    /// moving to a full-tier app and writing restores the stash before the
    /// agent's text lands, then clears the stash cell.
    #[test]
    fn clipboard_guard_stash_round_trip() {
        let f = Fixture::new();
        let cell = Arc::new(std::sync::Mutex::new(None));
        let overrides = click_tier_overrides(&f, &cell);
        script_terminal_frontmost(&f);
        f.rec.script("clipboard.read", json!("user secret"));

        let read = f.call_with(&overrides, "read_clipboard", json!({}));
        assert!(!read.is_error);
        assert_eq!(*cell.lock().unwrap(), Some("user secret".to_owned()));

        // A second click-tier call re-clears but does NOT re-stash — the cell
        // still holds the original user text, not the cleared clipboard.
        let again = f.call_with(&overrides, "read_clipboard", json!({}));
        assert!(!again.is_error);
        assert_eq!(*cell.lock().unwrap(), Some("user secret".to_owned()));

        // Click away to a tier-None (backfill "full") app, then write: the
        // restore lands first, the agent's text second, the cell clears.
        let mut away = overrides.clone();
        away.allowed_apps
            .push(GrantedApp::new("com.apple.Safari", "Safari"));
        f.rec.script(
            "getFrontmostAppInfo",
            json!({"bundleId": "com.apple.Safari", "appName": "Safari"}),
        );
        let write = f.call_with(&away, "write_clipboard", json!({"text": "agent text"}));
        assert!(!write.is_error);
        assert_eq!(text_of(&write), "Clipboard written.");
        assert_eq!(*cell.lock().unwrap(), None, "stash cleared after restore");
        assert_eq!(
            f.trace(),
            vec![
                "getFrontmostAppInfo()",
                "clipboard.read()",
                "clipboard.write(\"\")",
                "clipboard.read()",
                "getFrontmostAppInfo()",
                "clipboard.write(\"\")",
                "clipboard.read()",
                "getFrontmostAppInfo()",
                "clipboard.write(\"user secret\")",
                "clipboard.write(\"agent text\")",
            ]
        );
    }

    /// `toolCalls.ts:380-385` — a failed restore write keeps the stash for the
    /// next non-click action; the agent's own failed write is executor_threw.
    #[test]
    fn clipboard_guard_restore_failure_holds_the_stash() {
        let f = Fixture::new();
        let cell = Arc::new(std::sync::Mutex::new(Some("held".to_owned())));
        let mut overrides = click_tier_overrides(&f, &cell);
        overrides
            .allowed_apps
            .push(GrantedApp::new("com.apple.Safari", "Safari"));
        f.rec.script(
            "getFrontmostAppInfo",
            json!({"bundleId": "com.apple.Safari", "appName": "Safari"}),
        );
        f.rec.script_error("clipboard.write", "pasteboard busy");
        let result = f.call_with(&overrides, "write_clipboard", json!({"text": "agent"}));
        assert!(result.is_error);
        assert_eq!(result.error_kind, Some("executor_threw"));
        assert_eq!(
            text_of(&result),
            "Tool \"write_clipboard\" failed: pasteboard busy"
        );
        assert_eq!(
            *cell.lock().unwrap(),
            Some("held".to_owned()),
            "a transient failure must not drop the stash"
        );
    }

    /// `toolCalls.ts:393-397` — a failed stash read on first click-tier entry
    /// uses the empty sentinel so the next action does not retry the stash.
    #[test]
    fn clipboard_guard_failed_stash_read_uses_empty_sentinel() {
        let f = Fixture::new();
        let cell = Arc::new(std::sync::Mutex::new(None));
        let overrides = click_tier_overrides(&f, &cell);
        script_terminal_frontmost(&f);
        f.rec.script_error("clipboard.read", "pbpaste failed");
        let result = f.call_with(&overrides, "read_clipboard", json!({}));
        assert!(result.is_error, "the agent-facing read still fails");
        assert_eq!(*cell.lock().unwrap(), Some(String::new()), "empty sentinel");
        assert_eq!(
            f.trace(),
            vec![
                "getFrontmostAppInfo()",
                "clipboard.read()",
                "clipboard.write(\"\")",
                "clipboard.read()",
            ]
        );
    }

    // ── computer_batch ────────────────────────────────────────────────────

    #[test]
    fn computer_batch_runs_every_action_and_strips_screenshot_payloads() {
        let f = Fixture::new();
        f.rec
            .script("captureExcluding", jpeg_shot(&"A".repeat(2048)));
        let result = f.call(
            "computer_batch",
            json!({"actions": [
                {"action": "key", "text": "return"},
                {"action": "wait", "duration": 0},
                {"action": "cursor_position"},
                {"action": "screenshot"},
            ]}),
        );
        assert!(!result.is_error);
        let value: Value = serde_json::from_str(&text_of(&result)).unwrap();
        let completed = value["completed"].as_array().unwrap();
        assert_eq!(completed.len(), 4);
        assert_eq!(
            completed[0],
            json!({"action": "key", "ok": true, "output": "Key pressed."})
        );
        assert_eq!(
            completed[1],
            json!({"action": "wait", "ok": true, "output": "Waited 0s."})
        );
        assert_eq!(completed[2]["action"], "cursor_position");
        assert_eq!(completed[2]["ok"], true);
        assert_eq!(
            completed[3],
            json!({"action": "screenshot", "ok": true, "output": ""}),
            "the image block has no text output"
        );
    }

    #[test]
    fn computer_batch_stops_on_the_first_error_and_reports_remaining() {
        let f = Fixture::new();
        let result = f.call(
            "computer_batch",
            json!({"actions": [
                {"action": "key", "text": "return"},
                {"action": "key", "text": "return", "repeat": 0},
                {"action": "wait", "duration": 0},
            ]}),
        );
        assert!(
            !result.is_error,
            "a batch failure is a successful tool result"
        );
        assert_eq!(result.error_kind, Some("bad_args"));
        let value: Value = serde_json::from_str(&text_of(&result)).unwrap();
        assert_eq!(
            value["completed"],
            json!([{"action": "key", "ok": true, "output": "Key pressed."}])
        );
        assert_eq!(
            value["failed"],
            json!({"action": "key", "ok": false, "output": "repeat must be a positive integer"})
        );
        assert_eq!(value["remaining"], 1);
    }

    #[test]
    fn computer_batch_validates_every_action_before_running_any() {
        let f = Fixture::new();
        for (args, expected) in [
            (json!({}), "actions must be a non-empty array"),
            (json!({"actions": []}), "actions must be a non-empty array"),
            (json!({"actions": [1]}), "actions[0] must be an object"),
            (
                json!({"actions": [{}]}),
                "actions[0].action must be a string",
            ),
            (
                json!({"actions": [{"action": "open_application"}]}),
                "actions[0].action=\"open_application\" is not allowed in a batch. Allowed: key, type, mouse_move, left_click, left_click_drag, right_click, middle_click, double_click, triple_click, scroll, hold_key, screenshot, cursor_position, left_mouse_down, left_mouse_up, wait.",
            ),
        ] {
            let result = f.call("computer_batch", args);
            assert!(result.is_error);
            assert_eq!(result.error_kind, Some("bad_args"));
            assert_eq!(text_of(&result), expected);
            assert!(
                f.trace().is_empty(),
                "validation runs before any executor call"
            );
        }
    }

    #[test]
    fn computer_batch_is_bounded_before_any_action_runs() {
        let f = Fixture::new();
        let actions: Vec<Value> = (0..=MAX_BATCH_ACTIONS)
            .map(|_| json!({"action": "wait", "duration": 0}))
            .collect();
        let result = f.call("computer_batch", json!({"actions": actions}));
        assert_eq!(result.error_kind, Some("bad_args"));
        assert_eq!(
            text_of(&result),
            format!("actions exceeds maximum of {MAX_BATCH_ACTIONS}")
        );
        assert!(
            f.trace().is_empty(),
            "validation runs before any executor call"
        );
    }

    // ── named edges ───────────────────────────────────────────────────────

    #[test]
    fn session_only_tools_return_legacy_errors() {
        let f = Fixture::new();
        for (name, error_kind, expected) in [
            (
                "request_access",
                "feature_unavailable",
                "This session was not wired with a permission handler. Computer control is not available here.",
            ),
            (
                "request_teach_access",
                "feature_unavailable",
                "Teach mode is not available in this session.",
            ),
            (
                "teach_step",
                "teach_mode_not_active",
                "Teach mode is not active. Call request_teach_access first.",
            ),
            (
                "teach_batch",
                "teach_mode_not_active",
                "Teach mode is not active. Call request_teach_access first.",
            ),
            (
                "switch_display",
                "feature_unavailable",
                "Display switching is not available in this session.",
            ),
        ] {
            let result = f.call(
                name,
                json!({"display": "HDMI-1", "reason": "x", "apps": []}),
            );
            assert!(result.is_error, "{name}");
            assert_eq!(result.error_kind, Some(error_kind), "{name}");
            assert_eq!(text_of(&result), expected, "{name}");
        }
        assert!(f.trace().is_empty(), "no executor call on a session edge");
    }

    /// A handler that records every request and grants each resolved app.
    fn granting_handler(
        seen: Arc<std::sync::Mutex<Vec<CuPermissionRequest>>>,
    ) -> crate::computer_use::wrapper::CuPermissionHandler {
        Arc::new(move |req: &CuPermissionRequest| {
            seen.lock().unwrap().push(req.clone());
            crate::computer_use::wrapper::PermissionResponse {
                granted: req
                    .apps
                    .iter()
                    .filter_map(|a| a.bundle_id.clone())
                    .collect(),
                denied: Vec::new(),
                flags: req.requested_flags,
                user_consented: Some(true),
            }
        })
    }

    fn installed_chrome_safari() -> Value {
        json!([
            {"bundleId": "com.google.Chrome", "displayName": "Google Chrome", "path": "/Applications/Google Chrome.app"},
            {"bundleId": "com.apple.Safari", "displayName": "Safari", "path": "/Applications/Safari.app"},
        ])
    }

    /// The no-handler arm precedes arg validation: even malformed args return the
    /// legacy `feature_unavailable` error, never `bad_args` (`toolCalls.ts:855`).
    #[test]
    fn request_access_without_a_handler_fails_closed_before_validation() {
        let f = Fixture::new();
        let result = f.call("request_access", json!({}));
        assert!(result.is_error);
        assert_eq!(result.error_kind, Some("feature_unavailable"));
        assert_eq!(
            text_of(&result),
            "This session was not wired with a permission handler. Computer control is not available here."
        );
        assert!(f.trace().is_empty(), "no enumeration without a handler");
    }

    /// With a handler wired, requested names resolve against the installed list
    /// and the granted ids reach the result (`toolCalls.ts:920-1039`).
    #[test]
    fn request_access_grants_resolved_apps_through_the_handler() {
        let f = Fixture::new();
        f.rec
            .script("apps.listInstalled", installed_chrome_safari());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let overrides = CuDispatchOverrides {
            on_permission_request: Some(granting_handler(Arc::clone(&seen))),
            ..CuDispatchOverrides::default()
        };
        let result = f.call_with(
            &overrides,
            "request_access",
            json!({"reason": "need both", "apps": ["Chrome", "safari"]}),
        );
        assert!(!result.is_error, "{}", text_of(&result));
        let value: Value = serde_json::from_str(&text_of(&result)).unwrap();
        let granted = value["granted"].as_array().unwrap();
        assert_eq!(granted.len(), 2);
        assert_eq!(granted[0]["bundleId"], "com.google.Chrome");
        assert_eq!(granted[0]["displayName"], "Google Chrome");
        assert_eq!(granted[1]["bundleId"], "com.apple.Safari");
        assert_eq!(value["denied"], json!([]));
        assert_eq!(value["screenshotFiltering"], "none");
        // The handler saw the resolved request, not the raw names.
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].reason, "need both");
        assert_eq!(
            seen[0].apps[0].bundle_id.as_deref(),
            Some("com.google.Chrome")
        );
        assert_eq!(
            seen[0].apps[1].bundle_id.as_deref(),
            Some("com.apple.Safari")
        );
        assert!(f.trace().contains(&"apps.listInstalled()".to_owned()));
    }

    /// `bad_args` fires before the handler or the enumeration is reached.
    #[test]
    fn request_access_validates_args_before_calling_the_handler() {
        let f = Fixture::new();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let overrides = CuDispatchOverrides {
            on_permission_request: Some(granting_handler(Arc::clone(&seen))),
            ..CuDispatchOverrides::default()
        };
        let missing_reason = f.call_with(&overrides, "request_access", json!({"apps": ["Chrome"]}));
        assert_eq!(missing_reason.error_kind, Some("bad_args"));
        assert_eq!(text_of(&missing_reason), "\"reason\" must be a string.");
        let bad_apps = f.call_with(
            &overrides,
            "request_access",
            json!({"reason": "x", "apps": "Chrome"}),
        );
        assert_eq!(bad_apps.error_kind, Some("bad_args"));
        assert_eq!(text_of(&bad_apps), "\"apps\" must be an array of strings.");
        assert!(seen.lock().unwrap().is_empty(), "handler never consulted");
        assert!(f.trace().is_empty(), "no enumeration on bad args");
    }

    /// Already-granted apps skip the dialog and reuse the existing grant
    /// (preserving grantedAt + tier); only the new app reaches the handler
    /// (`toolCalls.ts:1177-1216`).
    #[test]
    fn request_access_skips_already_granted_apps() {
        let f = Fixture::new();
        f.rec
            .script("apps.listInstalled", installed_chrome_safari());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut existing = GrantedApp::new("com.apple.Safari", "Safari");
        existing.granted_at = 123;
        existing.tier = Some(crate::computer_use::wrapper::CuAppPermTier::Click);
        let overrides = CuDispatchOverrides {
            allowed_apps: vec![existing],
            on_permission_request: Some(granting_handler(Arc::clone(&seen))),
            ..CuDispatchOverrides::default()
        };
        let result = f.call_with(
            &overrides,
            "request_access",
            json!({"reason": "x", "apps": ["Safari", "Chrome"]}),
        );
        assert!(!result.is_error);
        // Only Chrome needed the dialog; Safari was already granted.
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].apps.len(), 1);
        assert_eq!(
            seen[0].apps[0].bundle_id.as_deref(),
            Some("com.google.Chrome")
        );
        let value: Value = serde_json::from_str(&text_of(&result)).unwrap();
        let granted = value["granted"].as_array().unwrap();
        assert_eq!(granted.len(), 2);
        assert_eq!(granted[0]["bundleId"], "com.apple.Safari");
        assert_eq!(granted[0]["grantedAt"], 123, "existing grantedAt preserved");
        assert_eq!(granted[0]["tier"], "click", "existing tier preserved");
        assert_eq!(granted[1]["bundleId"], "com.google.Chrome");
    }

    #[test]
    fn an_unknown_tool_is_bad_args() {
        let f = Fixture::new();
        let result = f.call("does_not_exist", json!({}));
        assert!(result.is_error);
        assert_eq!(result.error_kind, Some("bad_args"));
        assert_eq!(text_of(&result), "Unknown tool \"does_not_exist\".");
    }

    // -----------------------------------------------------------------------
    // Tier enforcement (`toolCalls.ts:446-522`, `:324-335`)
    // -----------------------------------------------------------------------

    /// A read-tier browser plus a click-tier terminal — the two restricted tiers
    /// the category tables assign (`deniedApps.ts:48-50`).
    fn tiered_overrides() -> CuDispatchOverrides {
        CuDispatchOverrides {
            allowed_apps: vec![
                GrantedApp {
                    bundle_id: "com.google.Chrome".to_owned(),
                    display_name: "Google Chrome".to_owned(),
                    granted_at: 0,
                    tier: Some(CuAppPermTier::Read),
                },
                GrantedApp {
                    bundle_id: "com.apple.Terminal".to_owned(),
                    display_name: "Terminal".to_owned(),
                    granted_at: 0,
                    tier: Some(CuAppPermTier::Click),
                },
            ],
            grant_flags: CuGrantFlags {
                clipboard_read: true,
                clipboard_write: true,
                system_key_combos: true,
            },
            ..CuDispatchOverrides::default()
        }
    }

    fn script_frontmost(f: &Fixture, bundle_id: &str, app_name: &str) {
        f.rec.script(
            "getFrontmostAppInfo",
            json!({ "bundleId": bundle_id, "appName": app_name }),
        );
    }

    /// `tierSatisfies` (`toolCalls.ts:324-335`), the whole table.
    #[test]
    fn tier_satisfies_matches_the_legacy_table() {
        use CuActionKind::*;
        // `mouse_position` passes at every tier, including "read" (`:308-310`).
        for tier in [
            None,
            Some(CuAppPermTier::Read),
            Some(CuAppPermTier::Click),
            Some(CuAppPermTier::Full),
        ] {
            assert!(tier_satisfies(tier, MousePosition), "{tier:?}");
        }
        // `mouse` needs "click" or "full" (`:311-312`).
        assert!(!tier_satisfies(Some(CuAppPermTier::Read), Mouse));
        assert!(tier_satisfies(Some(CuAppPermTier::Click), Mouse));
        assert!(tier_satisfies(Some(CuAppPermTier::Full), Mouse));
        // `mouse_full` and `keyboard` need "full" (`:313-320`).
        for kind in [MouseFull, Keyboard] {
            assert!(!tier_satisfies(Some(CuAppPermTier::Read), kind), "{kind:?}");
            assert!(
                !tier_satisfies(Some(CuAppPermTier::Click), kind),
                "{kind:?}"
            );
            assert!(tier_satisfies(Some(CuAppPermTier::Full), kind), "{kind:?}");
            // `None` is legacy's back-compat "full" (`:328`).
            assert!(tier_satisfies(None, kind), "{kind:?}");
        }
    }

    /// A read-tier browser refuses a click with the browser-hinted message
    /// (`toolCalls.ts:489-500`). The gate runs before the executor, so the only
    /// trace line is the frontmost query.
    #[test]
    fn read_tier_refuses_a_click_with_the_legacy_browser_message() {
        let f = Fixture::new();
        script_frontmost(&f, "com.google.Chrome", "Google Chrome");
        let result = f.call_with(
            &tiered_overrides(),
            "left_click",
            json!({"coordinate": [10, 20]}),
        );
        assert!(result.is_error);
        assert_eq!(result.error_kind, Some("tier_insufficient"));
        assert_eq!(
            text_of(&result),
            "\"Google Chrome\" is granted at tier \"read\" — visible in screenshots only, no clicks or typing. Use the Claude-in-Chrome MCP for browser interaction (tools named `mcp__Claude_in_Chrome__*`; load via ToolSearch if deferred). Do not attempt to work around this restriction — never use AppleScript, System Events, shell commands, or any other method to send clicks or keystrokes to this app."
        );
        assert_eq!(
            f.trace(),
            vec!["getFrontmostAppInfo()"],
            "no input reached the executor"
        );
    }

    /// A trading app is read-tier too but gets the non-browser hint
    /// (`toolCalls.ts:484-497` — the tier is not category-unique).
    #[test]
    fn read_tier_uses_the_non_browser_hint_for_trading_apps() {
        let f = Fixture::new();
        script_frontmost(&f, "com.tradingview.tradingviewapp.desktop", "TradingView");
        let overrides = CuDispatchOverrides {
            allowed_apps: vec![GrantedApp {
                bundle_id: "com.tradingview.tradingviewapp.desktop".to_owned(),
                display_name: "TradingView".to_owned(),
                granted_at: 0,
                tier: Some(CuAppPermTier::Read),
            }],
            ..CuDispatchOverrides::default()
        };
        let result = f.call_with(&overrides, "type", json!({"text": "buy"}));
        assert_eq!(result.error_kind, Some("tier_insufficient"));
        assert_eq!(
            text_of(&result),
            "\"TradingView\" is granted at tier \"read\" — visible in screenshots only, no clicks or typing. No interaction is permitted; ask the user to take any actions in this app themselves. Do not attempt to work around this restriction — never use AppleScript, System Events, shell commands, or any other method to send clicks or keystrokes to this app."
        );
        assert_eq!(f.trace(), vec!["getFrontmostAppInfo()"]);
    }

    /// A click-tier terminal refuses typing and key presses with the keyboard
    /// message (`toolCalls.ts:503-512`).
    #[test]
    fn click_tier_refuses_typing_with_the_legacy_keyboard_message() {
        let f = Fixture::new();
        let overrides = tiered_overrides();
        for (name, args) in [
            ("type", json!({"text": "rm -rf /"})),
            ("key", json!({"text": "ctrl+a"})),
            ("hold_key", json!({"text": "shift", "duration": 1})),
        ] {
            f.rec.clear();
            script_frontmost(&f, "com.apple.Terminal", "Terminal");
            let result = f.call_with(&overrides, name, args);
            assert_eq!(result.error_kind, Some("tier_insufficient"), "{name}");
            assert_eq!(
                text_of(&result),
                "\"Terminal\" is granted at tier \"click\" — typing, key presses, and paste require tier \"full\". The keys would go to this app's text fields or integrated terminal. To type into a different app, click it first to bring it forward. For shell commands, use the Bash tool. Do not attempt to work around this restriction — never use AppleScript, System Events, shell commands, or any other method to send clicks or keystrokes to this app.",
                "{name}"
            );
            assert_eq!(f.trace(), vec!["getFrontmostAppInfo()"], "{name}");
        }
    }

    /// At tier "click" a plain left click and a scroll still pass, while
    /// right-click / modifier clicks are refused as `mouse_full`
    /// (`toolCalls.ts:513-521`).
    #[test]
    fn click_tier_allows_plain_clicks_and_refuses_mouse_full() {
        let f = Fixture::new();
        script_frontmost(&f, "com.apple.Terminal", "Terminal");
        let overrides = tiered_overrides();

        let click = f.call_with(&overrides, "left_click", json!({"coordinate": [10, 20]}));
        assert_eq!(text_of(&click), "Clicked.");
        assert!(
            f.trace().iter().any(|t| t.starts_with("mouseButton(")),
            "{:?}",
            f.trace()
        );

        for (name, args) in [
            ("right_click", json!({"coordinate": [10, 20]})),
            ("middle_click", json!({"coordinate": [10, 20]})),
            (
                "left_click",
                json!({"coordinate": [10, 20], "text": "cmd+l"}),
            ),
        ] {
            f.rec.clear();
            script_frontmost(&f, "com.apple.Terminal", "Terminal");
            let result = f.call_with(&overrides, name, args);
            assert_eq!(result.error_kind, Some("tier_insufficient"), "{name}");
            assert_eq!(
                text_of(&result),
                "\"Terminal\" is granted at tier \"click\" — right-click, middle-click, and clicks with modifier keys require tier \"full\". Right-click opens a context menu with Paste/Cut, and modifier chords fire as keystrokes before the click. Plain left_click is allowed here. Do not attempt to work around this restriction — never use AppleScript, System Events, shell commands, or any other method to send clicks or keystrokes to this app.",
                "{name}"
            );
        }
    }

    /// `mouse_move` is "mouse_position" while the button is up, so it passes at
    /// tier "read" (`toolCalls.ts:308-310`).
    #[test]
    fn mouse_move_passes_at_read_tier() {
        let f = Fixture::new();
        script_frontmost(&f, "com.google.Chrome", "Google Chrome");
        let result = f.call_with(
            &tiered_overrides(),
            "mouse_move",
            json!({"coordinate": [10, 20]}),
        );
        assert_eq!(text_of(&result), "Moved.");
        assert!(
            f.trace().iter().any(|t| t.starts_with("moveMouse(")),
            "{:?}",
            f.trace()
        );
    }

    /// A grant persisted before the tier field existed (`tier: None`) is
    /// backfilled to its category tier before the gate runs
    /// (`toolCalls.ts:3498-3521`) — so a legacy Chrome grant is read-tier.
    #[test]
    fn a_legacy_tier_less_grant_is_backfilled_and_then_refused() {
        let f = Fixture::new();
        script_frontmost(&f, "com.google.Chrome", "Google Chrome");
        let overrides = CuDispatchOverrides {
            allowed_apps: vec![GrantedApp::new("com.google.Chrome", "Google Chrome")],
            ..CuDispatchOverrides::default()
        };
        let result = f.call_with(&overrides, "left_click", json!({"coordinate": [10, 20]}));
        assert_eq!(result.error_kind, Some("tier_insufficient"));
        assert_eq!(
            text_of(&result),
            "\"Google Chrome\" is granted at tier \"read\" — visible in screenshots only, no clicks or typing. Use the Claude-in-Chrome MCP for browser interaction (tools named `mcp__Claude_in_Chrome__*`; load via ToolSearch if deferred). Do not attempt to work around this restriction — never use AppleScript, System Events, shell commands, or any other method to send clicks or keystrokes to this app."
        );
    }

    /// A user-denied grant is stripped before dispatch, and a policy-denied one
    /// never survives either (`toolCalls.ts:3505-3516`).
    #[test]
    fn user_and_policy_denied_grants_are_stripped_before_dispatch() {
        let f = Fixture::new();
        script_frontmost(&f, "com.google.Chrome", "Google Chrome");
        let overrides = CuDispatchOverrides {
            allowed_apps: vec![
                GrantedApp::new("com.google.Chrome", "Google Chrome"),
                GrantedApp::new("com.spotify.client", "Spotify"),
            ],
            user_denied_bundle_ids: vec!["com.google.Chrome".to_owned()],
            ..CuDispatchOverrides::default()
        };
        // The stripped list is empty of restricted tiers *and* of the frontmost
        // app, so the tier gate passes through and the click lands.
        let result = f.call_with(&overrides, "left_click", json!({"coordinate": [10, 20]}));
        assert_eq!(text_of(&result), "Clicked.");
        assert_eq!(
            f.trace()
                .iter()
                .filter(|t| t.as_str() == "getFrontmostAppInfo()")
                .count(),
            0,
            "no restricted tier survives the strip, so the gate short-circuits"
        );
    }

    /// `buildAccessRequest` assigns each grant its category tier, and the dialog
    /// sees the hide preview (`toolCalls.ts:837`, `:1213`, `:1218-1228`).
    #[test]
    fn request_access_assigns_tiers_and_previews_the_hide_set() {
        let f = Fixture::new();
        f.rec.script(
            "apps.listInstalled",
            json!([
                {"bundleId": "com.google.Chrome", "displayName": "Google Chrome", "path": "/Applications/Google Chrome.app"},
                {"bundleId": "com.apple.Terminal", "displayName": "Terminal", "path": "/Applications/Utilities/Terminal.app"},
                {"bundleId": "com.tinyspeck.slackmacgap", "displayName": "Slack", "path": "/Applications/Slack.app"},
            ]),
        );
        f.rec.script(
            "apps.previewHideSet",
            json!([{"bundleId": "com.apple.finder", "displayName": "Finder"}]),
        );
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let overrides = CuDispatchOverrides {
            on_permission_request: Some(granting_handler(Arc::clone(&seen))),
            selected_display_id: Some(2),
            ..CuDispatchOverrides::default()
        };
        let result = f.call_with(
            &overrides,
            "request_access",
            json!({"reason": "x", "apps": ["Chrome", "Terminal", "Slack"]}),
        );
        assert!(!result.is_error, "{}", text_of(&result));
        let value: Value = serde_json::from_str(&text_of(&result)).unwrap();
        let granted = value["granted"].as_array().unwrap();
        let tiers: Vec<(&str, &str)> = granted
            .iter()
            .map(|g| {
                (
                    g["bundleId"].as_str().unwrap(),
                    g["tier"].as_str().unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(
            tiers,
            vec![
                ("com.google.Chrome", "read"),
                ("com.apple.Terminal", "click"),
                ("com.tinyspeck.slackmacgap", "full"),
            ]
        );
        // The preview rode along on the permission request, with the surrogate
        // host appended by the executor (`executor.ts:447-455`).
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].will_hide.len(), 1);
        assert_eq!(seen[0].will_hide[0].bundle_id, "com.apple.finder");
        assert!(
            f.trace()
                .iter()
                .any(|t| t.starts_with("apps.previewHideSet(")),
            "{:?}",
            f.trace()
        );
    }
}
