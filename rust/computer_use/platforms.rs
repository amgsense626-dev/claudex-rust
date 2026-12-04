
//! Port of `src/utils/computerUse/platforms/` — the cross-platform back-end
//! contract (`types.ts`, `index.ts`) and the two adapter objects
//! `executor.ts:317-379` builds on top of it.
//!
//! ## Why this shape
//!
//! Legacy has one interface per capability group (`InputPlatform`,
//! `ScreenshotPlatform`, `DisplayPlatform`, `AppsPlatform`) and a `loadPlatform()`
//! dispatcher that picks a backend by `process.platform`. `executor.ts` then wraps
//! that platform in **two adapter objects**: an inline
//! `apps/display/screenshot/resolvePrepareCapture` shim (`executor.ts:317-355`)
//! and a `getInput()` mapper (`executor.ts:361-379`), so that all 17 executor call
//! sites can say `cu.xxx` / `getInput().xxx` without per-site branching. Those two
//! adapters are the actual behaviour in this file — they translate the MCP
//! executor's expectations onto the narrower platform interface — so they are
//! ported here as [`PlatformHost`] and [`PlatformInput`] and tested directly.
//!
//! Every adapter method delegates to a [`Platform`] trait object; the recorder in
//! [`crate::computer_use::seams`] is what the tests drive it with. The only real
//! back-end left is PowerShell/Win32, described in `win32.rs`; the xdotool/scrot
//! and Swift back-ends were deleted with the non-Windows targets (round 120).

use std::sync::Arc;

use crate::computer_use::seams::{
    AppIdentity, DisplayGeometry, InputSink, InstalledApp, KeyAction, MouseButton,
    PrepareDisplayResult, ResolvePrepareCaptureResult, RunningApp, ScreenshotResult,
    ScrollDirection, WindowDisplays,
};

/// `platforms/types.ts:13-17` — `WindowHandle`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowHandle {
    /// Windows: HWND string (legacy `platforms/types.ts:13-17` also documents the
    /// macOS bundleId and Linux window ID; those back-ends are gone here).
    pub id: String,
    pub pid: i64,
    pub title: String,
    pub exe_path: Option<String>,
}

/// `platforms/types.ts:26-31` — `DisplayInfo`. Note this is *narrower* than
/// `DisplayGeometry`: no origin, and `displayId` mandatory. The adapter fills the
/// gap the way legacy's spread does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlatformDisplayInfo {
    pub width: f64,
    pub height: f64,
    pub scale_factor: Option<f64>,
    pub display_id: Option<i64>,
}

/// `platforms/types.ts:59-74` — Mode A global input, plus Mode B window-bound
/// input (Windows only, optional).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait InputPlatform: Send + Sync {
    fn move_mouse(&self, x: f64, y: f64) -> Result<(), String>;
    fn click(&self, x: f64, y: f64, button: MouseButton) -> Result<(), String>;
    fn type_text(&self, text: &str) -> Result<(), String>;
    fn key(&self, name: &str, action: KeyAction) -> Result<(), String>;
    fn keys(&self, parts: &[String]) -> Result<(), String>;
    fn scroll(&self, amount: f64, direction: ScrollDirection) -> Result<(), String>;
    fn mouse_location(&self) -> Result<(f64, f64), String>;

    /// Mode B. `platforms/types.ts:70-73` — all four are optional in the
    /// interface, so the default is "this backend cannot do window-bound input".
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn send_char(&self, _hwnd: &str, _char: &str) -> Result<(), String> {
        Err(WINDOW_BOUND_UNSUPPORTED.to_owned())
    }
    fn send_key(&self, _hwnd: &str, _vk: i64, _down: bool) -> Result<(), String> {
        Err(WINDOW_BOUND_UNSUPPORTED.to_owned())
    }
    fn send_click(
        &self,
        _hwnd: &str,
        _x: f64,
        _y: f64,
        _button: MouseButton,
    ) -> Result<(), String> {
        Err(WINDOW_BOUND_UNSUPPORTED.to_owned())
    }
    fn send_text(&self, _hwnd: &str, _text: &str) -> Result<(), String> {
        Err(WINDOW_BOUND_UNSUPPORTED.to_owned())
    }
}

/// The message the platform interface produces when a backend has no Mode B.
pub const WINDOW_BOUND_UNSUPPORTED: &str = "window-bound input is not supported here";

