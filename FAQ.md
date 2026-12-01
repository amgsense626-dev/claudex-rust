# Frequently Asked Questions

## General

### What is Claudex?

Claudex is a Rust CLI for interacting with Anthropic Claude and OpenAI-compatible APIs. It provides an interactive terminal interface, session management, tool integration, and advanced features like MCP server support and subagent spawning.

### Why is it Windows-only?

This is a Windows-focused build. The original implementation had cross-platform TypeScript code, but the Rust migration targets Windows specifically. The compile-time guard enforces this constraint.

### Can I use it on Mac or Linux?

No, the Rust build includes `compile_error!` for non-Windows targets. You would need to use the original TypeScript version or WSL on Windows.

### Is this an official Anthropic product?

No, this is an independent research fork. See the LICENSE file for details.

## Installation and Setup

### How do I get an API key?

1. Go to [Anthropic Console](https://console.anthropic.com/)
2. Sign up or log in
3. Navigate to API Keys section
4. Create a new key
5. Set it: `set ANTHROPIC_API_KEY=sk-ant-...` (CMD) or `$env:ANTHROPIC_API_KEY = "sk-ant-..."` (PowerShell)

### Where should I put my API key?

Three options:
1. **Environment variable**: `ANTHROPIC_API_KEY=sk-ant-...`
2. **Config file**: Add to `~/.claudex/config.json`
3. **CLI flag**: `claudex --api-key sk-ant-...` (not recommended - visible in process list)

Best practice: Use environment variable or config file.

### Do I need Bun or Node.js?

No, the Rust build is standalone. Bun/Node are only needed if you're running the legacy TypeScript version.

### What's the minimum Rust version?

Rust 1.98 or later. Check with `rustc --version`, update with `rustup update stable`.

## Usage

### How do I start a conversation?

```bash
# Interactive mode
claudex

# With specific model
claudex --model claude-sonnet-4-20250514

# Single question
claudex -p "Your question here"
```

### How do I resume the last conversation?

```bash
claudex --continue
```

Or specify a session:
```bash
claudex session resume <session-id>
```

### How do I see my conversation history?

```bash
# List all sessions
claudex session list

# Export session to markdown
claudex session export <session-id> > conversation.md

# Export latest session
claudex session export --latest > conversation.md
```

### What slash commands are available?

Type `/help` in interactive mode to see all commands. Common ones:

- `/model` - Switch model
- `/clear` - Start new conversation
- `/continue` - Resume previous session
- `/diff` - Show git changes
- `/export` - Export session
- `/help` - Show all commands

### How do I use an external editor?

Press `Ctrl+O` in interactive mode, or set `EDITOR` environment variable:

```bash
set EDITOR=code  # VS Code
set EDITOR=notepad
```

### How do I enable file operations?

Claudex has a permission system. Set permission mode:

```bash
# Allow all operations (use with caution)
claudex --permission-mode bypass

# Interactive approval for each operation
claudex --permission-mode interactive

# Edit/read allowed, destructive ops require approval
claudex --permission-mode accept-edits
```

## MCP Servers

### What are MCP servers?

Model Context Protocol servers extend Claudex with custom tools, resources, and prompts. See [MCP documentation](https://modelcontextprotocol.io/) for details.

### How do I add an MCP server?

1. Create or edit `~/.claudex/mcp.json`:
```json
{
  "mcpServers": {
    "filesystem": {
      "command": "mcp-server-filesystem",
      "args": ["C:\\Users\\YourName\\Documents"]
    }
  }
}
```

2. Run claudex with MCP enabled:
```bash
claudex --mcp ~/.claudex/mcp.json
```

### How do I list available MCP servers?

```bash
claudex mcp list ~/.claudex/mcp.json
```

### My MCP server isn't working. How do I debug it?

```bash
# Enable MCP debug logging
RUST_LOG=claudex::mcp=trace CLAUDEX_DEBUG_MCP=1 claudex --mcp ~/.claudex/mcp.json

# Test server manually
mcp-server-command arg1 arg2  # Should output JSON-RPC messages
```

See [DEBUGGING.md](DEBUGGING.md#mcp-server-issues) for more details.

## Sessions

### Where are sessions stored?

`~/.claudex/sessions/` (on Windows: `C:\Users\YourName\.claudex\sessions\`)

Each session is a JSON file named `<session-id>.json`.

### How do I delete old sessions?

```bash
# Delete specific session
claudex session delete <session-id>

# Or manually delete from filesystem
del %USERPROFILE%\.claudex\sessions\<session-id>.json
```

### Can I share a session with someone?

Yes, export to markdown:
```bash
claudex session export <session-id> > conversation.md
```

The markdown file is portable and readable.

### How do I migrate from the TypeScript version?

```bash
claudex session migrate <old-session-file>
```

This converts TypeScript/Doge format sessions to Rust format.

### What's the session file format?

Versioned JSON (not JSONL):
```json
{
  "version": 1,
  "id": "session-uuid",
  "created_at": "2024-11-29T00:00:00Z",
  "messages": [...],
  "state": {...}
}
```

## Models and Providers

### Which models are supported?

**Anthropic**:
- `claude-opus-4-20250514`
- `claude-sonnet-4-20250514`
- `claude-haiku-4-20250514`
- And all Claude 3.5/3.0 models

**OpenAI-compatible**: Any model from OpenAI-compatible endpoints.

### How do I use OpenAI instead of Anthropic?

```bash
claudex --provider openai --model gpt-4 --openai-api-key sk-...
```

Or set in config:
```json
{
  "provider": "openai",
  "openaiApiKey": "sk-...",
  "model": "gpt-4"
}
```

### How do I see available models?

```bash
claudex models
```

### What's the default model?

`claude-sonnet-4-20250514` (Claude Sonnet 4.0)

### Can I use custom API endpoints?

Yes, set base URL:
```bash
claudex --base-url https://your-proxy.com/v1 --model <model>
```

## Configuration

### Where is the config file?

`~/.claudex/config.json` (on Windows: `C:\Users\YourName\.claudex\config.json`)

### What goes in the config file?

```json
{
  "anthropicApiKey": "sk-ant-...",
  "model": "claude-sonnet-4-20250514",
  "maxTokens": 4096,
  "temperature": 1.0,
  "permissionMode": "interactive",
  "editor": "code"
}
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for all options.

### How does configuration precedence work?

Highest to lowest:
1. CLI arguments
2. Environment variables (`CLAUDEX_*`)
3. Explicit config file (`--settings`)
4. Default config (`~/.claudex/config.json`)

### How do I check my current configuration?

```bash
claudex doctor --details
```

## Development

### How do I contribute?

See [CONTRIBUTING.md](CONTRIBUTING.md) for the full guide. Quick start:

1. Fork the repository
2. Create a branch: `git checkout -b feature/my-feature`
3. Make changes, add tests
4. Run: `cargo fmt && cargo clippy && cargo test`
5. Commit and push
6. Open a pull request

### How do I run tests?

```bash
# All tests
cargo test

# Specific test
cargo test test_name

# Integration tests only
cargo test --test '*'

# With output
cargo test -- --nocapture
```

### How do I build for release?

```bash
cargo build --release
```

Binary is at `target/release/claudex.exe`.

### How do I debug compilation errors?

See [DEBUGGING.md](DEBUGGING.md#compilation-errors) for detailed steps.

Quick check:
```bash
cargo clean && cargo build 2>&1 | less
```

### How do I add a new feature?

1. Open an issue to discuss the design
2. Write tests first (TDD)
3. Implement the feature
4. Update documentation
5. Add CHANGELOG entry
6. Submit PR

See [CONTRIBUTING.md](CONTRIBUTING.md#common-development-tasks) for specifics.

## Troubleshooting

### "No API key found"

Set your API key:
```bash
set ANTHROPIC_API_KEY=sk-ant-...
```

Verify it's set:
```bash
echo %ANTHROPIC_API_KEY%  # CMD
echo $env:ANTHROPIC_API_KEY  # PowerShell
```

### "API request failed: 401 Unauthorized"

Your API key is invalid or expired. Check:
1. Key is correct (copy-paste from console)
2. Key has proper permissions
3. Account is active and in good standing

### "Session file not found"

The session ID doesn't exist or was deleted. List available sessions:
```bash
claudex session list
```

### Terminal UI is garbled

Try:
1. Resize terminal to at least 80 columns
2. Ensure terminal supports ANSI escape codes
3. Use `--no-chrome` flag for simpler UI
4. Check `TERM` environment variable

### Build is very slow

First build downloads and compiles all dependencies (~5 minutes). Subsequent builds are much faster.

Speed up:
```bash
# Use debug build during development (much faster)
cargo build

# Use release only for final testing
cargo build --release
```

### "Windows-only" compile error

This is expected on Mac/Linux. Claudex only builds on Windows. Use the TypeScript version or WSL.

### For more troubleshooting, see [TROUBLESHOOTING.md](TROUBLESHOOTING.md)

## Security

### Is my API key secure?

Best practices:
1. Never commit API keys to git
2. Use environment variables or config file (not CLI flags)
3. Set proper file permissions on `~/.claudex/config.json`
4. Don't share session exports that might contain API keys

### What data does Claudex send?

Claudex sends:
- Your prompts and conversation history
- Tool/function call results (file contents, command output)
- System messages (instructions for Claude)

Claudex does NOT send:
- Your API key to third parties (only to Anthropic/OpenAI APIs)
- Telemetry or analytics
- Files you don't explicitly reference

### Can Claude access my entire filesystem?

Only if you:
1. Use `--permission-mode bypass`
2. Approve specific file operations in interactive mode
3. Explicitly reference files in your prompts

Default permission mode (`interactive`) asks before every file operation.

### How do I report security issues?

**DO NOT open public GitHub issues for security vulnerabilities.**

Email: security@claudex.example (placeholder - check repo for actual contact)

## Performance

### Why is the first request slow?

First request includes:
- TLS handshake with API
- Authentication
- Initial response streaming

Subsequent requests in the same session are faster (connection pooled).

### How do I make responses faster?

1. Use smaller models: `claude-haiku-4-20250514` is fastest
2. Reduce `max-tokens` to limit response length
3. Keep sessions short (less context to send)
4. Use streaming (enabled by default in interactive mode)

### How much does it cost?

See [Anthropic Pricing](https://www.anthropic.com/pricing) for current rates.

Claudex itself is free and open-source. You only pay for API usage.

### Can I use Claudex offline?

No, Claudex requires internet access to call the Anthropic or OpenAI APIs. The models run on remote servers, not locally.

## Still Have Questions?

1. Check [TROUBLESHOOTING.md](TROUBLESHOOTING.md) for common issues
2. Read [CONTRIBUTING.md](CONTRIBUTING.md) for development questions
3. Search [GitHub Issues](https://github.com/claudex/claudex/issues)
4. Open a new issue if your question isn't answered
5. Join discussions at [GitHub Discussions](https://github.com/claudex/claudex/discussions)
