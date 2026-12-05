//! Theme configuration structures

use serde::{Deserialize, Serialize};

/// Complete theme configuration including colors, fonts, and spacing
#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ThemeConfig {
    /// Theme name (e.g., "dark", "solarized-dark", "nord")
    pub name: String,

    /// Font configuration
    pub font: FontConfig,

    /// Spacing and layout properties
    pub spacing: SpacingConfig,

    /// Color palette name (references tty::theme palettes)
    pub palette: String,
}

/// Font configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct FontConfig {
    /// Font family (terminal default if empty)
    pub family: String,

    /// Font size in points (0 = terminal default)
    pub size: u16,

    /// Font weight: "normal", "bold", "light"
    pub weight: String,

    /// Line height multiplier (1.0 = default, 1.5 = 1.5x spacing)
    pub line_height: f32,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            family: String::new(),
            size: 0,
            weight: "normal".to_string(),
            line_height: 1.0,
        }
    }
}

/// Spacing and layout configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SpacingConfig {
    /// Padding around main content (rows)
    pub padding: u16,

    /// Margin between UI sections (rows)
    pub section_margin: u16,

    /// Input area height (rows, 0 = auto)
    pub input_height: u16,

    /// Maximum progress rows to show
    pub max_progress_rows: u16,
}

impl Default for SpacingConfig {
    fn default() -> Self {
        Self {
            padding: 0,
            section_margin: 1,
            input_height: 8,
            max_progress_rows: 3,
        }
    }
}

impl ThemeConfig {
    /// Load theme from settings
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn from_settings() -> Self {
        // Try to load from config file, fall back to default
        Self::load_from_config().unwrap_or_else(|_| Self::default())
    }

    /// Create theme from name
    pub fn from_name(name: &str) -> Result<Self, String> {
        let palette = match name {
            "solarized-dark"
            | "solarized-light"
            | "nord"
            | "eye-care"
            | "high-contrast-dark"
            | "high-contrast-light" => name.to_string(),
            // Map to existing palettes
            other => other.to_string(),
        };

        Ok(Self {
            name: name.to_string(),
            palette,
            ..Self::default()
        })
    }

    /// Load from config file
    fn load_from_config() -> Result<Self, String> {
        // Read from ~/.codeness/theme.json
        let home = dirs::home_dir().ok_or("Cannot find home directory")?;
        let config_dir = home.join(".codeness");
        let theme_path = config_dir.join("theme.json");

        if !theme_path.exists() {
            return Err("Theme config not found".to_string());
        }

        let content = std::fs::read_to_string(&theme_path)
            .map_err(|e| format!("Cannot read theme config: {}", e))?;

        serde_json::from_str(&content).map_err(|e| format!("Invalid theme config: {}", e))
    }

    /// Save to config file
    pub fn save_to_config(&self) -> Result<(), String> {
        let home = dirs::home_dir().ok_or("Cannot find home directory")?;
        let config_dir = home.join(".codeness");

        std::fs::create_dir_all(&config_dir)
            .map_err(|e| format!("Cannot create config dir: {}", e))?;

        let theme_path = config_dir.join("theme.json");
        let content = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Cannot serialize theme: {}", e))?;

        std::fs::write(&theme_path, content)
            .map_err(|e| format!("Cannot write theme config: {}", e))
    }
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            name: "dark".to_string(),
            font: FontConfig::default(),
            spacing: SpacingConfig::default(),
            palette: "dark".to_string(),
        }
    }
}
