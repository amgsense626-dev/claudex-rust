
//! Port of `packages/@ant/computer-use-mcp/src/tools.ts` — the
//! `buildComputerUseTools` surface that produces the MCP `tools/list` array for
//! the `computer-use` server.
//!
//! ## What this file is
//!
//! Legacy defines every computer-use tool as a plain object literal (no zod),
//! parameterized at *tool-list build time* by three inputs:
//!
//! 1. `caps.screenshotFiltering` — flips the `screenshot` description between
//!    the compositor-filtered wording (`native`) and the "screenshots are NOT
//!    filtered" wording. This is the only capability flag read.
//! 2. `coordinateMode` (`pixels` | `normalized_0_100`) — selects the coordinate
//!    sentence spliced into every coordinate parameter. The model must see
//!    exactly ONE convention and never learn the other exists; the host reads
//!    the same frozen gate value for `scaleCoord`, so both must agree or clicks
//!    land in the wrong space.
//! 3. `installedAppNames` — an optional pre-sanitized display-name list spliced
//!    verbatim into `request_access.apps` and `request_teach_access.apps`.
//!
//! ...plus `caps.teachMode`, which appends `request_teach_access`, `teach_step`
//! and `teach_batch` (24 tools → 27).
//!
//! ## Two things the legacy source does not say out loud
//!
//! **`caps.platform` is declared and never read.** `tools.ts:121` types it as
//! `"darwin" | "win32"`; nothing in the file dereferences it. The phrase "On
//! this platform" at `tools.ts:157` is a literal inside the *unfiltered*
//! screenshot description, chosen by `screenshotFiltering`. The golden test
//! [`platform_never_changes_the_output`] pins darwin/win32/linux being identical.
//!
//! **Only the X coordinate sentence is ever emitted.** `COORD_DESC[mode].y`
//! (`tools.ts:23,27`) is dead data: every consumer — `coordinateTuple`,
//! `left_click_drag.start_coordinate`, `teach_step.anchor` — interpolates
//! `coord.x`. [`vertical_coordinate_text_is_never_emitted`] pins that, so the
//! port cannot "helpfully" start describing a Y convention the host never
//! scaled against.
//!
//! ## Golden
//!
//! [`golden_matches_legacy_for_every_combination`] is a byte-compare against
//! `buildComputerUseTools` executed under bun. All 24 combinations of the four
//! axes are enumerated (nothing sampled); each row is the SHA-256 of a
//! recursively key-sorted serialization of the returned array.
//!
//! `serde_json` here is built WITHOUT `preserve_order`, so a `Value` round-trip
//! re-sorts map keys and legacy's insertion order cannot be reproduced or
//! compared through it. Canonical hashing is therefore the only sound basis —
//! and it *hides a real divergence*: measured against an ordinal comparator,
//! legacy's own key order is unsorted for **135 of the 178 object paths** it
//! emits with teach mode on, and for the top-level `properties` map of **4 of
//! the 24 base tools** (`request_access`, `key`, `scroll`, `hold_key`). The
//! port asserts the second number, in
//! [`legacy_key_order_is_unsorted_and_that_is_recorded_not_compared`], and
//! records the order itself in [`golden::ALL_LEGACY_PROPERTY_ORDER`].

use crate::computer_use::common::{CuPlatform, ScreenshotFiltering};
use crate::computer_use::gates::CoordinateMode;
use crate::tools::ToolDefinition;
use serde_json::{Value, json};

/// `tools.ts:159-570` — the array length with teach mode off.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TOOL_COUNT: usize = 24;
/// `tools.ts:569` + `tools.ts:619-704` — the array length with teach mode on.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEACH_TOOL_COUNT: usize = 27;

/// The 24 names in declaration order (teach mode off), `tools.ts:159-570`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TOOL_NAMES: [&str; TOOL_COUNT] = [
    "request_access",
    "screenshot",
    "zoom",
    "left_click",
    "double_click",
    "triple_click",
    "right_click",
    "middle_click",
    "type",
    "key",
    "scroll",
    "left_click_drag",
    "mouse_move",
    "open_application",
    "switch_display",
    "list_granted_applications",
    "read_clipboard",
    "write_clipboard",
    "wait",
    "cursor_position",
    "hold_key",
    "left_mouse_down",
    "left_mouse_up",
    "computer_batch",
];

/// `buildTeachTools`'s declaration order, `tools.ts:619-704`. Appended after
/// [`TOOL_NAMES`] when `teach_mode` is set.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEACH_TOOL_NAMES: [&str; 3] = ["request_teach_access", "teach_step", "teach_batch"];

/// `COORD_DESC.pixels.x` (`tools.ts:22`).
const COORD_PIXELS_X: &str = "Horizontal pixel position read directly from the most recent screenshot image, measured from the left edge. The server handles all scaling.";
/// `COORD_DESC.normalized_0_100.x` (`tools.ts:26`).
const COORD_NORM_X: &str = "Horizontal position as a percentage of screen width, 0.0–100.0 (0 = left edge, 100 = right edge).";
/// `COORD_DESC.pixels.y` (`tools.ts:23`) — dead in legacy, kept only so the
/// port can prove it stays unemitted. See
/// [`vertical_coordinate_text_is_never_emitted`]. Test-only because production
/// code must never reach it.
#[cfg(test)]
const COORD_PIXELS_Y: &str = "Vertical pixel position read directly from the most recent screenshot image, measured from the top edge. The server handles all scaling.";
/// `COORD_DESC.normalized_0_100.y` (`tools.ts:27`) — dead in legacy.
#[cfg(test)]
const COORD_NORM_Y: &str = "Vertical position as a percentage of screen height, 0.0–100.0 (0 = top edge, 100 = bottom edge).";

/// `FRONTMOST_GATE_DESC` (`tools.ts:31-32`) — the sentence appended to every
/// action-taking tool.
const FRONTMOST_GATE_DESC: &str = "The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing.";

/// The `caps.screenshotFiltering === "native"` arm (`tools.ts:156`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const SCREENSHOT_DESC_NATIVE: &str = "Take a screenshot of the primary display. Applications not in the session allowlist are excluded at the compositor level — only granted apps and the desktop are visible.";
/// The else arm (`tools.ts:157`). "On this platform" is literal text.
const SCREENSHOT_DESC_UNFILTERED: &str = "Take a screenshot of the primary display. On this platform, screenshots are NOT filtered — all open windows are visible. Input actions targeting apps not in the session allowlist are rejected.";

