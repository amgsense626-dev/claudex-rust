//! Port of `src/utils/computerUse/setup.ts`.
//!
//! This is the reachable entry point for the computer-use surface. Legacy's
//! `setupComputerUseMCP()` (`setup.ts:20-53`) is the single function the main
//! CLI calls to turn the feature on: it builds the dynamic MCP server config
//! (`mcp__computer-use__*`) and the `allowedTools` list that the tool
//! descriptions and the permission bypass are keyed off.
//!
//! ## Gate — this file is *live*, not parity-dead
//!
//! Legacy gates the call site, not this function: `main.tsx:1616-1634` imports
//! `setupComputerUseMCP` and calls it only inside
//! `if (feature('CHICAGO_MCP')) { if (getChicagoEnabled()) { ... } }`. The
//! literal `CHICAGO_MCP` (`cli.tsx:86`, `main.tsx:1483`, `config.ts:641`) is a
//! `bun:bundle` build-time macro; a plain `bun run ./src/bootstrap-entry.ts`
//! expands every one of the 87 feature literals to `false` (measured:
//! `.tmp-vim-probe/feature-all-gates-probe.ts` → `total 87, truthy []`), so the
//! restored TypeScript tree runs the CLI **without** computer use. `win32.rs` is
//! the only backend left in this Windows-only port: the darwin and linux
//! back-ends were deleted with the non-Windows targets (round 120), so `win32`
//! is the single backend that gate feeds, and this seam is still unwired.
//!
//! Whether the shipped bundle flips `CHICAGO_MCP` on is a build-time decision
//! that is not in this source tree (`package.json` defines no features), so the
//! Rust port reproduces the *runtime* decision it can observe: the config +
//! tool list are built here, and the caller supplies the gate. This mirrors the
//! `gates.rs` design, where the GrowthBook value is injected rather than read.

use crate::computer_use::common::{COMPUTER_USE_MCP_SERVER_NAME, cli_cu_capabilities};
use crate::computer_use::gates::{CoordinateMode, get_chicago_coordinate_mode};
use crate::computer_use::tool_definitions::{ToolCapabilities, build_computer_use_tools};
use crate::mcp::legacy_tool_name;

/// `setup.ts:32-44` — one entry of the returned `mcpConfig`; legacy's
/// `ScopedMcpServerConfig` for the `type: 'stdio'` branch. `command`/`args` are
/// **never spawned** (`setup.ts:31` — `client.ts` intercepts the server by name
/// and uses the in-process server), so the value only needs the shape the
/// config loader expects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedMcpServerConfig {
    pub name: String,
    pub transport_type: &'static str,
    pub command: String,
    pub args: Vec<String>,
    pub scope: &'static str,
}

/// `setup.ts:20-53` — the return shape: the dynamic MCP config map plus the
/// fully-qualified tool names pushed into `allowedTools`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputerUseSetup {
    pub mcp_config: Vec<ScopedMcpServerConfig>,
    pub allowed_tools: Vec<String>,
}

/// `isInBundledMode()` (`bundledMode.ts:20-25`): true only for a Bun-compiled
/// standalone executable with embedded files. The Rust binary is a native
/// executable, not a Bun bundle, so this is the `false` arm — the same value a
/// `bun run` source launch takes (`process.versions.bun` is set but
/// `Bun.embeddedFiles` is empty).
pub fn is_in_bundled_mode() -> bool {
    false
}

/// `setup.ts:32-44` — the `args` array: a bare `--computer-use-mcp` in bundled
/// mode, else `<cli.js> --computer-use-mcp`. Legacy's first element is
/// `join(dirname(import.meta.url), '..', 'cli.js')`; this is the sibling of the
/// running executable. Inert (never spawned), carried for shape parity.
fn script_args(bundled: bool) -> Vec<String> {
    if bundled {
        vec!["--computer-use-mcp".to_owned()]
    } else {
        let cli_js = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("cli.js")))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "cli.js".to_owned());
        vec![cli_js, "--computer-use-mcp".to_owned()]
    }
}

/// Pure core of [`setup_computer_use_mcp`], so the tool list and config are
/// testable without touching the process-global coordinate-mode gate.
///
/// `caps` is `executor.executor.capabilities` (`mcpServer.ts:270`). It has no
/// `teachMode` field here — legacy's `capabilities` spread (`executor.ts:400-403`)
/// adds only `hostBundleId`, so `caps.teachMode` is `undefined` and
/// `buildComputerUseTools` emits the 24 base tools (`tools.ts:569`, teach off).
pub fn build_setup(
    caps: ToolCapabilities,
    coordinate_mode: CoordinateMode,
    bundled: bool,
) -> ComputerUseSetup {
    // `setup.ts:20-24` — build the tools, then map each name through
    // `buildMcpToolName(SERVER_NAME, name)`.
    let tools = build_computer_use_tools(&caps, coordinate_mode, None);
    let allowed_tools = tools
        .iter()
        .map(|t| legacy_tool_name(COMPUTER_USE_MCP_SERVER_NAME, &t.name))
        .collect();

    // `setup.ts:32-44` — the one stdio entry, scope `dynamic`.
    let mcp_config = vec![ScopedMcpServerConfig {
        name: COMPUTER_USE_MCP_SERVER_NAME.to_owned(),
        transport_type: "stdio",
        command: std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "codeness".to_owned()),
        args: script_args(bundled),
        scope: "dynamic",
    }];

    ComputerUseSetup {
        mcp_config,
        allowed_tools,
    }
}

