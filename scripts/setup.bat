@echo off
REM First-time setup script for Claudex development

setlocal

echo ========================================
echo Claudex Development Setup
echo ========================================
echo.

REM Check Rust installation
echo [1/5] Checking Rust installation...
rustc --version >nul 2>&1
if errorlevel 1 (
    echo ERROR: Rust is not installed.
    echo Please install from https://rustup.rs/
    exit /b 1
)
echo Rust version:
rustc --version
echo.

REM Check Rust version
echo [2/5] Checking Rust version...
for /f "tokens=2" %%i in ('rustc --version') do set RUST_VERSION=%%i
echo Current version: %RUST_VERSION%
echo Required: 1.98+
echo.

REM Update Rust if requested
set /p UPDATE="Update Rust to latest? (y/n): "
if /i "%UPDATE%"=="y" (
    echo Updating Rust...
    rustup update stable
    echo.
)

REM Install cargo tools
echo [3/5] Installing useful cargo tools...
echo.
echo These tools are optional but recommended:
echo   - cargo-watch: Auto-rebuild on file changes
echo   - cargo-outdated: Check for outdated dependencies
echo   - cargo-audit: Security vulnerability scanning
echo.
set /p INSTALL_TOOLS="Install cargo tools? (y/n): "
if /i "%INSTALL_TOOLS%"=="y" (
    echo Installing cargo-watch...
    cargo install cargo-watch
    echo Installing cargo-outdated...
    cargo install cargo-outdated
    echo Installing cargo-audit...
    cargo install cargo-audit
    echo.
)

REM Setup config directory
echo [4/5] Setting up config directory...
set CLAUDEX_DIR=%USERPROFILE%\.claudex
if not exist "%CLAUDEX_DIR%" (
    mkdir "%CLAUDEX_DIR%"
    echo Created %CLAUDEX_DIR%
)
if not exist "%CLAUDEX_DIR%\sessions" (
    mkdir "%CLAUDEX_DIR%\sessions"
    echo Created %CLAUDEX_DIR%\sessions
)
echo Config directory ready.
echo.

REM Check for API key
echo [5/5] Checking API key...
if "%ANTHROPIC_API_KEY%"=="" (
    echo WARNING: ANTHROPIC_API_KEY environment variable not set.
    echo.
    echo To set it temporarily (this session only):
    echo   set ANTHROPIC_API_KEY=sk-ant-your-key-here
    echo.
    echo To set it permanently:
    echo   1. Search "Environment Variables" in Windows
    echo   2. Add ANTHROPIC_API_KEY with your key
    echo   3. Restart terminal
    echo.
    echo Or add to config file: %CLAUDEX_DIR%\config.json
    echo   {"anthropicApiKey": "sk-ant-your-key-here"}
    echo.
) else (
    echo API key found in environment.
)
echo.

REM Initial build
echo ========================================
echo Setup complete! Ready to build.
echo ========================================
echo.
set /p BUILD="Run initial build? This will take 3-5 minutes. (y/n): "
if /i "%BUILD%"=="y" (
    echo Building...
    cargo build
    echo.
    echo Build complete!
    echo.
)

echo ========================================
echo Next Steps:
echo ========================================
echo.
echo Development:
echo   scripts\dev.bat build        - Build debug version
echo   scripts\dev.bat run -- -p "test"  - Run with args
echo   scripts\dev.bat test         - Run tests
echo.
echo Quick start:
echo   cargo run -- --help
echo   cargo run -- --model claude-sonnet-4-20250514
echo.
echo See README.md for setup details.
echo.

endlocal