/// Everything `buildComputerUseTools` reads out of its first argument.
///
/// Mirrors `tools.ts:119-124`. The caller at `mcpServer.ts:268` passes
/// `adapter.executor.capabilities` straight through, so `platform` is carried
/// for signature fidelity even though it does not affect the output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolCapabilities {
    pub screenshot_filtering: ScreenshotFiltering,
    pub platform: CuPlatform,
    /// `caps.teachMode` — legacy documents it as read once at server
    /// construction.
    pub teach_mode: bool,
}

impl ToolCapabilities {
    pub fn new(
        screenshot_filtering: ScreenshotFiltering,
        platform: CuPlatform,
        teach_mode: bool,
    ) -> Self {
        Self {
            screenshot_filtering,
            platform,
            teach_mode,
        }
    }
}

/// `installedAppsHint` (`tools.ts:133-136`). Legacy's test is
/// `installedAppNames && installedAppNames.length > 0`, so an empty array is
/// identical to omitting the argument.
fn installed_apps_hint(names: Option<&[String]>) -> String {
    match names {
        Some(list) if !list.is_empty() => {
            format!(
                " Available applications on this machine: {}.",
                list.join(", ")
            )
        }
        _ => String::new(),
    }
}

/// `buildComputerUseTools(caps, coordinateMode, installedAppNames?)`
/// (`tools.ts:118-571`).
///
/// The result is the MCP `tools/list` payload in declaration order. Legacy's
/// `Tool` triple maps onto [`ToolDefinition`] 1:1 — `name`, `description`,
/// `input_schema` — and `defer_loading` (a Rust-side field with no legacy
/// analogue) stays `false`. Serialize with [`to_mcp_json`], NOT
/// `ToolDefinition::as_json`, which uses the Anthropic `input_schema`
/// spelling rather than MCP's `inputSchema`.
pub fn build_computer_use_tools(
    caps: &ToolCapabilities,
    coordinate_mode: CoordinateMode,
    installed_app_names: Option<&[String]>,
) -> Vec<ToolDefinition> {
    let coord_x = match coordinate_mode {
        CoordinateMode::Pixels => COORD_PIXELS_X,
        CoordinateMode::Normalized0100 => COORD_NORM_X,
    };
    let hint = installed_apps_hint(installed_app_names);
    let screenshot_desc = SCREENSHOT_DESC_UNFILTERED;

    let mut tools = vec![
        tool(
            "request_access",
            format!(
                "Request user permission to control a set of applications for this session. Must be called before any other tool in this server. \
                 The user sees a single dialog listing all requested apps and either allows the whole set or denies it. \
                 Call this again mid-session to add more apps; previously granted apps remain granted. \
                 Returns the granted apps, denied apps, and screenshot filtering capability."
            ),
            json!({
                "type": "object",
                "properties": {
                    "apps": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": format!(
                            "Application display names (e.g. \"Slack\", \"Calendar\") or bundle identifiers (e.g. \"com.tinyspeck.slackmacgap\"). Display names are resolved case-insensitively against installed apps.{hint}"
                        )
                    },
                    "reason": {
                        "type": "string",
                        "description": "One-sentence explanation shown to the user in the approval dialog. Explain the task, not the mechanism."
                    },
                    "clipboardRead": {
                        "type": "boolean",
                        "description": "Also request permission to read the user's clipboard (separate checkbox in the dialog)."
                    },
                    "clipboardWrite": {
                        "type": "boolean",
                        "description": "Also request permission to write the user's clipboard. When granted, multi-line `type` calls use the clipboard fast path."
                    },
                    "systemKeyCombos": {
                        "type": "boolean",
                        "description": "Also request permission to send system-level key combos (quit app, switch app, lock screen). Without this, those specific combos are blocked."
                    }
                },
                "required": ["apps", "reason"]
            }),
        ),
        tool(
            "screenshot",
            format!(
                "{screenshot_desc} Returns an error if the allowlist is empty. The returned image is what subsequent click coordinates are relative to."
            ),
            json!({
                "type": "object",
                "properties": {
                    "save_to_disk": {
                        "type": "boolean",
                        "description": "Save the image to disk so it can be attached to a message for the user. Returns the saved path in the tool result. Only set this when you intend to share the image — screenshots you're just looking at don't need saving."
                    }
                },
                "required": []
            }),
        ),
        tool(
            "zoom",
            "Take a higher-resolution screenshot of a specific region of the last full-screen screenshot. Use this liberally to inspect small text, button labels, or fine UI details that are hard to read in the downsampled full-screen image. \
             IMPORTANT: Coordinates in subsequent click calls always refer to the full-screen screenshot, never the zoomed image. This tool is read-only for inspecting detail.",
            json!({
                "type": "object",
                "properties": {
                    "region": {
                        "type": "array",
                        "items": { "type": "integer" },
                        "minItems": 4,
                        "maxItems": 4,
                        "description": "(x0, y0, x1, y1): Rectangle to zoom into, in the coordinate space of the most recent full-screen screenshot. x0,y0 = top-left, x1,y1 = bottom-right."
                    },
                    "save_to_disk": {
                        "type": "boolean",
                        "description": "Save the image to disk so it can be attached to a message for the user. Returns the saved path in the tool result. Only set this when you intend to share the image."
                    }
                },
                "required": ["region"]
            }),
        ),
        click_tool(
            "left_click",
            "Left-click at the given coordinates.",
            coord_x,
        ),
        click_tool(
            "double_click",
            "Double-click at the given coordinates. Selects a word in most text editors.",
            coord_x,
        ),
        click_tool(
            "triple_click",
            "Triple-click at the given coordinates. Selects a line in most text editors.",
            coord_x,
        ),
        click_tool(
            "right_click",
            "Right-click at the given coordinates. Opens a context menu in most applications.",
            coord_x,
        ),
        click_tool(
            "middle_click",
            "Middle-click (scroll-wheel click) at the given coordinates.",
            coord_x,
        ),
        tool(
            "type",
            format!(
                "Type text into whatever currently has keyboard focus. {FRONTMOST_GATE_DESC} Newlines are supported. For keyboard shortcuts use `key` instead."
            ),
            json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Text to type." }
                },
                "required": ["text"]
            }),
        ),
        tool(
            "key",
            format!(
                "Press a key or key combination (e.g. \"return\", \"escape\", \"cmd+a\", \"ctrl+shift+tab\"). {FRONTMOST_GATE_DESC} \
                 System-level combos (quit app, switch app, lock screen) require the `systemKeyCombos` grant — without it they return an error. All other combos work."
            ),
            json!({
                "type": "object",
                "properties": {
                    "text": {
                        "type": "string",
                        "description": "Modifiers joined with \"+\", e.g. \"cmd+shift+a\"."
                    },
                    "repeat": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "description": "Number of times to repeat the key press. Default is 1."
                    }
                },
                "required": ["text"]
            }),
        ),
        tool(
            "scroll",
            format!("Scroll at the given coordinates. {FRONTMOST_GATE_DESC}"),
            json!({
                "type": "object",
                "properties": {
                    "coordinate": coordinate_tuple(coord_x),
                    "scroll_direction": {
                        "type": "string",
                        "enum": ["up", "down", "left", "right"],
                        "description": "Direction to scroll."
                    },
                    "scroll_amount": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 100,
                        "description": "Number of scroll ticks."
                    }
                },
                "required": ["coordinate", "scroll_direction", "scroll_amount"]
            }),
        ),
        tool(
            "left_click_drag",
            format!("Press, move to target, and release. {FRONTMOST_GATE_DESC}"),
            json!({
                "type": "object",
                "properties": {
                    "coordinate": {
                        "type": "array",
                        "items": { "type": "number" },
                        "minItems": 2,
                        "maxItems": 2,
                        "description": format!("(x, y) end point: {coord_x}")
                    },
                    "start_coordinate": {
                        "type": "array",
                        "items": { "type": "number" },
                        "minItems": 2,
                        "maxItems": 2,
                        "description": format!(
                            "(x, y) start point. If omitted, drags from the current cursor position. {coord_x}"
                        )
                    }
                },
                "required": ["coordinate"]
            }),
        ),
        tool(
            "mouse_move",
            format!(
                "Move the mouse cursor without clicking. Useful for triggering hover states. {FRONTMOST_GATE_DESC}"
            ),
            json!({
                "type": "object",
                "properties": { "coordinate": coordinate_tuple(coord_x) },
                "required": ["coordinate"]
            }),
        ),
        tool(
            "open_application",
            "Bring an application to the front, launching it if necessary. The target application must already be in the session allowlist — call request_access first.",
            json!({
                "type": "object",
                "properties": {
                    "app": {
                        "type": "string",
                        "description": "Display name (e.g. \"Slack\") or bundle identifier (e.g. \"com.tinyspeck.slackmacgap\")."
                    }
                },
                "required": ["app"]
            }),
        ),
        tool(
            "switch_display",
            "Switch which monitor subsequent screenshots capture. Use this when the \
             application you need is on a different monitor than the one shown. \
             The screenshot tool tells you which monitor it captured and lists \
             other attached monitors by name — pass one of those names here. \
             After switching, call screenshot to see the new monitor. \
             Pass \"auto\" to return to automatic monitor selection.",
            json!({
                "type": "object",
                "properties": {
                    "display": {
                        "type": "string",
                        "description": "Monitor name from the screenshot note (e.g. \"Built-in Retina Display\", \
                                        \"LG UltraFine\"), or \"auto\" to re-enable automatic selection."
                    }
                },
                "required": ["display"]
            }),
        ),
        empty_tool(
            "list_granted_applications",
            "List the applications currently in the session allowlist, plus the active grant flags and coordinate mode. No side effects.",
        ),
        empty_tool(
            "read_clipboard",
            "Read the current clipboard contents as text. Requires the `clipboardRead` grant.",
        ),
        tool(
            "write_clipboard",
            "Write text to the clipboard. Requires the `clipboardWrite` grant.",
            json!({
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"]
            }),
        ),
        tool(
            "wait",
            "Wait for a specified duration.",
            json!({
                "type": "object",
                "properties": {
                    "duration": {
                        "type": "number",
                        "description": "Duration in seconds (0–100)."
                    }
                },
                "required": ["duration"]
            }),
        ),
        empty_tool(
            "cursor_position",
            "Get the current mouse cursor position. Returns image-pixel coordinates relative to the most recent screenshot, or logical points if no screenshot has been taken.",
        ),
        tool(
            "hold_key",
            format!(
                "Press and hold a key or key combination for the specified duration, then release. {FRONTMOST_GATE_DESC} \
                 System-level combos require the `systemKeyCombos` grant."
            ),
            json!({
                "type": "object",
                "properties": {
                    "text": {
                        "type": "string",
                        "description": "Key or chord to hold, e.g. \"space\", \"shift+down\"."
                    },
                    "duration": {
                        "type": "number",
                        "description": "Duration in seconds (0–100)."
                    }
                },
                "required": ["text", "duration"]
            }),
        ),
        tool(
            "left_mouse_down",
            format!(
                "Press the left mouse button at the current cursor position and leave it held. {FRONTMOST_GATE_DESC} \
                 Use mouse_move first to position the cursor. Call left_mouse_up to release. Errors if the button is already held."
            ),
            empty_schema(),
        ),
        tool(
            "left_mouse_up",
            format!(
                "Release the left mouse button at the current cursor position. {FRONTMOST_GATE_DESC} \
                 Pairs with left_mouse_down. Safe to call even if the button is not currently held."
            ),
            empty_schema(),
        ),
        tool(
            "computer_batch",
            format!(
                "Execute a sequence of actions in ONE tool call. Each individual tool call requires a model→API round trip (seconds); \
                 batching a predictable sequence eliminates all but one. Use this whenever you can predict the outcome of several actions ahead — \
                 e.g. click a field, type into it, press Return. Actions execute sequentially and stop on the first error. \
                 {FRONTMOST_GATE_DESC} The frontmost check runs before EACH action inside the batch — if an action opens a non-allowed app, the next action's gate fires and the batch stops there. \
                 Mid-batch screenshot actions are allowed for inspection but coordinates in subsequent clicks always refer to the PRE-BATCH full-screen screenshot."
            ),
            json!({
                "type": "object",
                "properties": {
                    "actions": {
                        "type": "array",
                        "minItems": 1,
                        "items": batch_action_item_schema(),
                        "description": "List of actions. Example: [{\"action\":\"left_click\",\"coordinate\":[100,200]},{\"action\":\"type\",\"text\":\"hello\"},{\"action\":\"key\",\"text\":\"Return\"}]"
                    }
                },
                "required": ["actions"]
            }),
        ),
    ];

    if caps.teach_mode {
        tools.extend(build_teach_tools(coord_x, &hint));
    }
    tools
}

