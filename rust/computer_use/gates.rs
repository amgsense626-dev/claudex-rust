
//! Port of `src/utils/computerUse/gates.ts`.
//!
//! The runtime switchboard for the computer-use surface: one GrowthBook JSON
//! feature (`tengu_malort_pedway`) holds the master enable plus six independent
//! sub-gates plus the coordinate convention. Three behaviours of the legacy
//! file are load-bearing and are reproduced exactly:
//!
//! 1. `readConfig()` **spreads** the fetched value over the defaults
//!    (`gates.ts:26-34`), so a partial JSON like `{"enabled": true}` inherits
//!    the rest rather than yielding `undefined` fields. The generic on
//!    `getDynamicConfig` is a type assertion, not a validator.
//! 2. `getChicagoEnabled()` and `hasRequiredSubscription()` are **hardcoded
//!    `true`** in the shipped fork (`gates.ts:39-45`) — the subscription check
//!    body was replaced by the ant-bypass. Not a Rust simplification: that is
//!    what the spec says.
//! 3. The coordinate mode is **frozen at first read** (`gates.ts:52-59`),
//!    because tool descriptions and click scaling must agree for the lifetime
//!    of a session even if GrowthBook flips mid-turn.

use std::sync::{Mutex, OnceLock};

/// `gates.ts:7-10` — the config shape: the six `CuSubGates` booleans plus
/// `enabled` and `coordinateMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChicagoConfig {
    pub enabled: bool,
    pub pixel_validation: bool,
    pub clipboard_paste_multiline: bool,
    pub mouse_animation: bool,
    pub hide_before_action: bool,
    pub auto_target_display: bool,
    pub clipboard_guard: bool,
    pub coordinate_mode: CoordinateMode,
}

/// `types.ts:81` — `"pixels" | "normalized_0_100"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoordinateMode {
    #[default]
    Pixels,
    Normalized0100,
}

impl CoordinateMode {
    /// The wire string the GrowthBook JSON uses.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pixels => "pixels",
            Self::Normalized0100 => "normalized_0_100",
        }
    }

    /// Parse a GrowthBook `coordinateMode` value. Legacy has no validator, so
    /// an unrecognised string would flow through as whatever the provider
    /// returned; the only values with a defined meaning are the two wire
    /// strings, so anything else falls back to the default (`gates.ts:20`).
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pixels" => Some(Self::Pixels),
            "normalized_0_100" => Some(Self::Normalized0100),
            _ => None,
        }
    }
}

/// `gates.ts:12-21`.
pub const DEFAULTS: ChicagoConfig = ChicagoConfig {
    enabled: true,
    pixel_validation: false,
    clipboard_paste_multiline: true,
    mouse_animation: true,
    hide_before_action: true,
    auto_target_display: true,
    clipboard_guard: true,
    coordinate_mode: CoordinateMode::Pixels,
};

/// The six kill switches a caller consumes (`CuSubGates`, `types.ts:87-119`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CuSubGates {
    /// 9×9 exact-byte staleness guard before click.
    pub pixel_validation: bool,
    /// Route multi-line `type` through the clipboard fast path.
    pub clipboard_paste_multiline: bool,
    /// Ease-out-cubic mouse glide instead of teleport.
    pub mouse_animation: bool,
    /// Pre-action hide + defocus sequence.
    pub hide_before_action: bool,
    /// Auto-resolve the target display before each screenshot.
    pub auto_target_display: bool,
    /// Stash+clear the clipboard while a tier-"click" app is frontmost.
    pub clipboard_guard: bool,
}

impl CuSubGates {
    /// `ALL_SUB_GATES_ON` (`subGates.ts:3-10`).
    pub const ALL_ON: CuSubGates = CuSubGates {
        pixel_validation: true,
        clipboard_paste_multiline: true,
        mouse_animation: true,
        hide_before_action: true,
        auto_target_display: true,
        clipboard_guard: true,
    };

    /// `ALL_SUB_GATES_OFF` (`subGates.ts:12-19`).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const ALL_OFF: CuSubGates = CuSubGates {
        pixel_validation: false,
        clipboard_paste_multiline: false,
        mouse_animation: false,
        hide_before_action: false,
        auto_target_display: false,
        clipboard_guard: false,
    };
}

