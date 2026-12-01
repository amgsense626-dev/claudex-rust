//! Paired foregrounds and surfaces for the default RGB themes. Other modes keep
//! their own ANSI and color-vision-friendly palettes.

use ratatui::style::Color;

pub(crate) fn color(name: &str, role: &str) -> Option<Color> {
    let light = match name {
        "dark" => false,
        "light" => true,
        _ => return None,
    };
    let (dark, paper) = match role {
        "background" => (0x181B20, 0xFAFAF8),
        "text" => (0xE8E8E8, 0x242424),
        "userMessageBackground" => (0x373737, 0xF0F0F0),
        "messageActionsBackground" => (0x262B32, 0xEDF0F2),
        "userMessageBackgroundHover" => (0x303640, 0xE1E6E9),
        "selectionBg" => (0x304355, 0xC9DDF0),
        "promptBorder" => (0x71808C, 0x788590),
        "suggestion" | "syntaxFunction" => (0x93CCFF, 0x164D81),
        "permission" | "syntaxKeyword" => (0xD2AEF7, 0x69348A),
        "success" | "syntaxString" => (0x94D9B2, 0x195C43),
        "warning" => (0xF2C482, 0x794900),
        "error" => (0xFFADB0, 0x982E43),
        _ => return None,
    };
    let [_, r, g, b] = u32::to_be_bytes(if light { paper } else { dark });
    Some(Color::Rgb(r, g, b))
}