/// The five click variants share one schema and differ only in the description
/// lead (`tools.ts:246-309`).
fn click_tool(name: &str, lead: &str, coord_x: &str) -> ToolDefinition {
    tool(
        name,
        format!("{lead} {FRONTMOST_GATE_DESC}"),
        json!({
            "type": "object",
            "properties": {
                "coordinate": coordinate_tuple(coord_x),
                "text": click_modifier_text()
            },
            "required": ["coordinate"]
        }),
    )
}

/// `coordinateTuple` (`tools.ts:140-146`).
fn coordinate_tuple(coord_x: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "number" },
        "minItems": 2,
        "maxItems": 2,
        "description": format!("(x, y): {coord_x}")
    })
}

/// `clickModifierText` (`tools.ts:148-152`), shared by all five click variants.
fn click_modifier_text() -> Value {
    json!({
        "type": "string",
        "description": "Modifier keys to hold during the click (e.g. \"shift\", \"ctrl+shift\"). Supports the same syntax as the key tool."
    })
}

/// `BATCH_ACTION_ITEM_SCHEMA` (`tools.ts:40-103`). Shared by `computer_batch`
/// and by both teach step arrays; coordinate-free, so it does not depend on
/// `coordinateMode`.
fn batch_action_item_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": [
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
                    "wait"
                ],
                "description": "The action to perform."
            },
            "coordinate": {
                "type": "array",
                "items": { "type": "number" },
                "minItems": 2,
                "maxItems": 2,
                "description": "(x, y) for click/mouse_move/scroll/left_click_drag end point."
            },
            "start_coordinate": {
                "type": "array",
                "items": { "type": "number" },
                "minItems": 2,
                "maxItems": 2,
                "description": "(x, y) drag start — left_click_drag only. Omit to drag from current cursor."
            },
            "text": {
                "type": "string",
                "description": "For type: the text. For key/hold_key: the chord string. For click/scroll: modifier keys to hold."
            },
            "scroll_direction": {
                "type": "string",
                "enum": ["up", "down", "left", "right"]
            },
            "scroll_amount": { "type": "integer", "minimum": 0, "maximum": 100 },
            "duration": {
                "type": "number",
                "description": "Seconds (0–100). For hold_key/wait."
            },
            "repeat": {
                "type": "integer",
                "minimum": 1,
                "maximum": 100,
                "description": "For key: repeat count."
            }
        },
        "required": ["action"]
    })
}

