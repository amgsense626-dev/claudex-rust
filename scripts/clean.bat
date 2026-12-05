@echo off
REM Clean build artifacts and caches

setlocal

echo ========================================
echo Cleaning CodeNess Build
echo ========================================
echo.

set /p CLEAN_ALL="Clean everything including cargo cache? (y/n): "
echo.

if /i "%CLEAN_ALL%"=="y" (
    echo Cleaning build artifacts...
    cargo clean

    echo Removing cargo cache...
    if exist ".cargo-cache" (
        rmdir /s /q ".cargo-cache"
        echo Removed .cargo-cache
    )

    echo Removing target directory...
    if exist "target" (
        rmdir /s /q "target"
        echo Removed target
    )

    echo.
    echo Full clean complete.
) else (
    echo Cleaning build artifacts only...
    cargo clean
    echo.
    echo Clean complete. Cargo cache preserved.
)

echo.
echo Next build will be from scratch.
echo Run: scripts\dev.bat build

endlocal