/// `platforms/types.ts:80-87`.
pub trait ScreenshotPlatform: Send + Sync {
    /// Full-screen capture. Returns JPEG base64.
    fn capture_screen(&self, display_id: Option<i64>) -> Result<ScreenshotResult, String>;
    fn capture_region(&self, x: f64, y: f64, w: f64, h: f64) -> Result<ScreenshotResult, String>;
    /// `captureWindow?` — `None` models "this backend has no window capture".
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn capture_window(&self, _hwnd: &str) -> Result<Option<ScreenshotResult>, String> {
        Ok(None)
    }
}

/// `platforms/types.ts:93-96`.
pub trait DisplayPlatform: Send + Sync {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn list_all(&self) -> Vec<PlatformDisplayInfo>;
    fn get_size(&self, display_id: Option<i64>) -> PlatformDisplayInfo;
}

/// `platforms/types.ts:102-108`.
pub trait AppsPlatform: Send + Sync {
    fn list_running(&self) -> Vec<WindowHandle>;
    fn list_installed(&self) -> Result<Vec<crate::computer_use::seams::InstalledApp>, String>;
    fn open(&self, name: &str) -> Result<(), String>;
    fn get_frontmost_app(&self) -> Option<FrontmostApp>;
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn find_window_by_title(&self, title: &str) -> Option<WindowHandle>;
}

/// `platforms/types.ts:39-42` — `FrontmostAppInfo` (`{id, appName}`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrontmostApp {
    pub id: String,
    pub app_name: String,
}

/// `platforms/index.ts:10-15` — the four groups one backend implements.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct Platform {
    pub input: Arc<dyn InputPlatform>,
    pub screenshot: Arc<dyn ScreenshotPlatform>,
    pub display: Arc<dyn DisplayPlatform>,
    pub apps: Arc<dyn AppsPlatform>,
    /// `platforms/win32.ts:144` — `getBoundHwnd()`. Present as a field so the
    /// executor's frontmost branch is uniform; the win32 back-end supplies
    /// [`crate::computer_use::win32::get_bound_hwnd`].
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub bound_hwnd: fn() -> Option<i64>,
    /// `platforms/index.ts:33` — the unsupported-platform error text needs the
    /// raw platform string.
    pub name: &'static str,
}

impl Platform {
    /// `platforms/index.ts:19-37` — the dispatcher's error, verbatim.
    pub fn unsupported_message(platform: &str) -> String {
        format!("Computer Use not supported on {platform}")
    }
}

/// `platforms/index.ts:19-37` — `loadPlatform()`. Legacy `switch`es on
/// `process.platform`; this crate is Windows-only (`main.rs` carries a
/// `compile_error!` for every other target), so `win32` — whose concrete
/// back-end is [`crate::computer_use::win32::windows_platform`] — is the only
/// arm, and every other name gets legacy's verbatim unsupported-platform error.
/// The darwin and linux back-ends were deleted with the non-Windows targets
/// (round 120) rather than left compiled and unselectable.
///
/// The `shell` is the [`crate::computer_use::seams::Shell`] the executor owns;
/// legacy reaches a module-global `ps()`/`Bun.spawnSync`, so the Rust port must
/// take the seam as an argument rather than construct it.
pub fn load_platform(
    platform: &str,
    shell: Arc<dyn crate::computer_use::seams::Shell>,
) -> Result<Platform, String> {
    match platform {
        "win32" => Ok(crate::computer_use::win32::windows_platform(shell)),
        other => Err(Platform::unsupported_message(other)),
    }
}

// ---------------------------------------------------------------------------
// executor.ts:317-355 — the `cu` shim
// ---------------------------------------------------------------------------

/// `executor.ts:317-355`. Legacy's `const cu = cuNative ?? { apps: {...}, display:
/// {...}, screenshot: {...}, resolvePrepareCapture: ... }` object literal, method
/// by method. The non-obvious mappings are all preserved and each carries its
/// source line:
///
/// - `prepareDisplay` / `unhide` are **no-ops** on this path (`:319`, `:334`) —
///   there is no compositor-level hide on Windows/Linux.
/// - `previewHideSet` returns `[]` (`:320`).
/// - `findWindowDisplays` maps every requested id onto display `[0]` (`:321`).
/// - `appUnderPoint` is answered with the *frontmost* app (`:322-325`) — the
///   platform interface has no hit-test.
/// - `listInstalled` renames `id` -> `bundleId` (`:326-328`).
/// - `iconDataUrl` is always `null` (`:329`).
/// - `listRunning` maps a `WindowHandle`'s **title** into `displayName` (`:330-332`).
/// - `display.getSize` defaults `scaleFactor` to 1 and `displayId` to 0 (`:337-340`).
/// - `screenshot.captureExcluding(...args)` passes `args[4]` through as the
///   display id — the 5th positional argument, exactly as the source indexes it
///   (`:344`).
/// - `captureRegion(_, x, y, w, h, ...)` **discards the first argument** (the
///   allow-list, which this path cannot honour) and the output dimensions
///   (`:345-347`).
/// - `resolvePrepareCapture` fills `hidden: []` and `displayId: displayId ?? 0`
///   (`:348-354`).
pub struct PlatformHost {
    platform: Arc<Platform>,
}