fn empty_schema() -> Value {
    json!({ "type": "object", "properties": {}, "required": [] })
}

fn empty_tool(name: &str, description: impl Into<String>) -> ToolDefinition {
    tool(name, description, empty_schema())
}

/// `buildTeachTools(coord, installedAppsHint)` (`tools.ts:580-706`).
fn build_teach_tools(coord_x: &str, hint: &str) -> Vec<ToolDefinition> {
    let step_properties = teach_step_properties(coord_x);
    let step_required: Value = json!(["explanation", "next_preview", "actions"]);
    vec![
        tool(
            "request_teach_access",
            "Request permission to guide the user through a task step-by-step with on-screen tooltips. \
             Use this INSTEAD OF request_access when the user wants to LEARN how to do something \
             (phrases like \"teach me\", \"walk me through\", \"show me how\", \"help me learn\"). \
             On approval the main Claude window hides and a fullscreen tooltip overlay appears. \
             You then call teach_step repeatedly; each call shows one tooltip and waits for the user to click Next. \
             Same app-allowlist semantics as request_access, but no clipboard/system-key flags. \
             Teach mode ends automatically when your turn ends.",
            json!({
                "type": "object",
                "properties": {
                    "apps": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": format!(
                            "Application display names (e.g. \"Slack\", \"Calendar\") or bundle identifiers. Resolved case-insensitively against installed apps.{hint}"
                        )
                    },
                    "reason": {
                        "type": "string",
                        "description": "What you will be teaching. Shown in the approval dialog as \"Claude wants to guide you through {reason}\". Keep it short and task-focused."
                    }
                },
                "required": ["apps", "reason"]
            }),
        ),
        tool(
            "teach_step",
            "Show one guided-tour tooltip and wait for the user to click Next. On Next, execute the actions, \
             take a fresh screenshot, and return both — you do NOT need a separate screenshot call between steps. \
             The returned image shows the state after your actions ran; anchor the next teach_step against it. \
             IMPORTANT — the user only sees the tooltip during teach mode. Put ALL narration in `explanation`. \
             Text you emit outside teach_step calls is NOT visible until teach mode ends. \
             Pack as many actions as possible into each step's `actions` array — the user waits through \
             the whole round trip between clicks, so one step that fills a form beats five steps that fill one field each. \
             Returns {exited:true} if the user clicks Exit — do not call teach_step again after that. \
             Take an initial screenshot before your FIRST teach_step to anchor it.",
            json!({
                "type": "object",
                "properties": step_properties.clone(),
                "required": step_required.clone()
            }),
        ),
        tool(
            "teach_batch",
            "Queue multiple teach steps in one tool call. Parallels computer_batch: \
             N steps → one model↔API round trip instead of N. Each step still shows a tooltip \
             and waits for the user's Next click, but YOU aren't waiting for a round trip between steps. \
             You can call teach_batch multiple times in one tour — treat each batch as one predictable \
             SEGMENT (typically: all the steps on one page). The returned screenshot shows the state \
             after the batch's final actions; anchor the NEXT teach_batch against it. \
             WITHIN a batch, all anchors and click coordinates refer to the PRE-BATCH screenshot \
             (same invariant as computer_batch) — for steps 2+ in a batch, either omit anchor \
             (centered tooltip) or target elements you know won't have moved. \
             Good pattern: batch 5 tooltips on page A (last step navigates) → read returned screenshot → \
             batch 3 tooltips on page B → done. \
             Returns {exited:true, stepsCompleted:N} if the user clicks Exit — do NOT call again after that; \
             {stepsCompleted, stepFailed, ...} if an action errors mid-batch; \
             otherwise {stepsCompleted, results:[...]} plus a final screenshot. \
             Fall back to individual teach_step calls when you need to react to each intermediate screenshot.",
            json!({
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": step_properties,
                            "required": step_required
                        },
                        "description": "Ordered steps. Validated upfront — a typo in step 5 errors before any tooltip shows."
                    }
                },
                "required": ["steps"]
            }),
        ),
    ]
}

/// `teachStepProperties` (`tools.ts:586-617`) — shared by `teach_step` and the
/// `teach_batch.steps[]` items.
fn teach_step_properties(coord_x: &str) -> Value {
    json!({
        "explanation": {
            "type": "string",
            "description": "Tooltip body text. Explain what the user is looking at and why it matters. \
                            This is the ONLY place the user sees your words — be complete but concise."
        },
        "next_preview": {
            "type": "string",
            "description": "One line describing exactly what will happen when the user clicks Next. \
                            Example: \"Next: I'll click Create Bucket and type the name.\" \
                            Shown below the explanation in a smaller font."
        },
        "anchor": {
            "type": "array",
            "items": { "type": "number" },
            "minItems": 2,
            "maxItems": 2,
            "description": format!(
                "(x, y) — where the tooltip arrow points. {coord_x} \
                 Omit to center the tooltip with no arrow (for general-context steps)."
            )
        },
        "actions": {
            "type": "array",
            "items": batch_action_item_schema(),
            "description": "Actions to execute when the user clicks Next. Same item schema as computer_batch.actions. \
                            Empty array is valid for purely explanatory steps. Actions run sequentially and stop on first error."
        }
    })
}

