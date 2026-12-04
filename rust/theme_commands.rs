//! Theme switching commands for runtime theme changes

use anyhow::Result;

/// Switch theme command - changes theme at runtime
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn switch_theme(theme_name: &str) -> Result<String> {
    crate::themes::switch_to(theme_name)
        .map_err(|e| anyhow::anyhow!("Failed to switch theme: {}", e))?;

    Ok(format!("Switched to theme: {}", theme_name))
}

/// List available themes
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn list_themes() -> Vec<(&'static str, &'static str)> {
    crate::themes::ThemeSwitcher::available_themes()
}

/// Save current theme to config
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn save_theme() -> Result<String> {
    crate::themes::save_current().map_err(|e| anyhow::anyhow!("Failed to save theme: {}", e))?;

    Ok("Theme saved to config".to_string())
}

/// Get current theme info
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn current_theme_info() -> String {
    let config = crate::themes::current();
    format!(
        "Current theme: {}\n\
         Palette: {}\n\
         Font: {} {}pt ({})\n\
         Spacing: input={}rows, margin={}rows, padding={}rows",
        config.name,
        config.palette,
        if config.font.family.is_empty() {
            "default"
        } else {
            &config.font.family
        },
        config.font.size,
        config.font.weight,
        config.spacing.input_height,
        config.spacing.section_margin,
        config.spacing.padding
    )
}

/// Preview theme without saving
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn preview_theme(theme_name: &str) -> Result<String> {
    let mut switcher = crate::themes::ThemeSwitcher::new();
    switcher
        .preview(theme_name)
        .map_err(|e| anyhow::anyhow!("Failed to preview theme: {}", e))?;

    Ok(format!(
        "Previewing theme: {} (use /theme-accept or /theme-cancel)",
        theme_name
    ))
}