impl PlatformHost {
    pub fn new(platform: Arc<Platform>) -> Self {
        Self { platform }
    }
}

// `ComputerUseHost` is provided by the blanket impl in `seams.rs` (PlatformHost
// implements both of its supertraits), so it is not implemented here.

impl crate::computer_use::seams::ScreenCapture for PlatformHost {
    fn capture_excluding(
        &self,
        _allowed: &[String],
        _quality: f64,
        _target_width: f64,
        _target_height: f64,
        display_id: Option<i64>,
    ) -> Result<ScreenshotResult, String> {
        // `:344` — `platform.screenshot.captureScreen(args[4])`.
        self.platform.screenshot.capture_screen(display_id)
    }

    fn capture_region(
        &self,
        _allowed: &[String],
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        _out_width: f64,
        _out_height: f64,
        _quality: f64,
        _display_id: Option<i64>,
    ) -> Result<ScreenshotResult, String> {
        // `:345-347` — `_a` (allow-list) and every argument past `h` dropped.
        self.platform.screenshot.capture_region(x, y, w, h)
    }

    fn resolve_prepare_capture(
        &self,
        _allowed: &[String],
        _host: &str,
        _quality: f64,
        _target_width: f64,
        _target_height: f64,
        display_id: Option<i64>,
        _auto_resolve: bool,
        _do_hide: Option<bool>,
    ) -> Result<ResolvePrepareCaptureResult, String> {
        // `:348-354`.
        let shot = self.platform.screenshot.capture_screen(display_id)?;
        Ok(ResolvePrepareCaptureResult {
            shot,
            hidden: Vec::new(),
            activated: None,
            display_id: display_id.unwrap_or(0),
        })
    }
}

impl crate::computer_use::seams::NativeSurface for PlatformHost {
    fn drain_main_run_loop(&self) {
        // No CFRunLoop off macOS. `drainRunLoop` never starts the pump either,
        // so this is never called; it exists because the trait requires it.
    }

    fn display_size(&self, display_id: Option<i64>) -> Result<DisplayGeometry, String> {
        // `:336-340` — `{...d, scaleFactor: d.scaleFactor ?? 1, displayId: d.displayId ?? 0}`.
        let d = self.platform.display.get_size(display_id);
        Ok(DisplayGeometry {
            display_id: d.display_id.unwrap_or(0),
            width: d.width,
            height: d.height,
            scale_factor: d.scale_factor.unwrap_or(1.0),
            origin_x: 0.0,
            origin_y: 0.0,
        })
    }

    fn list_displays(&self) -> Result<Vec<DisplayGeometry>, String> {
        // `:341` — passed straight through, so the same `?? 1 / ?? 0` filling
        // does *not* happen on this path in legacy either (it returns the raw
        // `DisplayInfo[]`). Reproduced: origins default to zero because
        // `DisplayInfo` has none.
        Ok(self
            .platform
            .display
            .list_all()
            .into_iter()
            .map(|d| DisplayGeometry {
                display_id: d.display_id.unwrap_or(0),
                width: d.width,
                height: d.height,
                scale_factor: d.scale_factor.unwrap_or(1.0),
                origin_x: 0.0,
                origin_y: 0.0,
            })
            .collect())
    }

    fn prepare_display(
        &self,
        _allowlist: &[String],
        _host: &str,
        _display_id: Option<i64>,
    ) -> Result<PrepareDisplayResult, String> {
        // `:319` — `async () => ({activated: '', hidden: []})`.
        Ok(PrepareDisplayResult::default())
    }

    fn preview_hide_set(
        &self,
        _allowlist: &[String],
        _display_id: Option<i64>,
    ) -> Result<Vec<AppIdentity>, String> {
        // `:320`.
        Ok(Vec::new())
    }

    fn find_window_displays(&self, bundle_ids: &[String]) -> Result<Vec<WindowDisplays>, String> {
        // `:321` — `ids.map(b => ({bundleId: b, displayIds: [0]}))`.
        Ok(bundle_ids
            .iter()
            .map(|id| WindowDisplays {
                bundle_id: id.clone(),
                display_ids: vec![0],
            })
            .collect())
    }