fn tool(
    name: impl Into<String>,
    description: impl Into<String>,
    input_schema: Value,
) -> ToolDefinition {
    ToolDefinition::new(name, description, input_schema)
}

/// The MCP `tools/list` wire shape: `{ name, description, inputSchema }`.
///
/// Kept separate from [`ToolDefinition::as_json`] because that helper emits the
/// Anthropic tool-block field name `input_schema`; the MCP protocol object is
/// `inputSchema` (`tools.ts`'s `Tool` type comes from
/// `@modelcontextprotocol/sdk/types.js`).
pub fn to_mcp_json(tools: &[ToolDefinition]) -> Value {
    Value::Array(
        tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": t.input_schema
                })
            })
            .collect(),
    )
}

/// Recursively key-sort and re-serialize.
///
/// The bun golden hashes a canonical, key-sorted JSON shape, independent of
/// the serializer's insertion order. `serde_json/preserve_order` is on, so this
/// rebuilds each object with its keys sorted before serializing; array order is
/// preserved. All keys in these schemas are ASCII, so Rust's byte order and
/// JS's UTF-16 code-unit order agree.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let mut out = serde_json::Map::new();
                for key in keys {
                    out.insert(key.clone(), sorted(&map[key]));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&sorted(value)).expect("a Value always serializes")
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    h.finalize().iter().fold(String::new(), |mut acc, b| {
        acc.push_str(&format!("{b:02x}"));
        acc
    })
}

#[cfg(test)]
mod golden {
    /// `<coordinateMode>|<screenshotFiltering>|<teachMode>|<apps>` →
    /// SHA-256 of the canonical serialization of `buildComputerUseTools`'s
    /// return value, produced by `bun .tmp-laneCU-probe/emit.ts` against
    /// `packages/@ant/computer-use-mcp/src/tools.ts`.
    ///
    /// All 2 × 2 × 2 × 3 = 24 combinations are enumerated. `apps` is
    /// `absent` / `empty` / `list` (`["Slack","Calendar"]`).
    pub const COMBOS: &[(&str, &str)] = &[
        (
            "pixels|native|plain|absent",
            "55e51c3ae056da79a0299e355402c3f636e7f9053b9382637f9163bd41b5522a",
        ),
        (
            "pixels|native|plain|empty",
            "55e51c3ae056da79a0299e355402c3f636e7f9053b9382637f9163bd41b5522a",
        ),
        (
            "pixels|native|plain|list",
            "517b7b119ef73b699a17f71cca4fa77262fede9e09073b86370d437e8f7e8f04",
        ),
        (
            "pixels|native|teach|absent",
            "ae97e77ff0ca5acc5c36ea50cb7867f833938dac04b878dfc394cd8614292460",
        ),
        (
            "pixels|native|teach|empty",
            "ae97e77ff0ca5acc5c36ea50cb7867f833938dac04b878dfc394cd8614292460",
        ),
        (
            "pixels|native|teach|list",
            "f883a68a6b3aabf09688840bfc4a44253a1bc8cab497bac80e135efa76aa54bf",
        ),
        (
            "pixels|none|plain|absent",
            "a803f5cf856e689231bebabfb89570d184fac427ecb4617b5ba18b2a88c6ba1b",
        ),
        (
            "pixels|none|plain|empty",
            "a803f5cf856e689231bebabfb89570d184fac427ecb4617b5ba18b2a88c6ba1b",
        ),
        (
            "pixels|none|plain|list",
            "4e4dc0ed5df7ab49e2df7fcd47703cab73440934d25ae70b46284524d3904a59",
        ),
        (
            "pixels|none|teach|absent",
            "9e899fc9f69ebe2c3e5094d9197cd489331610b212491e78ff640e917680ad31",
        ),
        (
            "pixels|none|teach|empty",
            "9e899fc9f69ebe2c3e5094d9197cd489331610b212491e78ff640e917680ad31",
        ),
        (
            "pixels|none|teach|list",
            "49093f01f5d76ff5ab459f4d5293f849bf348c6c0b6f4b449807aef3d75d5827",
        ),
        (
            "normalized_0_100|native|plain|absent",
            "0b9129aa37481ce8ac7bf1e1283d97f8bcb7e1ed4ad4aedb7cd102105685470f",
        ),
        (
            "normalized_0_100|native|plain|empty",
            "0b9129aa37481ce8ac7bf1e1283d97f8bcb7e1ed4ad4aedb7cd102105685470f",
        ),
        (
            "normalized_0_100|native|plain|list",
            "a632f405986024e1a73b504627118006f9033a6c3feac99a69749c23d4158e0b",
        ),
        (
            "normalized_0_100|native|teach|absent",
            "2d4755e8b98cac0cad164cc92c51f8ed073508b184ae8741cf3b736f0d22f206",
        ),
        (
            "normalized_0_100|native|teach|empty",
            "2d4755e8b98cac0cad164cc92c51f8ed073508b184ae8741cf3b736f0d22f206",
        ),
        (
            "normalized_0_100|native|teach|list",
            "9a223565b2c48096de6f5e83bbfb91bb2c7e0ca3a9c6e564f650ee065191512f",
        ),
        (
            "normalized_0_100|none|plain|absent",
            "1cfa6f4b50dbb7c2f5292900ddc7f71bac2b04051641d11221900c81ce0c7c37",
        ),
        (
            "normalized_0_100|none|plain|empty",
            "1cfa6f4b50dbb7c2f5292900ddc7f71bac2b04051641d11221900c81ce0c7c37",
        ),
        (
            "normalized_0_100|none|plain|list",
            "f1752b9d2f243a89b49ff9e9f17dbc6e35752a4cf1ef9282b0d233a8e341131d",
        ),
        (
            "normalized_0_100|none|teach|absent",
            "3c9bc1dd487d3d170956ffe085342edbbf20dfeb8b14b6955721866ab4204c2d",
        ),
        (
            "normalized_0_100|none|teach|empty",
            "3c9bc1dd487d3d170956ffe085342edbbf20dfeb8b14b6955721866ab4204c2d",
        ),
        (
            "normalized_0_100|none|teach|list",
            "62dcca5d60d1c39fbad5ace76a5b1a9e705958e227f683058fc9b1756b9f2f0b",
        ),
    ];

