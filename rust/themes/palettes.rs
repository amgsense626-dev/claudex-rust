//! Extended color palettes for new themes: Solarized, Nord, eye-care variants, high-contrast

use crate::tty::theme_corpus::Palette;

/// Solarized dark theme palette - optimized for readability
pub const PALETTE_SOLARIZED_DARK: Palette = &[
    ("autoAccept", "rgb(181, 137, 0)"),               // base1
    ("background", "rgb(0, 43, 54)"),                 // base03
    ("bashBorder", "rgb(220, 50, 47)"),               // red
    ("bashMessageBackgroundColor", "rgb(7, 54, 66)"), // base02
    ("blue_FOR_SUBAGENTS_ONLY", "rgb(38, 139, 210)"), // blue
    ("briefLabelClaude", "rgb(203, 75, 22)"),         // orange
    ("briefLabelYou", "rgb(42, 161, 152)"),           // cyan
    ("chromeYellow", "rgb(181, 137, 0)"),             // yellow
    ("claude", "rgb(203, 75, 22)"),                   // orange
    ("claudeBlueShimmer_FOR_SYSTEM_SPINNER", "rgb(88, 166, 255)"), // lighter blue
    ("claudeBlue_FOR_SYSTEM_SPINNER", "rgb(38, 139, 210)"), // blue
    ("claudeShimmer", "rgb(236, 123, 60)"),           // lighter orange
    ("clawd_background", "rgb(0, 43, 54)"),           // base03
    ("clawd_body", "rgb(203, 75, 22)"),               // orange
    ("cyan_FOR_SUBAGENTS_ONLY", "rgb(42, 161, 152)"), // cyan
    ("diffAdded", "rgb(70, 130, 60)"),                // green blend
    ("diffAddedDimmed", "rgb(45, 85, 40)"),           // darker green
    ("diffAddedWord", "rgb(133, 153, 0)"),            // green
    ("diffRemoved", "rgb(150, 60, 50)"),              // red blend
    ("diffRemovedDimmed", "rgb(90, 40, 35)"),         // darker red
    ("diffRemovedWord", "rgb(220, 50, 47)"),          // red
    ("error", "rgb(220, 50, 47)"),                    // red
    ("fastMode", "rgb(203, 75, 22)"),                 // orange
    ("fastModeShimmer", "rgb(236, 123, 60)"),         // lighter orange
    ("green_FOR_SUBAGENTS_ONLY", "rgb(133, 153, 0)"), // green
    ("ide", "rgb(42, 161, 152)"),                     // cyan
    ("inactive", "rgb(101, 123, 131)"),               // base1
    ("inactiveShimmer", "rgb(147, 161, 161)"),        // base0
    ("inverseText", "rgb(253, 246, 227)"),            // base3
    ("memoryBackgroundColor", "rgb(7, 54, 66)"),      // base02
    ("merged", "rgb(108, 113, 196)"),                 // violet
    ("messageActionsBackground", "rgb(7, 54, 66)"),   // base02
    ("orange_FOR_SUBAGENTS_ONLY", "rgb(203, 75, 22)"), // orange
    ("permission", "rgb(42, 161, 152)"),              // cyan
    ("permissionShimmer", "rgb(88, 190, 180)"),       // lighter cyan
    ("pink_FOR_SUBAGENTS_ONLY", "rgb(108, 113, 196)"), // magenta
    ("planMode", "rgb(42, 161, 152)"),                // cyan
    ("professionalBlue", "rgb(38, 139, 210)"),        // blue
    ("promptBorder", "rgb(88, 110, 117)"),            // base1 mix
    ("promptBorderShimmer", "rgb(147, 161, 161)"),    // base0
    ("purple_FOR_SUBAGENTS_ONLY", "rgb(108, 113, 196)"), // magenta
    ("rainbow_blue", "rgb(38, 139, 210)"),            // blue
    ("rainbow_blue_shimmer", "rgb(88, 166, 255)"),    // light blue
    ("rainbow_green", "rgb(133, 153, 0)"),            // green
    ("rainbow_green_shimmer", "rgb(173, 193, 50)"),   // light green
    ("rainbow_indigo", "rgb(108, 113, 196)"),         // magenta
    ("rainbow_indigo_shimmer", "rgb(158, 163, 246)"), // light magenta
    ("rainbow_orange", "rgb(203, 75, 22)"),           // orange
    ("rainbow_orange_shimmer", "rgb(236, 123, 60)"),  // light orange
    ("rainbow_red", "rgb(220, 50, 47)"),              // red
    ("rainbow_red_shimmer", "rgb(255, 100, 97)"),     // light red
    ("rainbow_violet", "rgb(108, 113, 196)"),         // magenta
    ("rainbow_violet_shimmer", "rgb(158, 163, 246)"), // light magenta
    ("rainbow_yellow", "rgb(181, 137, 0)"),           // yellow
    ("rainbow_yellow_shimmer", "rgb(230, 187, 50)"),  // light yellow
    ("rate_limit_empty", "rgb(88, 110, 117)"),        // base1
    ("rate_limit_fill", "rgb(42, 161, 152)"),         // cyan
    ("red_FOR_SUBAGENTS_ONLY", "rgb(220, 50, 47)"),   // red
    ("remember", "rgb(42, 161, 152)"),                // cyan
    ("selectionBg", "rgb(7, 54, 66)"),                // base02
    ("subtle", "rgb(88, 110, 117)"),                  // base01
    ("success", "rgb(133, 153, 0)"),                  // green
    ("suggestion", "rgb(42, 161, 152)"),              // cyan
    ("text", "rgb(131, 148, 150)"),                   // base0
    ("userMessageBackground", "rgb(7, 54, 66)"),      // base02
    ("userMessageBackgroundHover", "rgb(0, 43, 54)"), // base03
    ("warning", "rgb(181, 137, 0)"),                  // yellow
    ("warningShimmer", "rgb(230, 187, 50)"),          // light yellow
    ("yellow_FOR_SUBAGENTS_ONLY", "rgb(181, 137, 0)"), // yellow
];

