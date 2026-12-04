# TS → Rust Parity Matrix

This document tracks the migration status from the TypeScript codebase to Rust.

## Overview

- **Total legacy TS references**: 347 annotations across Rust codebase
- **Most referenced TS files**: attachments.ts (286), client.ts (247), index.ts (242), insights.ts (227)
- **Rust files with most annotations**: main.rs (28), api.rs (24), commands.rs (21), mcp/legacy.rs (20)

## Core Module Mapping

| Rust Module | Primary TS Source | Status | Notes |
|-------------|-------------------|--------|-------|
| rust/api.rs | src/services/api/claude.ts | ✅ Complete | Core API client, retry logic, streaming |
| rust/providers.rs | src/services/api/* | ✅ Complete | Multi-provider adapters (Anthropic, OpenAI, Gemini, Bedrock, Vertex) |
| rust/session.rs | src/session/* | ✅ Complete | Session lifecycle, persistence |
| rust/agents.rs | src/agents/* | ✅ Complete | Agent execution and orchestration |
| rust/permissions.rs | src/permissions/* | ✅ Complete | Permission system and gates |
| rust/auth.rs | src/utils/auth.ts | ✅ Complete | Credential handling, DPAPI protection |
| rust/commands.rs | src/commands.ts | ✅ Complete | CLI command dispatch |
| rust/main.rs | src/index.ts, src/cli/* | ✅ Complete | Entry point, initialization |

## Tool System

| Rust Module | Primary TS Source | Status | Notes |
|-------------|-------------------|--------|-------|
| rust/tools/mod.rs | src/Tool.ts, src/tools/* | ✅ Complete | Tool registry and dispatch |
| rust/tools/file_tools.rs | src/tools/FileReadTool.ts, FileEditTool.ts | ✅ Complete | Read, Write, Edit tools |
| rust/tools/search_tools.rs | src/tools/GrepSearchTool.ts, FileSearchTool.ts | ✅ Complete | Grep, file search |
| rust/tools/shell_tools.rs | src/tools/bash.ts | ✅ Complete | Bash execution |
| rust/tools/worktree_session.rs | src/tools/EnterWorktreeTool.ts | ✅ Complete | Worktree management |

## Attachments & Context

| Rust Module | Primary TS Source | Status | Notes |
|-------------|-------------------|--------|-------|
| rust/attachments.rs | src/utils/attachments.ts | ✅ Complete | File attachment system (286 references) |
| rust/attachments_corpus.rs | src/utils/attachments.ts | ✅ Complete | Corpus management |
| rust/compact.rs | src/services/compact.ts | ✅ Complete | Context compaction |

## Configuration & State

| Rust Module | Primary TS Source | Status | Notes |
|-------------|-------------------|--------|-------|
| rust/config.rs | src/utils/config.ts | ✅ Complete | Settings loading and merging (157 references) |
| rust/legacy_config.rs | src/utils/legacyProviders.ts | 🔵 Parked | Import/export not wired |

## MCP Integration

| Rust Module | Primary TS Source | Status | Notes |
|-------------|-------------------|--------|-------|
| rust/mcp/legacy.rs | src/mcp/* | ✅ Complete | OAuth store, server lifecycle (20 references) |
| rust/mcp/mod.rs | src/mcp/* | ✅ Complete | Protocol implementation |

## UI & Output

| Rust Module | Primary TS Source | Status | Notes |
|-------------|-------------------|--------|-------|
| rust/tty.rs | src/cli/print.ts | ✅ Complete | Terminal output formatting |
| rust/insights_html.rs | src/cli/insights.ts | ✅ Complete | HTML report generation (227 insights.ts refs) |
| rust/plugins.rs | src/services/pluginLoader.ts | ✅ Complete | Plugin system (118 references) |

## Computer Use

| Rust Module | Primary TS Source | Status | Notes |
|-------------|-------------------|--------|-------|
| rust/computer_use/* | src/services/computerUse/* | ✅ Complete | Computer use tool implementation |

## Parked Features

The following modules are compiled but not advertised in tool definitions, gated by feature flags or user type:

- `rust/tools/brief_tool.rs` - gated by `feature('KAIROS')` / `feature('KAIROS_BRIEF')`
- `rust/tools/discover_skills.rs` - gated by `feature('EXPERIMENTAL_SKILL_SEARCH')`  
- `rust/tools/send_user_file.rs` - gated by `feature('KAIROS')`
- `rust/tools/sleep_tool.rs` - gated by `feature('PROACTIVE')` / `feature('KAIROS')`
- `rust/tools/tungsten.rs` - gated by `USER_TYPE === 'ant'`, literal `isEnabled()` false
- `rust/tools/bash_sandbox_gate.rs` - port of `shouldUseSandbox.ts`, registered for type-checking

## Migration Notes

### Completed Cleanups

- **Dead code linting restored** (commit c7e6bc6): Removed crate-level `#![allow(dead_code)]` from api.rs, session.rs, agents.rs, permissions.rs, auth.rs - all compile clean
- **MCP OAuth DPAPI protection** (commit 725e8c6): Full DPAPI encryption for mcp-oauth.json with migration path from plaintext

### Legacy Comment Density

Files with 10+ legacy references requiring review:
- main.rs: 28 annotations
- api.rs: 24 annotations  
- commands.rs: 21 annotations
- mcp/legacy.rs: 20 annotations
- plugins.rs: 16 annotations
- tools/mod.rs: 15 annotations
- permissions.rs: 14 annotations
- insights_html.rs: 11 annotations

## Status Legend

- ✅ **Complete**: Functionality ported, tested, in use
- 🔵 **Parked**: Compiled but not wired / feature-gated
- ⏸️ **Deferred**: Design undecided, not blocking
- ❌ **Dropped**: Intentionally not porting

---

*Generated 2026-12-04 from codebase analysis*