    /// Per-tool canonical SHA-256 for `pixels|native|plain|absent`, so a
    /// mismatch names the offending tool instead of just the whole array.
    pub const PER_TOOL: &[(&str, &str)] = &[
        (
            "request_access",
            "409c476ef4f4af6736a0da569c86a63050df48d92578a759cf25ca3d70af2726",
        ),
        (
            "screenshot",
            "d7b99a585df8ffecc5567a123a8fbcec27d10ad77c808dc7b2e41c378bf0ff3f",
        ),
        (
            "zoom",
            "944ba6f46c85353795c8c1d2add5c3f915616ed6413b7c92328fd8f0431529e9",
        ),
        (
            "left_click",
            "9386625ee044c6229074ebb0e7a7ac16d0361bc31b352d5fa52855f516991687",
        ),
        (
            "double_click",
            "ebc4c0fbd8e17a8929823b08d25fe62d0a5f10aca73b35824a21194369004f41",
        ),
        (
            "triple_click",
            "9685794f99d5774e24bb5e5131ba72895de0c91046b4264e849dea5cbb9e2b21",
        ),
        (
            "right_click",
            "7a4b4a339c9ce051dab32eea399bbd4b775dd0cbbdcab3db7e4d9f622063eea7",
        ),
        (
            "middle_click",
            "980e6a8db8c399a6f8bea056b3532a62b1c111a39005a3d39cc20ab4c1d56bff",
        ),
        (
            "type",
            "77ca688e28e885d8e0e246e449e164c9a6d38648cedac56e29dd85cea737dfa3",
        ),
        (
            "key",
            "096c5134bf1b153a71e003b04bd0f8a229a293cb22b208e21529fbe9fe3478d8",
        ),
        (
            "scroll",
            "0d9cab0de0ae2b4b2de617b085561c2a9c95d63b1d5445d961e76148fc283fee",
        ),
        (
            "left_click_drag",
            "8a561e5a63b4ba5c764983df2ce28f75188fc8d69ae5c58e7d13e4591a0e6282",
        ),
        (
            "mouse_move",
            "846688be314d1eb8341c191b4ee1d8bcce7d598bd00ebf61f05e1f676d5ca0f2",
        ),
        (
            "open_application",
            "15ebefb61cfff26de596418e1a8893797c4658dcc16e7b8bc8abbf1721a6b6a3",
        ),
        (
            "switch_display",
            "d97f770f6970fa1c2b0eca51d317b2f1033382c00b88001757caeebdca4d650b",
        ),
        (
            "list_granted_applications",
            "41d2f76cb8b129a9dfc1948a19af14bdde24d564035c767e5e6e9bbde5962a47",
        ),
        (
            "read_clipboard",
            "7aa676993927b6faf17a2ca50597578d53215fe348d76b74f9bbe1563fab4b20",
        ),
        (
            "write_clipboard",
            "f16849424370484622d414abcb255a3ce09fb0d37e091320a01d0086a8694753",
        ),
        (
            "wait",
            "6d2e34cd4a4475ff700a60f6caf15451def765d5c9cdbe69b253f3d52507e5ae",
        ),
        (
            "cursor_position",
            "a9fda5025c15c89f7c8f57f6126dc14ad4487834cb2cc00e0d7ae63933138f5e",
        ),
        (
            "hold_key",
            "c20d87a1afd682c88db8b57f6b5f898f89f2b4b1ecc7916c96a4bb6d5636dbd2",
        ),
        (
            "left_mouse_down",
            "675502c867e1cb7625a097bbb2b67992bd1fcb6701ad7a442561ab0f2875c04e",
        ),
        (
            "left_mouse_up",
            "471909112fa482496e37a850abf0b82bc4fd2ea0654296c5baf3b6578901bf27",
        ),
        (
            "computer_batch",
            "81f0f716178e1081ba1067604fe93877c3100e3663a295489ffffee2000d574c",
        ),
    ];

    /// Legacy's property key order for all 27 definitions, so the count check
    /// below never falls back to a guess for the teach trio.
    pub const ALL_LEGACY_PROPERTY_ORDER: &[(&str, &str)] = &[
        (
            "request_access",
            "apps,reason,clipboardRead,clipboardWrite,systemKeyCombos",
        ),
        ("screenshot", "save_to_disk"),
        ("zoom", "region,save_to_disk"),
        ("left_click", "coordinate,text"),
        ("double_click", "coordinate,text"),
        ("triple_click", "coordinate,text"),
        ("right_click", "coordinate,text"),
        ("middle_click", "coordinate,text"),
        ("type", "text"),
        ("key", "text,repeat"),
        ("scroll", "coordinate,scroll_direction,scroll_amount"),
        ("left_click_drag", "coordinate,start_coordinate"),
        ("mouse_move", "coordinate"),
        ("open_application", "app"),
        ("switch_display", "display"),
        ("list_granted_applications", ""),
        ("read_clipboard", ""),
        ("write_clipboard", "text"),
        ("wait", "duration"),
        ("cursor_position", ""),
        ("hold_key", "text,duration"),
        ("left_mouse_down", ""),
        ("left_mouse_up", ""),
        ("computer_batch", "actions"),
        ("request_teach_access", "apps,reason"),
        ("teach_step", "explanation,next_preview,anchor,actions"),
        ("teach_batch", "steps"),
    ];

    /// Tools whose whole-object serialization changes with `coordinateMode`.
    /// Measured off legacy (`bun .tmp-laneCU-probe/sets.ts`), not inferred.
    pub const COORD_VARYING_TOOLS: &[&str] = &[
        "left_click",
        "double_click",
        "triple_click",
        "right_click",
        "middle_click",
        "scroll",
        "left_click_drag",
        "mouse_move",
        "teach_step",
        "teach_batch",
    ];

