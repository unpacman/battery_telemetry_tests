@echo off
rem Battery Telemetry - safe update.  Double-click this file in the folder you unzipped.  It asks for administrator
rem rights once, backs everything up, updates, checks the result and rolls back automatically if anything fails.
setlocal
net session >nul 2>&1
if %errorlevel% neq 0 (
  powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -ArgumentList '%*' -Verb RunAs"
  exit /b
)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0Update-BatteryTelemetry.ps1" %*
echo.
pause
