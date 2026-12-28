@echo off
setlocal EnableExtensions

:: Resolve script directory safely (handles spaces, special chars, and UNC paths)
set "APP_DIR=%~dp0"
set "SELF_PATH=%~f0"
set "PASS_ARGS=%*"

:: Check for Administrator privileges
net session >nul 2>&1
if %errorlevel% neq 0 (
    echo Requesting Administrator privileges...
    if defined PASS_ARGS (
        powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Process -FilePath $env:SELF_PATH -ArgumentList $env:PASS_ARGS -Verb RunAs"
    ) else (
        powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Process -FilePath $env:SELF_PATH -Verb RunAs"
    )
    if %errorlevel% neq 0 (
        echo Elevation was cancelled or failed ^(exit code %errorlevel%^).
        pause
        exit /b %errorlevel%
    )
    exit /b 0
)

pushd "%APP_DIR%"
if %errorlevel% neq 0 (
    echo Failed to switch to application directory: "%APP_DIR%"
    pause
    exit /b 1
)

set "EXE=%APP_DIR%target\release\attendance_register.exe"

if not exist "%EXE%" (
    echo Release binary not found:
    echo   "%EXE%"
    where cargo >nul 2>&1
    if %errorlevel% neq 0 (
        echo Error: Rust/Cargo was not found on PATH. Please install Rust or build the release binary first.
        popd
        pause
        exit /b 1
    )
    echo Building Attendance Register Pro ^(release^)...
    cargo build --release
    if %errorlevel% neq 0 (
        set "BUILD_ERR=%errorlevel%"
        echo Build failed with exit code %BUILD_ERR%.
        popd
        pause
        exit /b %BUILD_ERR%
    )
)

start "" "%EXE%" %*
popd
exit /b 0
