@echo off
REM Watch mode for development - auto-rebuild on file changes

setlocal

echo ========================================
echo CodeNess Watch Mode
echo ========================================
echo.

REM Check if cargo-watch is installed
cargo watch --version >nul 2>&1
if errorlevel 1 (
    echo cargo-watch is not installed.
    echo.
    set /p INSTALL="Install cargo-watch? (y/n): "
    if /i "!INSTALL!"=="y" (
        echo Installing cargo-watch...
        cargo install cargo-watch
        echo.
    ) else (
        echo Cannot run watch mode without cargo-watch.
        exit /b 1
    )
)

echo Watching for changes...
echo Press Ctrl+C to stop.
echo.

REM Watch and run cargo check + test on changes
cargo watch -x check -x test

endlocal
