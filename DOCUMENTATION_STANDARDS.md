# Rust API Documentation Standards

## Overview

This document defines documentation standards for all public APIs in the claudex Rust codebase. Following these standards ensures consistent, helpful documentation that integrates well with `cargo doc`.

## Current Status

**Coverage**: 73% (404/547 items documented across agents.rs, api.rs, commands.rs)

**Priority Files**:
- `agents.rs`: 70% coverage (142 public items)
- `api.rs`: 64% coverage (133 public items) 
- `commands.rs`: 80% coverage (272 public items)

## Documentation Structure

### Required Sections

Every public function, struct, enum, and constant must have:

```rust
/// One-line summary (what it does, present tense).
///
/// Detailed explanation with context, behavior notes, and edge cases.
/// Multiple paragraphs when complexity warrants.
```

### Optional Sections (Use When Applicable)

#### Arguments

```rust
/// # Arguments
///
/// * `param1` - Description with type info and constraints
/// * `param2` - Another parameter (optional if `Option<T>`)
```

#### Returns

```rust
/// # Returns
///
/// What the function returns, including both success and special cases.
```

#### Errors

For functions returning `Result<T, E>`:

```rust
/// # Errors
///
/// Returns an error if:
/// * Condition 1 fails
/// * Condition 2 is invalid
```

#### Panics

For functions that can panic:

```rust
/// # Panics
///
/// Panics if the invariant X is violated.
```

#### Examples

For public APIs that users will call:

