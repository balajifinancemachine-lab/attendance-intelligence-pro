@echo off
setlocal EnableExtensions
cd /d "%~dp0\.."

set "EXE=%~dp0..\target\release\attendance_register.exe"

if not exist "%EXE%" (
    echo [INFO] Release binary not found. Building attendance_register.exe...
    cargo build --release
    if errorlevel 1 (
        echo [ERROR] Cargo build failed.
        pause
        exit /b 1
    )
)

if /i "%~1"=="--check" (
    echo EXE=%EXE%
    exit /b 0
)

start "" "%EXE%" %*
exit /b 0
