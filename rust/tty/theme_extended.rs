//! Extended theme integration - bridges new themes module with existing tty::theme

use crate::themes::palettes::*;
use crate::tty::theme_corpus::Palette;

/// Extended theme names including new themes
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const EXTENDED_THEME_NAMES: &[&str] = &[
    // Original 6 themes
    "dark",
    "light",
    "light-daltonized",
    "dark-daltonized",
    "light-ansi",
    "dark-ansi",
    // New themes
    "solarized-dark",
    "solarized-light",
    "nord",
    "eye-care",
    "high-contrast-dark",
    "high-contrast-light",
];

/// Extended palettes including new themes
pub const EXTENDED_PALETTES: &[(&str, Palette)] = &[
    // Original 6 (reference from theme_corpus)
    ("dark", crate::tty::theme_corpus::PALETTE_DARK),
    ("light", crate::tty::theme_corpus::PALETTE_LIGHT),
    (
        "light-daltonized",
        crate::tty::theme_corpus::PALETTE_LIGHT_DALTONIZED,
    ),
    (
        "dark-daltonized",
        crate::tty::theme_corpus::PALETTE_DARK_DALTONIZED,
    ),
    ("light-ansi", crate::tty::theme_corpus::PALETTE_LIGHT_ANSI),
    ("dark-ansi", crate::tty::theme_corpus::PALETTE_DARK_ANSI),
    // New themes
    ("solarized-dark", PALETTE_SOLARIZED_DARK),
    ("solarized-light", &PALETTE_SOLARIZED_LIGHT),
    ("nord", PALETTE_NORD),
    ("eye-care", PALETTE_EYE_CARE),
    ("high-contrast-dark", PALETTE_HIGH_CONTRAST_DARK),
    ("high-contrast-light", PALETTE_HIGH_CONTRAST_LIGHT),
];