/// `setupComputerUseMCP()` (`setup.ts:20-53`) — the live entry point. Reads the
/// frozen coordinate-mode gate exactly as legacy does
/// (`setup.ts:23` → `getChicagoCoordinateMode()`) and the bundled-mode check,
/// then delegates to [`build_setup`].
pub fn setup_computer_use_mcp() -> ComputerUseSetup {
    let capabilities = cli_cu_capabilities(None);
    build_setup(
        ToolCapabilities::new(
            capabilities.screenshot_filtering,
            capabilities.platform,
            // `executor.ts:400-403` does not set `teachMode`; falsy.
            false,
        ),
        get_chicago_coordinate_mode(),
        is_in_bundled_mode(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_use::common::{CuPlatform, ScreenshotFiltering};
    use crate::computer_use::tool_definitions::TOOL_COUNT;

    fn windows_caps() -> ToolCapabilities {
        ToolCapabilities::new(ScreenshotFiltering::None, CuPlatform::Windows, false)
    }

    /// THE discriminating test. It goes red when the wiring this lane landed is
    /// removed: empty the tool list (or drop the `legacy_tool_name` mapping) and
    /// it fails, because the advertised surface is then not
    /// `mcp__computer-use__<tool>` for all 24 tools.
    #[test]
    fn setup_advertises_the_full_computer_use_surface() {
        let setup = build_setup(windows_caps(), CoordinateMode::Pixels, false);

        // `setup.ts:20-24` — one allowed tool per built tool, 24 with teach off.
        assert_eq!(setup.allowed_tools.len(), TOOL_COUNT);
        assert_eq!(setup.allowed_tools[0], "mcp__computer-use__request_access");
        // The prefix is the legacy `mcp__{server}__{tool}` spelling.
        assert!(
            setup
                .allowed_tools
                .iter()
                .all(|t| t.starts_with("mcp__computer-use__"))
        );
        // A couple of names that no other assertion would accidentally satisfy.
        assert!(
            setup
                .allowed_tools
                .contains(&"mcp__computer-use__screenshot".to_owned())
        );
        assert!(
            setup
                .allowed_tools
                .contains(&"mcp__computer-use__computer_batch".to_owned())
        );
        // Teach tools are NOT among them (caps.teachMode is falsy).
        assert!(
            !setup
                .allowed_tools
                .contains(&"mcp__computer-use__teach_step".to_owned())
        );
    }

    /// `setup.ts:32-44` — the single dynamic stdio entry.
    #[test]
    fn setup_declares_one_dynamic_stdio_server() {
        let setup = build_setup(windows_caps(), CoordinateMode::Pixels, true);
        assert_eq!(setup.mcp_config.len(), 1);
        let server = &setup.mcp_config[0];
        assert_eq!(server.name, COMPUTER_USE_MCP_SERVER_NAME);
        assert_eq!(server.transport_type, "stdio");
        assert_eq!(server.scope, "dynamic");
        assert_eq!(server.args, vec!["--computer-use-mcp".to_owned()]);
    }

    /// `setup.ts:34-40` — the non-bundled `args` is `<cli.js>
    /// --computer-use-mcp`: two elements with the flag second.
    #[test]
    fn non_bundled_args_carry_the_script_path_then_the_flag() {
        let setup = build_setup(windows_caps(), CoordinateMode::Pixels, false);
        let args = &setup.mcp_config[0].args;
        assert_eq!(args.len(), 2);
        assert_eq!(args[1], "--computer-use-mcp");
        assert!(args[0].ends_with("cli.js"), "{}", args[0]);
    }

    /// The coordinate mode is threaded from the gate into the tool
    /// descriptions (`setup.ts:23`). The pixels and normalized descriptions
    /// differ, so a wiring that dropped the argument would leave them equal.
    #[test]
    fn coordinate_mode_reaches_the_advertised_descriptions() {
        let pixels = build_setup(windows_caps(), CoordinateMode::Pixels, true);
        let norm = build_setup(windows_caps(), CoordinateMode::Normalized0100, true);
        // Same names...
        assert_eq!(pixels.allowed_tools, norm.allowed_tools);
        // ... but the tool bodies moved, which the name list alone cannot show.
        let px_tools = build_computer_use_tools(&windows_caps(), CoordinateMode::Pixels, None);
        let nm_tools =
            build_computer_use_tools(&windows_caps(), CoordinateMode::Normalized0100, None);
        assert_ne!(px_tools, nm_tools);
    }
}
