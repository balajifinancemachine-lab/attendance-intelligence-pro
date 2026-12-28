@echo off
setlocal EnableExtensions
set "APP_DIR=%~dp0"
set "SELF_PATH=%~f0"

net session >nul 2>&1
if %errorlevel% neq 0 (
    powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Process -FilePath $env:SELF_PATH -Verb RunAs"
    exit /b %errorlevel%
)

pushd "%APP_DIR%"
start "" "%APP_DIR%attendance-go.exe" %*
popd
exit /b 0
