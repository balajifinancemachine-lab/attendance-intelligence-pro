@echo off
setlocal EnableExtensions
set "TASK_NAME=AttendanceMonthlyWhatsApp1st6AM"
set "RUNNER=%~dp0Run_Monthly_WhatsApp_Report.bat"

schtasks /Create /TN "%TASK_NAME%" /TR "cmd /c \"\"%RUNNER%\"\"" /SC MONTHLY /D 1 /ST 06:00 /F
if errorlevel 1 (
    echo [ERROR] Failed to create scheduled task "%TASK_NAME%".
    exit /b 1
)

echo [OK] Scheduled task "%TASK_NAME%" created for the 1st of every month at 6:00 AM.
schtasks /Query /TN "%TASK_NAME%" /FO LIST /V | findstr /i "TaskName Status Next"
exit /b 0
