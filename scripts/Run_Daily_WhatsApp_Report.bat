@echo off
setlocal EnableExtensions EnableDelayedExpansion
cd /d "%~dp0\.."

set "APP_SCRIPT=%~dp0..\DailyWhatsAppReport.py"
set "PY_EXE="
set "PYW_EXE="

call :find_latest_python

if not defined PY_EXE (
    echo [Daily Attendance] No Python 3.10+ found. Installing latest Python ^(All Users^)...
    where winget >nul 2>&1
    if !errorlevel! equ 0 (
        for %%V in (3.15 3.14 3.13 3.12) do (
            if not defined PY_EXE (
                winget install --id Python.Python.%%V --scope machine --silent --accept-package-agreements --accept-source-agreements >nul 2>&1
                call :find_latest_python
            )
        )
    )
)

if not defined PY_EXE (
    echo [Daily Attendance] Downloading latest Python installer ^(All Users^)...
    set "PY_INST=%TEMP%\python-latest-amd64.exe"
    powershell -NoProfile -ExecutionPolicy Bypass -Command "try { [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; $html = (Invoke-WebRequest -Uri 'https://www.python.org/downloads/windows/' -UseBasicParsing).Content; $m = [regex]::Matches($html, 'https://www\.python\.org/ftp/python/3\.\d+\.\d+/python-3\.\d+\.\d+-amd64\.exe') | Select-Object -First 1; $url = if ($m) { $m.Value } else { 'https://www.python.org/ftp/python/3.13.2/python-3.13.2-amd64.exe' }; Invoke-WebRequest -Uri $url -OutFile '%TEMP%\python-latest-amd64.exe' -UseBasicParsing } catch { exit 1 }"
    if exist "!PY_INST!" (
        "!PY_INST!" /quiet InstallAllUsers=1 PrependPath=1 Include_test=0
        del /f /q "!PY_INST!" >nul 2>&1
    )
    call :find_latest_python
)

if not defined PY_EXE (
    echo [ERROR] Could not find or install Python 3.10+.
    exit /b 1
)

"!PY_EXE!" "!APP_SCRIPT!" %*
exit /b %errorlevel%

:find_latest_python
set "PY_EXE="
set "PYW_EXE="
set "BEST_VER=0"

for /f "usebackq tokens=1,2 delims=;" %%A in (`powershell -NoProfile -Command "$ErrorActionPreference='SilentlyContinue'; $cands=@(); foreach($f in (Get-ChildItem (Join-Path $env:ProgramFiles 'Python3*\python.exe'))){$cands+=$f.FullName}; foreach($w in (where.exe python)){$cands+=$w}; $cands+='C:\easytime\Python\python.exe'; $best=$null; $bestVer=0; $bestSys=$false; $seen=@{}; foreach($p in $cands){ if(-not $p -or $seen[$p] -or $p -match 'WindowsApps' -or -not (Test-Path $p)){continue}; $seen[$p]=$true; $isEasy=($p -match 'easytime'); if($bestSys -and $isEasy){continue}; $pv=(Get-Item $p).VersionInfo.ProductVersion; if($pv -match '^(\d+)\.(\d+)\.(\d+)'){ $vn=[int]$Matches[1]*10000+[int]$Matches[2]*100+[int]$Matches[3]; if($vn -ge 31000 -and (($bestSys -eq $false -and -not $isEasy) -or $vn -gt $bestVer)){ $bestVer=$vn; $best=$p; if(-not $isEasy){$bestSys=$true} } } }; if($best){Write-Output ($bestVer.ToString()+';'+$best)}"`) do (
    set "BEST_VER=%%A"
    set "PY_EXE=%%B"
)
goto :eof