/// Nord theme palette - arctic, north-bluish color scheme
pub const PALETTE_NORD: Palette = &[
    ("autoAccept", "rgb(163, 190, 140)"), // nord14 green
    ("background", "rgb(46, 52, 64)"),    // nord0
    ("bashBorder", "rgb(191, 97, 106)"),  // nord11 red
    ("bashMessageBackgroundColor", "rgb(36, 41, 51)"), // nord1
    ("blue_FOR_SUBAGENTS_ONLY", "rgb(136, 192, 208)"), // nord9 light blue
    ("briefLabelClaude", "rgb(208, 135, 112)"), // nord12 orange
    ("briefLabelYou", "rgb(129, 161, 193)"), // nord9 blue
    ("chromeYellow", "rgb(235, 203, 139)"), // nord13 yellow
    ("claude", "rgb(208, 135, 112)"),     // nord12 orange
    ("claudeBlueShimmer_FOR_SYSTEM_SPINNER", "rgb(136, 192, 208)"), // nord9
    ("claudeBlue_FOR_SYSTEM_SPINNER", "rgb(129, 161, 193)"), // nord9
    ("claudeShimmer", "rgb(229, 161, 142)"), // lighter orange
    ("clawd_background", "rgb(46, 52, 64)"), // nord0
    ("clawd_body", "rgb(208, 135, 112)"), // nord12
    ("cyan_FOR_SUBAGENTS_ONLY", "rgb(143, 188, 187)"), // nord8 cyan
    ("diffAdded", "rgb(100, 130, 100)"),  // green blend
    ("diffAddedDimmed", "rgb(60, 90, 60)"), // darker green
    ("diffAddedWord", "rgb(163, 190, 140)"), // nord14
    ("diffRemoved", "rgb(140, 80, 90)"),  // red blend
    ("diffRemovedDimmed", "rgb(80, 50, 60)"), // darker red
    ("diffRemovedWord", "rgb(191, 97, 106)"), // nord11
    ("error", "rgb(191, 97, 106)"),       // nord11 red
    ("fastMode", "rgb(208, 135, 112)"),   // nord12
    ("fastModeShimmer", "rgb(229, 161, 142)"), // lighter
    ("green_FOR_SUBAGENTS_ONLY", "rgb(163, 190, 140)"), // nord14
    ("ide", "rgb(129, 161, 193)"),        // nord9
    ("inactive", "rgb(76, 86, 106)"),     // nord3
    ("inactiveShimmer", "rgb(216, 222, 233)"), // nord6
    ("inverseText", "rgb(236, 239, 244)"), // nord6
    ("memoryBackgroundColor", "rgb(36, 41, 51)"), // nord1
    ("merged", "rgb(136, 192, 208)"),     // nord9
    ("messageActionsBackground", "rgb(36, 41, 51)"), // nord1
    ("orange_FOR_SUBAGENTS_ONLY", "rgb(208, 135, 112)"), // nord12
    ("permission", "rgb(143, 188, 187)"), // nord8
    ("permissionShimmer", "rgb(163, 211, 206)"), // lighter cyan
    ("pink_FOR_SUBAGENTS_ONLY", "rgb(191, 97, 106)"), // nord11
    ("planMode", "rgb(143, 188, 187)"),   // nord8
    ("professionalBlue", "rgb(129, 161, 193)"), // nord9
    ("promptBorder", "rgb(76, 86, 106)"), // nord3
    ("promptBorderShimmer", "rgb(216, 222, 233)"), // nord6
    ("purple_FOR_SUBAGENTS_ONLY", "rgb(136, 192, 208)"), // nord9
    ("rainbow_blue", "rgb(129, 161, 193)"), // nord9
    ("rainbow_blue_shimmer", "rgb(136, 192, 208)"), // nord9 light
    ("rainbow_green", "rgb(163, 190, 140)"), // nord14
    ("rainbow_green_shimmer", "rgb(191, 215, 165)"), // lighter green
    ("rainbow_indigo", "rgb(136, 192, 208)"), // nord9
    ("rainbow_indigo_shimmer", "rgb(163, 211, 230)"), // lighter
    ("rainbow_orange", "rgb(208, 135, 112)"), // nord12
    ("rainbow_orange_shimmer", "rgb(229, 161, 142)"), // lighter
    ("rainbow_red", "rgb(191, 97, 106)"), // nord11
    ("rainbow_red_shimmer", "rgb(216, 141, 150)"), // lighter
    ("rainbow_violet", "rgb(136, 192, 208)"), // nord9
    ("rainbow_violet_shimmer", "rgb(163, 211, 230)"), // lighter
    ("rainbow_yellow", "rgb(235, 203, 139)"), // nord13
    ("rainbow_yellow_shimmer", "rgb(242, 219, 171)"), // lighter
    ("rate_limit_empty", "rgb(76, 86, 106)"), // nord3
    ("rate_limit_fill", "rgb(143, 188, 187)"), // nord8
    ("red_FOR_SUBAGENTS_ONLY", "rgb(191, 97, 106)"), // nord11
    ("remember", "rgb(163, 190, 140)"),   // nord14
    ("selectionBg", "rgb(36, 41, 51)"),   // nord1
    ("subtle", "rgb(76, 86, 106)"),       // nord3
    ("success", "rgb(163, 190, 140)"),    // nord14
    ("suggestion", "rgb(143, 188, 187)"), // nord8
    ("text", "rgb(216, 222, 233)"),       // nord4
    ("userMessageBackground", "rgb(36, 41, 51)"), // nord1
    ("userMessageBackgroundHover", "rgb(46, 52, 64)"), // nord0
    ("warning", "rgb(235, 203, 139)"),    // nord13
    ("warningShimmer", "rgb(242, 219, 171)"), // lighter yellow
    ("yellow_FOR_SUBAGENTS_ONLY", "rgb(235, 203, 139)"), // nord13
];

