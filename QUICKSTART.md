# Quick Start Guide

Get Claudex running in under 5 minutes.

## Prerequisites

- **Windows** (required - this is a Windows-only build)
- **Rust 1.98+** - Install via [rustup](https://rustup.rs/)
- **An endpoint and model or deployment ID** - Use the values your provider supplies, and its API key if it requires one.

## 1. Build from the Checkout

Open PowerShell in the repository directory containing `Cargo.toml`:

```powershell
cargo build --locked --release --bin claudex
```

Build takes ~5 minutes on first run (downloads dependencies and compiles).

## 2. Choose Your Endpoint and Deployment

Replace the example URL and ID with those supplied by your provider. For a private gateway, choose its wire format, not a model family: `openai` for Chat Completions or `anthropic` for Messages. First-party endpoints can use their published model IDs too.

```powershell
$apiFormat = 'openai'
$baseUrl = 'https://gateway.example/v1'
$deployment = 'Lab/Chat.v2'
$env:CLAUDEX_API_KEY = [System.Net.NetworkCredential]::new('', (Read-Host 'Endpoint API key' -AsSecureString)).Password
```

## 3. First Run

In the same PowerShell window:

```powershell
# Single question
cargo run --locked --release -- --api-format $apiFormat --base-url $baseUrl --model $deployment -p 'What is Rust?'

# Interactive mode
cargo run --locked --release -- --api-format $apiFormat --base-url $baseUrl --model $deployment

# Show help without making a model request
cargo run --locked --release -- --help
```

## 4. Install Globally (Optional)

```bash
cargo install --path .
claudex --help
```

## Common First Commands

```powershell
# List configured provider profiles (this is not a remote model catalog)
claudex provider list

# Create a new conversation
claudex --api-format $apiFormat --base-url $baseUrl --model $deployment

# Resume last session
claudex --api-format $apiFormat --base-url $baseUrl --model $deployment --continue

# Print the latest saved conversation for this directory as text
claudex export --stdout
```

## Interactive Mode Shortcuts

Once in interactive mode:

- `/help` - Show all slash commands
- `/model` - Switch model
- `/clear` - Start new conversation
- `/diff` - Show git changes
- `/exit` - Quit the session
- `Ctrl+O` - Open the transcript; press again to return to the prompt
- `Ctrl+G` - Open the current draft in the configured external editor

## Troubleshooting

**"No API key found"**
Check the current PowerShell process without displaying the key. If the result is `False`, repeat step 2 in this window. A `True` result confirms presence, not validity.

```powershell
-not [string]::IsNullOrWhiteSpace($env:CLAUDEX_API_KEY)
```

**Build errors**
```bash
rustup update            # Update Rust toolchain
cargo clean              # Clear build cache
cargo build --release    # Rebuild from scratch
```

**"Windows-only" error on Mac/Linux**
```
This is expected - Claudex only builds on Windows.
```

## Next Steps

- **[CONTRIBUTING.md](CONTRIBUTING.md)** - Full development guide
- **[DEBUGGING.md](DEBUGGING.md)** - Debugging tools and techniques
- **[ARCHITECTURE.md](ARCHITECTURE.md)** - System design overview
- **[FAQ.md](FAQ.md)** - Frequently asked questions

## Development Workflow

```bash
# Fast iteration (debug build)
cargo run -- <args>

# Check without building
cargo check

# Run tests
cargo test

# Format code
cargo fmt

# Run linter
cargo clippy
```

## Configuration File Location

The default native config root on Windows is `$HOME\.claudex`; `CLAUDEX_CONFIG_DIR` overrides it.

- **Provider profiles**: `config.json` under the config root; user settings are in `settings.json` there.
- **Saved conversations**: `data\sessions\` under the config root by default.
- **MCP servers**: `mcp.json` under the config root, or `.mcp.json` in the project.
- **Debug logs**: pass `--debug-file .\claudex-debug.txt` to choose a file explicitly.

## Getting Help

- Run `claudex --help` for CLI options
- Run `claudex <subcommand> --help` for specific commands
- Type `/help` in interactive mode
- See [FAQ.md](FAQ.md) for common questions
- Open an issue on GitHub for bugs

---

**Ready to contribute?** Read [CONTRIBUTING.md](CONTRIBUTING.md) for development setup and coding standards.
