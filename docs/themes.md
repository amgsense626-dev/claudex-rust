# Multi-Theme System Implementation

## Interactive TUI

`/theme` previews the focused row. Enter saves the selection in `config.json` and applies it to the current session; Esc discards the preview. The interactive picker renders the legacy six-palette vocabulary (the compiled build keeps the gated `auto` row out of the picker). The extra palettes described below are added to the renderer and can be selected by name with `/theme <name>` or a persisted `theme` value; they are not rendered as picker rows.

Customize individual roles in `$CODENESS_CONFIG_DIR/config.json` (normally `~/.codeness/config.json`), then restart. Overrides follow the resolved palette, including when `theme` is `auto`. Unknown roles and malformed values are ignored. Use `#RRGGBB` or a named `ansi:` color.

### Layout contract

The prompt surface is a three-part stack, top to bottom:

1. **Session rail** - one non-wrapping row with the model, then project/billing/session metadata as width allows. It is hidden only when the welcome banner owns the top of the screen.
2. **Conversation preview** - the newest transcript rows, capped at 3 / 6 / 8 rows for Compact / Standard / Wide. It never takes the editor's rows and is suppressed while a dialog, search or suggestion list owns the keyboard. `ctrl+O` remains the full transcript, with scrolling, selection, find and OSC 8 links.
3. **Composer + status** - the editor, progress rows and exactly one primary status row. The session rail and status row are the last chrome dropped on short terminals; preview, welcome banner, progress and panels go first.

The transcript screen (`ctrl+O`) keeps its full-height reader: one conversation header row, the scrollable body, and one footer row. `Esc` returns to the prompt.

Message blocks use a restrained role language:

- user: `❯` marker and the user-message background, literal markdown;
- assistant: `●` marker, Markdown body, optional timestamp/model metadata on the first row;
- tool: `Tool:`/`◇` marker, bold tool name, quiet right-aligned `running` / `✓ done` / `✗ failed` state on wide rows;
- thinking: `∴` marker, dim italic text; its result row remains attached to the tool call;
- error: `error` colour, with the same inline block geometry as the row it failed;
- system: dim, marker-free notices.

Every row is measured in display cells, so CJK and emoji never shift the block gutter. Long tool output is capped and ends with a `… +N lines (ctrl+o …)` hint; the live band pins a `▌` cursor to the last row without adding a row.

```json
{
  "theme": "auto",
  "themeOverrides": {
    "dark": { "syntaxKeyword": "#E2BBFF", "promptBorder": "#83909C" },
    "light": { "syntaxKeyword": "#633380", "suggestion": "#164D81" }
  }
}
```

The default dark and light RGB themes use separate colors for code keywords, functions, strings, status messages, borders and selected text backgrounds. ANSI themes use the terminal's own palette, so their contrast depends on terminal settings.

## Extended API overview

The extended API exposes 12 palette names, runtime switching, font/spacing configuration, and a separate persistent store. It is compiled into the binary alongside the interactive TUI theme path.

## Architecture

### Core Modules

1. **`rust/themes/`** - New theme system module
   - `mod.rs` - Main interface with runtime switching (OnceLock + RwLock)
   - `config.rs` - ThemeConfig, FontConfig, SpacingConfig structures
   - `palettes.rs` - 6 new color palettes (each with 69 tokens)
   - `switcher.rs` - ThemeSwitcher for preview/accept/cancel workflow
   - `tests.rs` - Unit tests

2. **`rust/theme_commands.rs`** - Command interface
   - `switch_theme()` - Direct theme switch
   - `preview_theme()` - Preview without saving
   - `list_themes()` - Available themes
   - `current_theme_info()` - Display current config
   - `save_theme()` - Persist to ~/.codeness/theme.json

3. **`rust/theme_ui.rs`** - UI integration
   - `apply_theme_style()` - Convert theme tokens to ratatui styles
   - `parse_color()` - RGB and ANSI color parsing
   - `get_spacing()` - Retrieve spacing configuration

4. **`rust/tty/theme_extended.rs`** - Bridge layer
   - `EXTENDED_THEME_NAMES` - 12 theme names
   - `EXTENDED_PALETTES` - Palette lookup including new themes
   - `extended_palette()` - Get palette by name