impl ChicagoConfig {
    pub fn sub_gates(&self) -> CuSubGates {
        CuSubGates {
            pixel_validation: self.pixel_validation,
            clipboard_paste_multiline: self.clipboard_paste_multiline,
            mouse_animation: self.mouse_animation,
            hide_before_action: self.hide_before_action,
            auto_target_display: self.auto_target_display,
            clipboard_guard: self.clipboard_guard,
        }
    }
}

/// The GrowthBook read, injected.
///
/// Legacy goes through
/// `getDynamicConfig_CACHED_MAY_BE_STALE('tengu_malort_pedway', DEFAULTS)`
/// (`gates.ts:29-32`), which is a synchronous disk-cache read. Rust has no
/// GrowthBook client in-tree yet (the analytics lane's
/// `is_sink_killed(sink, cached_config)` is the only cached-config consumer),
/// so this seam is how the real value gets wired: `main.rs` supplies a
/// provider that reads the same cached feature JSON, and the default provider
/// returns `None`, which means "no cached value" → pure defaults.
pub trait ConfigProvider: Send + Sync {
    /// The cached `tengu_malort_pedway` object, or `None` when absent.
    fn feature(&self) -> Option<serde_json::Value>;
}

struct NoConfig;

impl ConfigProvider for NoConfig {
    fn feature(&self) -> Option<serde_json::Value> {
        None
    }
}

fn provider_slot() -> &'static Mutex<Box<dyn ConfigProvider>> {
    static PROVIDER: OnceLock<Mutex<Box<dyn ConfigProvider>>> = OnceLock::new();
    PROVIDER.get_or_init(|| Mutex::new(Box::new(NoConfig)))
}

/// Install the GrowthBook-backed provider. Wiring point for `main.rs`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn set_config_provider(provider: impl ConfigProvider + 'static) {
    let mut slot = provider_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = Box::new(provider);
}

/// Drop the provider and un-freeze the coordinate mode. Test teardown only —
/// legacy has no equivalent because its process is per-test.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn reset_for_tests() {
    set_config_provider(NoConfig);
    let mut frozen = frozen_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *frozen = None;
}

/// `gates.ts:26-34` — defaults, overridden by whatever fields the cached JSON
/// actually contains. Unknown keys are ignored; a missing/garbage value for a
/// known key leaves the default (legacy would set `undefined`, which the
/// boolean consumers treat as falsy — see [`merge_partial`]'s handling note).
pub fn read_config() -> ChicagoConfig {
    let feature = {
        let slot = provider_slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.feature()
    };
    merge_partial(DEFAULTS, feature.as_ref())
}

fn merge_partial(base: ChicagoConfig, over: Option<&serde_json::Value>) -> ChicagoConfig {
    let Some(value) = over else { return base };
    // `{...DEFAULTS, ...partial}` — a non-object spread (array, string, number)
    // contributes its own enumerable properties, which for anything but a plain
    // object is nothing observable. Only object keys merge.
    let Some(map) = value.as_object() else {
        return base;
    };
    let mut out = base;
    if let Some(v) = map.get("enabled").and_then(|v| v.as_bool()) {
        out.enabled = v;
    }
    if let Some(v) = map.get("pixelValidation").and_then(|v| v.as_bool()) {
        out.pixel_validation = v;
    }
    if let Some(v) = map.get("clipboardPasteMultiline").and_then(|v| v.as_bool()) {
        out.clipboard_paste_multiline = v;
    }
    if let Some(v) = map.get("mouseAnimation").and_then(|v| v.as_bool()) {
        out.mouse_animation = v;
    }
    if let Some(v) = map.get("hideBeforeAction").and_then(|v| v.as_bool()) {
        out.hide_before_action = v;
    }
    if let Some(v) = map.get("autoTargetDisplay").and_then(|v| v.as_bool()) {
        out.auto_target_display = v;
    }
    if let Some(v) = map.get("clipboardGuard").and_then(|v| v.as_bool()) {
        out.clipboard_guard = v;
    }
    if let Some(v) = map
        .get("coordinateMode")
        .and_then(|v| v.as_str())
        .and_then(CoordinateMode::parse)
    {
        out.coordinate_mode = v;
    }
    out
}