/// Eye-care theme - reduced blue light, optimized for extended viewing
pub const PALETTE_EYE_CARE: Palette = &[
    ("autoAccept", "rgb(200, 150, 50)"),               // warm accent
    ("background", "rgb(30, 32, 25)"),                 // dark warm
    ("bashBorder", "rgb(220, 100, 80)"),               // warm red
    ("bashMessageBackgroundColor", "rgb(40, 42, 35)"), // slightly lighter warm
    ("blue_FOR_SUBAGENTS_ONLY", "rgb(120, 160, 180)"), // desaturated blue
    ("briefLabelClaude", "rgb(220, 130, 60)"),         // warm orange
    ("briefLabelYou", "rgb(140, 160, 140)"),           // desaturated cyan
    ("chromeYellow", "rgb(220, 170, 50)"),             // warm yellow
    ("claude", "rgb(220, 130, 60)"),                   // warm orange
    ("claudeBlueShimmer_FOR_SYSTEM_SPINNER", "rgb(150, 180, 200)"), // lighter warm blue
    ("claudeBlue_FOR_SYSTEM_SPINNER", "rgb(120, 160, 180)"), // warm blue
    ("claudeShimmer", "rgb(240, 150, 100)"),           // lighter warm
    ("clawd_background", "rgb(30, 32, 25)"),           // dark warm
    ("clawd_body", "rgb(220, 130, 60)"),               // warm orange
    ("cyan_FOR_SUBAGENTS_ONLY", "rgb(140, 160, 140)"), // desaturated
    ("diffAdded", "rgb(80, 120, 60)"),                 // muted green
    ("diffAddedDimmed", "rgb(50, 80, 40)"),            // darker muted
    ("diffAddedWord", "rgb(130, 160, 80)"),            // warm green
    ("diffRemoved", "rgb(160, 80, 70)"),               // muted red
    ("diffRemovedDimmed", "rgb(100, 50, 45)"),         // darker muted
    ("diffRemovedWord", "rgb(220, 100, 80)"),          // warm red
    ("error", "rgb(220, 100, 80)"),                    // warm red
    ("fastMode", "rgb(220, 130, 60)"),                 // warm orange
    ("fastModeShimmer", "rgb(240, 150, 100)"),         // lighter warm
    ("green_FOR_SUBAGENTS_ONLY", "rgb(130, 160, 80)"), // warm green
    ("ide", "rgb(140, 160, 140)"),                     // desaturated cyan
    ("inactive", "rgb(120, 120, 100)"),                // neutral gray
    ("inactiveShimmer", "rgb(160, 160, 140)"),         // lighter neutral
    ("inverseText", "rgb(240, 240, 220)"),             // warm white
    ("memoryBackgroundColor", "rgb(40, 42, 35)"),      // warm bg
    ("merged", "rgb(150, 140, 180)"),                  // desaturated violet
    ("messageActionsBackground", "rgb(40, 42, 35)"),   // warm bg
    ("orange_FOR_SUBAGENTS_ONLY", "rgb(220, 130, 60)"), // warm
    ("permission", "rgb(140, 160, 140)"),              // desaturated cyan
    ("permissionShimmer", "rgb(170, 190, 170)"),       // lighter
    ("pink_FOR_SUBAGENTS_ONLY", "rgb(200, 110, 140)"), // warm pink
    ("planMode", "rgb(140, 160, 140)"),                // desaturated
    ("professionalBlue", "rgb(120, 160, 180)"),        // desaturated
    ("promptBorder", "rgb(100, 100, 85)"),             // neutral border
    ("promptBorderShimmer", "rgb(140, 140, 120)"),     // lighter
    ("purple_FOR_SUBAGENTS_ONLY", "rgb(150, 140, 180)"), // desaturated
    ("rainbow_blue", "rgb(120, 160, 180)"),            // warm blue
    ("rainbow_blue_shimmer", "rgb(150, 180, 200)"),    // lighter
    ("rainbow_green", "rgb(130, 160, 80)"),            // warm green
    ("rainbow_green_shimmer", "rgb(160, 190, 110)"),   // lighter
    ("rainbow_indigo", "rgb(150, 140, 180)"),          // desaturated
    ("rainbow_indigo_shimmer", "rgb(180, 170, 210)"),  // lighter
    ("rainbow_orange", "rgb(220, 130, 60)"),           // warm
    ("rainbow_orange_shimmer", "rgb(240, 150, 100)"),  // lighter
    ("rainbow_red", "rgb(220, 100, 80)"),              // warm red
    ("rainbow_red_shimmer", "rgb(240, 130, 110)"),     // lighter
    ("rainbow_violet", "rgb(150, 140, 180)"),          // desaturated
    ("rainbow_violet_shimmer", "rgb(180, 170, 210)"),  // lighter
    ("rainbow_yellow", "rgb(220, 170, 50)"),           // warm yellow
    ("rainbow_yellow_shimmer", "rgb(240, 190, 100)"),  // lighter
    ("rate_limit_empty", "rgb(100, 100, 85)"),         // neutral
    ("rate_limit_fill", "rgb(140, 160, 140)"),         // desaturated
    ("red_FOR_SUBAGENTS_ONLY", "rgb(220, 100, 80)"),   // warm red
    ("remember", "rgb(130, 160, 80)"),                 // warm green
    ("selectionBg", "rgb(40, 42, 35)"),                // warm bg
    ("subtle", "rgb(100, 100, 85)"),                   // neutral
    ("success", "rgb(130, 160, 80)"),                  // warm green
    ("suggestion", "rgb(140, 160, 140)"),              // desaturated
    ("text", "rgb(200, 200, 180)"),                    // warm white
    ("userMessageBackground", "rgb(40, 42, 35)"),      // warm bg
    ("userMessageBackgroundHover", "rgb(50, 52, 45)"), // lighter warm
    ("warning", "rgb(220, 170, 50)"),                  // warm yellow
    ("warningShimmer", "rgb(240, 190, 100)"),          // lighter
    ("yellow_FOR_SUBAGENTS_ONLY", "rgb(220, 170, 50)"), // warm
];

