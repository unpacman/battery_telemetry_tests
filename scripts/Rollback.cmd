@echo off
rem Battery Telemetry - go back to the version that was installed before the last update (restores program files,
rem config.ini, holds and tray settings from %ProgramData%\BatteryTelemetry\backups).  Asks for administrator rights.
setlocal
net session >nul 2>&1
if %errorlevel% neq 0 (
  powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -ArgumentList '%*' -Verb RunAs"
  exit /b
)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0Update-BatteryTelemetry.ps1" -Rollback %*
echo.
pause
