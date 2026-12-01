# WCAG 2.1 AA Accessibility Implementation

## Overview

This implementation provides comprehensive accessibility features for the Claudex TUI to meet WCAG 2.1 Level AA compliance standards.

## Implemented Features

### 1. Keyboard Navigation (WCAG 2.1.1, 2.4.3, 2.4.7)

**Module**: `keyboard_navigation.rs`

- **Focus Manager**: Tab-order navigation with context awareness
- **Keyboard Shortcuts**: Global and context-specific shortcuts
- **Navigation Hints**: Contextual help for available actions
- **Focus Restoration**: Return to previous context on dialog close

**Usage**:
```rust
use crate::keyboard_navigation::{FocusManager, NavigationContext, FocusableElement};

let mut focus_mgr = FocusManager::new();

// Register focusable elements
focus_mgr.register(FocusableElement {
    id: "submit_button".to_owned(),
    label: "Submit".to_owned(),
    context: NavigationContext::PromptInput,
    tab_index: 1,
    enabled: true,
    shortcut: Some("ctrl+enter".to_owned()),
});

// Navigate
focus_mgr.focus_next(); // Tab
focus_mgr.focus_previous(); // Shift+Tab
focus_mgr.focus_by_shortcut("ctrl+enter"); // Direct access
```

### 2. Screen Reader Support (WCAG 4.1.2)

**Module**: `screen_reader.rs`

- **Semantic Annotations**: ARIA-equivalent roles and labels
- **Live Regions**: Dynamic content announcements
- **Priority System**: Critical, high, medium, low announcements
- **Context Descriptions**: Verbose navigation state

**Usage**:
```rust
use crate::screen_reader::{announce, AnnouncementPriority, describe_context};

// Announce state change
announce(AnnouncementPriority::Medium, "File saved successfully");

// Critical error
announce(AnnouncementPriority::Critical, "Connection lost");

// Context change
let description = describe_context(NavigationContext::Dialog);
announce(AnnouncementPriority::High, description);
```

### 3. Color Contrast & Accessibility (WCAG 1.4.3, 1.4.6)

**Module**: `accessibility.rs`

- **Contrast Validation**: Automated WCAG AA/AAA contrast checking
- **Color-Blind Modes**: Protanopia, deuteranopia, tritanopia, monochrome
- **Focus Indicators**: Visual indicators beyond color (shapes, borders)
- **High Contrast Themes**: 7:1 contrast ratios (AAA level)

**Usage**:
```rust
use crate::accessibility::{
    contrast_ratio, meets_contrast_aa, adjust_for_color_blind, 
    ColorBlindMode, FocusStyle
};

// Check contrast
let fg = Color::Blue;
let bg = Color::Black;
if meets_contrast_aa(fg, bg, false) {
    // Safe to use
}

// Apply color-blind adjustments
let adjusted = adjust_for_color_blind(Color::Red, ColorBlindMode::Protanopia);
// Red becomes yellow for red-green color blindness

// Focus indicators
let (prefix, suffix, modifiers) = FocusStyle::Primary.indicator(true);
// Returns: ("► ", " ◄", BOLD | UNDERLINED)
```

### 4. Accessible Color Palettes (WCAG 1.4.1)

**Module**: `themes/accessible_palettes.rs`

Five WCAG-compliant themes:

1. **High Contrast Dark**: 7:1 minimum contrast (AAA)
2. **High Contrast Light**: 7:1 minimum contrast (AAA)
3. **Protanopia Friendly**: Red-green color blind (uses blue-yellow axis)
4. **Tritanopia Friendly**: Blue-yellow color blind (uses red-green axis)
5. **Monochrome**: Complete color blindness (grayscale only)

**Usage**:
```rust
use crate::themes::{get_palette, status_symbol};

let palette = get_palette("high-contrast-dark").unwrap();
let error_color = palette.get("error").unwrap();

// Status symbols (not just color)
let symbol = status_symbol("success"); // "✓"
let symbol = status_symbol("error");   // "✗"
```

### 5. Responsive Layout (WCAG 1.4.10, 1.4.12)

**Module**: `responsive_layout.rs`