/// High contrast dark theme - maximum accessibility
pub const PALETTE_HIGH_CONTRAST_DARK: Palette = &[
    ("autoAccept", "rgb(255, 255, 0)"),                // bright yellow
    ("background", "rgb(0, 0, 0)"),                    // pure black
    ("bashBorder", "rgb(255, 0, 0)"),                  // bright red
    ("bashMessageBackgroundColor", "rgb(20, 20, 20)"), // near black
    ("blue_FOR_SUBAGENTS_ONLY", "rgb(0, 150, 255)"),   // bright blue
    ("briefLabelClaude", "rgb(255, 150, 0)"),          // bright orange
    ("briefLabelYou", "rgb(0, 200, 255)"),             // bright cyan
    ("chromeYellow", "rgb(255, 255, 0)"),              // bright yellow
    ("claude", "rgb(255, 150, 0)"),                    // bright orange
    ("claudeBlueShimmer_FOR_SYSTEM_SPINNER", "rgb(100, 200, 255)"), // bright blue
    ("claudeBlue_FOR_SYSTEM_SPINNER", "rgb(0, 150, 255)"),
    ("claudeShimmer", "rgb(255, 180, 50)"), // bright orange
    ("clawd_background", "rgb(0, 0, 0)"),   // pure black
    ("clawd_body", "rgb(255, 150, 0)"),     // bright
    ("cyan_FOR_SUBAGENTS_ONLY", "rgb(0, 200, 255)"), // bright cyan
    ("diffAdded", "rgb(0, 180, 0)"),        // bright green
    ("diffAddedDimmed", "rgb(0, 100, 0)"),  // dark green
    ("diffAddedWord", "rgb(0, 255, 0)"),    // bright lime
    ("diffRemoved", "rgb(180, 0, 0)"),      // bright red blend
    ("diffRemovedDimmed", "rgb(100, 0, 0)"), // dark red
    ("diffRemovedWord", "rgb(255, 0, 0)"),  // bright red
    ("error", "rgb(255, 0, 0)"),            // bright red
    ("fastMode", "rgb(255, 150, 0)"),       // bright
    ("fastModeShimmer", "rgb(255, 180, 50)"), // bright
    ("green_FOR_SUBAGENTS_ONLY", "rgb(0, 255, 0)"), // bright
    ("ide", "rgb(0, 150, 255)"),            // bright blue
    ("inactive", "rgb(128, 128, 128)"),     // mid gray
    ("inactiveShimmer", "rgb(192, 192, 192)"), // light gray
    ("inverseText", "rgb(255, 255, 255)"),  // white
    ("memoryBackgroundColor", "rgb(20, 20, 20)"), // near black
    ("merged", "rgb(150, 0, 255)"),         // bright magenta
    ("messageActionsBackground", "rgb(20, 20, 20)"), // near black
    ("orange_FOR_SUBAGENTS_ONLY", "rgb(255, 150, 0)"), // bright
    ("permission", "rgb(0, 200, 255)"),     // bright cyan
    ("permissionShimmer", "rgb(100, 230, 255)"), // lighter cyan
    ("pink_FOR_SUBAGENTS_ONLY", "rgb(255, 0, 150)"), // bright magenta
    ("planMode", "rgb(0, 200, 255)"),       // bright cyan
    ("professionalBlue", "rgb(0, 150, 255)"), // bright blue
    ("promptBorder", "rgb(255, 255, 255)"), // white
    ("promptBorderShimmer", "rgb(200, 200, 200)"), // light gray
    ("purple_FOR_SUBAGENTS_ONLY", "rgb(150, 0, 255)"), // bright magenta
    ("rainbow_blue", "rgb(0, 150, 255)"),   // bright blue
    ("rainbow_blue_shimmer", "rgb(100, 200, 255)"), // lighter blue
    ("rainbow_green", "rgb(0, 255, 0)"),    // bright green
    ("rainbow_green_shimmer", "rgb(100, 255, 100)"), // lighter
    ("rainbow_indigo", "rgb(150, 0, 255)"), // bright magenta
    ("rainbow_indigo_shimmer", "rgb(200, 100, 255)"), // lighter
    ("rainbow_orange", "rgb(255, 150, 0)"), // bright orange
    ("rainbow_orange_shimmer", "rgb(255, 180, 50)"), // lighter
    ("rainbow_red", "rgb(255, 0, 0)"),      // bright red
    ("rainbow_red_shimmer", "rgb(255, 100, 100)"), // lighter
    ("rainbow_violet", "rgb(150, 0, 255)"), // bright magenta
    ("rainbow_violet_shimmer", "rgb(200, 100, 255)"), // lighter
    ("rainbow_yellow", "rgb(255, 255, 0)"), // bright yellow
    ("rainbow_yellow_shimmer", "rgb(255, 255, 150)"), // lighter
    ("rate_limit_empty", "rgb(128, 128, 128)"), // mid gray
    ("rate_limit_fill", "rgb(0, 200, 255)"), // bright cyan
    ("red_FOR_SUBAGENTS_ONLY", "rgb(255, 0, 0)"), // bright red
    ("remember", "rgb(0, 200, 255)"),       // bright cyan
    ("selectionBg", "rgb(50, 50, 50)"),     // dark gray
    ("subtle", "rgb(128, 128, 128)"),       // mid gray
    ("success", "rgb(0, 255, 0)"),          // bright green
    ("suggestion", "rgb(0, 150, 255)"),     // bright blue
    ("text", "rgb(255, 255, 255)"),         // white
    ("userMessageBackground", "rgb(20, 20, 20)"), // near black
    ("userMessageBackgroundHover", "rgb(40, 40, 40)"), // dark gray
    ("warning", "rgb(255, 255, 0)"),        // bright yellow
    ("warningShimmer", "rgb(255, 255, 150)"), // lighter yellow
    ("yellow_FOR_SUBAGENTS_ONLY", "rgb(255, 255, 0)"), // bright yellow
];

