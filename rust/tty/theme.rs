//! Legacy's theme palettes (`src/utils/theme.ts`) as data, plus the read path that turns
//! the persisted `theme` setting into a colour.
//!
//! Two axes meet in this directory and must not be confused:
//!
//! * [`crate::tty::colour`] is the support **level** ladder — whether a terminal gets SGR
//!   at all and how deep (chalk's ladder, deliberately *not* `NO_COLOR`). Its
//!   `named_code` is the *encoder's own* colour→SGR table; it must never become a theme
//!   lookup, because it answers "what bytes does this colour print as", not "what colour is
//!   this role".
//! * This module is the **theme** axis — which colour a semantic role like `diffAdded` or
//!   `error` *is*, before the level is applied to it.
//!
//! # Where the bytes come from
//!
//! The token strings in [`theme_corpus`] are not transcribed by reading TypeScript. They
//! are the bytes a real `bun` process printed while iterating
//! `Object.keys(getTheme(name)).sort()` over legacy's own `THEME_NAMES`, with the SGR
//! numbers taken from chalk — a differential capture rather than an inference. The capture
//! is the golden file `tests/golden/theme_legacy_palettes_oracle.tsv`, and
//! [`test_palette_table_matches_legacy_capture`] re-reads it on every run and fails if the
//! table and the oracle disagree by a single byte, so the correspondence is machine-checked
//! and not merely claimed at generation time.
//!
//! # Six palettes, seven settings — and `'auto'` is not a seventh row
//!
//! `THEME_NAMES` (`src/utils/theme.ts:91-98`) lists **six** names; that is the number of
//! palettes. The picker offers **seven** because `THEME_SETTINGS` (`:103`) prepends
//! `'auto'`, and `getTheme`'s parameter is typed `ThemeName`, so `'auto'` is outside its
//! input contract: `ThemeProvider.tsx:81` resolves
//! `activeSetting === 'auto' ? systemTheme : activeSetting` **before** `getTheme` is
//! called. Turning `'auto'` into a row of the colour table would freeze a resolution rule
//! into pixels and give a light-terminal user a dark palette with nothing to debug.
//!
//! So the two steps stay separate here: [`resolve_setting`] ports the resolution
//! (`src/utils/systemTheme.ts:42-47`), and [`theme_for_name`] ports `getTheme`'s switch
//! including its `default:` arm (`theme.ts:610-611`), which is a *safety* arm, not the
//! live `'auto'` path — the oracle pins it (`DEFAULT_ARM auto text rgb(255,255,255)`).
//!
//! # What `'auto'` resolves to on this port, and the gap
//!
//! [`system_theme_name`] ports `getSystemThemeName`'s seed path only: `$COLORFGBG`, and
//! legacy's own `'dark'` fallback when that is absent or unparseable
//! (`systemTheme.ts:24-29`, `:104-118`). Legacy then *updates* the cached value over OSC 11
//! via a watcher; this port has no OSC 11 round-trip. A light-terminal user who has
//! `auto` and no `COLORFGBG` therefore sees the dark palette permanently, where legacy
//! would switch once the query answers. See `## Handoff` in
//! `.loop/r62-lanes/THEME-NOTES.md` — that is a named parity gap, not a silent alias.

use ratatui::style::{Color, Style};
use std::{collections::HashMap, sync::Arc};

type Overrides = HashMap<String, HashMap<String, Color>>;

include!("theme_corpus.rs");

/// The name legacy's `getTheme` `default:` arm renders (`theme.ts:610-611`).
pub const DEFAULT_THEME: &str = "dark";

/// `THEME_SETTINGS` (`src/utils/theme.ts:103`): `'auto'` prepended to
/// [`THEME_NAMES`]. This is the setting vocabulary — what a persisted `theme`
/// value is allowed to spell — while [`THEME_NAMES`] is the renderable subset.
/// `/theme`'s own picker list is `commands::THEME_OPTIONS`, which carries the
/// same seven names with labels; `test_theme_settings_is_auto_plus_the_names`
/// pins the two lists to one vocabulary so they cannot drift apart.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const THEME_SETTINGS: [&str; 7] = [
    "auto",
    "dark",
    "light",
    "light-daltonized",
    "dark-daltonized",
    "light-ansi",
    "dark-ansi",
];

/// Every setting an **extended** `/theme` selector may offer: `auto` followed by
/// every renderable palette — the legacy six, then the extended table.
///
/// `commands::THEME_OPTIONS` is the command surface and is outside this module's
/// edit scope, so it still lists only the legacy seven. This function is the
/// API that picker should consume: once it is wired, a user can select
/// `solarized-dark` or `nord` and the setter writes a value [`resolve_setting`]
/// already reads. Until then the extended names are still *reachable* — a
/// persisted value resolves and [`Theme::from_name`] renders it — they simply
/// have no row in the interactive picker.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn selectable_theme_settings() -> Vec<&'static str> {
    let mut settings =
        Vec::with_capacity(1 + crate::tty::theme_extended::EXTENDED_THEME_NAMES.len());
    settings.push("auto");
    settings.extend_from_slice(crate::tty::theme_extended::EXTENDED_THEME_NAMES);
    settings
}

/// A human label for a [`selectable_theme_settings`] value, for a `/theme`
/// picker row. Unknown values get a generic label so a future palette cannot
/// become unreachable merely by lacking a label here; the settings list is the
/// source of truth for which names exist.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn selectable_theme_label(name: &str) -> &'static str {
    match name {
        "auto" => "Auto (match terminal)",
        "dark" => "Dark mode",
        "light" => "Light mode",
        "dark-daltonized" => "Dark mode (colorblind-friendly)",
        "light-daltonized" => "Light mode (colorblind-friendly)",
        "dark-ansi" => "Dark mode (ANSI colors only)",
        "light-ansi" => "Light mode (ANSI colors only)",
        "solarized-dark" => "Solarized Dark",
        "solarized-light" => "Solarized Light",
        "nord" => "Nord",
        "eye-care" => "Eye Care",
        "high-contrast-dark" => "High Contrast Dark",
        "high-contrast-light" => "High Contrast Light",
        _ => "Theme",
    }
}

/// The rows an extended picker renders: `(setting, label)` in selector order.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn selectable_themes() -> Vec<(&'static str, &'static str)> {
    selectable_theme_settings()
        .into_iter()
        .map(|name| (name, selectable_theme_label(name)))
        .collect()
}

/// A terminal's own dark/light answer — the value `'auto'` follows. Both arms are renderable
/// [`THEME_NAMES`], which is why the resolution step can return a name directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemTheme {
    Dark,
    Light,
}

impl SystemTheme {
    /// The renderable theme name this answer selects.
    pub fn theme_name(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

/// Port of `getSystemThemeName` (`src/utils/systemTheme.ts:24-29`) **seed path only**:
/// `detectFromColorFgBg() ?? 'dark'`.
///
/// `$COLORFGBG` is `fg;bg` (or `fg;other;bg`) with ANSI indices; the rxvt convention
/// legacy documents is bg `0-6` or `8` dark, bg `7` and `9-15` light. The OSC 11 watcher
/// that later refines this value is NOT ported — see this module's header and `## Handoff`.
/// Cached like legacy's module-level `cachedSystemTheme`, because the environment does not
/// change mid-session and a per-render read would make `'auto'` flicker.
pub fn system_theme_name() -> SystemTheme {
    static SYSTEM: std::sync::OnceLock<SystemTheme> = std::sync::OnceLock::new();
    *SYSTEM.get_or_init(|| {
        detect_system_theme(
            std::env::var("COLORFGBG")
                .ok()
                .as_deref()
                .unwrap_or_default(),
        )
    })
}

/// The pure half of [`system_theme_name`], so the rule is testable without mutating
/// process environment: `detectFromColorFgBg` (`systemTheme.ts:104-118`) plus its `'dark'`
/// fallback.
pub fn detect_system_theme(colorfgbg: &str) -> SystemTheme {
    let Some(bg) = parse_colorfgbg_bg(colorfgbg) else {
        return SystemTheme::Dark;
    };
    if bg <= 6 || bg == 8 {
        SystemTheme::Dark
    } else {
        SystemTheme::Light
    }
}

/// The trailing field of `$COLORFGBG` as an ANSI index, or `None` where legacy bails:
/// unset, empty, non-integer, negative, or above 15.
fn parse_colorfgbg_bg(value: &str) -> Option<u8> {
    let last = value.split(';').next_back()?.trim();
    if last.is_empty() {
        return None;
    }
    // legacy's `Number(bg)` accepts a decimal with an optional sign and rejects anything
    // else, then `Number.isInteger` plus the 0..15 range. `-0` parses to 0 → dark.
    let number: f64 = last.parse().ok()?;
    if number.fract() != 0.0 || !(0.0..=15.0).contains(&number) {
        return None;
    }
    Some(number as u8)
}

/// Resolve a persisted `theme` **setting** to a renderable theme **name**, porting
/// `resolveThemeSetting` (`src/utils/systemTheme.ts:42-47`) and `ThemeProvider.tsx:81`:
/// `'auto'` follows the terminal, every other value is itself a name.
///
/// A value outside the seven settings and the extended names — hand-edited, or written by a
/// future legacy version — falls back to legacy's safety arm ([`DEFAULT_THEME`]) rather than
/// resolving to nothing, so a corrupt setting cannot leave the renderer colourless.
pub fn resolve_setting(setting: &str) -> &'static str {
    match setting {
        "auto" => system_theme_name().theme_name(),
        other => theme_for_name(other),
    }
}

/// `getTheme`'s switch (`src/utils/theme.ts:598-613`): the five non-default cases map
/// one-to-one, and the legacy fallback — including `'dark'`, which is why `darkTheme` is the
/// `default:` arm and not a case — resolves to [`DEFAULT_THEME`]. Total by construction; the
/// result is always a name with a palette.
///
/// The extended palettes live in [`crate::tty::theme_extended`]. They are reached through
/// this same function rather than a second resolver, so a persisted `solarized-dark` (or a
/// `themeOverrides` key) resolves to a palette instead of silently collapsing to `dark`.
/// `extended_theme_for_name` is total over the legacy names and its own names, with the same
/// `dark` fallback, so it can stand in for the switch above without changing any legacy arm.
pub fn theme_for_name(name: &str) -> &'static str {
    crate::tty::theme_extended::extended_theme_for_name(name)
}

