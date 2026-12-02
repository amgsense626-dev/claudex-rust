@echo off
setlocal EnableExtensions DisableDelayedExpansion
pushd "%~dp0.." || exit /b 1

set "targets="
set "harness="
if not "%~3"=="" goto invalid
if /i "%~1"=="unit" goto unit
if /i "%~1"=="integration" goto integration
if /i "%~1"=="specific" goto specific
if /i "%~1"=="serial" goto serial
if not "%~2"=="" goto invalid
if "%~1"=="" goto run
if /i "%~1"=="all" goto run
if /i "%~1"=="verbose" goto verbose
if /i "%~1"=="nocapture" goto nocapture
if /i "%~1"=="help" goto help
if /i "%~1"=="--help" goto help
goto invalid

:unit
set "targets=--bin claudex"
if "%~2"=="" goto run
goto named

:integration
set "targets=--test *"
if "%~2"=="" goto run
set "targets=--test"
goto named

:specific
if "%~2"=="" goto invalid
set "harness=-- --nocapture"
goto named

:serial
set "targets=--bin claudex"
set "harness=-- --test-threads=1"
if "%~2"=="" goto run
goto named

:verbose
set "harness=-- --nocapture --test-threads=1"
goto run

:nocapture
set "harness=-- --nocapture"
goto run

:help
echo Usage: test.bat [mode] [name]
echo   all                    Run all tests ^(default^)
echo   unit [filter]          Run unit tests in the claudex binary
echo   integration [target]   Run all integration targets or one named target
echo   specific filter        Run matching tests across targets, with output
echo   serial [filter]        Run binary unit tests with one test thread
echo   verbose                Show test output and use one test thread
echo   nocapture              Show test output with normal parallelism
echo   See scripts\nextest.bat for grouped nextest runs ^(slow-timeouts^).
set "rc=0"
goto finish

:invalid
>&2 echo Invalid test arguments. Run test.bat --help for usage.
set "rc=2"
goto finish

:named
cargo test --locked %targets% "%~2" %harness%
set "rc=%errorlevel%"
goto finish

:run
cargo test --locked %targets% %harness%
set "rc=%errorlevel%"

:finish
popd
exit /b %rc%
