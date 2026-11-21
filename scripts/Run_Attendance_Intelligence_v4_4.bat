@echo off
setlocal EnableExtensions
cd /d "%~dp0"
title Attendance Intelligence Pro v4.4

where py >nul 2>nul
if not errorlevel 1 (
    set "PYTHON_CMD=py -3"
) else (
    where python >nul 2>nul
    if errorlevel 1 goto :no_python
    set "PYTHON_CMD=python"
)

%PYTHON_CMD% -c "import tkinter" >nul 2>nul
if errorlevel 1 goto :no_tk

%PYTHON_CMD% -c "import reportlab" >nul 2>nul
if errorlevel 1 (
    echo Installing required PDF component: ReportLab...
    %PYTHON_CMD% -m pip install --user reportlab
    if errorlevel 1 goto :install_failed
)

echo Starting Attendance Intelligence Pro...
if exist "..\AttendanceIntelligencePro.pyw" (
    set "APP_TARGET=..\AttendanceIntelligencePro.pyw"
) else (
    set "APP_TARGET=AttendanceIntelligencePro.pyw"
)
%PYTHON_CMD% "%APP_TARGET%"
set "APP_EXIT=%ERRORLEVEL%"
if not "%APP_EXIT%"=="0" (
    echo.
    echo The application stopped with exit code %APP_EXIT%.
    pause
)
exit /b %APP_EXIT%

:no_python
echo Python 3 was not found. Install Python 3.9 or newer and enable Add Python to PATH.
pause
exit /b 1

:no_tk
echo Tkinter is missing from this Python installation.
echo Install a standard Windows Python build that includes Tcl/Tk.
pause
exit /b 1

:install_failed
echo ReportLab could not be installed automatically.
echo Run: python -m pip install --user reportlab
pause
exit /b 1