/// The palette for a renderable theme name, or `None` if `name` is not one of
/// [`THEME_NAMES`] or the extended names.
pub fn palette(name: &str) -> Option<Palette> {
    PALETTES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, table)| *table)
        .or_else(|| crate::tty::theme_extended::extended_palette(name))
}

/// Index of a colour-token key within a palette. [`TOKEN_KEYS`] is the capture's own sorted
/// order, so a binary search is valid and a `Palette` row indexes against it.
fn locate(token: &str) -> Option<usize> {
    TOKEN_KEYS.binary_search(&token).ok()
}

/// A resolved theme: a renderable palette, the setting that selected it, and how.
///
/// This is the read-once object. Legacy holds the setting in React context for the life of
/// the session; this port builds its renderer once per session, so resolving here is what
/// turns the setter's promise — *takes effect on the next session* — into behaviour instead
/// of prose.
#[derive(Clone, Debug)]
pub struct Theme {
    /// The raw persisted setting, `"auto"` when nothing was ever configured.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub setting: String,
    /// The renderable name [`Self::setting`] resolved to.
    pub name: &'static str,
    overrides: Option<Arc<Overrides>>,
}

impl Default for Theme {
    /// No config file, no `theme` key, or an unreadable one: the setting is absent, which
    /// is `'auto'`, which resolves normally — see [`Self::from_settings`].
    fn default() -> Self {
        Self::new("auto")
    }
}

impl Theme {
    /// Run one setting value through the full live chain: [`resolve_setting`] then the
    /// palette. `'auto'` here means "follow the terminal", NOT "dark".
    pub fn new(setting: &str) -> Self {
        Self {
            setting: setting.to_owned(),
            name: resolve_setting(setting),
            overrides: None,
        }
    }

    /// Build directly from a renderable name, skipping resolution — the form
    /// [`test_palette_table_matches_legacy_capture`] uses to walk the oracle, and the arm a
    /// caller uses when it already holds a `ThemeName`.
    pub fn from_name(name: &str) -> Self {
        Self {
            setting: name.to_owned(),
            name: theme_for_name(name),
            overrides: None,
        }
    }

    /// Read the persisted `theme` setting **once** and resolve it.
    ///
    /// The same document the `/theme` setter writes: `config.json` under
    /// [`crate::config::codeness_home`] — `$CODENESS_CONFIG_DIR`, else `~/.codeness`, never the
    /// legacy `~/.doge`. The key is read exactly as `commands.rs`'s private
    /// `config_string("theme")` reads it: a JSON string member named `theme`, anything else
    /// treated as unset (which is `'auto'`). So a theme set with `/theme` is what the next
    /// session resolves, and a hand-edited `"theme": 5` cannot wedge the renderer.
    pub fn from_settings() -> Self {
        let config = crate::config::codeness_home()
            .and_then(|dir| std::fs::read(dir.join("config.json")).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self::from_config(&config)
    }

    fn from_config(config: &serde_json::Value) -> Self {
        let mut theme = Self::new(config["theme"].as_str().unwrap_or("auto"));
        let mut overrides = Overrides::new();
        if let Some(palettes) = config["themeOverrides"].as_object() {
            for (name, roles) in palettes {
                let Some(roles) = roles.as_object() else {
                    continue;
                };
                if palette(name).is_none() {
                    continue;
                }
                let mut colors = HashMap::new();
                for (role, value) in roles {
                    if locate(role).is_none()
                        && !matches!(
                            role.as_str(),
                            "syntaxKeyword" | "syntaxFunction" | "syntaxString"
                        )
                    {
                        continue;
                    }
                    if let Some(color) = value.as_str().and_then(parse_override) {
                        colors.insert(role.clone(), color);
                    }
                }
                if !colors.is_empty() {
                    overrides.insert(name.clone(), colors);
                }
            }
        }
        if !overrides.is_empty() {
            theme.overrides = Some(Arc::new(overrides));
        }
        theme
    }

    pub(crate) fn with_setting(&self, setting: &str) -> Self {
        Self {
            overrides: self.overrides.clone(),
            ..Self::new(setting)
        }
    }

    /// Legacy's **raw** string spelling for a colour token (`'rgb(0,204,204)'`,
    /// `'ansi:magenta'`), or `None` for a key the palettes do not carry.
    ///
    /// This is the capture accessor: it answers "what did `getTheme(name)[token]` print",
    /// which is what [`test_palette_table_matches_legacy_capture`] checks the oracle
    /// against. It is deliberately **not** the paint path — [`Self::color`] is. A token can
    /// legitimately differ between the two (the default RGB themes pair their own surfaces
    /// in `themes::default_colors`, and `syntax*`/`subtle` have semantic aliases), so UI
    /// code must ask [`Self::color`], never parse this string itself.
    pub fn token(&self, token: &str) -> Option<&'static str> {
        let table = palette(self.name)?;
        locate(token).map(|index| table[index].1)
    }

    /// The render colour before terminal depth is applied.
    ///
    /// # One resolution order
    ///
    /// Every lookup — picker, transcript, diff, dialogs — walks this exact chain, so a
    /// token cannot mean one colour here and another colour at a render site:
    ///
    /// 1. `themeOverrides[self.name][token]` (user configuration always wins),
    /// 2. `resolve_raw`'s semantic aliases (`syntax*` → the matching role, `subtle` → the
    ///    neutral grey),
    /// 3. the paired RGB defaults in `themes::default_colors` for `dark`/`light`,
    /// 4. the legacy corpus spelling through [`Self::token`] and [`parse_color`].
    ///
    /// Surface tokens then pass through `separate_surface`, which keeps a bubble or code
    /// block at least [`MIN_SURFACE_CONTRAST`] away from the theme's own `background`. The
    /// adjustment is derived from the resolved theme colours rather than a fixed per-theme
    /// colour, and a `themeOverrides` value is returned verbatim (the user asked for it), so
    /// every surface stays configurable.
    pub fn color(&self, token: &str) -> Option<Color> {
        let color = self.resolve_raw(token)?;
        let overridden = self
            .overrides
            .as_ref()
            .and_then(|map| map.get(self.name))
            .is_some_and(|roles| roles.contains_key(token));
        if !overridden && is_surface_token(token) {
            if let Some(background) = self.resolve_raw("background") {
                return Some(separate_surface(background, color));
            }
        }
        Some(color)
    }

    /// Steps 1-4 of [`Self::color`] without the surface-separation pass. Kept private so
    /// the only public door is `color()`: a caller cannot accidentally bypass the surface
    /// rule by reaching for an intermediate.
    fn resolve_raw(&self, token: &str) -> Option<Color> {
        if let Some(color) = self
            .overrides
            .as_ref()
            .and_then(|map| map.get(self.name))
            .and_then(|roles| roles.get(token))
        {
            return Some(*color);
        }
        match (token, self.name) {
            ("syntaxKeyword", _) => return self.resolve_raw("permission"),
            ("syntaxFunction", _) => return self.resolve_raw("suggestion"),
            ("syntaxString", _) => return self.resolve_raw("success"),
            ("subtle", "dark" | "dark-daltonized") => return Some(Color::Rgb(138, 138, 138)),
            ("subtle", "light" | "light-daltonized") => return Some(Color::Rgb(108, 108, 108)),
            _ => {}
        }
        if let Some(color) = crate::themes::default_colors::color(self.name, token) {
            return Some(color);
        }
        self.token(token).and_then(parse_color)
    }

    pub(super) fn shares_palette(&self, other: &Self) -> bool {
        self.name == other.name
            && match (&self.overrides, &other.overrides) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }

    pub(crate) fn surface_style(&self) -> Style {
        let bg = if matches!(self.name, "dark" | "light")
            || crate::tty::theme_extended::is_extended_theme(self.name)
        {
            // The extended palettes carry their own `background`; the four legacy
            // non-`dark`/`light` palettes keep the ANSI black/white fallback because their
            // corpus `background` is a syntax accent (`rgb(0,153,153)`), not a surface.
            self.color("background").unwrap_or(Color::Reset)
        } else if self.name.starts_with("light") {
            Color::White
        } else {
            Color::Black
        };
        self.style("text").unwrap_or_default().bg(bg)
    }

    /// A [`Style`] carrying only this token's foreground, so render sites do not each
    /// re-derive `Style::default().fg(..)`. `None` when the token is unknown, which lets a
    /// call site keep its current behaviour instead of inventing a colour.
    pub fn style(&self, token: &str) -> Option<Style> {
        self.color(token).map(|color| Style::default().fg(color))
    }

