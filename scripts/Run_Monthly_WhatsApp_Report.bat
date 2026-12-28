@echo off
setlocal EnableExtensions
cd /d "%~dp0\.."

set "EXE=%~dp0..\target\release\attendance_register.exe"
set "TASK_LOG=%~dp0..\attendance.log"

if not exist "%EXE%" (
    echo %date% %time% [INFO] Release binary not found. Building attendance_register.exe...>> "%TASK_LOG%"
    cargo build --release
    if errorlevel 1 (
        echo %date% %time% [ERROR] Cargo build failed.>> "%TASK_LOG%"
        echo [ERROR] Cargo build failed.
        exit /b 1
    )
)

"%EXE%" --monthly-report %*
set "RC=%errorlevel%"
if not "%RC%"=="0" (
    echo %date% %time% [ERROR] Monthly WhatsApp PDF report exited with code %RC%.>> "%TASK_LOG%"
)
exit /b %RC%
