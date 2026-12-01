# Troubleshooting Guide

Step-by-step solutions for common Claudex issues.

## Installation Issues

### Rust Installation Fails

**Symptom**: Can't install Rust via rustup

**Solutions**:
1. Download from [rustup.rs](https://rustup.rs/)
2. Run installer as Administrator if needed
3. Restart terminal after installation
4. Verify: `rustc --version`

**Still failing?**
- Check antivirus isn't blocking the installer
- Ensure internet connection is stable
- Try Visual Studio C++ Build Tools if prompted

### Build Fails: "Rust version too old"

**Symptom**: 
```
error: package requires rustc 1.98 or newer
```

**Solution**:
```bash
rustup update stable
rustc --version  # Should show 1.98+
cargo clean
cargo build
```

### Build Fails: "linker not found"

**Symptom**:
```
error: linker `link.exe` not found
```

**Solution**:
Install Visual Studio C++ Build Tools:
1. Download from [Visual Studio downloads](https://visualstudio.microsoft.com/downloads/)
2. Select "Desktop development with C++"
3. Install and restart
4. Retry build

### Build Fails: "failed to fetch"

**Symptom**:
```
error: failed to fetch https://github.com/...
```

**Solutions**:
1. Check internet connection
2. Check if behind corporate proxy:
   ```bash
   set HTTP_PROXY=http://proxy:port
   set HTTPS_PROXY=http://proxy:port
   ```
3. Retry: `cargo clean && cargo build`

### Build is Extremely Slow

**Symptom**: Build takes 20+ minutes

**Solutions**:
1. First build is slow (downloads dependencies) - this is normal
2. Use debug build during development: `cargo build` (not `--release`)
3. Enable parallel compilation: add to `~/.cargo/config.toml`:
   ```toml
   [build]
   jobs = 4  # Or number of CPU cores
   ```
4. Use faster linker: 
   ```toml
   [target.x86_64-pc-windows-msvc]
   linker = "rust-lld.exe"
   ```

## Runtime Issues

### "No API key found"

**Symptom**: 
```
Error: No API key found. Set ANTHROPIC_API_KEY or add to config.
```

**Solutions**:

**CMD**:
```bash
set ANTHROPIC_API_KEY=sk-ant-your-key-here
claudex --help  # Test it works
```

**PowerShell**:
```powershell
$env:ANTHROPIC_API_KEY = "sk-ant-your-key-here"
claudex --help
```

**Persistent (config file)**:
```bash
mkdir %USERPROFILE%\.claudex
echo {"anthropicApiKey":"sk-ant-your-key-here"} > %USERPROFILE%\.claudex\config.json
```

**Verify**:
```bash
claudex doctor --details
```

### "API request failed: 401 Unauthorized"

**Symptom**: 
```
Error: API request failed: 401 Unauthorized
```

**Causes**:
1. **Wrong API key**: Copy-paste error or old key
2. **Expired key**: Key was revoked
3. **Wrong provider**: Using Anthropic key with `--provider openai`

**Solutions**:
1. Get new key from [Anthropic Console](https://console.anthropic.com/)
2. Verify key format: Should start with `sk-ant-`
3. Test key directly:
   ```bash
   curl -H "x-api-key: %ANTHROPIC_API_KEY%" https://api.anthropic.com/v1/messages
   ```
4. Check provider matches API key:
   ```bash
   claudex doctor --details  # Shows active provider
   ```

### "API request failed: 429 Too Many Requests"

**Symptom**:
```
Error: API request failed: 429 Too Many Requests
```

**Cause**: Rate limit exceeded

**Solutions**:
1. **Wait**: Rate limits reset after 1 minute
2. **Upgrade plan**: Higher tiers have higher limits
3. **Add delays**: Use `--delay` flag between requests
4. **Check usage**: Visit Anthropic Console → Usage

### "API request failed: timeout"

**Symptom**:
```
Error: API request failed: request timeout after 60s
```

**Solutions**:
1. **Increase timeout**:
   ```bash
   claudex --timeout 120 -p "Your prompt"
   ```
2. **Check network**:
   ```bash
   curl -I https://api.anthropic.com  # Should return 200
   ```
3. **Try smaller prompt**: Large contexts can timeout
4. **Check firewall/proxy**: May be blocking long-lived connections

### Session File Corrupted

**Symptom**:
```
Error: Failed to load session: JSON parse error
```

**Solutions**:

**Check file integrity**:
```bash
type %USERPROFILE%\.claudex\sessions\<session-id>.json
jq empty %USERPROFILE%\.claudex\sessions\<session-id>.json
```

**Find last good backup**:
```bash
dir /O-D %USERPROFILE%\.claudex\sessions\
```

**Manual fix** (if JSON is incomplete):
1. Open in editor: `notepad %USERPROFILE%\.claudex\sessions\<session-id>.json`
2. Check last character is `}` or `]`
3. Remove incomplete lines
4. Validate: `jq empty <file>`

**Export to markdown** (if readable but corrupted):
```bash
claudex session export <session-id> > backup.md
```

### "Session not found"

**Symptom**:
```
Error: Session not found: <session-id>
```

**Solutions**:

**List available sessions**:
```bash
claudex session list
```

**Check session directory**:
```bash
dir %USERPROFILE%\.claudex\sessions\
```

**Use `--continue` to resume last session**:
```bash
claudex --continue
```

## MCP Server Issues

### "MCP server not found"

**Symptom**:
```
Error: MCP server 'xyz' not found in config
```

**Solutions**:

**Check config file exists**:
```bash
type %USERPROFILE%\.claudex\mcp.json
```

**Verify server is listed**:
```bash
claudex mcp list %USERPROFILE%\.claudex\mcp.json
```

**Add server to config**:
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

### "MCP server failed to start"

**Symptom**:
```
Error: Failed to start MCP server: command not found
```

**Solutions**:

**Check server binary exists**:
```bash
where mcp-server-filesystem  # Should show path
```

**Test server manually**:
```bash
mcp-server-filesystem arg1 arg2
# Should output JSON-RPC messages, not errors
```

**Check server path**:
- Use full path in `mcp.json` if not in PATH
- Escape backslashes: `"command": "C:\\tools\\mcp-server.exe"`

**Enable debug logging**:
```bash
RUST_LOG=claudex::mcp=trace CLAUDEX_DEBUG_MCP=1 claudex --mcp %USERPROFILE%\.claudex\mcp.json
```

### MCP Tools Not Available

**Symptom**: Server starts but tools don't appear

**Solutions**:

**Check server initialization**:
```bash
RUST_LOG=claudex::mcp=debug claudex --mcp %USERPROFILE%\.claudex\mcp.json
# Should show "Received tools: [...]"
```

**Verify server outputs JSON-RPC**:
- Server should only write JSON to stdout
- Logs/errors should go to stderr
- Test: `mcp-server-cmd 2>&1 | findstr "jsonrpc"`

**Check tool permissions**:
- Some tools require permission approval
- Try `--permission-mode bypass` for testing

## Terminal UI Issues

### UI is Garbled or Overlapping Text

**Symptom**: Text overlaps, colors missing, layout broken

**Solutions**:

**Check terminal size**:
```bash
mode con  # Should show at least 80 cols x 24 rows
```

**Resize terminal**:
- Minimum: 40 cols x 20 rows
- Recommended: 80 cols x 24 rows or larger

**Try simpler UI**:
```bash
claudex --no-chrome  # Disables fancy UI elements
```

**Check TERM variable**:
```bash
echo %TERM%  # Should be unset or "xterm" on Windows
```

**Update Windows Terminal** (if using):
- Download from Microsoft Store
- Or use CMD/PowerShell directly

### Input Not Responding

**Symptom**: Can't type, keyboard input ignored

**Solutions**:

**Check if waiting for external editor**:
- If pressed Ctrl+O, editor should open
- Close editor to return to claudex

**Check if process is busy**:
- Wait for current operation to complete
- Look for progress indicators

**Force quit and restart**:
```bash
Ctrl+C
claudex --continue  # Resume session
```

### Colors Don't Work

**Symptom**: ANSI escape codes visible as text

**Solutions**:

**Use Windows Terminal**:
- Download from Microsoft Store
- Supports full ANSI colors

**Enable colors in CMD** (Windows 10+):
```bash
reg add HKCU\Console /v VirtualTerminalLevel /t REG_DWORD /d 1
```

**Restart terminal** after enabling colors

### Cursor Position Wrong

**Symptom**: Cursor appears in wrong location, overlaps text

**Solutions**:

**Clear screen**:
```bash
cls  # CMD
clear  # PowerShell/Git Bash
```

**Restart claudex**:
```bash
Ctrl+C
claudex --continue
```

**Check terminal emulator**:
- Some terminals have cursor position bugs
- Try Windows Terminal or standard CMD

## Permission Issues

### "Operation denied: insufficient permissions"

**Symptom**:
```
Error: Operation denied by permission system
```

**Solutions**:

**Check permission mode**:
```bash
claudex doctor --details
```

**Use interactive mode** (recommended):
```bash
claudex --permission-mode interactive
# Approves operations on-demand
```

**Use bypass mode** (caution):
```bash
claudex --permission-mode bypass
# Allows all operations - use only if you trust the model
```

**Check specific permission**:
- File reads: Allowed in `interactive` mode
- File writes: Require approval in `interactive` mode
- Bash commands: Require approval in `interactive` mode
- Network: Usually allowed

### Can't Read/Write Files

**Symptom**: File operations fail even with permissions

**Solutions**:

**Check file exists**:
```bash
dir path\to\file
```

**Check file permissions** (Windows):
```bash
icacls path\to\file
```

**Run as Administrator** (if needed):
- Right-click CMD/PowerShell → Run as Administrator
- Only needed for system files

**Check file isn't locked**:
- Close other programs using the file
- Check Task Manager for processes locking file

## Performance Issues

### Very Slow Responses

**Symptom**: Takes minutes to get response

**Solutions**:

**Use smaller model**:
```bash
claudex --model claude-haiku-4-20250514  # Fastest
```

**Reduce max tokens**:
```bash
claudex --max-tokens 1024  # Shorter responses
```

**Clear session history**:
```bash
claudex /clear  # Start fresh conversation
```

**Check network speed**:
```bash
curl -w "@-" -o nul https://api.anthropic.com/v1/messages
```

**Check API status**: Visit [Anthropic Status Page](https://status.anthropic.com/)

### High Memory Usage

**Symptom**: Process uses multiple GB of RAM

**Causes**:
1. **Large session history**: Many messages in session
2. **Large file contexts**: Reading many/large files
3. **Memory leak**: Bug in code

**Solutions**:

**Start new session**:
```bash
claudex /clear
```

**Limit history size**: Edit `~/.claudex/config.json`:
```json
{
  "maxHistoryMessages": 50
}
```

**Monitor memory**:
```bash
# Task Manager → Details → claudex.exe
# Or PowerShell:
Get-Process claudex | Select-Object WorkingSet
```

**Report if persistent**: May be a bug - open issue with:
- Steps to reproduce
- Memory usage over time
- `claudex doctor` output

## Debugging

### How to Get Detailed Logs

**Enable all logging**:
```bash
set RUST_LOG=debug
set RUST_BACKTRACE=1
set CLAUDEX_DEBUG_API=1
set CLAUDEX_DEBUG_MCP=1
claudex <your-command> 2> debug.log
```

**Check logs**:
```bash
type debug.log | more
```

**Log locations**:
- Stdout/stderr: Terminal output
- File logs: `~/.claudex/logs/` (if configured)
- Session files: `~/.claudex/sessions/`

### How to Report Bugs

**Before reporting**:
1. Run `claudex doctor --details > diagnostics.txt`
2. Enable debug logging and capture output
3. Create minimal reproduction case
4. Check existing issues

**Bug report should include**:
- Rust version: `rustc --version`
- Claudex version: `claudex --version`
- Windows version: `winver`
- Full command run
- Error output
- Expected behavior
- Actual behavior
- Diagnostics: `claudex doctor --details`

**Submit to**: [GitHub Issues](https://github.com/claudex/claudex/issues)

### Where to Get Help

1. **[FAQ.md](FAQ.md)** - Common questions
2. **[DEBUGGING.md](DEBUGGING.md)** - Detailed debugging guide
3. **[CONTRIBUTING.md](CONTRIBUTING.md)** - Development workflow
4. **GitHub Issues** - Bug reports and feature requests
5. **GitHub Discussions** - General questions and discussions

## Still Stuck?

Run full diagnostics:
```bash
claudex doctor --details > diagnostics.txt
```

Enable debug logging:
```bash
set RUST_LOG=trace
set RUST_BACKTRACE=full
set CLAUDEX_DEBUG_API=1
set CLAUDEX_DEBUG_MCP=1
claudex <your-command> 2> full-debug.log
```

Open an issue with:
- `diagnostics.txt`
- `full-debug.log` (remove any API keys first!)
- Description of issue
- Steps to reproduce

We're here to help! 🦀
