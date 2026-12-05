@echo off
REM Generate or verify the fast100 TUI golden frames.
REM
REM The capture runs the real binary through a Windows ConPTY, so it is
REM Windows-only and runs one child at a time. `check` compares only the final
REM screen grid against tests\golden\fast100; the per-capture header (binary
REM path, exit code, byte counts) is ignored because it is machine-specific.
REM
REM Usage:
REM   scripts\tui_snapshots.bat check [binary] [extra python args...]
REM   scripts\tui_snapshots.bat generate [binary] [extra python args...]
REM   scripts\tui_snapshots.bat help
REM
REM `binary` defaults to target\release\codeness.exe, then
REM target\debug\codeness.exe. Release is the intended capture target.

setlocal EnableExtensions DisableDelayedExpansion
pushd "%~dp0.." || exit /b 1

set "mode=%~1"
if "%mode%"=="" set "mode=check"
if /i "%mode%"=="help" goto help
if /i "%mode%"=="--help" goto help
if /i "%mode%"=="check" goto resolve_bin
if /i "%mode%"=="generate" goto resolve_bin
goto invalid

:resolve_bin
set "BIN=%~2"
if not "%BIN%"=="" goto bin_ready
if exist "target\release\codeness.exe" set "BIN=target\release\codeness.exe"
if not defined BIN if exist "target\debug\codeness.exe" set "BIN=target\debug\codeness.exe"
if not defined BIN goto no_bin

:bin_ready
if not exist "%BIN%" (
    >&2 echo Binary not found: %BIN%
    >&2 echo Build it first: cargo build --release --bin codeness
    set "rc=2"
    goto finish
)

shift
shift
set "extra="
:collect
if "%~1"=="" goto run
set "extra=%extra% "%~1""
shift
goto collect

:run
set "PY=py -3 -I"
where py >nul 2>&1 || set "PY=python -I"

REM Clear host-injected provider variables: the script sets its own per-screen
REM environment, but a leaked credential or base URL would change startup.
for %%V in (
    CLAUDE_CODE_EFFORT_LEVEL
    CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS
    CLAUDE_CODE_DISABLE_FAST_MODE
    CLAUDE_CODE_SUBAGENT_MODEL
    CLAUDE_CODE_OAUTH_TOKEN
    CLAUDE_CODE_USE_BEDROCK
    CLAUDE_CODE_USE_VERTEX
    CLAUDE_CODE_USE_FOUNDRY
    CLAUDE_CONFIG_DIR
    ANTHROPIC_API_KEY
    ANTHROPIC_AUTH_TOKEN
    ANTHROPIC_BASE_URL
    OPENAI_API_KEY
    OPENAI_BASE_URL
    BEDROCK_BASE_URL
    VERTEX_BASE_URL
    ANTHROPIC_VERTEX_PROJECT_ID
    ANTHROPIC_FOUNDRY_BASE_URL
    ANTHROPIC_FOUNDRY_RESOURCE
    CODENESS_API_KEY
    CODENESS_API_FORMAT
    CODENESS_BASE_URL
    CODENESS_MODEL
    CODENESS_CONFIG_DIR
    CODENESS_BEDROCK_BEARER_TOKEN
    CODENESS_VERTEX_ACCESS_TOKEN
    DOGE_API_KEY
    DOGE_BASE_URL
    MAX_THINKING_TOKENS
) do set "%%V="

if /i "%mode%"=="check" (
    %PY% tests\fast100_tui_snapshots.py --bin "%BIN%" --check %extra%
) else (
    %PY% tests\fast100_tui_snapshots.py --bin "%BIN%" %extra%
)
set "rc=%errorlevel%"
goto finish

:no_bin
>&2 echo No codeness.exe found in target\release or target\debug.
>&2 echo Build one first: cargo build --release --bin codeness
set "rc=2"
goto finish

:help
echo Generate or verify the fast100 TUI golden frames.
echo.
echo Usage: tui_snapshots.bat [mode] [binary] [extra python args...]
echo   check      Capture and compare against tests\golden\fast100 (default)
echo   generate   Capture and overwrite the goldens
echo   help       Show this text
echo.
echo Requirements: Windows ConPTY, Python 3.8+, and a built codeness.exe.
echo Goldens: tests\golden\fast100\tui_^<screen^>_^<cols^>x^<rows^>.txt + tui_snapshots.json
echo check exits 0 on a match, 1 on mismatch or missing golden, 2 on a bad
echo binary/argument. It writes fresh captures to target\fast100-tui\actual\.
echo generate overwrites the goldens without comparing them; review the diff
echo before committing and never hand-edit a frame.
echo.
echo Examples:
echo   scripts\tui_snapshots.bat check
echo   scripts\tui_snapshots.bat generate target\release\codeness.exe
echo   scripts\tui_snapshots.bat check target\debug\codeness.exe --screen model --cols 80
echo.
echo The Python driver is tests\fast100_tui_snapshots.py (Windows ConPTY only).
set "rc=0"
goto finish

:invalid
>&2 echo Invalid TUI snapshot mode. Run scripts\tui_snapshots.bat help for usage.
set "rc=2"
goto finish

:finish
popd
exit /b %rc%