## Built-in Themes

### Original (6)
- `dark` - Default dark theme
- `light` - Default light theme
- `dark-daltonized` - Colorblind-friendly dark
- `light-daltonized` - Colorblind-friendly light
- `dark-ansi` - ANSI colors dark
- `light-ansi` - ANSI colors light

### New (6)
- `solarized-dark` - Solarized dark palette (optimized readability)
- `solarized-light` - Solarized light palette
- `nord` - Arctic, north-bluish color scheme
- `eye-care` - Reduced blue light for extended viewing
- `high-contrast-dark` - Maximum accessibility dark
- `high-contrast-light` - Maximum accessibility light

## Color Palette Structure

Each palette contains 69 color tokens:
- UI elements: `text`, `background`, `subtle`, `inactive`
- Semantic: `error`, `warning`, `success`, `permission`
- Diff: `diffAdded`, `diffRemoved`, `diffAddedWord`, etc.
- Branding: `claude`, `claudeShimmer`, `fastMode`
- Rainbow: 7 colors × 2 variants (normal + shimmer)
- Subagent colors: `blue_FOR_SUBAGENTS_ONLY`, etc.

Format: `"rgb(R,G,B)"` or `"ansi:colorname"`

## Configuration Structure

```rust
ThemeConfig {
    name: String,           // Theme identifier
    palette: String,        // Color palette name
    font: FontConfig {
        family: String,     // Font family (empty = terminal default)
        size: u16,          // Size in points (0 = default)
        weight: String,     // "normal", "bold", "light"
        line_height: f32,   // Line spacing multiplier
    },
    spacing: SpacingConfig {
        padding: u16,              // Content padding (rows)
        section_margin: u16,       // Section spacing (rows)
        input_height: u16,         // Input area height (0 = auto)
        max_progress_rows: u16,    // Max progress indicators
    },
}
```

Stored in: `~/.codeness/theme.json` by the extended API. The `/theme` command persists its `theme` value in `config.json` instead.

## Runtime Theme Switching

### Implementation
- Global state: `OnceLock<Arc<RwLock<ThemeConfig>>>`
- Thread-safe read/write access
- Lock poisoning handled gracefully (uses poisoned value)

### API
```rust
// Direct switch (immediate effect)
themes::switch_to("nord")?;

// Preview workflow (with rollback)
let mut switcher = ThemeSwitcher::new();
switcher.preview("solarized-dark")?;  // Try it out
switcher.accept()?;                    // Keep it
// or
switcher.cancel()?;                    // Revert to original

// Save to config
themes::save_current()?;

// Get current config
let config = themes::current();
```

## UI Integration

### Color Application
```rust
use crate::theme_ui::apply_theme_style;

let style = apply_theme_style(&theme, "error");  // Returns ratatui::Style
```

### Spacing Retrieval
```rust
use crate::theme_ui::get_spacing;

let (padding, margin, input_height) = get_spacing();
```

### Existing UI Components
Theme tokens resolve through `tty::theme::Theme::style()`:
```rust
let error_style = theme.style("error").unwrap_or_default();
```

Extended themes integrate transparently via `theme_extended::extended_palette()`.

## Command Interface

### Slash commands
- `/theme` - Open the interactive picker (or list the available names when no picker is active)
- `/theme <name>` - Persist a legacy or extended palette name to `config.json`

The `theme_commands` preview/accept/cancel API is programmatic; it is not exposed as separate `/theme-list`, `/theme-preview`, `/theme-accept`, `/theme-cancel`, or `/theme-info` slash commands.

### Programmatic
```rust
use crate::theme_commands;

// Switch and display info
let result = theme_commands::switch_theme("nord")?;
println!("{}", result);

// List themes
for (name, label) in theme_commands::list_themes() {
    println!("{}: {}", name, label);
}

// Show current
println!("{}", theme_commands::current_theme_info());
```

## Testing

### Unit Tests (`rust/themes/tests.rs`)
- Theme creation for all 12 themes
- Default configuration validation
- ThemeSwitcher workflow
- Font/spacing defaults
- Available themes list

