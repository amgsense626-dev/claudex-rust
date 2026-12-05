@echo off
REM Quick development workflow script

setlocal

echo ========================================
echo CodeNess Development Helper
echo ========================================
echo.

if "%1"=="" goto usage
if "%1"=="build" goto build
if "%1"=="run" goto run
if "%1"=="test" goto test
if "%1"=="check" goto check
if "%1"=="fmt" goto fmt
if "%1"=="clippy" goto clippy
if "%1"=="clean" goto clean
if "%1"=="doc" goto doc
goto usage

:usage
echo Usage: dev.bat [command]
echo.
echo Commands:
echo   build   - Build debug version (fast)
echo   run     - Build and run with args (e.g., dev run -- --help)
echo   test    - Run all tests
echo   check   - Quick compile check (no codegen)
echo   fmt     - Format code
echo   clippy  - Run linter
echo   clean   - Clean build artifacts
echo   doc     - Generate and open documentation
echo.
echo Examples:
echo   dev build
echo   dev run -- --model claude-sonnet-4-20250514 -p "test"
echo   dev test
goto end

:build
echo Building debug version...
cargo build
goto end

:run
echo Building and running...
shift
cargo run %*
goto end

:test
echo Running tests...
cargo test -- --nocapture
goto end

:check
echo Running quick compile check...
cargo check
goto end

:fmt
echo Formatting code...
cargo fmt
echo Checking formatting...
cargo fmt -- --check
goto end

:clippy
echo Running clippy linter...
cargo clippy --all-targets --all-features
goto end

:clean
echo Cleaning build artifacts...
cargo clean
echo Cleaned successfully.
goto end

:doc
echo Generating documentation...
cargo doc --no-deps --open
goto end

:end
endlocal