    fn app_under_point(&self, _x: f64, _y: f64) -> Result<Option<AppIdentity>, String> {
        // `:322-325`.
        Ok(self
            .platform
            .apps
            .get_frontmost_app()
            .map(|info| AppIdentity {
                bundle_id: info.id,
                display_name: info.app_name,
            }))
    }

    fn list_installed(&self) -> Result<Vec<InstalledApp>, String> {
        // `:326-328` — `id` renamed to `bundleId`.
        self.platform.apps.list_installed()
    }

    fn icon_data_url(&self, _path: &str) -> Option<String> {
        // `:329` — `() => null`.
        None
    }

    fn list_running(&self) -> Result<Vec<RunningApp>, String> {
        // `:330-332` — `{bundleId: w.id, displayName: w.title}`.
        Ok(self
            .platform
            .apps
            .list_running()
            .into_iter()
            .map(|w| RunningApp {
                bundle_id: w.id,
                display_name: w.title,
                pid: None,
            })
            .collect())
    }

    fn open_app(&self, bundle_id: &str) -> Result<(), String> {
        // `:333`.
        self.platform.apps.open(bundle_id)
    }

    fn unhide(&self, _bundle_ids: &[String]) -> Result<(), String> {
        // `:334`.
        Ok(())
    }

    fn check_accessibility(&self) -> bool {
        // `hostAdapter.ts:47` gates the TCC probe on darwin, so this path is
        // unreachable in legacy too; true is what `ensureOsPermissions` returns
        // for a non-darwin host.
        true
    }

    fn check_screen_recording(&self) -> bool {
        // Same reasoning as `check_accessibility`.
        true
    }

    fn register_escape(&self, _on_escape: Arc<dyn Fn() + Send + Sync>) -> bool {
        // `escHotkey.ts:26` — off-darwin never reaches the host at all.
        false
    }

    fn unregister_hotkey(&self) -> Result<(), String> {
        Ok(())
    }

    fn notify_expected_escape(&self) {}
}

// ---------------------------------------------------------------------------
// executor.ts:361-379 — the getInput() mapper
// ---------------------------------------------------------------------------

/// `executor.ts:361-379` — the non-darwin arm of `getInput()`, which presents a
/// [`Platform`] as an [`InputSink`]. Two mappings are load-bearing quirks of the
/// source:
///
/// - `mouseButton(btn, action, count)` calls `platform.click(0, 0, btn)`.
///   Coordinates are hardcoded to `(0, 0)` because "real coords handled by caller
///   via moveMouse" (`:370`); the click therefore happens at wherever `moveMouse`
///   last put the cursor, and on a bound HWND the coordinates are window-relative
///   and ignored anyway.
/// - `getFrontmostAppInfo()` maps `{id, appName}` -> `{bundleId, appName}` and
///   returns `null` when there is no frontmost app (`:373-376`).
pub struct PlatformInput {
    platform: Arc<Platform>,
}

impl PlatformInput {
    pub fn new(platform: Arc<Platform>) -> Self {
        Self { platform }
    }
}

impl InputSink for PlatformInput {
    fn move_mouse(&self, x: f64, y: f64, _animated: bool) -> Result<(), String> {
        // `:365` — the `_animated` flag is dropped: the platform interface has no
        // animated move, and `moveAndSettle` always passes `false` anyway.
        self.platform.input.move_mouse(x, y)
    }

    fn key(&self, name: &str, action: KeyAction) -> Result<(), String> {
        self.platform.input.key(name, action)
    }

    fn keys(&self, parts: &[String]) -> Result<(), String> {
        self.platform.input.keys(parts)
    }

    fn mouse_location(&self) -> Result<(f64, f64), String> {
        self.platform.input.mouse_location()
    }

    fn mouse_button(
        &self,
        button: MouseButton,
        _action: crate::computer_use::seams::ButtonAction,
        _click_count: u32,
    ) -> Result<(), String> {
        // `:369-370`.
        self.platform.input.click(0.0, 0.0, button)
    }

    fn mouse_scroll(&self, amount: f64, direction: ScrollDirection) -> Result<(), String> {
        self.platform.input.scroll(amount, direction)
    }

    fn type_text(&self, text: &str) -> Result<(), String> {
        self.platform.input.type_text(text)
    }

