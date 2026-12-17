@echo off
setlocal EnableExtensions
set "TASK_NAME=AttendanceDailyWhatsApp1155PM"
set "RUNNER=%~dp0Run_Daily_WhatsApp_Report.bat"

schtasks /Create /TN "%TASK_NAME%" /TR "cmd /c \"\"%RUNNER%\"\"" /SC DAILY /ST 23:55 /F
if errorlevel 1 (
    echo [ERROR] Failed to create scheduled task "%TASK_NAME%".
    exit /b 1
)

echo [OK] Scheduled task "%TASK_NAME%" created for 11:55 PM daily.
schtasks /Query /TN "%TASK_NAME%" /FO LIST /V | findstr /i "TaskName Status Next"
exit /b 0