/// High contrast light theme - maximum accessibility
pub const PALETTE_HIGH_CONTRAST_LIGHT: Palette = &[
    ("autoAccept", "rgb(0, 0, 150)"),                     // dark blue
    ("background", "rgb(255, 255, 255)"),                 // pure white
    ("bashBorder", "rgb(150, 0, 0)"),                     // dark red
    ("bashMessageBackgroundColor", "rgb(240, 240, 240)"), // light gray
    ("blue_FOR_SUBAGENTS_ONLY", "rgb(0, 0, 200)"),        // dark blue
    ("briefLabelClaude", "rgb(150, 100, 0)"),             // dark orange
    ("briefLabelYou", "rgb(0, 100, 150)"),                // dark cyan
    ("chromeYellow", "rgb(150, 100, 0)"),                 // dark yellow
    ("claude", "rgb(150, 100, 0)"),                       // dark orange
    ("claudeBlueShimmer_FOR_SYSTEM_SPINNER", "rgb(0, 50, 200)"), // dark blue
    ("claudeBlue_FOR_SYSTEM_SPINNER", "rgb(0, 0, 200)"),  // dark blue
    ("claudeShimmer", "rgb(180, 120, 20)"),               // dark orange
    ("clawd_background", "rgb(255, 255, 255)"),           // white
    ("clawd_body", "rgb(150, 100, 0)"),                   // dark
    ("cyan_FOR_SUBAGENTS_ONLY", "rgb(0, 100, 150)"),      // dark cyan
    ("diffAdded", "rgb(0, 100, 0)"),                      // dark green
    ("diffAddedDimmed", "rgb(150, 200, 150)"),            // light green
    ("diffAddedWord", "rgb(0, 150, 0)"),                  // green
    ("diffRemoved", "rgb(150, 0, 0)"),                    // dark red
    ("diffRemovedDimmed", "rgb(200, 150, 150)"),          // light red
    ("diffRemovedWord", "rgb(200, 0, 0)"),                // bright red
    ("error", "rgb(150, 0, 0)"),                          // dark red
    ("fastMode", "rgb(150, 100, 0)"),                     // dark orange
    ("fastModeShimmer", "rgb(200, 150, 50)"),             // lighter
    ("green_FOR_SUBAGENTS_ONLY", "rgb(0, 100, 0)"),       // dark green
    ("ide", "rgb(0, 0, 200)"),                            // dark blue
    ("inactive", "rgb(100, 100, 100)"),                   // dark gray
    ("inactiveShimmer", "rgb(150, 150, 150)"),            // light gray
    ("inverseText", "rgb(0, 0, 0)"),                      // black
    ("memoryBackgroundColor", "rgb(240, 240, 240)"),      // light gray
    ("merged", "rgb(100, 0, 150)"),                       // dark magenta
    ("messageActionsBackground", "rgb(240, 240, 240)"),   // light gray
    ("orange_FOR_SUBAGENTS_ONLY", "rgb(150, 100, 0)"),    // dark
    ("permission", "rgb(0, 100, 150)"),                   // dark cyan
    ("permissionShimmer", "rgb(0, 150, 200)"),            // lighter cyan
    ("pink_FOR_SUBAGENTS_ONLY", "rgb(150, 0, 100)"),      // dark magenta
    ("planMode", "rgb(0, 100, 150)"),                     // dark cyan
    ("professionalBlue", "rgb(0, 0, 200)"),               // dark blue
    ("promptBorder", "rgb(0, 0, 0)"),                     // black
    ("promptBorderShimmer", "rgb(100, 100, 100)"),        // dark gray
    ("purple_FOR_SUBAGENTS_ONLY", "rgb(100, 0, 150)"),    // dark magenta
    ("rainbow_blue", "rgb(0, 0, 200)"),                   // dark blue
    ("rainbow_blue_shimmer", "rgb(0, 50, 220)"),          // lighter
    ("rainbow_green", "rgb(0, 100, 0)"),                  // dark green
    ("rainbow_green_shimmer", "rgb(0, 150, 0)"),          // lighter
    ("rainbow_indigo", "rgb(100, 0, 150)"),               // dark magenta
    ("rainbow_indigo_shimmer", "rgb(150, 50, 200)"),      // lighter
    ("rainbow_orange", "rgb(150, 100, 0)"),               // dark orange
    ("rainbow_orange_shimmer", "rgb(200, 150, 50)"),      // lighter
    ("rainbow_red", "rgb(150, 0, 0)"),                    // dark red
    ("rainbow_red_shimmer", "rgb(200, 50, 50)"),          // lighter
    ("rainbow_violet", "rgb(100, 0, 150)"),               // dark magenta
    ("rainbow_violet_shimmer", "rgb(150, 50, 200)"),      // lighter
    ("rainbow_yellow", "rgb(150, 100, 0)"),               // dark yellow
    ("rainbow_yellow_shimmer", "rgb(200, 150, 50)"),      // lighter
    ("rate_limit_empty", "rgb(100, 100, 100)"),           // dark gray
    ("rate_limit_fill", "rgb(0, 100, 150)"),              // dark cyan
    ("red_FOR_SUBAGENTS_ONLY", "rgb(150, 0, 0)"),         // dark red
    ("remember", "rgb(0, 100, 150)"),                     // dark cyan
    ("selectionBg", "rgb(200, 200, 255)"),                // light blue
    ("subtle", "rgb(100, 100, 100)"),                     // dark gray
    ("success", "rgb(0, 100, 0)"),                        // dark green
    ("suggestion", "rgb(0, 0, 200)"),                     // dark blue
    ("text", "rgb(0, 0, 0)"),                             // black
    ("userMessageBackground", "rgb(240, 240, 240)"),      // light gray
    ("userMessageBackgroundHover", "rgb(220, 220, 220)"), // lighter gray
    ("warning", "rgb(150, 100, 0)"),                      // dark yellow
    ("warningShimmer", "rgb(200, 150, 50)"),              // lighter
    ("yellow_FOR_SUBAGENTS_ONLY", "rgb(150, 100, 0)"),    // dark yellow
];