### Integration Tests (manual)
1. Switch theme: `theme_commands::switch_theme("nord")?`
2. Verify UI updates with new colors
3. Save config: `theme_commands::save_theme()?`
4. Restart app, verify theme persisted
5. Preview workflow: preview → accept/cancel
6. Test all 12 themes render correctly

## File Structure

```
rust/
├── main.rs (added mod theme_commands, theme_ui, themes)
├── theme_commands.rs (command interface)
├── theme_ui.rs (UI integration helpers)
├── themes/
│   ├── mod.rs (main module + runtime switching)
│   ├── config.rs (ThemeConfig structures)
│   ├── palettes.rs (6 new palettes)
│   ├── switcher.rs (ThemeSwitcher)
│   └── tests.rs (unit tests)
├── tty.rs (declares `mod theme_extended`)
└── tty/
    ├── theme.rs (original theme system)
    ├── theme_corpus.rs (original 6 palettes)
    ├── theme_picker.rs (theme selection dialog)
    └── theme_extended.rs (bridge to new themes)
```

There is no `rust/tty/tty.rs` file. The interactive picker keeps the legacy
six-palette vocabulary, while `/theme <name>` and a persisted `theme` value can
select the extended palettes.

## Dependencies

No new external dependencies required:
- Uses existing `serde`, `serde_json` for config serialization
- Uses existing `dirs` for home directory resolution
- Uses existing `ratatui` for color/style types
- Standard library `Arc`, `RwLock`, `OnceLock` for concurrency

## Backward Compatibility

- Original 6 themes unchanged
- Existing `tty::theme` API preserved
- Color token system (69 tokens) maintained
- UI components require no changes to use existing themes
- New themes opt-in via explicit name selection

## Future Enhancements

1. **Custom Themes** - User-defined palettes in config
2. **Theme Editor** - Interactive palette customization
3. **Import/Export** - Share theme files
4. **Dark/Light Auto-switch** - Follow system time or OS setting
5. **Per-Panel Themes** - Different themes for different UI areas
6. **Gradual Transitions** - Fade between themes
7. **Terminal Detection** - Auto-select high-contrast for accessibility needs

## Usage Example

```rust
// At application startup
use crate::themes;

// Load saved theme or default
let theme = themes::current();
println!("Starting with theme: {}", theme.name);

// User switches theme via command
theme_commands::switch_theme("nord")?;

// UI automatically uses new theme on next render
// (theme system uses global singleton)

// Save choice for next session
theme_commands::save_theme()?;

// Or use preview workflow
let mut switcher = ThemeSwitcher::new();
switcher.preview("eye-care")?;
// User sees changes...
if user_likes_it {
    switcher.accept()?;
} else {
    switcher.cancel()?;
}
```

## Implementation Notes

### Lock Poisoning
Theme lock poisoning is handled gracefully - if a panic occurs while holding the write lock, subsequent readers get the poisoned value rather than panicking. This ensures the UI continues to render even if theme switching fails catastrophically.

### Performance
- Theme resolution: O(1) via global singleton
- Palette lookup: O(n) linear search over 12 palettes (acceptable for small n)
- Color token lookup: O(log n) binary search over 69 tokens
- No allocations on read path after initial load

### Thread Safety
All public functions are thread-safe:
- `current()` - concurrent reads allowed
- `switch_to()` - single writer, blocks readers during switch
- `save_current()` - independent of runtime state

## Color Design Philosophy

### Solarized
Based on Ethan Schoonover's precision color palette. Reduces brightness contrast between background and content while maintaining good syntax differentiation.

### Nord
Inspired by arctic landscapes. Cool color palette dominated by blues and muted tones. Comfortable for extended use.

### Eye-Care
Specifically designed to reduce blue light emission (400-490nm wavelength). Warmer color temperature (2700K-3500K equivalent). Desaturated colors to reduce eye strain.

### High-Contrast
Maximum luminance difference for accessibility compliance (WCAG AAA). Pure black/white backgrounds with bright, saturated accent colors. Essential for users with visual impairments.