/// Solarized Light palette (matches Solarized Dark structure)
pub const PALETTE_SOLARIZED_LIGHT: Palette = &[
    ("autoAccept", "rgb(133, 153, 0)"),                   // base1
    ("background", "rgb(253, 246, 227)"),                 // base3
    ("bashBorder", "rgb(220, 50, 47)"),                   // red
    ("bashMessageBackgroundColor", "rgb(238, 232, 213)"), // base2
    ("blue_FOR_SUBAGENTS_ONLY", "rgb(38, 139, 210)"),     // blue
    ("briefLabelClaude", "rgb(203, 75, 22)"),             // orange
    ("briefLabelYou", "rgb(42, 161, 152)"),               // cyan
    ("chromeYellow", "rgb(181, 137, 0)"),                 // yellow
    ("claude", "rgb(203, 75, 22)"),                       // orange
    ("claudeBlueShimmer_FOR_SYSTEM_SPINNER", "rgb(88, 166, 255)"), // lighter blue
    ("claudeBlue_FOR_SYSTEM_SPINNER", "rgb(38, 139, 210)"), // blue
    ("claudeShimmer", "rgb(236, 123, 60)"),               // lighter orange
    ("clawd_background", "rgb(253, 246, 227)"),           // base3
    ("clawd_body", "rgb(203, 75, 22)"),                   // orange
    ("cyan_FOR_SUBAGENTS_ONLY", "rgb(42, 161, 152)"),     // cyan
    ("diffAdded", "rgb(173, 213, 183)"),                  // light green blend
    ("diffAddedDimmed", "rgb(220, 230, 220)"),            // lighter green
    ("diffAddedWord", "rgb(133, 153, 0)"),                // green
    ("diffRemoved", "rgb(240, 183, 190)"),                // light red blend
    ("diffRemovedDimmed", "rgb(248, 220, 225)"),          // lighter red
    ("diffRemovedWord", "rgb(220, 50, 47)"),              // red
    ("error", "rgb(220, 50, 47)"),                        // red
    ("fastMode", "rgb(203, 75, 22)"),                     // orange
    ("fastModeShimmer", "rgb(236, 123, 60)"),             // lighter orange
    ("green_FOR_SUBAGENTS_ONLY", "rgb(133, 153, 0)"),     // green
    ("ide", "rgb(42, 161, 152)"),                         // cyan
    ("inactive", "rgb(147, 161, 161)"),                   // base0
    ("inactiveShimmer", "rgb(101, 123, 131)"),            // base1
    ("inverseText", "rgb(0, 43, 54)"),                    // base03
    ("memoryBackgroundColor", "rgb(238, 232, 213)"),      // base2
    ("merged", "rgb(108, 113, 196)"),                     // violet
    ("messageActionsBackground", "rgb(238, 232, 213)"),   // base2
    ("orange_FOR_SUBAGENTS_ONLY", "rgb(203, 75, 22)"),    // orange
    ("permission", "rgb(42, 161, 152)"),                  // cyan
    ("permissionShimmer", "rgb(88, 190, 180)"),           // lighter cyan
    ("pink_FOR_SUBAGENTS_ONLY", "rgb(108, 113, 196)"),    // magenta
    ("planMode", "rgb(42, 161, 152)"),                    // cyan
    ("professionalBlue", "rgb(38, 139, 210)"),            // blue
    ("promptBorder", "rgb(147, 161, 161)"),               // base0
    ("promptBorderShimmer", "rgb(88, 110, 117)"),         // base1
    ("purple_FOR_SUBAGENTS_ONLY", "rgb(108, 113, 196)"),  // magenta
    ("rainbow_blue", "rgb(38, 139, 210)"),                // blue
    ("rainbow_blue_shimmer", "rgb(88, 166, 255)"),        // light blue
    ("rainbow_green", "rgb(133, 153, 0)"),                // green
    ("rainbow_green_shimmer", "rgb(173, 193, 50)"),       // light green
    ("rainbow_indigo", "rgb(108, 113, 196)"),             // magenta
    ("rainbow_indigo_shimmer", "rgb(158, 163, 246)"),     // light magenta
    ("rainbow_orange", "rgb(203, 75, 22)"),               // orange
    ("rainbow_orange_shimmer", "rgb(236, 123, 60)"),      // light orange
    ("rainbow_red", "rgb(220, 50, 47)"),                  // red
    ("rainbow_red_shimmer", "rgb(255, 100, 97)"),         // light red
    ("rainbow_violet", "rgb(108, 113, 196)"),             // magenta
    ("rainbow_violet_shimmer", "rgb(158, 163, 246)"),     // light magenta
    ("rainbow_yellow", "rgb(181, 137, 0)"),               // yellow
    ("rainbow_yellow_shimmer", "rgb(230, 187, 50)"),      // light yellow
    ("rate_limit_empty", "rgb(147, 161, 161)"),           // base0
    ("rate_limit_fill", "rgb(42, 161, 152)"),             // cyan
    ("red_FOR_SUBAGENTS_ONLY", "rgb(220, 50, 47)"),       // red
    ("remember", "rgb(42, 161, 152)"),                    // cyan
    ("selectionBg", "rgb(238, 232, 213)"),                // base2
    ("subtle", "rgb(147, 161, 161)"),                     // base0
    ("success", "rgb(133, 153, 0)"),                      // green
    ("suggestion", "rgb(42, 161, 152)"),                  // cyan
    ("text", "rgb(101, 123, 131)"),                       // base00
    ("userMessageBackground", "rgb(238, 232, 213)"),      // base2
    ("userMessageBackgroundHover", "rgb(253, 246, 227)"), // base3
    ("warning", "rgb(181, 137, 0)"),                      // yellow
    ("warningShimmer", "rgb(230, 187, 50)"),              // light yellow
    ("yellow_FOR_SUBAGENTS_ONLY", "rgb(181, 137, 0)"),    // yellow
];

/// Whether `name` is one of the palettes that exist only here. The legacy six are
/// deliberately excluded: their corpus `background` is a syntax accent, and
/// `Theme::surface_style` relies on that distinction.
pub fn is_extended_theme(name: &str) -> bool {
    matches!(
        name,
        "solarized-dark"
            | "solarized-light"
            | "nord"
            | "eye-care"
            | "high-contrast-dark"
            | "high-contrast-light"
    )
}

/// Get palette for extended theme name
pub fn extended_palette(name: &str) -> Option<Palette> {
    EXTENDED_PALETTES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, table)| *table)
}

/// Resolve extended theme name (includes new themes)
pub fn extended_theme_for_name(name: &str) -> &'static str {
    match name {
        // Original themes
        "light" => "light",
        "light-ansi" => "light-ansi",
        "dark-ansi" => "dark-ansi",
        "light-daltonized" => "light-daltonized",
        "dark-daltonized" => "dark-daltonized",
        // New themes
        "solarized-dark" => "solarized-dark",
        "solarized-light" => "solarized-light",
        "nord" => "nord",
        "eye-care" => "eye-care",
        "high-contrast-dark" => "high-contrast-dark",
        "high-contrast-light" => "high-contrast-light",
        // Default fallback (dark)
        _ => "dark",
    }
}