    fn frontmost_app(
        &self,
    ) -> Result<Option<crate::computer_use::seams::FrontmostAppInfo>, String> {
        Ok(self.platform.apps.get_frontmost_app().map(|info| {
            crate::computer_use::seams::FrontmostAppInfo {
                bundle_id: info.id,
                app_name: info.app_name,
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_use::seams::{
        ButtonAction, InstalledApp as SeamInstalledApp, ScreenshotResult as SeamShot,
    };
    use crate::computer_use::seams::{ComputerUseHost, NativeSurface};
    use std::sync::Mutex;

    // ── a recording platform backend ───────────────────────────────────────

    #[derive(Default)]
    struct Script {
        calls: Mutex<Vec<String>>,
        displays: Vec<PlatformDisplayInfo>,
        running: Vec<WindowHandle>,
        installed: Vec<SeamInstalledApp>,
        frontmost: Option<FrontmostApp>,
        shot: SeamShot,
    }

    impl Script {
        fn log(&self, line: &str) {
            self.calls.lock().unwrap().push(line.to_owned());
        }
        fn trace(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    struct Backend(Arc<Script>);

    impl InputPlatform for Backend {
        fn move_mouse(&self, x: f64, y: f64) -> Result<(), String> {
            self.0.log(&format!("input.moveMouse({x}, {y})"));
            Ok(())
        }
        fn click(&self, x: f64, y: f64, button: MouseButton) -> Result<(), String> {
            self.0
                .log(&format!("input.click({x}, {y}, {})", button.as_str()));
            Ok(())
        }
        fn type_text(&self, text: &str) -> Result<(), String> {
            self.0.log(&format!("input.typeText({text:?})"));
            Ok(())
        }
        fn key(&self, name: &str, action: KeyAction) -> Result<(), String> {
            self.0
                .log(&format!("input.key({name:?}, {:?})", action.as_str()));
            Ok(())
        }
        fn keys(&self, parts: &[String]) -> Result<(), String> {
            self.0.log(&format!("input.keys({:?})", parts));
            Ok(())
        }
        fn scroll(&self, amount: f64, direction: ScrollDirection) -> Result<(), String> {
            self.0
                .log(&format!("input.scroll({amount}, {:?})", direction.as_str()));
            Ok(())
        }
        fn mouse_location(&self) -> Result<(f64, f64), String> {
            self.0.log("input.mouseLocation()");
            Ok((7.0, 9.0))
        }
    }

    impl ScreenshotPlatform for Backend {
        fn capture_screen(&self, display_id: Option<i64>) -> Result<SeamShot, String> {
            self.0
                .log(&format!("screenshot.captureScreen({display_id:?})"));
            Ok(self.0.shot.clone())
        }
        fn capture_region(&self, x: f64, y: f64, w: f64, h: f64) -> Result<SeamShot, String> {
            self.0
                .log(&format!("screenshot.captureRegion({x}, {y}, {w}, {h})"));
            Ok(self.0.shot.clone())
        }
    }

    impl DisplayPlatform for Backend {
        fn list_all(&self) -> Vec<PlatformDisplayInfo> {
            self.0.log("display.listAll()");
            self.0.displays.clone()
        }
        fn get_size(&self, display_id: Option<i64>) -> PlatformDisplayInfo {
            self.0.log(&format!("display.getSize({display_id:?})"));
            self.0
                .displays
                .iter()
                .find(|d| display_id.is_none() || d.display_id == display_id)
                .copied()
                .unwrap_or_default()
        }
    }

    impl AppsPlatform for Backend {
        fn list_running(&self) -> Vec<WindowHandle> {
            self.0.log("apps.listRunning()");
            self.0.running.clone()
        }
        fn list_installed(&self) -> Result<Vec<SeamInstalledApp>, String> {
            self.0.log("apps.listInstalled()");
            Ok(self.0.installed.clone())
        }
        fn open(&self, name: &str) -> Result<(), String> {
            self.0.log(&format!("apps.open({name:?})"));
            Ok(())
        }
        fn get_frontmost_app(&self) -> Option<FrontmostApp> {
            self.0.log("apps.getFrontmostApp()");
            self.0.frontmost.clone()
        }
        fn find_window_by_title(&self, title: &str) -> Option<WindowHandle> {
            self.0.log(&format!("apps.findWindowByTitle({title:?})"));
            self.0
                .running
                .iter()
                .find(|w| w.title.contains(title))
                .cloned()
        }
    }

    fn no_bound() -> Option<i64> {
        None
    }

    fn platform(script: Arc<Script>) -> Arc<Platform> {
        let backend = Arc::new(Backend(Arc::clone(&script)));
        Arc::new(Platform {
            input: backend.clone(),
            screenshot: backend.clone(),
            display: backend.clone(),
            apps: backend,
            bound_hwnd: no_bound,
            name: "test",
        })
    }

    fn host(script: Arc<Script>) -> Arc<dyn ComputerUseHost> {
        Arc::new(PlatformHost::new(platform(script)))
    }

    fn input(script: Arc<Script>) -> Arc<dyn InputSink> {
        Arc::new(PlatformInput::new(platform(script)))
    }

    // ── dispatcher ─────────────────────────────────────────────────────────

    #[test]
    fn unsupported_platform_message_is_verbatim() {
        // `platforms/index.ts:33`.
        assert_eq!(
            Platform::unsupported_message("freebsd"),
            "Computer Use not supported on freebsd"
        );
    }

    // ── PlatformHost ───────────────────────────────────────────────────────

    #[test]
    fn capture_excluding_forwards_only_the_display_id() {
        // `:344` — `args[4]`.
        let script = Arc::new(Script::default());
        let h = host(script.clone());
        let out = crate::computer_use::seams::ScreenCapture::capture_excluding(
            &*h,
            &["com.foo".to_owned()],
            0.75,
            1568.0,
            980.0,
            Some(2),
        )
        .unwrap();
        assert_eq!(out, script.shot.clone());
        assert_eq!(script.trace(), vec!["screenshot.captureScreen(Some(2))"]);
    }

    #[test]
    fn capture_region_drops_the_allow_list_and_the_output_size() {
        // `:345-347`.
        let script = Arc::new(Script::default());
        let h = host(script.clone());
        crate::computer_use::seams::ScreenCapture::capture_region(
            &*h,
            &["com.foo".to_owned()],
            10.0,
            20.0,
            30.0,
            40.0,
            999.0,
            888.0,
            0.75,
            Some(1),
        )
        .unwrap();
        assert_eq!(
            script.trace(),
            vec!["screenshot.captureRegion(10, 20, 30, 40)"]
        );
    }

    #[test]
    fn resolve_prepare_capture_fills_the_two_missing_fields() {
        // `:348-354` — `hidden: []`, `displayId: displayId ?? 0`.
        let script = Arc::new(Script::default());
        let h = host(script);
        let out = crate::computer_use::seams::ScreenCapture::resolve_prepare_capture(
            &*h,
            &[],
            "host",
            0.75,
            100.0,
            100.0,
            Some(3),
            true,
            Some(false),
        )
        .unwrap();
        assert_eq!(out.display_id, 3);
        assert!(out.hidden.is_empty());
        assert_eq!(out.activated, None);

        let h2 = host(Arc::new(Script::default()));
        let out2 = crate::computer_use::seams::ScreenCapture::resolve_prepare_capture(
            &*h2,
            &[],
            "host",
            0.75,
            100.0,
            100.0,
            None,
            true,
            None,
        )
        .unwrap();
        assert_eq!(out2.display_id, 0, "`displayId ?? 0`");
    }

    #[test]
    fn display_size_defaults_scale_factor_and_id() {
        // `:337-340` — a backend that reports neither gets 1 and 0.
        let mut script = Script::default();
        script.displays = vec![PlatformDisplayInfo {
            width: 1280.0,
            height: 800.0,
            scale_factor: None,
            display_id: None,
        }];
        let script = Arc::new(script);
        let h = host(script);
        let d = crate::computer_use::seams::NativeSurface::display_size(&*h, None).unwrap();
        assert_eq!(d.scale_factor, 1.0);
        assert_eq!(d.display_id, 0);
        assert_eq!((d.width, d.height), (1280.0, 800.0));
    }

    #[test]
    fn display_size_keeps_an_explicit_scale_factor() {
        let mut script = Script::default();
        script.displays = vec![PlatformDisplayInfo {
            width: 1440.0,
            height: 900.0,
            scale_factor: Some(2.0),
            display_id: Some(4),
        }];
        let h = host(Arc::new(script));
        let d = crate::computer_use::seams::NativeSurface::display_size(&*h, Some(4)).unwrap();
        assert_eq!((d.scale_factor, d.display_id), (2.0, 4));
    }

    #[test]
    fn prepare_display_and_unhide_are_no_ops_and_preview_hide_set_is_empty() {
        // `:319`, `:320`, `:334` — no compositor-level hide off macOS.
        let script = Arc::new(Script::default());
        let h = host(script.clone());
        let n: &dyn crate::computer_use::seams::NativeSurface = &*h;
        let prepared = n.prepare_display(&["a".to_owned()], "host", None).unwrap();
        assert_eq!(prepared.activated, "");
        assert!(prepared.hidden.is_empty());
        assert!(n.preview_hide_set(&[], None).unwrap().is_empty());
        assert!(n.unhide(&["x".to_owned()]).is_ok());
        // None of them reach the backend.
        assert!(script.trace().is_empty());
    }

    #[test]
    fn find_window_displays_maps_every_id_onto_display_zero() {
        // `:321`.
        let h = host(Arc::new(Script::default()));
        let out =
            NativeSurface::find_window_displays(&*h, &["a".to_owned(), "b".to_owned()]).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].bundle_id, "a");
        assert_eq!(out[0].display_ids, vec![0]);
        assert_eq!(out[1].bundle_id, "b");
    }

    #[test]
    fn app_under_point_answers_with_the_frontmost_app() {
        // `:322-325` — the platform interface has no hit-test.
        let mut script = Script::default();
        script.frontmost = Some(FrontmostApp {
            id: "notepad.exe".to_owned(),
            app_name: "Notepad".to_owned(),
        });
        let script = Arc::new(script);
        let h = host(script.clone());
        let out = NativeSurface::app_under_point(&*h, 10.0, 20.0).unwrap();
        assert_eq!(
            out,
            Some(AppIdentity {
                bundle_id: "notepad.exe".to_owned(),
                display_name: "Notepad".to_owned()
            })
        );
        assert_eq!(script.trace(), vec!["apps.getFrontmostApp()"]);

        // And null when there is none.
        let h2 = host(Arc::new(Script::default()));
        assert_eq!(
            NativeSurface::app_under_point(&*h2, 1.0, 1.0).unwrap(),
            None
        );
    }

    #[test]
    fn list_installed_passes_the_platform_apps_through() {
        // `:326-328` — the `id` -> `bundleId` rename happens in the platform
        // back-end, so the adapter is a straight delegation.
        let mut script = Script::default();
        script.installed = vec![SeamInstalledApp {
            bundle_id: "cmd".to_owned(),
            display_name: "Command Prompt".to_owned(),
            path: "C:\\Windows\\System32\\cmd.exe".to_owned(),
        }];
        let script = Arc::new(script);
        let h = host(script.clone());
        let out = NativeSurface::list_installed(&*h).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].bundle_id, "cmd");
        assert_eq!(script.trace(), vec!["apps.listInstalled()"]);
    }

    #[test]
    fn icon_data_url_is_always_null() {
        // `:329`.
        let h = host(Arc::new(Script::default()));
        assert_eq!(NativeSurface::icon_data_url(&*h, "C:\\x"), None);
    }

    #[test]
    fn list_running_maps_window_title_to_display_name() {
        // `:330-332` — `bundleId: w.id`, `displayName: w.title`.
        let mut script = Script::default();
        script.running = vec![
            WindowHandle {
                id: "196622".to_owned(),
                pid: 4242,
                title: "Untitled - Notepad".to_owned(),
                exe_path: None,
            },
            WindowHandle {
                id: "65540".to_owned(),
                pid: 99,
                title: "Settings".to_owned(),
                exe_path: Some("C:\\explorer.exe".to_owned()),
            },
        ];
        let h = host(Arc::new(script));
        let out = NativeSurface::list_running(&*h).unwrap();
        assert_eq!(out[0].bundle_id, "196622");
        assert_eq!(out[0].display_name, "Untitled - Notepad");
        assert_eq!(out[1].display_name, "Settings");
        assert_eq!(out[0].pid, None, "the shim drops pid, as the source does");
    }

    #[test]
    fn open_app_delegates() {
        // `:333`.
        let script = Arc::new(Script::default());
        let h = host(script.clone());
        NativeSurface::open_app(&*h, "notepad").unwrap();
        assert_eq!(script.trace(), vec!["apps.open(\"notepad\")"]);
    }

    #[test]
    fn list_displays_carries_the_backend_shape() {
        // `:341`.
        let mut script = Script::default();
        script.displays = vec![
            PlatformDisplayInfo {
                width: 1920.0,
                height: 1080.0,
                scale_factor: None,
                display_id: Some(0),
            },
            PlatformDisplayInfo {
                width: 2560.0,
                height: 1440.0,
                scale_factor: Some(1.5),
                display_id: Some(1),
            },
        ];
        let script = Arc::new(script);
        let h = host(script.clone());
        let out = NativeSurface::list_displays(&*h).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].scale_factor, 1.5);
        assert_eq!(out[0].scale_factor, 1.0, "?? 1 filling");
        assert_eq!(script.trace(), vec!["display.listAll()"]);
    }

    #[test]
    fn escape_registration_is_false_off_darwin() {
        // `escHotkey.ts:26` is the real gate; the shim reports the same.
        let h = host(Arc::new(Script::default()));
        assert!(!NativeSurface::register_escape(&*h, Arc::new(|| {})));
    }

    // ── PlatformInput ──────────────────────────────────────────────────────

    #[test]
    fn input_mapper_forwards_the_simple_methods() {
        let script = Arc::new(Script::default());
        let s = input(script.clone());
        s.move_mouse(3.0, 4.0, true).unwrap();
        s.key("a", KeyAction::Release).unwrap();
        s.keys(&["ctrl".to_owned(), "c".to_owned()]).unwrap();
        s.mouse_scroll(-2.0, ScrollDirection::Horizontal).unwrap();
        s.type_text("hi").unwrap();
        assert_eq!(
            script.trace(),
            vec![
                "input.moveMouse(3, 4)",
                "input.key(\"a\", \"release\")",
                "input.keys([\"ctrl\", \"c\"])",
                "input.scroll(-2, \"horizontal\")",
                "input.typeText(\"hi\")",
            ]
        );
    }

    #[test]
    fn mouse_button_clicks_at_the_origin_and_ignores_action_and_count() {
        // `:369-370`'s `p.click(0, 0, btn)` with the `// simplified` comment.
        let script = Arc::new(Script::default());
        let s = input(script.clone());
        s.mouse_button(MouseButton::Right, ButtonAction::Click, 3)
            .unwrap();
        assert_eq!(script.trace(), vec!["input.click(0, 0, right)"]);
    }

    #[test]
    fn input_frontmost_renames_id_to_bundle_id() {
        // `:373-376`.
        let mut script = Script::default();
        script.frontmost = Some(FrontmostApp {
            id: "C:\\a.exe".to_owned(),
            app_name: "a".to_owned(),
        });
        let s = input(Arc::new(script));
        assert_eq!(
            s.frontmost_app().unwrap(),
            Some(crate::computer_use::seams::FrontmostAppInfo {
                bundle_id: "C:\\a.exe".to_owned(),
                app_name: "a".to_owned()
            })
        );

        let s2 = input(Arc::new(Script::default()));
        assert_eq!(s2.frontmost_app().unwrap(), None);
    }

    #[test]
    fn input_mouse_location_is_the_backends() {
        let script = Arc::new(Script::default());
        let s = input(script);
        assert_eq!(s.mouse_location().unwrap(), (7.0, 9.0));
    }

    #[test]
    fn mode_b_defaults_to_unsupported() {
        // `platforms/types.ts:70-73` — all four are optional.
        struct Bare;
        impl InputPlatform for Bare {
            fn move_mouse(&self, _x: f64, _y: f64) -> Result<(), String> {
                Ok(())
            }
            fn click(&self, _x: f64, _y: f64, _b: MouseButton) -> Result<(), String> {
                Ok(())
            }
            fn type_text(&self, _t: &str) -> Result<(), String> {
                Ok(())
            }
            fn key(&self, _n: &str, _a: KeyAction) -> Result<(), String> {
                Ok(())
            }
            fn keys(&self, _p: &[String]) -> Result<(), String> {
                Ok(())
            }
            fn scroll(&self, _a: f64, _d: ScrollDirection) -> Result<(), String> {
                Ok(())
            }
            fn mouse_location(&self) -> Result<(f64, f64), String> {
                Ok((0.0, 0.0))
            }
        }
        let bare = Bare;
        assert_eq!(
            bare.send_char("1", "a").unwrap_err(),
            "window-bound input is not supported here"
        );
        assert!(bare.send_key("1", 0x41, true).is_err());
        assert!(bare.send_click("1", 0.0, 0.0, MouseButton::Left).is_err());
        assert!(bare.send_text("1", "x").is_err());
    }

    #[test]
    fn window_capture_default_is_none() {
        struct Bare;
        impl ScreenshotPlatform for Bare {
            fn capture_screen(&self, _d: Option<i64>) -> Result<SeamShot, String> {
                Ok(SeamShot::default())
            }
            fn capture_region(
                &self,
                _x: f64,
                _y: f64,
                _w: f64,
                _h: f64,
            ) -> Result<SeamShot, String> {
                Ok(SeamShot::default())
            }
        }
        assert_eq!(Bare.capture_window("1").unwrap(), None);
    }

    #[test]
    fn bound_hwnd_is_exposed_through_the_platform() {
        // `executor.ts:739` reaches `getBoundHwnd()`; the Port struct carries it
        // as a function pointer so it needs no allocation.
        let p = platform(Arc::new(Script::default()));
        assert_eq!((p.bound_hwnd)(), None);
        assert_eq!(p.name, "test");
    }

    #[allow(dead_code)]
    fn _install_shape(app: InstalledApp) -> InstalledApp {
        // Compile-time check that the shared InstalledApp type is the one the
        // executor returns.
        app
    }
}