/// `gates.ts:39-41` — hardcoded `true`. The Max/Pro gate was replaced by the
/// ant bypass; dogfooding continues regardless of subscription tier.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn has_required_subscription() -> bool {
    true
}

/// `gates.ts:43-45` — the whole function body is `return true`.
pub fn get_chicago_enabled() -> bool {
    true
}

/// `gates.ts:47-50` — sub-gates, i.e. the config minus `enabled` and
/// `coordinateMode`.
pub fn get_chicago_sub_gates() -> CuSubGates {
    read_config().sub_gates()
}

fn frozen_slot() -> &'static Mutex<Option<CoordinateMode>> {
    static FROZEN: OnceLock<Mutex<Option<CoordinateMode>>> = OnceLock::new();
    FROZEN.get_or_init(|| Mutex::new(None))
}

/// `gates.ts:52-59` — read once, then frozen for the process lifetime.
///
/// A live read here would let a mid-session GrowthBook flip tell the model
/// "pixels" while transforming clicks as normalized, because `setup.ts` builds
/// tool descriptions and `executor.ts` scales coordinates off the same value.
pub fn get_chicago_coordinate_mode() -> CoordinateMode {
    let mut frozen = frozen_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(mode) = *frozen {
        return mode;
    }
    let mode = read_config().coordinate_mode;
    *frozen = Some(mode);
    mode
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Static(serde_json::Value);
    impl ConfigProvider for Static {
        fn feature(&self) -> Option<serde_json::Value> {
            Some(self.0.clone())
        }
    }
    struct Absent;
    impl ConfigProvider for Absent {
        fn feature(&self) -> Option<serde_json::Value> {
            None
        }
    }

    /// The production wiring shape: a `ConfigProvider` over one isolated JSON
    /// file. Legacy reads the same value through the GrowthBook disk cache
    /// (`gates.ts:29-32`), so a file is the closest stand-in that keeps the
    /// fixture off the network and out of the process environment.
    struct FileProvider(std::path::PathBuf);
    impl ConfigProvider for FileProvider {
        fn feature(&self) -> Option<serde_json::Value> {
            let text = std::fs::read_to_string(&self.0).ok()?;
            serde_json::from_str(&text).ok()
        }
    }

    /// The frozen-mode static is process state, so every test that touches the
    /// provider takes this guard — the same serialisation the legacy comment
    /// ("Tests will need to either inject the cache or run serially") calls for.
    fn guard() -> std::sync::MutexGuard<'static, ()> {
        static SERIALIZER: Mutex<()> = Mutex::new(());
        SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn with_feature(value: serde_json::Value, f: impl FnOnce()) {
        let _g = guard();
        reset_for_tests();
        set_config_provider(Static(value));
        f();
        reset_for_tests();
    }

    /// Same isolation as [`with_feature`], but the cached value comes from a
    /// throwaway file, exercising the file -> JSON -> `read_config` path a real
    /// growthbook-cache wiring would use.
    fn with_feature_file(contents: &str, f: impl FnOnce()) {
        let _g = guard();
        reset_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cached_features.json");
        std::fs::write(&path, contents).unwrap();
        set_config_provider(FileProvider(path));
        f();
        reset_for_tests();
    }

    #[test]
    fn defaults_match_the_legacy_table() {
        // `gates.ts:13-20` field by field.
        assert_eq!(
            DEFAULTS,
            ChicagoConfig {
                enabled: true,
                pixel_validation: false,
                clipboard_paste_multiline: true,
                mouse_animation: true,
                hide_before_action: true,
                auto_target_display: true,
                clipboard_guard: true,
                coordinate_mode: CoordinateMode::Pixels,
            }
        );
    }

    #[test]
    fn partial_json_inherits_the_rest_of_the_defaults() {
        // `gates.ts:23-25` spells this case out: `{"enabled": true}` alone.
        with_feature(json!({"enabled": false}), || {
            let config = read_config();
            assert!(!config.enabled);
            // Untouched keys keep their defaults, not undefined.
            assert!(config.mouse_animation);
            assert!(config.hide_before_action);
            assert!(!config.pixel_validation);
            assert_eq!(config.coordinate_mode, CoordinateMode::Pixels);
        });
    }

    #[test]
    fn coordinate_mode_is_read_from_the_feature() {
        with_feature(json!({"coordinateMode": "normalized_0_100"}), || {
            assert_eq!(
                read_config().coordinate_mode,
                CoordinateMode::Normalized0100
            );
        });
    }

    #[test]
    fn unrecognised_values_leave_defaults_in_place() {
        // A wrong type or an unknown enum string must not flip anything: the
        // legacy spread would put a non-boolean there and the consumers' truthiness
        // checks would then decide. Falling back to the default keeps the boolean
        // surface honest.
        with_feature(
            json!({"mouseAnimation": "nope", "coordinateMode": "points", "extra": 1}),
            || {
                assert!(read_config().mouse_animation);
                assert_eq!(read_config().coordinate_mode, CoordinateMode::Pixels);
            },
        );
    }

    #[test]
    fn non_object_feature_contributes_nothing() {
        with_feature(json!([1, 2, 3]), || {
            assert_eq!(read_config(), DEFAULTS);
        });
        with_feature(json!("enabled"), || {
            assert_eq!(read_config(), DEFAULTS);
        });
    }

    #[test]
    fn absent_feature_is_pure_defaults() {
        let _g = guard();
        reset_for_tests();
        set_config_provider(Absent);
        assert_eq!(read_config(), DEFAULTS);
        assert_eq!(get_chicago_sub_gates(), DEFAULTS.sub_gates());
        reset_for_tests();
    }

    #[test]
    fn sub_gates_drop_enabled_and_coordinate_mode() {
        // `gates.ts:48` destructures those two away with rest-only.
        //
        // The provider slot and the frozen coordinate mode are process statics,
        // so this read needs the same serialisation as every `with_feature*`
        // caller: without it a parallel test's provider leaks in and the
        // defaults asserted below are whatever that test happened to install.
        let _g = guard();
        reset_for_tests();
        let gates = get_chicago_sub_gates();
        assert_eq!(gates, DEFAULTS.sub_gates());
        assert_eq!(gates.pixel_validation, false);
        assert_eq!(gates.clipboard_guard, true);
        reset_for_tests();
    }

    #[test]
    fn enabled_and_subscription_are_hardcoded_true_in_this_fork() {
        // `gates.ts:39-45` — both bodies are `return true` regardless of the
        // feature value, so even `"enabled": false` from GrowthBook does not
        // disable the surface. Pinned so nobody "fixes" this into a live read.
        with_feature(json!({"enabled": false}), || {
            assert!(get_chicago_enabled());
            assert!(has_required_subscription());
            // ... while read_config still reports the raw gate value.
            assert!(!read_config().enabled);
        });
    }

    #[test]
    fn coordinate_mode_freezes_at_first_read() {
        // `gates.ts:55-58` — a later provider change must not move the value.
        let _g = guard();
        reset_for_tests();
        set_config_provider(Static(json!({"coordinateMode": "normalized_0_100"})));
        assert_eq!(
            get_chicago_coordinate_mode(),
            CoordinateMode::Normalized0100
        );
        set_config_provider(Static(json!({"coordinateMode": "pixels"})));
        assert_eq!(
            get_chicago_coordinate_mode(),
            CoordinateMode::Normalized0100,
            "frozen: the second read must not observe the flip"
        );
        // But a fresh read_config still sees the new value — only the accessor
        // is frozen.
        assert_eq!(read_config().coordinate_mode, CoordinateMode::Pixels);
        reset_for_tests();
    }

    #[test]
    fn wire_strings_are_verbatim() {
        assert_eq!(CoordinateMode::Pixels.as_str(), "pixels");
        assert_eq!(CoordinateMode::Normalized0100.as_str(), "normalized_0_100");
    }

    #[test]
    fn all_on_all_off_are_complements() {
        for (a, b) in [
            (
                CuSubGates::ALL_ON.pixel_validation,
                CuSubGates::ALL_OFF.pixel_validation,
            ),
            (
                CuSubGates::ALL_ON.clipboard_paste_multiline,
                CuSubGates::ALL_OFF.clipboard_paste_multiline,
            ),
            (
                CuSubGates::ALL_ON.mouse_animation,
                CuSubGates::ALL_OFF.mouse_animation,
            ),
            (
                CuSubGates::ALL_ON.hide_before_action,
                CuSubGates::ALL_OFF.hide_before_action,
            ),
            (
                CuSubGates::ALL_ON.auto_target_display,
                CuSubGates::ALL_OFF.auto_target_display,
            ),
            (
                CuSubGates::ALL_ON.clipboard_guard,
                CuSubGates::ALL_OFF.clipboard_guard,
            ),
        ] {
            assert_ne!(a, b);
        }
    }

    // ── isolated-file config fixture ───────────────────────────────────────

    /// The full `tengu_malort_pedway` object on disk, every field present. This
    /// is the field-by-field pairing of `gates.ts:12-21` with the six
    /// `CuSubGates` plus the two non-sub-gate keys.
    const FULL_FEATURE: &str = r#"{
        "enabled": false,
        "pixelValidation": true,
        "clipboardPasteMultiline": false,
        "mouseAnimation": false,
        "hideBeforeAction": false,
        "autoTargetDisplay": false,
        "clipboardGuard": false,
        "coordinateMode": "normalized_0_100"
    }"#;

    #[test]
    fn file_backed_config_drives_read_config_and_sub_gates() {
        with_feature_file(FULL_FEATURE, || {
            assert_eq!(
                read_config(),
                ChicagoConfig {
                    enabled: false,
                    pixel_validation: true,
                    clipboard_paste_multiline: false,
                    mouse_animation: false,
                    hide_before_action: false,
                    auto_target_display: false,
                    clipboard_guard: false,
                    coordinate_mode: CoordinateMode::Normalized0100,
                }
            );
            assert_eq!(
                get_chicago_sub_gates(),
                CuSubGates {
                    pixel_validation: true,
                    clipboard_paste_multiline: false,
                    mouse_animation: false,
                    hide_before_action: false,
                    auto_target_display: false,
                    clipboard_guard: false,
                },
                "`gates.ts:48` drops enabled + coordinateMode and keeps the rest"
            );
            assert_eq!(
                get_chicago_coordinate_mode(),
                CoordinateMode::Normalized0100
            );
        });
    }

    #[test]
    fn file_backed_partial_config_inherits_defaults() {
        with_feature_file(
            r#"{"hideBeforeAction": false, "pixelValidation": true}"#,
            || {
                let config = read_config();
                assert!(!config.hide_before_action, "the field present on disk");
                assert!(config.pixel_validation);

                // Everything absent from the file stays at `gates.ts:12-21`.
                assert!(config.enabled);
                assert!(config.clipboard_paste_multiline);
                assert!(config.mouse_animation);
                assert!(config.auto_target_display);
                assert!(config.clipboard_guard);
                assert_eq!(config.coordinate_mode, CoordinateMode::Pixels);

                let gates = get_chicago_sub_gates();
                assert!(!gates.hide_before_action);
                assert_eq!(
                    gates,
                    CuSubGates {
                        pixel_validation: true,
                        clipboard_paste_multiline: true,
                        mouse_animation: true,
                        hide_before_action: false,
                        auto_target_display: true,
                        clipboard_guard: true,
                    }
                );
            },
        );
    }

    #[test]
    fn a_missing_config_file_is_pure_defaults() {
        let _g = guard();
        reset_for_tests();
        let dir = tempfile::tempdir().unwrap();
        set_config_provider(FileProvider(dir.path().join("absent.json")));
        assert_eq!(read_config(), DEFAULTS);
        assert_eq!(get_chicago_sub_gates(), DEFAULTS.sub_gates());
        reset_for_tests();
    }

    #[test]
    fn a_malformed_config_file_is_pure_defaults() {
        with_feature_file("{ this is not json", || {
            assert_eq!(read_config(), DEFAULTS);
        });
    }

    #[test]
    fn a_later_file_write_is_seen_by_the_next_read() {
        // The provider is the cache boundary; `read_config` must merge whatever
        // it returns on each call, not memoise the first result.
        let _g = guard();
        reset_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cached_features.json");
        std::fs::write(&path, r#"{"mouseAnimation": false}"#).unwrap();
        set_config_provider(FileProvider(path.clone()));
        assert!(!read_config().mouse_animation);
        std::fs::write(&path, r#"{"mouseAnimation": true}"#).unwrap();
        assert!(read_config().mouse_animation);
        reset_for_tests();
    }
}
