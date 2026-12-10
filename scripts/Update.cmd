@echo off
rem Battery Telemetry - safe update / roll back.  Double-click it in the folder you unzipped (or in the program folder
rem to roll back).  Asks for administrator rights once.  Everything is backed up first; a failed update rolls back by itself.
setlocal
net session >nul 2>&1
if %errorlevel% neq 0 (
  powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -ArgumentList '%*' -Verb RunAs"
  exit /b
)
set "ARGS=%*"
if "%~1"=="" (
  echo.
  echo   U  Update to the version in this folder   ^(backup + automatic rollback^)
  echo   R  Roll back to the version before the last update
  echo.
  choice /C UR /N /M "Choose U or R: "
  if errorlevel 2 set "ARGS=-Rollback"
)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0Update-BatteryTelemetry.ps1" %ARGS%
echo.
pause