- **Breakpoints**: XSmall, Small, Medium, Large, XLarge
- **Text Scaling**: 1.0x to 2.0x (100%-200%)
- **Text Spacing**: Line height adjustments
- **Adaptive Layouts**: Column/row layouts respond to terminal size

**Usage**:
```rust
use crate::responsive_layout::{ResponsiveLayout, Breakpoint, create_main_layout};

let layout = ResponsiveLayout::new(width, height)
    .with_text_scale(1.5)    // 150% text size
    .with_text_spacing(1.2); // 120% line height

let regions = create_main_layout(&layout);
// regions.chrome, regions.content, regions.input, regions.footer

// Responsive decisions
if layout.should_stack() {
    // Single column layout for narrow terminals
}
```

### 6. UI Integration (WCAG 1.3.1, 1.4.1)

**Module**: `ui_accessibility.rs`

- **Accessible Widgets**: Buttons, menus, progress bars with proper semantics
- **Focus Visualization**: Enhanced indicators with shapes and text
- **Status Rendering**: Symbols + color (not color alone)
- **Navigation Hints**: Context-aware keyboard shortcuts display

**Usage**:
```rust
use crate::ui_accessibility::{render_button, render_progress, render_status};

// Accessible button with focus
let button_line = render_button("Submit", focused, enabled, &palette);

// Progress with percentage text
let progress_line = render_progress(5, 10, "Loading", width, &palette);

// Status with symbol
let status_line = render_status("success", "Complete", &palette);
```

## Configuration

### Runtime Configuration

```rust
use crate::accessibility::{AccessibilityConfig, ColorBlindMode, set_config};

let config = AccessibilityConfig {
    high_contrast: true,
    color_blind_mode: ColorBlindMode::Protanopia,
    enhanced_focus: true,
    screen_reader: false,
    text_scale: 1.5,
    text_spacing: 1.2,
    reduce_motion: true,
    keyboard_only: true,
    show_shortcuts: true,
};

set_config(config);
```

### Persistent Settings

Add to `~/.claudex/config.json`:

```json
{
  "accessibility": {
    "high_contrast": false,
    "color_blind_mode": "none",
    "enhanced_focus": true,
    "screen_reader": false,
    "text_scale": 1.0,
    "text_spacing": 1.0,
    "reduce_motion": false,
    "keyboard_only": false,
    "show_shortcuts": true
  }
}
```

## Integration Examples

### Example 1: Accessible Dialog

```rust
use crate::accessibility::{SemanticLabel, SemanticRole};
use crate::keyboard_navigation::{FocusManager, NavigationContext};
use crate::screen_reader::announce_context_change;
use crate::ui_accessibility::render_button;

fn show_dialog(state: &mut State) {
    // Announce context change
    announce_context_change(
        state.prev_context,
        NavigationContext::Dialog
    );
    
    // Register focusable elements
    state.focus_mgr.set_context(NavigationContext::Dialog);
    
    // Render with focus indicators
    let ok_button = render_button(
        "OK",
        state.focus_mgr.current_focus().map(|e| e.id == "ok").unwrap_or(false),
        true,
        &state.palette
    );
}
```

### Example 2: Accessible Menu

```rust
use crate::ui_accessibility::render_menu_item;

fn render_menu(items: &[MenuItem], selected: usize, palette: &AccessiblePalette) -> Vec<Line> {
    items.iter().enumerate().map(|(i, item)| {
        render_menu_item(
            &item.label,
            item.shortcut.as_deref(),
            i == selected,
            item.enabled,
            palette
        )
    }).collect()
}
```

### Example 3: Progress Feedback

```rust
use crate::screen_reader::announce_progress;
use crate::ui_accessibility::render_progress;

fn update_progress(current: usize, total: usize) {
    // Screen reader announcement (every 10%)
    announce_progress(current, total, "Processing files");
    
    // Visual progress bar with percentage text
    let progress_line = render_progress(
        current,
        total,
        "Processing",
        terminal_width,
        &palette
    );
}
```

## Testing Accessibility

### Keyboard Navigation Test

```bash
# Navigate with Tab/Shift+Tab only
# No mouse, all features should be accessible
cargo run

# In TUI:
# - Tab through all focusable elements
# - Use keyboard shortcuts (?, Ctrl+O, Ctrl+T, etc.)
# - Navigate menus with arrow keys
# - Activate buttons with Enter
```