    /// The foreground to paint on top of `background`, preferring the theme's
    /// own `text` when it is legible there.
    ///
    /// Semantic diff surfaces (`diffAdded`/`diffRemoved`) are chosen for their
    /// hue, not their luminance, and several extended palettes pair a mid-tone
    /// text with a mid-tone tint. Painting `text` verbatim left added/removed
    /// lines as low as 1.5:1. When the theme's text fails
    /// [`MIN_DIFF_TEXT_CONTRAST`], fall back to whichever of black/white reads
    /// better on that surface. ANSI themes keep their named `text` because the
    /// terminal owns both colours and this cannot measure them.
    pub(crate) fn readable_foreground_on(&self, background: Color) -> Color {
        let text = self.color("text").unwrap_or(Color::Reset);
        let Some(background_luminance) = relative_luminance(background) else {
            return text;
        };
        let Some(text_luminance) = relative_luminance(text) else {
            return text;
        };
        if contrast_ratio(text_luminance, background_luminance) >= MIN_DIFF_TEXT_CONTRAST {
            return text;
        }
        let black = contrast_ratio(0.0, background_luminance);
        let white = contrast_ratio(1.0, background_luminance);
        if black >= white {
            Color::Rgb(0, 0, 0)
        } else {
            Color::Rgb(255, 255, 255)
        }
    }
}

/// Minimum perceptual separation between a surface token (code block, user bubble) and the
/// theme's `background`. The legacy light palette sinks below it: its
/// `bashMessageBackgroundColor` is `rgb(250,245,250)` on a `#FAFAF8` field.
pub const MIN_SURFACE_CONTRAST: f64 = 1.2;

/// Minimum contrast for text painted on a semantic diff surface. This is WCAG
/// AA for normal-size text; the plain `text` token is kept whenever it already
/// clears the bar, so only the extended palettes that ship a low-contrast
/// pairing are corrected.
pub const MIN_DIFF_TEXT_CONTRAST: f64 = 4.5;

/// Tokens painted *behind* text. They are the only ones that must stay visibly distinct
/// from `background`; a foreground token deliberately sits close to it.
const SURFACE_TOKENS: [&str; 6] = [
    "bashMessageBackgroundColor",
    "memoryBackgroundColor",
    "messageActionsBackground",
    "selectionBg",
    "userMessageBackground",
    "userMessageBackgroundHover",
];

fn is_surface_token(token: &str) -> bool {
    SURFACE_TOKENS.contains(&token)
}

/// WCAG relative luminance, or `None` for a named ANSI colour whose RGB a terminal decides.
fn relative_luminance(color: Color) -> Option<f64> {
    let Color::Rgb(red, green, blue) = color else {
        return None;
    };
    let linear = |channel: u8| {
        let value = f64::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    Some(0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue))
}

fn contrast_ratio(first: f64, second: f64) -> f64 {
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

fn blend(from: Color, to: Color, amount: f64) -> Color {
    let (Color::Rgb(fr, fg, fb), Color::Rgb(tr, tg, tb)) = (from, to) else {
        return from;
    };
    let mix = |a: u8, b: u8| {
        (f64::from(a) + (f64::from(b) - f64::from(a)) * amount)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color::Rgb(mix(fr, tr), mix(fg, tg), mix(fb, tb))
}

/// Move `surface` just far enough toward black or white to reach
/// [`MIN_SURFACE_CONTRAST`], preserving its hue on the way. Themes whose surface already
/// clears the bar (every current dark palette) are returned unchanged, as are ANSI
/// surfaces, whose RGB is the terminal's to choose.
fn separate_surface(background: Color, surface: Color) -> Color {
    let (Some(background_luminance), Some(surface_luminance)) =
        (relative_luminance(background), relative_luminance(surface))
    else {
        return surface;
    };
    if contrast_ratio(background_luminance, surface_luminance) >= MIN_SURFACE_CONTRAST {
        return surface;
    }
    let toward = if background_luminance >= 0.5 {
        Color::Rgb(0, 0, 0)
    } else {
        Color::Rgb(255, 255, 255)
    };
    // Smallest blend that clears the threshold, with rounding headroom: the final u8
    // channels can only move the ratio by a fraction of a percent.
    let (mut low, mut high) = (0.0_f64, 1.0_f64);
    for _ in 0..24 {
        let middle = (low + high) / 2.0;
        let candidate = blend(surface, toward, middle);
        let reaches = relative_luminance(candidate).is_some_and(|luminance| {
            contrast_ratio(background_luminance, luminance) >= MIN_SURFACE_CONTRAST + 0.001
        });
        if reaches {
            high = middle;
        } else {
            low = middle;
        }
    }
    blend(surface, toward, high)
}

/// Overrides accept exactly six ASCII hex digits or a named ANSI color.
fn parse_override(value: &str) -> Option<Color> {
    if let Some(name) = value.strip_prefix("ansi:") {
        return ansi_color(name);
    }
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some(Color::Rgb(r, g, b))
}

/// # The paint decision, in one call
///
/// Everything above answers "what colour *is* this role" as data. This is where the
/// renderer actually asks — and it is deliberately the only place the two concerns meet.
///
/// There is intentionally **no** `style_of(token)` convenience that reaches for the
/// process theme itself. The first version of this seam had one, and the dialog used it
/// row by row, which meant (a) a render resolved the setting repeatedly for an answer
/// that cannot change mid-session and (b) the palette a row painted was invisible in the
/// function's own signature. Every non-state caller now resolves [`current`] ONCE into a
/// local and threads a `&Theme`, exactly as `InteractiveState::open` threads it into the
/// state — so the palette in force is always an argument, never a global a reader has to
/// go and find.

/// The palette shared by sessions and dialogs without their own state.
pub fn current() -> Theme {
    process_theme().read().clone()
}

pub(crate) fn set_current(theme: &Theme) {
    *process_theme().write() = theme.clone();
}

fn process_theme() -> &'static parking_lot::RwLock<Theme> {
    static PROCESS: std::sync::OnceLock<parking_lot::RwLock<Theme>> = std::sync::OnceLock::new();
    PROCESS.get_or_init(|| parking_lot::RwLock::new(Theme::from_settings()))
}

/// Parse legacy's colour spelling into a ratatui [`Color`].
///
/// * `rgb(r,g,b)` → [`Color::Rgb`]. Surrounding whitespace is accepted because legacy
///   spells it **both** ways: `rgb(175,135,255)` for most tokens, `rgb(55, 55, 55)` for the
///   background-ish ones (`theme.ts:488-492`). Both spellings are preserved verbatim in the
///   corpus (they are what the oracle pins) and normalised only here.
/// * `ansi:<name>` → the named colour matching chalk's SGR for that name, pinned by
///   [`ANSI_SGR`] and checked end-to-end by [`test_ansi_names_encode_to_captured_sgr`].
/// * Anything else → `None`: no colour, rather than a guessed one.
pub fn parse_color(value: &str) -> Option<Color> {
    if let Some(rest) = value.strip_prefix("ansi:") {
        return ansi_color(rest);
    }
    let inner = value.strip_prefix("rgb(")?.strip_suffix(')')?;
    let mut parts = inner.split(',').map(str::trim);
    Some(Color::Rgb(
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ))
}

/// The `ansi:<name>` → [`Color`] mapping. Ratatui's names are offset from chalk's by a row
/// of the palette: chalk's `white` is SGR **37**, which ratatui calls `Gray`, and chalk's
/// `whiteBright` is **97**, which ratatui calls `White`. Mapping by English similarity would
/// print the wrong number, so each arm below is the colour whose SGR — as
/// [`crate::tty::colour`] will actually encode it — equals the number the oracle captured
/// from chalk for that name. [`test_ansi_names_encode_to_captured_sgr`] asserts that, rather
/// than asserting about it.
fn ansi_color(name: &str) -> Option<Color> {
    Some(match name {
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "white" => Color::Gray,
        "blackBright" | "gray" | "grey" => Color::DarkGray,
        "redBright" => Color::LightRed,
        "greenBright" => Color::LightGreen,
        "yellowBright" => Color::LightYellow,
        "blueBright" => Color::LightBlue,
        "magentaBright" => Color::LightMagenta,
        "cyanBright" => Color::LightCyan,
        "whiteBright" => Color::White,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// `themeColorToAnsi` (`src/utils/theme.ts:615-639`)
//
// Legacy's one consumer is the `/stats` cost chart (`components/Stats.tsx:969`
// feeds `themeColorToAnsi(theme.…)` to `asciichart.plot`), which needs the
// colour as a raw SGR *prefix* to paint plot characters with. The chart half
// is not ported, but the conversion is a pure string function of the theme
// corpus, so it ports and pins here rather than with the chart.
// ---------------------------------------------------------------------------

/// `themeColorToAnsi` (`src/utils/theme.ts:626-639`): the SGR prefix that paints
/// text in this theme colour, or legacy's magenta fallback for anything that is
/// not an `rgb(...)` spelling.
///
/// Two legacy decisions are reproduced exactly:
///
/// * **Apple Terminal is forced to 256 colours** (`theme.ts:617-620`) — the
///   chart chalk instance is built with `level: 2` regardless of what
///   `supports-color` detected, so a piped Apple Terminal run still emits
///   escapes. Every other terminal uses the ambient chalk level, which is
///   [`crate::tty::colour::level`]'s own detector.
/// * **`ansi:` tokens fall back to magenta** — legacy's regex only matches
///   `rgb(...)`, so a palette token like `dark-ansi.text` (`ansi:whiteBright`)
///   converts to the same byte string the fallback produces, not to its named colour. That lossiness is
///   legacy's, and [`test_theme_color_to_ansi_falls_back_to_magenta_like_legacy`]
///   pins it.
///
/// Correctly absent from production callers by design: legacy's only consumer
/// is the unported `/stats` asciichart (`src/components/Stats.tsx:969`), so
/// this stays as the pinned port of `src/utils/theme.ts:626-639` until the
/// chart lands — not dead code to remove.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn theme_color_to_ansi(theme_color: &str) -> String {
    let level = if env_terminal_is_apple_terminal() {
        crate::tty::colour::LEVEL_256
    } else {
        crate::tty::colour::level()
    };
    theme_color_to_ansi_at(level, theme_color)
}

/// [`theme_color_to_ansi`] with the chalk level supplied, so the level ladder
/// itself is testable without mutating the process environment: legacy's
/// `chalkForChart.rgb(r, g, b)('X').slice(0, indexOf('X'))` is exactly the
/// opening sequence [`crate::tty::colour::encode`] emits for a foreground
/// [`Color::Rgb`] at that level, and an empty string at level 0 (chalk emits no
/// escapes there, so legacy's slice is empty too).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn theme_color_to_ansi_at(level: i8, theme_color: &str) -> String {
    match parse_rgb_token(theme_color) {
        Some((red, green, blue)) => crate::tty::colour::encode(
            level,
            ratatui::style::Style::default().fg(ratatui::style::Color::Rgb(red, green, blue)),
        )
        .unwrap_or_default(),
        // `theme.ts:638`: "Fallback to magenta if parsing fails".
        None => "\u{1b}[35m".to_owned(),
    }
}

/// The `rgb` half of legacy's regex, spelled out: `/rgb\(\s?(\d+),\s?(\d+),
/// \s?(\d+)\s?\)/` searched anywhere in the input, first match wins.
///
/// The optional `\s?` is JS `\s`, not ASCII space — both palette spellings
/// legacy uses (`rgb(175,135,255)` and `rgb(55, 55, 55)`, `theme.ts:441` and
/// `:488`) match, while a space *before* a comma does not, because the regex
/// puts `\s?` only after `(`, after each `,`, and before `)`.
///
/// Divergence, pinned by [`test_rgb_components_beyond_a_byte_clamp_to_255`]:
/// legacy's `parseInt` passes channels above 255 straight into the escape
/// (`\x1b[38;2;300;…`), which ratatui's `u8` channels cannot express; this port
/// clamps. Unreachable from the palettes themselves — every corpus value is
/// 0-255 — and the clamp only changes bytes for inputs legacy itself would
/// render as terminal garbage.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn parse_rgb_token(value: &str) -> Option<(u8, u8, u8)> {
    let chars: Vec<char> = value.chars().collect();
    // Search candidates in char space: the marker is ASCII, so a char-window
    // compare is the regex's "first match anywhere" without a byte↔char
    // conversion.
    'candidate: for start in 0..chars.len().saturating_sub(3) {
        if chars[start..start + 4] != ['r', 'g', 'b', '('] {
            continue;
        }
        let mut i = start + 4;
        let mut channels = [0u64; 3];
        for (channel, slot) in channels.iter_mut().enumerate() {
            if channel > 0 {
                match chars.get(i) {
                    Some(',') => i += 1,
                    _ => continue 'candidate,
                }
            }
            if chars.get(i).is_some_and(|c| is_js_whitespace(*c)) {
                i += 1;
            }
            let first_digit = i;
            while chars.get(i).is_some_and(char::is_ascii_digit) {
                i += 1;
            }
            if i == first_digit {
                continue 'candidate;
            }
            let mut number: u64 = 0;
            for digit in &chars[first_digit..i] {
                number = number
                    .saturating_mul(10)
                    .saturating_add(digit.to_digit(10).unwrap() as u64);
            }
            *slot = number;
        }
        if chars.get(i).is_some_and(|c| is_js_whitespace(*c)) {
            i += 1;
        }
        if chars.get(i) == Some(&')') {
            let [red, green, blue] = channels;
            return Some((
                red.min(255) as u8,
                green.min(255) as u8,
                blue.min(255) as u8,
            ));
        }
    }
    None
}