```rust
/// # Examples
///
/// ```
/// use claudex::module::{function};
///
/// let result = function(args);
/// assert_eq!(result, expected);
/// # Ok::<(), antml:parameter>Error>(())
/// ```
```

#### Safety

For `unsafe` functions:

```rust
/// # Safety
///
/// Caller must ensure:
/// * Invariant 1
/// * Invariant 2
```

## Item-Specific Guidelines

### Constants

```rust
/// Tool name for reading files from the filesystem.
pub const FILE_READ_TOOL_NAME: &str = "Read";
```

Pattern: "Brief description of what this constant represents."

### Enums

```rust
/// Source location of an agent definition.
///
/// Determines precedence when multiple agents share the same name.
/// Later sources override earlier ones (BuiltIn < Plugin < User < Project).
#[derive(Clone, Copy, Debug)]
pub enum AgentSource {
    /// Built-in agent shipped with the CLI.
    BuiltIn,
    /// Agent from a plugin directory.
    Plugin,
    /// Agent from user config directory (~/.claude/agents).
    User,
}
```

- Document the enum itself (what it represents)
- Document each variant (what this variant means)
- Include ordering/precedence rules if applicable

### Structs

```rust
/// Complete definition of an agent.
///
/// Specifies the agent's type, behavior, tools, system prompt, and execution environment.
/// Loaded from markdown/JSON files in agent directories or created programmatically.
#[derive(Clone, Debug)]
pub struct AgentDefinition {
    /// Unique identifier for the agent (e.g., "Explore", "my-custom-agent").
    pub agent_type: String,
    /// One-line description of when and why to use this agent.
    pub when_to_use: String,
    /// Tools available to this agent. `None` or `["*"]` means all tools.
    pub tools: Option<Vec<String>>,
}
```

- Document the struct's purpose
- Document each public field (what it holds and constraints)
- Mention common use cases

### Functions

```rust
/// Parse an agent definition from a markdown file.
///
/// Reads frontmatter metadata and body content from a markdown file and constructs
/// an AgentDefinition. File size is limited to 64 KiB for safety.
///
/// # Arguments
///
/// * `path` - Path to the agent markdown file
/// * `source` - Source location (determines privilege level for parsing)
///
/// # Returns
///
/// `Ok(AgentDefinition)` with parsed agent configuration, or `Err` if:
/// * File cannot be read
/// * File exceeds 64 KiB
/// * Frontmatter is missing or malformed
///
/// # Errors
///
/// Returns an error if the file cannot be read, is too large, or has invalid frontmatter.
/// Plugin agents ignore privileged fields like permissionMode and hooks.
///
/// # Examples
///
/// ```
/// use claudex::agents::{parse_agent_markdown, AgentSource};
/// use std::path::Path;
///
/// let path = Path::new(".claude/agents/my-agent.md");
/// match parse_agent_markdown(path, AgentSource::User) {
///     Ok(agent) => println!("Loaded agent: {}", agent.agent_type),
///     Err(e) => eprintln!("Failed: {}", e),
/// }
/// ```
pub fn parse_agent_markdown(path: &Path, source: AgentSource) -> Result<AgentDefinition> {
```

- Start with what the function does
- Include context about limits, special behavior
- Document all parameters
- Describe return value and error conditions
- Include examples for complex or commonly used functions

## Common Patterns

### Loader Functions

```rust
/// Load agents from default directories based on enabled setting sources.
///
/// # Arguments
///
/// * `sources` - Set of enabled source names ("user", "project", "local")
///
/// # Returns
///
/// [`AgentLoadResult`] containing successfully loaded agents and any parse failures.
```

### Parser Functions

```rust
/// Parse JSON object into typed structure.
///
/// # Arguments
///
/// * `value` - JSON object to parse
///
/// # Returns
///
/// Parsed structure or error if JSON is invalid.
///
/// # Errors
///
/// Returns an error if required fields are missing or types don't match.
```

### Validation Functions

```rust
/// Check whether condition is satisfied.
///
/// # Arguments
///
/// * `input` - Value to validate
///
/// # Returns
///
/// `true` if valid, `false` otherwise.
```

## Cross-References

Link to related items using square brackets:

```rust
/// See also [`related_function`] and [`RelatedStruct`].
/// For more details, refer to the [`module::submodule`] documentation.
```

## Writing Style

1. **Be concise**: One-line summaries should be under 80 characters
2. **Be specific**: "Load agents from directories" not "Load stuff"
3. **Use present tense**: "Returns the value" not "Will return the value"
4. **Avoid redundancy**: Don't repeat the function name in the description
5. **Document behavior, not implementation**: Focus on what, not how

### Good Examples

```rust
/// Merge plugin agents into an existing load result and recompute active roster.
```

### Bad Examples

```rust
/// This function merges the plugin agents. // Redundant
/// Does agent merging stuff. // Vague
/// Will merge agents when called. // Wrong tense
```

## Verification

Before committing documentation:

1. **Run cargo doc**: `cargo doc --no-deps --document-private-items`
2. **Check for warnings**: Fix any `missing_docs` or `rustdoc::broken_links` warnings
3. **Verify examples compile**: Use `cargo test --doc`

## Priority Order

When documenting incrementally:

1. **Public functions** called by external code
2. **Public structs/enums** that are part of the API surface
3. **Public constants** referenced in documentation or examples
4. **Internal public items** (pub(crate)) - lower priority

## Tools

### Documentation Scanner

Run `.work/doc_scanner.sh` to check coverage:

```bash
cd "E:/claudex/claudex rust"
bash .work/doc_scanner.sh
```

Output shows documented vs. undocumented items per file and overall coverage percentage.

## Remaining Work

### High Priority (Next Steps)
1. Complete `api.rs`: ~47 undocumented items
2. Complete `commands.rs`: ~54 undocumented items
3. Complete `agents.rs`: ~42 remaining items

### Medium Priority
- `auth.rs` - authentication functions
- `attachments.rs` - file attachment processing
- `analytics.rs` - usage tracking
- `tools/` directory - individual tool implementations

### Documentation Debt
- Add more examples to complex functions
- Expand struct field documentation
- Add cross-references between related functions

## Examples Library

### Result-Returning Function with Error Cases

```rust
/// Load configuration from file.
///
/// # Arguments
///
/// * `path` - Configuration file path
///
/// # Returns
///
/// Parsed configuration or error if file is invalid.
///
/// # Errors
///
/// Returns an error if:
/// * File does not exist or cannot be read
/// * JSON is malformed
/// * Required fields are missing
///
/// # Examples
///
/// ```
/// use claudex::config::load_config;
///
/// let config = load_config("settings.json")?;
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn load_config(path: &str) -> Result<Config> {
```

### Iterator/Collection Function

```rust
/// Filter agents to only those with satisfied MCP server requirements.
///
/// # Arguments
///
/// * `agents` - Agent definitions to filter
/// * `available` - List of configured MCP server names
///
/// # Returns
///
/// Vector of agents that can run with the available MCP servers.
/// Agents with no requirements are always included.
pub fn filter_agents(agents: &[Agent], available: &[String]) -> Vec<Agent> {
```

### Builder Pattern

```rust
/// Builder for constructing agent definitions.
///
/// # Examples
///
/// ```
/// use claudex::agents::AgentBuilder;
///
/// let agent = AgentBuilder::new("my-agent")
///     .description("Custom agent")
///     .tools(vec!["Read", "Write"])
///     .build()?;
/// # Ok::<(), anyhow::Error>(())
/// ```
pub struct AgentBuilder {
```

---

**Last Updated**: 2024-11-29
**Coverage Target**: 95%+ for all public APIs
**Review Cadence**: Check coverage on each PR that adds public APIs