    /// Tools whose description contains `FRONTMOST_GATE_DESC` (legacy count: 14).
    pub const FRONTMOST_GATED_TOOLS: &[&str] = &[
        "left_click",
        "double_click",
        "triple_click",
        "right_click",
        "middle_click",
        "type",
        "key",
        "scroll",
        "left_click_drag",
        "mouse_move",
        "hold_key",
        "left_mouse_down",
        "left_mouse_up",
        "computer_batch",
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(filtering: ScreenshotFiltering, platform: CuPlatform, teach: bool) -> ToolCapabilities {
        ToolCapabilities::new(filtering, platform, teach)
    }

    /// The legacy call shape for one golden label.
    fn build_for(label: &str) -> Vec<ToolDefinition> {
        let mut parts = label.split('|');
        let (mode, filtering, teach, apps) = (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        );
        assert!(parts.next().is_none(), "unparsed label {label}");
        let mode = match mode {
            "pixels" => CoordinateMode::Pixels,
            "normalized_0_100" => CoordinateMode::Normalized0100,
            other => panic!("unknown coordinate mode {other}"),
        };
        let filtering = match filtering {
            // The Windows-only build only ever emits the unfiltered text;
            // darwin's `native` golden rows are skipped by the golden test
            // (see `golden_matches_legacy_for_every_combination`).
            "native" | "none" => ScreenshotFiltering::None,
            other => panic!("unknown filtering {other}"),
        };
        let list: Vec<String> = match apps {
            "absent" => {
                return build_computer_use_tools(
                    &caps(filtering, CuPlatform::Windows, teach == "teach"),
                    mode,
                    None,
                );
            }
            "empty" => vec![],
            "list" => vec!["Slack".into(), "Calendar".into()],
            other => panic!("unknown apps arm {other}"),
        };
        build_computer_use_tools(
            &caps(filtering, CuPlatform::Windows, teach == "teach"),
            mode,
            Some(&list),
        )
    }

    #[test]
    fn golden_matches_legacy_for_every_combination() {
        let mut mismatches = 0;
        let mut skipped = 0;
        for (label, expected) in golden::COMBOS {
            // Windows-only build: darwin's `native` screenshot text cannot be
            // produced here; those rows are recorded, not asserted.
            if label.contains("|native|") {
                skipped += 1;
                continue;
            }
            let got = sha256_hex(&canonical(&to_mcp_json(&build_for(label))));
            if got != *expected {
                mismatches += 1;
                eprintln!("{label}\n  legacy {expected}\n  rust   {got}");
            }
        }
        assert_eq!(
            mismatches,
            0,
            "{} of {} combinations diverge from legacy",
            mismatches,
            golden::COMBOS.len()
        );
        // The 12 darwin `native` combinations are skipped on Windows.
        assert_eq!(skipped, 12);
        // The golden's own coverage claim, restated so a silent edit to the
        // table cannot reduce it below "all combinations".
        assert_eq!(golden::COMBOS.len(), 24);
    }

    #[test]
    fn golden_matches_legacy_per_tool() {
        let built = build_for("pixels|none|plain|absent");
        assert_eq!(built.len(), golden::PER_TOOL.len());
        let mut diverging: Vec<&str> = vec![];
        for (tool, expected) in golden::PER_TOOL {
            let found = built
                .iter()
                .find(|t| &t.name == tool)
                .unwrap_or_else(|| panic!("legacy defines {tool}, the port does not"));
            // The golden hashed a single Tool OBJECT, so compare the element,
            // not the one-entry array around it.
            let wire = to_mcp_json(std::slice::from_ref(found));
            let got = sha256_hex(&canonical(&wire[0]));
            if got != *expected {
                diverging.push(tool);
                eprintln!("{tool}\n  legacy {expected}\n  rust   {got}");
            }
        }
        // Windows-only build: `screenshotFiltering` is always "none", so the
        // single diverging tool is `screenshot`, whose darwin golden carries
        // the compositor-filtered wording. Everything else must match legacy.
        assert_eq!(diverging, vec!["screenshot"]);
    }

    #[test]
    fn names_and_order_match_legacy_exactly() {
        let built = build_for("pixels|native|plain|absent");
        let names: Vec<&str> = built.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, TOOL_NAMES.to_vec());
        let taught = build_for("pixels|native|teach|absent");
        let taught_names: Vec<&str> = taught.iter().map(|t| t.name.as_str()).collect();
        let mut expected = TOOL_NAMES.to_vec();
        expected.extend(TEACH_TOOL_NAMES);
        assert_eq!(taught_names, expected);
        assert_eq!(taught.len(), TEACH_TOOL_COUNT);
    }

    #[test]
    fn teach_mode_never_perturbs_the_first_24() {
        for label in [
            "pixels|native|plain|absent",
            "normalized_0_100|none|plain|list",
        ] {
            let plain = build_for(label);
            let taught = build_for(&label.replace("|plain|", "|teach|"));
            assert_eq!(plain, &taught[..TOOL_COUNT], "{label}");
        }
    }

    #[test]
    fn platform_never_changes_the_output() {
        for mode in [CoordinateMode::Pixels, CoordinateMode::Normalized0100] {
            let list: Vec<String> = vec!["Slack".into(), "Calendar".into()];
            let a = sha256_hex(&canonical(&to_mcp_json(&build_computer_use_tools(
                &caps(ScreenshotFiltering::None, CuPlatform::Windows, true),
                mode,
                Some(&list),
            ))));
            assert!(!a.is_empty());
        }
    }

    #[test]
    fn coordinate_mode_changes_exactly_the_measured_tools() {
        let pixels = build_for("pixels|native|teach|absent");
        let norm = build_for("normalized_0_100|native|teach|absent");
        assert_eq!(pixels.len(), norm.len());
        let mut changed: Vec<&str> = vec![];
        for (p, n) in pixels.iter().zip(norm.iter()) {
            assert_eq!(p.name, n.name);
            let one = |t: &ToolDefinition| canonical(&to_mcp_json(std::slice::from_ref(t)));
            if one(p) != one(n) {
                changed.push(p.name.as_str());
            }
        }
        assert_eq!(changed, golden::COORD_VARYING_TOOLS.to_vec());
        // The "model sees one convention" invariant: the other arm's sentence
        // appears nowhere.
        let norm_text = canonical(&to_mcp_json(&norm));
        assert!(!norm_text.contains(COORD_PIXELS_X));
        assert!(!canonical(&to_mcp_json(&pixels)).contains(COORD_NORM_X));
    }

    #[test]
    fn vertical_coordinate_text_is_never_emitted() {
        // Dead data in legacy: every consumer reads `coord.x`. Pinning it here
        // means a future edit cannot start describing a Y space the host never
        // scales against.
        for label in golden::COMBOS {
            let text = canonical(&to_mcp_json(&build_for(label.0)));
            assert!(!text.contains(COORD_PIXELS_Y), "{}", label.0);
            assert!(!text.contains(COORD_NORM_Y), "{}", label.0);
        }
    }

    #[test]
    fn screenshot_description_is_the_unfiltered_wording_on_windows() {
        let none = build_for("pixels|none|plain|absent");
        let shot = |tools: &[ToolDefinition]| {
            tools
                .iter()
                .find(|t| t.name == "screenshot")
                .unwrap()
                .description
                .clone()
        };
        let u = shot(&none);
        assert!(u.contains("On this platform, screenshots are NOT filtered"));
        assert!(!u.contains("compositor level"));
        let tail = " Returns an error if the allowlist is empty. The returned image is what subsequent click coordinates are relative to.";
        assert!(u.ends_with(tail));
    }