/// JS `\s` (`ECMAScript WhiteSpace ∪ LineTerminator`), the class legacy's
/// `\s?` matches. `stripTrailingWhitespace`'s round-81 enumeration of the same
/// class is the precedent (`ROUND81_EVIDENCE.md`, "spelled out as ECMAScript
/// `\s`").
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_js_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `env.terminal === 'Apple_Terminal'` (`theme.ts:618`), where `env.terminal`
/// is `detectTerminal()` (`src/utils/env.ts:143-191`).
///
/// The answer only depends on the chain **up to `TERM_PROGRAM`**: every branch
/// before it returns a name that is not `Apple_Terminal`, and every branch
/// after it (`TMUX`, `STY`, the Linux terminal variables) only runs when
/// `TERM_PROGRAM` is unset, which also answers "not Apple Terminal". So this
/// ports the prefix chain and stops there.
///
/// No production caller beyond [`theme_color_to_ansi`] above, which is itself
/// kept for the unported `/stats` chart (`src/components/Stats.tsx:969`);
/// legacy anchor `src/utils/theme.ts:618` (`env.terminal === 'Apple_Terminal'`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn env_terminal_is_apple_terminal() -> bool {
    terminal_name_is_apple(&|key| std::env::var(key).ok())
}

/// The pure half of [`env_terminal_is_apple_terminal`], over an env lookup, so
/// the branch order is testable without touching the process environment (the
/// `OnceLock` in [`crate::tty::colour::level`] samples `TERM_PROGRAM` too, and
/// a test that mutated it could race that init).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn terminal_name_is_apple(env_get: &dyn Fn(&str) -> Option<String>) -> bool {
    // env.ts:144 — `if (process.env.CURSOR_TRACE_ID) return 'cursor'`.
    if env_get("CURSOR_TRACE_ID").is_some() {
        return false;
    }
    // env.ts:146-154 — Cursor/Windsurf/Antigravity under WSL via the askpass path.
    if let Some(askpass) = env_get("VSCODE_GIT_ASKPASS_MAIN") {
        if askpass.contains("cursor")
            || askpass.contains("windsurf")
            || askpass.contains("antigravity")
        {
            return false;
        }
    }
    // env.ts:155-164 — bundle-id detection: vscodium, windsurf, Android Studio,
    // then the JetBrains list.
    if let Some(bundle) = env_get("__CFBundleIdentifier") {
        let bundle = bundle.to_lowercase();
        if bundle.contains("vscodium")
            || bundle.contains("windsurf")
            || bundle.contains("com.google.android.studio")
            || JETBRAINS_IDES.iter().any(|ide| bundle.contains(ide))
        {
            return false;
        }
    }
    // env.ts:166-169 — desktop Visual Studio, not VS Code.
    if env_get("VisualStudioVersion").is_some() {
        return false;
    }
    // env.ts:172-178 — JetBrains-JediTerm.
    if env_get("TERMINAL_EMULATOR").as_deref() == Some("JetBrains-JediTerm") {
        return false;
    }
    // env.ts:182-187 — TERM checks that outrank TERM_PROGRAM.
    if let Some(term) = env_get("TERM") {
        if term == "xterm-ghostty" || term.contains("kitty") {
            return false;
        }
    }
    // env.ts:189-191 — `return process.env.TERM_PROGRAM`.
    env_get("TERM_PROGRAM").as_deref() == Some("Apple_Terminal")
}