### Screen Reader Test

```rust
// Enable screen reader mode
let mut config = accessibility::config().write().unwrap();
config.screen_reader = true;

// Check announcements
let announcements = screen_reader::drain_announcements();
for msg in announcements {
    println!("[SR] {}", msg);
}
```

### Contrast Validation

```rust
use crate::accessibility::{contrast_ratio, meets_contrast_aa};

// Test all theme colors
let palette = high_contrast_dark();
let bg = palette.get("background").unwrap();

for (token, fg) in palette.colors.iter() {
    let ratio = contrast_ratio(*fg, bg);
    let passes = meets_contrast_aa(*fg, bg, false);
    println!("{}: {:.2}:1 {}", token, ratio, if passes { "✓" } else { "✗" });
}
```

### Color-Blind Simulation

```bash
# Test with different modes
# 1. Set color_blind_mode to Protanopia
# 2. Verify red/green are distinguishable by shape/text, not just color
# 3. Check status indicators have symbols (✓ ✗ ⚠)
```

## WCAG 2.1 Compliance Checklist

### Level A (Fully Supported)
- ✅ 1.3.1 Info and Relationships: Semantic structure maintained
- ✅ 1.4.1 Use of Color: Not color alone (symbols, text, focus indicators)
- ✅ 2.1.1 Keyboard: All functionality keyboard accessible
- ✅ 2.1.2 No Keyboard Trap: Focus can move away from all elements
- ✅ 2.4.1 Bypass Blocks: Skip links via shortcuts
- ✅ 2.4.3 Focus Order: Logical tab order
- ✅ 4.1.2 Name, Role, Value: Semantic labels provided

### Level AA (Fully Supported)
- ✅ 1.4.3 Contrast (Minimum): 4.5:1 for normal text, 3:1 for large
- ✅ 1.4.10 Reflow: Content reflows at 200% zoom (text scaling)
- ✅ 1.4.11 Non-text Contrast: 3:1 for UI components
- ✅ 1.4.12 Text Spacing: Adjustable line height
- ✅ 1.4.13 Content on Hover: No hover-only content in TUI
- ✅ 2.4.7 Focus Visible: Enhanced focus indicators
- ✅ 4.1.3 Status Messages: Screen reader announcements

### Level AAA (Partially Supported)
- ✅ 1.4.6 Contrast (Enhanced): 7:1 available via high-contrast themes
- ⚠️ 2.4.8 Location: Context breadcrumbs (implement in UI layer)
- ⚠️ 3.2.5 Change on Request: No automatic navigation (verify in UI)

## Performance Considerations

- **Focus Manager**: O(n) for tab navigation, O(1) for ID lookup
- **Screen Reader Buffer**: 50-announcement limit to prevent memory growth
- **Contrast Validation**: Cached results recommended for repeated checks
- **Layout Calculations**: Computed once per resize, not per frame

## Known Limitations

1. **OSC 11 Detection**: System theme detection uses `$COLORFGBG` only (no OSC 11 query)
2. **Screen Reader Output**: Terminal-based, not native screen reader integration
3. **Text Scaling**: Affects layout calculations, may require UI adjustments
4. **Symbol Support**: Unicode symbols (✓✗⚠) require compatible terminal font

## Future Enhancements

1. **Voice Navigation**: Voice command support for hands-free operation
2. **Custom Keybindings**: User-configurable keyboard shortcuts
3. **Accessibility Audit**: Automated WCAG compliance checking
4. **Theme Editor**: Visual theme creator with contrast validation
5. **Screen Reader Bridge**: Native NVDA/JAWS integration on Windows

## References

- [WCAG 2.1 Guidelines](https://www.w3.org/WAI/WCAG21/quickref/)
- [WebAIM Contrast Checker](https://webaim.org/resources/contrastchecker/)
- [Color Blindness Simulator](https://www.color-blindness.com/coblis-color-blindness-simulator/)
- [Accessible TUI Design Patterns](https://github.com/ratatui-org/ratatui/discussions/accessibility)

## Support

For accessibility issues or feature requests, file an issue with:
- Terminal emulator and version
- Accessibility feature in use (screen reader, color-blind mode, etc.)
- Expected vs actual behavior
- Screenshots or screen reader output logs