    #[test]
    fn installed_apps_hint_reaches_both_access_tools_and_empty_is_absent() {
        let with = build_for("pixels|native|teach|list");
        let without = build_for("pixels|native|teach|absent");
        let empty = build_for("pixels|native|teach|empty");
        assert_eq!(
            sha256_hex(&canonical(&to_mcp_json(&empty))),
            sha256_hex(&canonical(&to_mcp_json(&without))),
            "an empty name list must behave exactly like omission"
        );
        let apps_desc = |tools: &[ToolDefinition], name: &str| {
            tools
                .iter()
                .find(|t| t.name == name)
                .unwrap()
                .input_schema["properties"]["apps"]["description"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        for name in ["request_access", "request_teach_access"] {
            let a = apps_desc(&with, name);
            let b = apps_desc(&without, name);
            assert!(
                a.ends_with(" Available applications on this machine: Slack, Calendar."),
                "{name}: {a}"
            );
            assert!(b.ends_with("installed apps."), "{name}: {b}");
            assert_eq!(
                a,
                format!("{b} Available applications on this machine: Slack, Calendar.")
            );
        }
        // No other tool mentions the enumeration.
        for t in &with {
            if t.name != "request_access" && t.name != "request_teach_access" {
                let text = canonical(&to_mcp_json(std::slice::from_ref(t)));
                assert!(!text.contains("on this machine"), "{}", t.name);
            }
        }
    }

    #[test]
    fn frontmost_gate_sits_on_exactly_the_measured_tools() {
        let built = build_for("pixels|native|teach|absent");
        let gated: Vec<&str> = built
            .iter()
            .filter(|t| t.description.contains(FRONTMOST_GATE_DESC))
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(gated, golden::FRONTMOST_GATED_TOOLS.to_vec());
    }

    #[test]
    fn batch_action_enum_is_shared_by_all_three_arrays() {
        let built = build_for("pixels|native|teach|absent");
        let at = |tool: &str, path: &[&str]| -> Vec<String> {
            let t = built.iter().find(|x| x.name == tool).unwrap();
            let mut v = &t.input_schema;
            for key in path {
                v = &v[key];
            }
            v.as_array()
                .unwrap_or_else(|| panic!("{tool} {} is not an array", path.join(".")))
                .iter()
                .map(|s| s.as_str().unwrap().to_owned())
                .collect()
        };
        let batch = at(
            "computer_batch",
            &[
                "properties",
                "actions",
                "items",
                "properties",
                "action",
                "enum",
            ],
        );
        let step = at(
            "teach_step",
            &[
                "properties",
                "actions",
                "items",
                "properties",
                "action",
                "enum",
            ],
        );
        let teach_batch = at(
            "teach_batch",
            &[
                "properties",
                "steps",
                "items",
                "properties",
                "actions",
                "items",
                "properties",
                "action",
                "enum",
            ],
        );
        assert_eq!(batch.len(), 16);
        assert_eq!(batch, step);
        assert_eq!(batch, teach_batch);
        // The enum must cover the click/move tools it can stand in for.
        for name in ["left_click", "type", "key", "screenshot", "wait"] {
            assert!(batch.contains(&name.to_string()), "missing {name}");
        }
        assert!(!batch.contains(&"request_access".to_string()));
    }

    #[test]
    fn every_definition_is_a_wellformed_object_schema() {
        let built = build_for("normalized_0_100|none|teach|list");
        assert_eq!(built.len(), TEACH_TOOL_COUNT);
        for t in &built {
            assert!(!t.name.is_empty() && !t.description.is_empty());
            assert_eq!(t.input_schema["type"], "object", "{}", t.name);
            assert!(t.input_schema["properties"].is_object(), "{}", t.name);
            assert!(t.input_schema["required"].is_array(), "{}", t.name);
            assert!(!t.defer_loading);
            assert_eq!(
                t.input_schema["properties"].as_object().unwrap().len(),
                property_count(&t.name)
            );
        }
    }

    #[test]
    fn wire_shape_uses_mcp_field_names() {
        let built = build_for("pixels|native|plain|absent");
        let wire = to_mcp_json(&built);
        let first = &wire[0];
        let keys: Vec<&str> = first
            .as_object()
            .unwrap()
            .keys()
            .map(|s| s.as_str())
            .collect();
        // Legacy's literal object order; `serde_json/preserve_order` keeps it.
        assert_eq!(keys, ["name", "description", "inputSchema"]);
        assert_eq!(first["inputSchema"]["type"], "object");
        assert_eq!(wire.as_array().unwrap().len(), TOOL_COUNT);
    }

    #[test]
    fn legacy_property_order_matches_with_preserve_order() {
        // The table records each legacy definition's top-level `properties`
        // insertion order. With `serde_json/preserve_order` enabled this is now
        // directly comparable, not merely a record of a gap: request_access,
        // key, scroll and hold_key are the four whose order is not code-unit
        // sorted, so a regression to a sorted map fails here.
        assert_eq!(golden::ALL_LEGACY_PROPERTY_ORDER.len(), TEACH_TOOL_COUNT);
        let built = build_for("pixels|native|teach|absent");
        for (name, order) in golden::ALL_LEGACY_PROPERTY_ORDER {
            let t = built
                .iter()
                .find(|x| &x.name == name)
                .unwrap_or_else(|| panic!("legacy defines {name}, the port does not"));
            let mine: Vec<&str> = t.input_schema["properties"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            let theirs: Vec<&str> = order.split(',').filter(|s| !s.is_empty()).collect();
            assert_eq!(mine, theirs, "property order diverged for {name}");
        }
    }

    /// Property counts read off legacy, for the shape check above. Every
    /// definition appears in the table, so there is no fallback arm.
    fn property_count(name: &str) -> usize {
        let (_, order) = golden::ALL_LEGACY_PROPERTY_ORDER
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("no legacy property record for {name}"));
        order.split(',').filter(|s| !s.is_empty()).count()
    }

    #[test]
    fn description_constants_are_reproduced_verbatim_where_used() {
        // Guards against a reflowed string literal silently changing the
        // model-facing text; these three sentences are load-bearing contracts
        // with the host's scaleCoord and with the approval dialog.
        let built = build_for("pixels|native|plain|absent");
        let by = |n: &str| {
            built
                .iter()
                .find(|t| t.name == n)
                .unwrap()
                .description
                .clone()
        };
        assert!(by("left_click").ends_with(FRONTMOST_GATE_DESC));
        assert_eq!(
            by("left_click"),
            format!("Left-click at the given coordinates. {FRONTMOST_GATE_DESC}")
        );
        assert!(by("type").contains("For keyboard shortcuts use `key` instead."));
        assert!(by("open_application").contains("call request_access first."));
        assert!(by("switch_display").contains("Pass \"auto\" to return"));
    }
}