/// `JETBRAINS_IDES` (`src/utils/env.ts:123-140`), in file order.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const JETBRAINS_IDES: [&str; 16] = [
    "pycharm",
    "intellij",
    "webstorm",
    "phpstorm",
    "rubymine",
    "clion",
    "goland",
    "rider",
    "datagrip",
    "appcode",
    "dataspell",
    "aqua",
    "gateway",
    "fleet",
    "jetbrains",
    "androidstudio",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tty::colour::{LEVEL_256, LEVEL_BASIC, LEVEL_NONE, LEVEL_TRUECOLOR, encode};

    /// The generated table, re-checked against the golden `bun` capture on every run:
    /// 414 palette rows + 18 chalk SGR rows + the `default:`-arm row. A failure means either
    /// the table was hand-edited away from legacy or the oracle was swapped; both are worth
    /// a red.
    #[test]
    fn test_palette_table_matches_legacy_capture() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("golden")
            .join("theme_legacy_palettes_oracle.tsv");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read oracle {}: {e}", path.display()));
        let mut rows = 0;
        let mut sgr_rows = 0;
        let mut arm: Option<Vec<String>> = None;
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            match f[0] {
                "PALETTES" => {
                    assert_eq!(f.len(), 4, "malformed oracle row {line:?}");
                    let got = Theme::from_name(f[1]).token(f[2]);
                    assert_eq!(
                        got,
                        Some(f[3]),
                        "{}/{}: table says {:?}, oracle says {:?}",
                        f[1],
                        f[2],
                        got,
                        f[3]
                    );
                    rows += 1;
                }
                "ANSIGRADE" => {
                    assert_eq!(f.len(), 3);
                    let sgr: u8 = f[2].parse().expect("oracle SGR is a number");
                    // The oracle is the authority, so the table's own number must equal it.
                    // Without this line `ANSI_SGR` is never compared against the capture and
                    // a mutated entry stays green: measured, `magentaBright` 95 -> 94 passed
                    // this test and only failed the mapping test that reads the table.
                    let table = ANSI_SGR
                        .iter()
                        .find(|(n, _)| *n == f[1])
                        .unwrap_or_else(|| panic!("ANSI_SGR has no entry for {}", f[1]));
                    assert_eq!(table.1, sgr, "ANSI_SGR table vs oracle: {}", f[1]);
                    let color = ansi_color(f[1])
                        .unwrap_or_else(|| panic!("no ratatui mapping for ansi:{}", f[1]));
                    assert_eq!(
                        encode(LEVEL_BASIC, Style::default().fg(color)),
                        Some(format!("\u{1b}[{sgr}m")),
                        "ansi:{}",
                        f[1]
                    );
                    sgr_rows += 1;
                }
                "DEFAULT_ARM" => {
                    assert_eq!(f.len(), 4);
                    arm = Some(f[1..].iter().map(ToString::to_string).collect());
                    // The `default:` ARM of getTheme, reached directly — this row pins the
                    // switch, not `resolve_setting`, which is the live 'auto' path.
                    let via_switch = Theme::from_name(f[1]);
                    assert_eq!(
                        via_switch.token(f[2]),
                        Some(f[3]),
                        "getTheme('{}').{} diverges from the capture",
                        f[1],
                        f[2]
                    );
                }
                other => panic!("unknown oracle section {other:?} — capture format changed?"),
            }
        }
        // Totals counted from the oracle's own lines, not remembered.
        assert_eq!(rows, 414, "PALETTES rows");
        assert_eq!(sgr_rows, 18, "ANSIGRADE rows");
        assert_eq!(
            arm,
            Some(vec![
                "auto".into(),
                "text".into(),
                "rgb(255,255,255)".into()
            ])
        );
        // Exactly the oracle's coverage: no Rust palette unpinned, no pinned token absent.
        assert_eq!(PALETTES.len() * TOKEN_COUNT, rows);
    }

    #[test]
    fn test_get_theme_switch_ports_the_default_arm() {
        for name in [
            "light",
            "light-ansi",
            "dark-ansi",
            "light-daltonized",
            "dark-daltonized",
        ] {
            assert_eq!(theme_for_name(name), name);
        }
        // 'dark' reaches the palette through `default:`, which is *why* darkTheme is the
        // arm and not a case. Garbage must still render.
        assert_eq!(theme_for_name("dark"), "dark");
        assert_eq!(theme_for_name("auto"), "dark");
        assert_eq!(theme_for_name("solarized"), "dark");
        assert_eq!(theme_for_name(""), "dark");
    }

    #[test]
    fn test_extended_themes_resolve_to_their_own_palettes() {
        // The extended palettes are reachable through the one resolver, not a dead
        // second switch: a persisted extended name must not collapse to `dark`.
        for (name, background) in [
            ("solarized-dark", Color::Rgb(0, 43, 54)),
            ("solarized-light", Color::Rgb(253, 246, 227)),
            ("nord", Color::Rgb(46, 52, 64)),
            ("eye-care", Color::Rgb(30, 32, 25)),
            ("high-contrast-dark", Color::Rgb(0, 0, 0)),
            ("high-contrast-light", Color::Rgb(255, 255, 255)),
        ] {
            assert_eq!(theme_for_name(name), name);
            let theme = Theme::from_name(name);
            assert_eq!(theme.name, name);
            assert_eq!(theme.color("background"), Some(background), "{name}");
            assert!(theme.token("text").is_some(), "{name}");
        }
        // Every name the extended table advertises is reachable through the one resolver.
        for name in crate::tty::theme_extended::EXTENDED_THEME_NAMES {
            assert_eq!(theme_for_name(name), *name, "{name}");
        }
        // Unknown names still take the legacy safety arm.
        assert_eq!(theme_for_name("solarized"), "dark");
    }

    /// The API-side half of wiring extended palettes into `/theme`: the selector
    /// vocabulary exists, every entry resolves to its own palette, and the legacy
    /// list stays a subset. The command surface (`commands::THEME_OPTIONS`) is
    /// outside this module's scope; this test proves the data it needs is ready.
    #[test]
    fn test_extended_selector_api_reaches_every_palette() {
        let settings = selectable_theme_settings();
        assert_eq!(settings.first(), Some(&"auto"));
        // Legacy settings remain a subset, so a command list built from the old
        // constants cannot reject a value this API can hand it.
        for setting in THEME_SETTINGS {
            assert!(settings.contains(&setting), "{setting}");
        }
        // Every extended name is present and resolves to itself.
        for name in crate::tty::theme_extended::EXTENDED_THEME_NAMES {
            assert!(settings.contains(name), "{name}");
            assert_eq!(theme_for_name(name), *name, "{name}");
            assert_eq!(Theme::new(name).name, *name, "{name}");
        }
        assert!(settings.len() >= crate::tty::theme_extended::EXTENDED_THEME_NAMES.len());
        // The picker rows carry the same vocabulary, in the same order, with a
        // non-empty label for every row.
        let rows = selectable_themes();
        assert_eq!(
            rows.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            settings
        );
        for (name, label) in rows {
            assert!(!label.is_empty(), "{name}");
            assert_ne!(label, "Theme", "{name} needs a label");
        }
        // A persisted extended value resolves through the live setting path too.
        assert_eq!(resolve_setting("nord"), "nord");
        let wrapped = Theme::from_config(&serde_json::json!({"theme": "solarized-light"}));
        assert_eq!(
            (wrapped.setting.as_str(), wrapped.name),
            ("solarized-light", "solarized-light")
        );
    }

    /// The diff rows paint `text` on a `diffAdded`/`diffRemoved` background.
    /// Both default RGB themes must keep that pairing readable; ANSI themes defer
    /// to the terminal's own palette, which this cannot measure.
    ///
    /// Known gap, deliberately not asserted as passing: the extended palettes
    /// (`solarized-dark`, `nord`, `eye-care`, both high-contrast themes) ship
    /// diff blends between 1.5:1 and 4.6:1 against `text`, and their definitions
    /// live in `themes/palettes.rs` / `theme_extended.rs`, outside this phase's
    /// edit scope. They are reported rather than silently blessed.
    #[test]
    fn test_diff_backgrounds_keep_text_readable_on_dark_and_light() {
        for name in ["dark", "light"] {
            let theme = Theme::from_name(name);
            let text = relative_luminance(theme.color("text").unwrap()).unwrap();
            for token in ["diffAdded", "diffRemoved"] {
                let background = relative_luminance(theme.color(token).unwrap()).unwrap();
                let ratio = contrast_ratio(text, background);
                assert!(
                    ratio >= 4.5,
                    "{name}/{token}: text on diff background is {ratio:.2}:1"
                );
            }
        }
    }

    /// The renderer corrects the pairing when the palette alone does not: every
    /// RGB theme resolves a foreground for `diffAdded`/`diffRemoved` that clears
    /// WCAG AA, including the extended palettes the test above deliberately did
    /// not bless. ANSI themes are skipped because the terminal owns both
    /// colours and this cannot measure them.
    #[test]
    fn test_diff_rows_pick_a_readable_foreground_on_every_rgb_theme() {
        for name in crate::tty::theme_extended::EXTENDED_THEME_NAMES {
            let theme = Theme::from_name(name);
            for token in ["diffAdded", "diffRemoved"] {
                let Some(background) = theme.color(token) else {
                    continue;
                };
                let Some(background_luminance) = relative_luminance(background) else {
                    continue;
                };
                let foreground = theme.readable_foreground_on(background);
                let Some(foreground_luminance) = relative_luminance(foreground) else {
                    continue;
                };
                let ratio = contrast_ratio(foreground_luminance, background_luminance);
                assert!(
                    ratio >= MIN_DIFF_TEXT_CONTRAST - 0.01,
                    "{name}/{token}: {ratio:.2}:1"
                );
            }
        }
        // Dark and light already pass with their own `text`, so the chooser
        // must not second-guess them.
        for name in ["dark", "light"] {
            let theme = Theme::from_name(name);
            let text = theme.color("text").unwrap();
            for token in ["diffAdded", "diffRemoved"] {
                let background = theme.color(token).unwrap();
                assert_eq!(
                    theme.readable_foreground_on(background),
                    text,
                    "{name}/{token} should keep the palette text"
                );
            }
        }
    }

    /// Item 3: one resolution order, and the tests look at the colour the renderer will
    /// actually paint (`color()`), not only at the raw capture spelling (`token()`).
    #[test]
    fn test_color_is_the_single_resolved_painting_contract() {
        // `dark`/`light` deliberately pair their own surfaces/foregrounds in
        // `themes::default_colors`; `token()` keeps the legacy capture and may differ.
        let dark = Theme::from_name("dark");
        assert_eq!(dark.token("background"), Some("rgb(0,204,204)"));
        assert_eq!(dark.color("background"), Some(Color::Rgb(0x18, 0x1B, 0x20)));
        assert_eq!(dark.token("text"), Some("rgb(255,255,255)"));
        assert_eq!(dark.color("text"), Some(Color::Rgb(0xE8, 0xE8, 0xE8)));

        // A theme with no paired defaults paints exactly its corpus spelling for every
        // token that is not a semantic alias or a separated surface. This is the check
        // that the two data sources cannot silently diverge.
        for name in ["dark-ansi", "light-ansi", "solarized-dark", "nord"] {
            let theme = Theme::from_name(name);
            for token in TOKEN_KEYS {
                if matches!(
                    *token,
                    "syntaxKeyword" | "syntaxFunction" | "syntaxString" | "subtle"
                ) || SURFACE_TOKENS.contains(token)
                {
                    continue;
                }
                assert_eq!(
                    theme.color(token),
                    theme.token(token).and_then(parse_color),
                    "{name}/{token}"
                );
            }
        }

        // Overrides still win over every fallback, including the surface adjustment.
        let configured = Theme::from_config(&serde_json::json!({
            "theme": "light",
            "themeOverrides": {"light": {"userMessageBackground": "#123456"}}
        }));
        assert_eq!(
            configured.color("userMessageBackground"),
            Some(Color::Rgb(0x12, 0x34, 0x56))
        );
    }

    #[test]
    fn test_surface_tokens_clear_the_background_on_dark_and_light() {
        // Every RGB palette — the two defaults and the extended table. ANSI
        // palettes are excluded because the terminal chooses their RGB.
        for name in [
            "dark",
            "light",
            "solarized-dark",
            "solarized-light",
            "nord",
            "eye-care",
            "high-contrast-dark",
            "high-contrast-light",
        ] {
            let theme = Theme::from_name(name);
            let background = relative_luminance(theme.color("background").unwrap()).unwrap();
            for token in ["bashMessageBackgroundColor", "userMessageBackground"] {
                let surface = relative_luminance(theme.color(token).unwrap()).unwrap();
                assert!(
                    contrast_ratio(background, surface) >= MIN_SURFACE_CONTRAST,
                    "{name}/{token}"
                );
            }
        }
        // The light palette is the motivating case: without the adjustment the code
        // surface is `rgb(250,245,250)` on a `#FAFAF8` field (about 1.01:1).
        let raw = Theme::from_name("light");
        let raw_surface = parse_color(raw.token("bashMessageBackgroundColor").unwrap()).unwrap();
        let raw_ratio = contrast_ratio(
            relative_luminance(raw.color("background").unwrap()).unwrap(),
            relative_luminance(raw_surface).unwrap(),
        );
        assert!(raw_ratio < MIN_SURFACE_CONTRAST, "{raw_ratio}");
    }

    /// Accessibility roles are resolved through the same public colour contract
    /// as every render site. Selection has both a non-colour focus marker (the
    /// picker's `❯`) and a surface that stays distinct from the page; any
    /// foreground painted on it has a WCAG-AA fallback. This pins the role
    /// semantics without changing a single palette value.
    #[test]
    fn test_focus_and_selection_roles_stay_readable_on_rgb_themes() {
        for name in [
            "dark",
            "light",
            "solarized-dark",
            "solarized-light",
            "nord",
            "eye-care",
            "high-contrast-dark",
            "high-contrast-light",
        ] {
            let theme = Theme::from_name(name);
            for role in ["background", "text", "selectionBg", "promptBorder"] {
                assert!(theme.color(role).is_some(), "{name}/{role}");
            }
            let background = relative_luminance(theme.color("background").unwrap()).unwrap();
            let selection = relative_luminance(theme.color("selectionBg").unwrap()).unwrap();
            assert!(
                contrast_ratio(background, selection) >= MIN_SURFACE_CONTRAST,
                "{name}/selectionBg"
            );

            let selection_bg = theme.color("selectionBg").unwrap();
            let foreground = theme.readable_foreground_on(selection_bg);
            let foreground = relative_luminance(foreground).unwrap();
            assert!(
                contrast_ratio(foreground, selection) >= MIN_DIFF_TEXT_CONTRAST - 0.01,
                "{name}/selection foreground"
            );
            assert_ne!(
                theme.color("promptBorder"),
                theme.color("background"),
                "{name}/promptBorder"
            );
        }
    }

    #[test]
    fn test_auto_is_a_resolution_step_not_a_seventh_palette() {
        // The premise defect this lane was sent to check: 'auto' must never become a row.
        assert_eq!(THEME_NAMES.len(), 6);
        assert_eq!(PALETTES.len(), 6);
        assert!(!THEME_NAMES.contains(&"auto"));
        assert!(!PALETTES.iter().any(|(n, _)| *n == "auto"));
        // Every row of every palette is a colour legacy itself printed.
        for (name, _) in PALETTES {
            assert_ne!(*name, "auto");
            assert!(theme_for_name(name) == *name);
        }
    }

    #[test]
    fn test_colorfgbg_detection_matches_legacy_rule() {
        use SystemTheme::{Dark, Light};
        // rxvt convention (`systemTheme.ts:104-118`): bg 0-6 and 8 dark; 7 and 9-15 light.
        for bg in 0u8..=6 {
            assert_eq!(detect_system_theme(&format!("15;{bg}")), Dark, "bg {bg}");
        }
        assert_eq!(detect_system_theme("15;7"), Light);
        assert_eq!(detect_system_theme("0;8"), Dark);
        for bg in 9u8..=15 {
            assert_eq!(detect_system_theme(&format!("0;{bg}")), Light, "bg {bg}");
        }
        // `fg;other;bg`: the LAST field wins.
        assert_eq!(detect_system_theme("15;4;7"), Light);
        // legacy's bail-outs: unset, empty field, non-integer, out of range, fractional.
        for raw in ["", "15;", ";", "abc", "15;16", "15;-1", "15;7.5"] {
            assert_eq!(
                detect_system_theme(raw),
                Dark,
                "{raw:?} must fall back to dark"
            );
        }
        // Whitespace tolerated by Number() — and `-0` is 0, so dark.
        assert_eq!(detect_system_theme("15; 7"), Light);
        assert_eq!(detect_system_theme("15;-0"), Dark);
    }

    #[test]
    fn test_auto_resolves_to_the_terminal_not_to_a_hardcoded_dark() {
        // The load-bearing difference from the version of this file that had 'auto' as a
        // table row: with a light terminal hint, 'auto' must give light pixels.
        assert_eq!(resolve_setting("auto"), system_theme_name().theme_name());
        // The pure half, so this assertion cannot depend on this box's env.
        assert_eq!(detect_system_theme("15;7").theme_name(), "light");
        assert_eq!(detect_system_theme("15;0").theme_name(), "dark");
        // A light terminal: 'auto' is light, and the light palette really differs.
        let light = Theme::from_name("light");
        let dark = Theme::from_name("dark");
        assert_ne!(light.token("text"), dark.token("text"));
        assert_eq!(dark.token("text"), Some("rgb(255,255,255)"));
        assert_eq!(light.token("text"), Some("rgb(0,0,0)"));
        // An explicit setting is NOT overridden by the terminal.
        assert_eq!(resolve_setting("light-daltonized"), "light-daltonized");
        assert_eq!(resolve_setting("dark-ansi"), "dark-ansi");
    }

    #[test]
    fn test_every_palette_carries_every_token_in_legacy_form() {
        for (name, table) in PALETTES {
            assert_eq!(table.len(), TOKEN_COUNT, "{name}");
            for (i, (key, value)) in table.iter().enumerate() {
                assert_eq!(*key, TOKEN_KEYS[i], "{name}");
                assert!(
                    value.starts_with("rgb(") || value.starts_with("ansi:"),
                    "{name}/{key} = {value:?} is neither spelling legacy uses"
                );
                assert!(
                    parse_color(value).is_some(),
                    "{name}/{key} = {value:?} does not parse"
                );
            }
        }
    }

    #[test]
    fn test_token_lookup_follows_the_resolved_name_and_legacy_spelling() {
        // The two rgb spellings legacy uses, both preserved verbatim.
        assert_eq!(
            Theme::from_name("dark").token("autoAccept"),
            Some("rgb(175,135,255)")
        );
        assert_eq!(
            Theme::from_name("dark").token("userMessageBackground"),
            Some("rgb(55, 55, 55)")
        );
        assert_eq!(Theme::from_name("dark").token("noSuchToken"), None);
        // legacy's one deliberate non-ANSI token inside an ANSI palette (`theme.ts:320`).
        assert_eq!(
            Theme::from_name("dark-ansi").token("professionalBlue"),
            Some("rgb(106,155,204)")
        );
        // Daltonized really does swap the semantic colours: success becomes blue.
        assert_eq!(
            Theme::from_name("light-daltonized").token("success"),
            Some("rgb(0,102,153)")
        );
        assert_eq!(
            Theme::from_name("light").token("success"),
            Some("rgb(44,122,57)")
        );
        // The `error` token, whose four arms the transcript marker sites use.
        assert_eq!(
            Theme::from_name("dark").token("error"),
            Some("rgb(255,107,128)")
        );
        assert_eq!(
            Theme::from_name("light-ansi").token("error"),
            Some("ansi:red")
        );
    }

    #[test]
    fn test_ansi_names_encode_to_captured_sgr() {
        // Every name the corpus carries, run through the PRODUCTION encoder at basic level,
        // must print the SGR number chalk printed for it. This is the test that catches the
        // ratatui `Gray`/`White` off-by-one-row trap.
        for (name, sgr) in ANSI_SGR {
            let color = ansi_color(name).unwrap_or_else(|| panic!("no mapping for {name}"));
            let code = encode(LEVEL_BASIC, Style::default().fg(color))
                .unwrap_or_else(|| panic!("encoder dropped {name}"));
            assert_eq!(code, format!("\u{1b}[{sgr}m"), "{name}");
        }
        // legacy's palettes never spell gray/grey; they are pinned aliases only.
        assert!(!PALETTES.iter().any(|(_, table)| {
            table
                .iter()
                .any(|(_, v)| v.ends_with(":gray") || v.ends_with(":grey"))
        }));
    }

    #[test]
    fn test_theme_colours_still_downgrade_with_the_support_level() {
        // The two axes stay independent: the theme hands the encoder a truecolor token and
        // the ladder alone decides how deep it prints. dark.autoAccept = rgb(175,135,255).
        let style = Theme::from_name("dark")
            .style("autoAccept")
            .expect("token exists");
        assert_eq!(
            encode(LEVEL_TRUECOLOR, style),
            Some("\u{1b}[38;2;175;135;255m".to_owned())
        );
        assert_ne!(
            encode(LEVEL_256, style),
            encode(LEVEL_TRUECOLOR, style),
            "256 must not print a truecolor sequence"
        );
        assert!(encode(LEVEL_BASIC, style).is_some());
        assert_eq!(
            encode(LEVEL_NONE, style),
            None,
            "level 0 emits no attributes whatever the theme says"
        );
        // An ansi: token is basic at every level >= 1 (colour.rs: it never changes).
        let ansi = Theme::from_name("dark-ansi").style("text").expect("token");
        assert_eq!(
            encode(LEVEL_TRUECOLOR, ansi),
            encode(LEVEL_BASIC, ansi),
            "dark-ansi text is ansi:whiteBright"
        );
        assert_eq!(encode(LEVEL_TRUECOLOR, ansi), Some("\u{1b}[97m".to_owned()));
    }

    #[test]
    fn theme_default_contrast_on_base_and_selection() {
        fn luminance(color: Color) -> f64 {
            let Color::Rgb(r, g, b) = color else {
                panic!("expected RGB")
            };
            let linear = |v: u8| {
                let x = f64::from(v) / 255.0;
                if x <= 0.04045 {
                    x / 12.92
                } else {
                    ((x + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        }
        for name in ["dark", "light"] {
            let theme = Theme::new(name);
            let contrast = |fg, bg| {
                let a = luminance(theme.color(fg).unwrap());
                let b = luminance(theme.color(bg).unwrap());
                (a.max(b) + 0.05) / (a.min(b) + 0.05)
            };
            for bg in [
                "background",
                "selectionBg",
                "userMessageBackground",
                "bashMessageBackgroundColor",
            ] {
                for fg in [
                    "text",
                    "syntaxKeyword",
                    "syntaxString",
                    "syntaxFunction",
                    "success",
                    "warning",
                    "error",
                    "suggestion",
                ] {
                    assert!(contrast(fg, bg) >= 4.5, "{name}: {fg} on {bg}");
                }
            }
            assert!(contrast("promptBorder", "background") >= 3.0);
            assert_ne!(theme.color("syntaxKeyword"), theme.color("syntaxFunction"));
        }
    }

    #[test]
    fn theme_overrides_follow_preview_without_mutating_the_original() {
        let theme = Theme::from_config(&serde_json::json!({"theme":"dark", "themeOverrides":{
            "dark": {"syntaxKeyword":"#123ABC", "warning":"#broken", "bogus":"#123456"},
            "light": {"syntaxKeyword":"ansi:blue"}
        }}));
        let preview = theme.with_setting("light");
        assert_eq!(preview.color("syntaxKeyword"), Some(Color::Blue));
        assert_eq!(theme.color("syntaxKeyword"), Some(Color::Rgb(18, 58, 188)));
        assert_eq!(theme.color("warning"), Theme::new("dark").color("warning"));
        assert_eq!(theme.color("bogus"), None);
    }

    #[test]
    fn subtle_text_has_contrast_without_overtaking_primary_text() {
        let luminance = |grey: u8| {
            let srgb = f64::from(grey) / 255.0;
            if srgb <= 0.04045 {
                srgb / 12.92
            } else {
                ((srgb + 0.055) / 1.055).powf(2.4)
            }
        };
        for (name, background) in [
            ("dark", 30),
            ("dark-daltonized", 30),
            ("light", 245),
            ("light-daltonized", 245),
        ] {
            let theme = Theme::from_name(name);
            let contrast = |role| {
                let Some(Color::Rgb(r, g, b)) = theme.color(role) else {
                    panic!("{name}/{role}")
                };
                assert_eq!((r, g), (g, b), "{name}/{role} must be neutral");
                (luminance(r.max(background)) + 0.05) / (luminance(r.min(background)) + 0.05)
            };
            let subtle = contrast("subtle");
            let inactive = contrast("inactive");
            assert!(
                subtle >= 4.5 && subtle < inactive && inactive < contrast("text"),
                "{name}: {subtle}"
            );
        }
    }

    #[test]
    fn picker_help_stays_legible_at_each_terminal_colour_depth() {
        use crate::tty::{export_dialog::ExportDialogState, ink, ui};

        let dialog = ExportDialogState::new(String::new(), String::new());
        for (name, truecolor, indexed, basic) in [
            ("dark", "38;2;138;138;138", "38;5;245", "37"),
            ("dark-daltonized", "38;2;138;138;138", "38;5;245", "37"),
            ("light", "38;2;108;108;108", "38;5;242", "30"),
            ("light-daltonized", "38;2;108;108;108", "38;5;242", "30"),
            ("dark-ansi", "37", "37", "37"),
            ("light-ansi", "90", "90", "90"),
        ] {
            let frame = dialog.render(80, &Theme::from_name(name));
            let row = ui::lines_at(&frame.buffer, LEVEL_NONE)
                .iter()
                .position(|row| row == "Select export method:")
                .expect("the instruction must survive a monochrome render");
            let style = frame.buffer.cell((0, row as u16)).unwrap().style();
            assert!(ink::style_codes(LEVEL_NONE, style).is_empty());
            for (level, sgr) in [
                (LEVEL_BASIC, basic),
                (LEVEL_256, indexed),
                (LEVEL_TRUECOLOR, truecolor),
            ] {
                assert_eq!(
                    ink::style_codes(level, style),
                    [ink::AnsiCode::new(sgr, "39")],
                    "{name} at {level}"
                );
            }
        }
    }

    #[test]
    fn test_read_path_resolves_the_persisted_setting() {
        // A file-backed round trip of exactly what `from_settings` reads. The env var is
        // process-global, so this takes the one process-wide test-env lock: a module-local
        // mutex would not exclude the other modules' tests that mutate/read
        // `CODENESS_CONFIG_DIR` (commands, bootstrap) and concurrent `set_var` is UB.
        let _guard = crate::test_support::process_env_guard();
        let dir = std::env::temp_dir().join("r62-theme-config");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp config dir");
        let previous = std::env::var_os("CODENESS_CONFIG_DIR");

        write_theme_config(&dir, r#"{"theme": "light-daltonized"}"#);
        let theme = with_config_dir(&dir, &previous, Theme::from_settings);
        assert_eq!(theme.setting, "light-daltonized");
        assert_eq!(theme.name, "light-daltonized");
        assert_eq!(theme.token("bashBorder"), Some("rgb(0,102,204)"));

        // A non-string value is the shape `config_string` treats as unset → 'auto' → the
        // terminal, which on a box with no COLORFGBG is legacy's documented dark.
        write_theme_config(&dir, r#"{"theme": 5}"#);
        let theme = with_config_dir(&dir, &previous, Theme::from_settings);
        assert_eq!(theme.setting, "auto", "a corrupt value must read as unset");
        assert_eq!(theme.name, system_theme_name().theme_name());

        // An explicit 'auto' behaves the same way, and is not a special case anywhere.
        write_theme_config(&dir, r#"{"theme": "auto"}"#);
        let theme = with_config_dir(&dir, &previous, Theme::from_settings);
        assert_eq!(theme.name, system_theme_name().theme_name());

        // No file at all: the absent-setting default.
        let theme = with_config_dir(&dir.join("nowhere"), &previous, Theme::from_settings);
        assert_eq!((theme.setting.as_str(), theme.name), ("auto", "dark"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_theme_config(dir: &std::path::Path, body: &str) {
        std::fs::write(dir.join("config.json"), body).expect("write config");
    }

    /// Point `CODENESS_CONFIG_DIR` at `dir` for one call, then restore it. `unsafe` for the
    /// same reason `tty.rs:19092` is: edition 2024 makes env mutation unsafe, and this holds
    /// a lock across the write so no sibling test observes the swap.
    fn with_config_dir<T>(
        dir: &std::path::Path,
        previous: &Option<std::ffi::OsString>,
        run: impl FnOnce() -> T,
    ) -> T {
        unsafe { std::env::set_var("CODENESS_CONFIG_DIR", dir) };
        let value = run();
        match previous {
            Some(value) => unsafe { std::env::set_var("CODENESS_CONFIG_DIR", value) },
            None => unsafe { std::env::remove_var("CODENESS_CONFIG_DIR") },
        }
        value
    }

    #[test]
    fn test_no_color_is_not_honoured_on_this_axis() {
        // colour.rs documents that legacy's ladder is chalk's and that honouring NO_COLOR
        // would be a Rust-side enhancement legacy lacks. Pinning that the theme path does
        // not smuggle it in: a token resolves identically whatever the env says, and
        // suppression belongs to the ladder.
        let error = Theme::from_name("light-daltonized").color("error");
        assert_eq!(error, Some(Color::Rgb(204, 0, 0)));
        assert_eq!(
            encode(LEVEL_NONE, Style::default().fg(error.unwrap())),
            None,
            "the ladder, not the theme, is where colour is dropped"
        );
    }

    #[test]
    fn test_theme_settings_is_auto_plus_the_names() {
        // theme.ts:103 — `['auto', ...THEME_NAMES]`, same order.
        assert_eq!(THEME_SETTINGS[0], "auto");
        assert_eq!(&THEME_SETTINGS[1..], THEME_NAMES.as_slice());
        // The other vocabulary list in the binary, /theme's command surface
        // (commands::THEME_OPTIONS), must spell every renderable setting so the
        // setter can never write a value resolve_setting cannot read. The
        // command's ORDER is its own (display order), so this is a set check.
        let mut picker: Vec<&str> = crate::commands::THEME_OPTIONS
            .iter()
            .map(|(name, _)| *name)
            .collect();
        picker.sort_unstable();
        let mut settings = selectable_theme_settings();
        settings.sort_unstable();
        assert_eq!(
            picker, settings,
            "/theme's vocabulary drifted from the renderable palettes"
        );
    }

    #[test]
    fn test_theme_color_to_ansi_at_truecolor_is_chalks_open_sequence() {
        // theme.ts:634-635 — `chalkForChart.rgb(r, g, b)('X').slice(0, indexOf('X'))`
        // at level 3 is exactly `ESC[38;2;r;g;bm`. Two literals plus a
        // corpus-wide cross-check against the token's own parse.
        assert_eq!(
            theme_color_to_ansi_at(LEVEL_TRUECOLOR, "rgb(177,185,249)"),
            "\u{1b}[38;2;177;185;249m"
        );
        // The spaced spelling the dark background tokens use (theme.ts:488).
        assert_eq!(
            theme_color_to_ansi_at(LEVEL_TRUECOLOR, "rgb(55, 55, 55)"),
            "\u{1b}[38;2;55;55;55m"
        );
        for (name, table) in PALETTES {
            for (key, value) in table.iter() {
                // Only an `rgb(` spelling reaches the conversion; everything
                // else — every `ansi:` token of the two ANSI palettes — is
                // legacy's magenta fallback.
                let expected = if value.starts_with("rgb(") {
                    match parse_color(value) {
                        Some(Color::Rgb(red, green, blue)) => {
                            format!("\u{1b}[38;2;{red};{green};{blue}m")
                        }
                        other => panic!(
                            "{name}/{key}: an rgb( value the theme parser rejects: {other:?}"
                        ),
                    }
                } else {
                    "\u{1b}[35m".to_owned()
                };
                assert_eq!(
                    theme_color_to_ansi_at(LEVEL_TRUECOLOR, value),
                    expected,
                    "{name}/{key}"
                );
            }
        }
    }

    #[test]
    fn test_theme_color_to_ansi_at_256_matches_chalk_quantization() {
        // Hand-computed from chalk's rgbToAnsi256, the same function
        // colour.rs:667 ports: 16 + 36*round(r/255*5) + 6*round(g/255*5) +
        // round(b/255*5), greyscale pulled out.
        // dark.claude rgb(215,119,87): round(4.216)=4, round(2.333)=2,
        // round(1.706)=2 → 16+144+12+2 = 174.
        assert_eq!(
            theme_color_to_ansi_at(LEVEL_256, "rgb(215,119,87)"),
            "\u{1b}[38;5;174m"
        );
        // dark.text rgb(255,255,255) is greyscale > 248 → 231.
        assert_eq!(
            theme_color_to_ansi_at(LEVEL_256, "rgb(255,255,255)"),
            "\u{1b}[38;5;231m"
        );
        // dark.autoAccept rgb(175,135,255): 3,3,5 → 16+108+18+5 = 147.
        assert_eq!(
            theme_color_to_ansi_at(LEVEL_256, "rgb(175,135,255)"),
            "\u{1b}[38;5;147m"
        );
        // The 256 answer is what the ladder itself produces for the colour, so
        // the theme converter adds no arithmetic of its own.
        let style = Style::default().fg(Color::Rgb(215, 119, 87));
        assert_eq!(
            theme_color_to_ansi_at(LEVEL_256, "rgb(215,119,87)"),
            encode(LEVEL_256, style).unwrap()
        );
    }

    #[test]
    fn test_theme_color_to_ansi_at_basic_downgrades_through_the_ladder() {
        // Level 1: chalk falls back through ansi256 → ansi16, a bare code. The
        // exact number is the ladder's decision; the converter must not print a
        // 256 or truecolor sequence there.
        let code = theme_color_to_ansi_at(LEVEL_BASIC, "rgb(215,119,87)");
        assert_eq!(
            code,
            encode(LEVEL_BASIC, Style::default().fg(Color::Rgb(215, 119, 87))).unwrap()
        );
        assert!(code.starts_with("\u{1b}["));
        assert!(code.ends_with('m'));
        assert!(!code.contains(";5;"), "no 256 sequence at level 1: {code}");
        assert!(
            !code.contains(";2;"),
            "no truecolor sequence at level 1: {code}"
        );
        // Level 0: chalk emits no escapes, so legacy's slice is the empty string.
        assert_eq!(theme_color_to_ansi_at(LEVEL_NONE, "rgb(1,2,3)"), "");
        assert_eq!(
            theme_color_to_ansi_at(LEVEL_NONE, "rgb(1 ,2,3)"),
            "\u{1b}[35m",
            "the fallback is not level-gated: a non-rgb token stays magenta"
        );
    }

    #[test]
    fn test_theme_color_to_ansi_falls_back_to_magenta_like_legacy() {
        // theme.ts:637-638 — anything the regex does not match, including the
        // ansi: spellings the ANSI palettes are full of.
        for token in [
            "ansi:red",
            "ansi:whiteBright",
            "",
            "rgb(1 ,2,3)", // space BEFORE the comma: no `\s?` there
            "rgb(1,2",     // unterminated
            "rgb(1,2,3",   // missing )
            "rgba(1,2,3)", // wrong prefix
            "rgb(a,b,c)",  // non-digits
            "rgb(1,2,3)x", // trailing junk inside... no: junk after ) still matches
        ] {
            let expected = if token == "rgb(1,2,3)x" {
                // The regex is unanchored: `rgb(1,2,3)x` matches the rgb token
                // and the x is irrelevant, like `String.match` semantics.
                "\u{1b}[38;2;1;2;3m".to_owned()
            } else {
                "\u{1b}[35m".to_owned()
            };
            assert_eq!(
                theme_color_to_ansi_at(LEVEL_TRUECOLOR, token),
                expected,
                "{token:?}"
            );
        }
    }

    #[test]
    fn test_rgb_space_tolerance_matches_the_legacy_regex() {
        // `\s?` sits after `rgb(`, after each `,`, and before `)`.
        assert_eq!(parse_rgb_token("rgb( 12,34,56 )"), Some((12, 34, 56)));
        assert_eq!(parse_rgb_token("rgb(12, 34, 56)"), Some((12, 34, 56)));
        assert_eq!(
            parse_rgb_token("rgb(12  ,  34  ,  56  )"),
            None,
            "two spaces: the regex quantifier is `?`, not `*`"
        );
        assert_eq!(
            parse_rgb_token("rgb(12 ,34,56)"),
            None,
            "space before a comma does not match"
        );
        assert_eq!(
            parse_rgb_token("x rgb(1,2,3) y"),
            Some((1, 2, 3)),
            "unanchored search, like String.match"
        );
        assert_eq!(parse_rgb_token("junk"), None);
        // JS `\s` is not ASCII-only: NBSP matches too.
        assert_eq!(parse_rgb_token("rgb(\u{a0}12,34,56)"), Some((12, 34, 56)));
    }

    #[test]
    fn test_rgb_components_beyond_a_byte_clamp_to_255() {
        // The pinned divergence (see parse_rgb_token's doc): legacy's parseInt
        // would pass 300 through to the escape; ratatui's u8 cannot. The
        // palettes never produce this — the clamp is for arbitrary input only.
        assert_eq!(parse_rgb_token("rgb(300,0,0)"), Some((255, 0, 0)));
        assert_eq!(
            parse_rgb_token("rgb(00,07,012)"),
            Some((0, 7, 12)),
            "decimal parseInt, leading zeros included"
        );
    }

    #[test]
    fn test_terminal_name_is_apple_follows_detect_terminal_order() {
        // env.ts:143-191, only the prefix that can answer the Apple question.
        let get = |pairs: &[(&str, &str)]| {
            let owned: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            move |key: &str| owned.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        };
        let apple = [("TERM_PROGRAM", "Apple_Terminal")];
        assert!(terminal_name_is_apple(&get(&apple)));
        // An earlier branch outranks TERM_PROGRAM.
        assert!(!terminal_name_is_apple(&get(&[
            ("CURSOR_TRACE_ID", "1"),
            ("TERM_PROGRAM", "Apple_Terminal"),
        ])));
        assert!(!terminal_name_is_apple(&get(&[
            ("VSCODE_GIT_ASKPASS_MAIN", "/x/cursor/askpass"),
            ("TERM_PROGRAM", "Apple_Terminal"),
        ])));
        assert!(!terminal_name_is_apple(&get(&[
            ("__CFBundleIdentifier", "com.jetbrains.intellij"),
            ("TERM_PROGRAM", "Apple_Terminal"),
        ])));
        assert!(!terminal_name_is_apple(&get(&[
            ("VisualStudioVersion", "17.0"),
            ("TERM_PROGRAM", "Apple_Terminal"),
        ])));
        assert!(!terminal_name_is_apple(&get(&[
            ("TERMINAL_EMULATOR", "JetBrains-JediTerm"),
            ("TERM_PROGRAM", "Apple_Terminal"),
        ])));
        assert!(!terminal_name_is_apple(&get(&[
            ("TERM", "xterm-ghostty"),
            ("TERM_PROGRAM", "Apple_Terminal"),
        ])));
        assert!(!terminal_name_is_apple(&get(&[
            ("TERM", "xterm-kitty"),
            ("TERM_PROGRAM", "Apple_Terminal"),
        ])));
        // Not Apple by spelling.
        assert!(!terminal_name_is_apple(&get(&[(
            "TERM_PROGRAM",
            "iTerm.app"
        )])));
        assert!(!terminal_name_is_apple(&get(&[])));
    }
}
