@echo off
setlocal EnableExtensions
title Battery Telemetry - control menu
rem ===========================================================================
rem  BatteryTelemetry_Menu.bat  -  the ONE script for everything.
rem
rem  Start it with a double-click.  Ten top-level entries, most with a short sub-menu.
rem  Options marked [admin] (install, uninstall,
rem  service start/stop/restart, clean start, update) need an Administrator
rem  window: right-click this file -> "Run as administrator".  When you started
rem  it normally those options only print a reminder - the window is never
rem  closed behind your back.
rem
rem  Direct use (no menu):   BatteryTelemetry_Menu.bat  reset ["C:\old folder"]
rem                                                      getkey 2
rem                                                      cloud
rem                                                      dashboard
rem
rem  Every option is a call to battery_telemetry.exe (see:  battery_telemetry.exe help).
rem  Python is needed ONLY by options "Get a plug key" and "Import cloud history"
rem  (tuya_cloud.py, standard library only - nothing to pip install).
rem
rem  FOLDERS are never hard-coded: they come from  battery_telemetry.exe paths
rem  (config.ini / environment BT_LOG_DIR, BT_ARCHIVE_DIR, BT_EXPORT_DIR, BT_CONFIG /
rem  flags).  Set BT_CONFIG before starting this menu to use another config file.
rem
rem  NOTE FOR MAINTAINERS: keep this file CRLF, ASCII only; labels are never placed
rem  inside parenthesised blocks; paths with spaces are always quoted; values read
rem  from the exe go through a temp file ("set /p") instead of for /f backticks
rem  (backticks break when the exe path starts with a quote).
rem ===========================================================================
set "HERE=%~dp0"
set "BT=%HERE%battery_telemetry.exe"
set "TRAY=%HERE%battery_tray.exe"
set "CFG=%HERE%config.ini"
if defined BT_CONFIG set "CFG=%BT_CONFIG%"
set "ADMIN=0"
fltmc >nul 2>&1 && set "ADMIN=1"
if not exist "%BT%" (
  echo battery_telemetry.exe not found next to this script.
  pause & exit /b 1
)

rem ---- direct sub-commands ---------------------------------------------------
if /i "%~1"=="reset"     goto RESET
if /i "%~1"=="getkey"    goto GETKEY
if /i "%~1"=="cloud"     goto CLOUD
if /i "%~1"=="dashboard" ("%BT%" dashboard --config "%CFG%" & exit /b 0)

:MENU
set "RET="
cls
echo ==============================================================================
echo   BATTERY ^& SMART-PLUG TELEMETRY  -  control menu
echo ==============================================================================
"%BT%" version
"%BT%" maintenance --config "%CFG%"
if "%ADMIN%"=="1" (echo   Running as: ADMINISTRATOR) else (echo   Running as: standard user  ^(items marked [admin] need "Run as administrator"^))
echo.
echo    1  Set up              wizard, health check, install the service
echo    2  Dashboard           open it in your browser
echo    3  Status              service, battery and plugs right now
echo    4  Manual control      hold a plug ON / OFF / auto, pause the always-on socket
echo    5  Configuration       edit config.ini or set one value
echo    6  Service             start, stop, restart, maintenance, taskbar icon, uninstall
echo    7  Update              install a new version or roll back
echo    8  Data                daily report, archive, verify / repair, folders
echo    9  Cloud tools         get a plug key, import Smart Life history ^(Python^)
echo   10  Advanced            clean start after an old install, merge log folders
echo.
echo    0  Exit
echo ==============================================================================
set "C="
set /p C="Choose: "
if "%C%"=="1"  goto M_SETUP
if "%C%"=="2"  ("%BT%" dashboard --config "%CFG%" & pause & goto MENU)
if "%C%"=="3"  goto STATUS
if "%C%"=="4"  goto M_MANUAL
if "%C%"=="5"  goto M_CONFIG
if "%C%"=="6"  goto M_SERVICE
if "%C%"=="7"  goto M_UPDATE
if "%C%"=="8"  goto M_DATA
if "%C%"=="9"  goto M_CLOUD
if "%C%"=="10" goto M_ADV
if "%C%"=="0"  exit /b 0
goto MENU

rem ---- sub-menus.  RET tells :BACK which menu to return to after an action. -----
:M_SETUP
set "RET=M_SETUP"
cls
echo  SET UP
echo.
echo   1  Setup wizard                     ^(plug addresses, ids and keys, thresholds^)
echo   2  Health check ^(doctor^)            ^(fix every FAIL it reports^)
echo   3  Install the service [admin]      ^(starts at boot; also the taskbar icon + dashboard link^)
echo.
echo   0  Back
set "C="
set /p C="Choose: "
if "%C%"=="1" ("%BT%" setup --config "%CFG%" & pause & goto BACK)
if "%C%"=="2" ("%BT%" doctor --config "%CFG%" & pause & goto BACK)
if "%C%"=="3" goto INSTALL
if "%C%"=="0" goto MENU
goto M_SETUP

:STATUS
"%BT%" status --config "%CFG%"
echo.
set "OK="
set /p OK="Run the full health check as well? (y/n) [n]: "
if /i "%OK%"=="y" "%BT%" doctor --config "%CFG%"
pause & goto MENU

:M_MANUAL
set "RET=M_MANUAL"
cls
echo  MANUAL CONTROL   ^(same as the taskbar icon's right-click menu^)
echo.
echo   1  Hold a plug ON / OFF, or set it back to automatic
echo   2  Pause / resume the always-on socket
echo.
echo   0  Back
set "C="
set /p C="Choose: "
if "%C%"=="1" goto HOLD
if "%C%"=="2" goto PAUSE
if "%C%"=="0" goto MENU
goto M_MANUAL

:M_CONFIG
set "RET=M_CONFIG"
cls
echo  CONFIGURATION   ^(a running service applies a saved change within 1-2 seconds^)
echo.
echo   1  Edit config.ini in Notepad
echo   2  Set one value ^(Section.key and the new value^)
echo.
echo   0  Back
set "C="
set /p C="Choose: "
if "%C%"=="1" ("%BT%" config edit --config "%CFG%" & goto BACK)
if "%C%"=="2" goto SETKEY
if "%C%"=="0" goto MENU
goto M_CONFIG

:M_SERVICE
set "RET=M_SERVICE"
cls
echo  SERVICE
echo.
echo   1  Start or stop [admin]
echo   2  Restart [admin]
echo   3  Maintenance mode ON / OFF [admin]     ^(turns everything off for updates^)
echo   4  Start the taskbar icon                ^(if you closed it^)
echo   5  Uninstall the service [admin]
echo.
echo   0  Back
set "C="
set /p C="Choose: "
if "%C%"=="1" goto SVC
if "%C%"=="2" goto RESTART
if "%C%"=="3" goto MAINT
if "%C%"=="4" goto APPLET
if "%C%"=="5" goto UNINSTALL
if "%C%"=="0" goto MENU
goto M_SERVICE

:M_UPDATE
set "RET=M_UPDATE"
cls
echo  UPDATE
echo.
echo   1  Update from a downloaded release folder ^(backup + automatic rollback^) [admin]
echo   2  Roll back the last update [admin]
echo.
echo   0  Back
set "C="
set /p C="Choose: "
if "%C%"=="1" goto UPDATE
if "%C%"=="2" goto ROLLBACK
if "%C%"=="0" goto MENU
goto M_UPDATE

:M_DATA
set "RET=M_DATA"
cls
echo  DATA
echo.
echo   1  Daily report ^(CSV^)
echo   2  Archive old months now
echo   3  Verify data files ^(offers to repair what it finds^)
echo   4  Folders: show where everything is, open the exports folder
echo   5  Battery health: report
echo   6  Battery health: import the Windows battery report now
echo   7  Laptop telemetry: status ^(what is stored, sources^)
echo   8  Laptop telemetry: import Open Hardware Monitor history now
echo   9  Laptop telemetry: archive closed months ^(7-Zip^) now
echo   P  Laptop telemetry: probe native sources ^(NVIDIA, Energy Meter^)
echo.
echo   0  Back
set "C="
set /p C="Choose: "
if "%C%"=="1" goto REPORT
if "%C%"=="2" ("%BT%" archive --all --config "%CFG%" & pause & goto BACK)
if "%C%"=="3" goto VERIFY
if "%C%"=="4" goto FOLDERS
if "%C%"=="5" ("%BT%" health --config "%CFG%" & pause & goto BACK)
if "%C%"=="6" ("%BT%" health test import --config "%CFG%" & pause & goto BACK)
if "%C%"=="7" ("%BT%" telemetry status --config "%CFG%" & pause & goto BACK)
if "%C%"=="8" ("%BT%" telemetry import --config "%CFG%" & pause & goto BACK)
if "%C%"=="9" ("%BT%" telemetry archive --config "%CFG%" & pause & goto BACK)
if /i "%C%"=="P" ("%BT%" telemetry probe & pause & goto BACK)
if "%C%"=="0" goto MENU
goto M_DATA

:VERIFY
"%BT%" verify --config "%CFG%"
if not errorlevel 1 ( pause & goto BACK )
echo.
echo Repairing rewrites the affected files sorted and de-duplicated; the originals are kept as .pre-repair.
echo The service must be stopped first ^(menu 6 - Service - Start or stop^).
set "OK="
set /p OK="Repair now? (y/n) [n]: "
if /i "%OK%"=="y" "%BT%" verify --repair --config "%CFG%"
pause & goto BACK

:FOLDERS
"%BT%" paths --config "%CFG%"
echo.
set "OK="
set /p OK="Open the exports folder? (y/n) [n]: "
if /i not "%OK%"=="y" goto BACK
call :GETPATH export EXPDIR
if not exist "%EXPDIR%" mkdir "%EXPDIR%"
start "" explorer "%EXPDIR%"
goto BACK

:M_CLOUD
set "RET=M_CLOUD"
cls
echo  CLOUD TOOLS   ^(need Python 3 for these steps only; internet is used only here^)
echo.
echo   1  Get a plug's local key
echo   2  Import Smart Life / Tuya history
echo.
echo   0  Back
set "C="
set /p C="Choose: "
if "%C%"=="1" goto GETKEY
if "%C%"=="2" goto CLOUD
if "%C%"=="0" goto MENU
goto M_CLOUD

:M_ADV
set "RET=M_ADV"
cls
echo  ADVANCED / ONE-TIME
echo.
echo   1  Clean start: remove an OLDER install [admin]
echo   2  Merge another log folder into the data folder ^(service stopped^)
echo.
echo   0  Back
set "C="
set /p C="Choose: "
if "%C%"=="1" goto RESET
if "%C%"=="2" goto MERGELOGS
if "%C%"=="0" goto MENU
goto M_ADV

:BACK
if defined RET goto %RET%
goto MENU

rem ---- helpers ----------------------------------------------------------------
:NEEDADMIN
if "%ADMIN%"=="1" exit /b 0
echo.
echo  This option needs an Administrator window.
echo  Close this menu, right-click BatteryTelemetry_Menu.bat and choose "Run as administrator".
echo.
pause
exit /b 1

rem  :GETPATH <config|log|archive|export|tray> <VARIABLE>   (spaces-safe, temp-file based)
:GETPATH
set "%~2="
"%BT%" paths --get %~1 --config "%CFG%" > "%TEMP%\bt_path.tmp" 2>nul
set /p %~2= < "%TEMP%\bt_path.tmp"
del "%TEMP%\bt_path.tmp" 2>nul
exit /b 0

rem  :GETCFG <Section.key> <VARIABLE>
:GETCFG
set "%~2="
"%BT%" config get %~1 --config "%CFG%" > "%TEMP%\bt_cfg.tmp" 2>nul
set /p %~2= < "%TEMP%\bt_cfg.tmp"
del "%TEMP%\bt_cfg.tmp" 2>nul
exit /b 0

:FINDPY
set "PY="
where py >nul 2>&1 && set "PY=py -3"
if not defined PY ( where python >nul 2>&1 && set "PY=python" )
if defined PY exit /b 0
echo.
echo  Python was not found.  It is needed ONLY for this one step ^(Tuya cloud download^).
echo  Install it:   winget install Python.Python.3.12     ^(or https://www.python.org/downloads/^)
echo  then run this option again.  You can uninstall Python afterwards.
echo.
exit /b 1

rem ---- service ----------------------------------------------------------------
:INSTALL
call :NEEDADMIN
if errorlevel 1 goto BACK
echo.
echo Step 1/3: health check
"%BT%" doctor --config "%CFG%"
echo.
echo Step 2/3: registering the Windows service ^(starts at boot, before login^), the taskbar icon and the dashboard link handler
"%BT%" install --config "%CFG%"
echo.
echo Step 3/3: result
sc query BatteryTelemetry
echo.
echo If STATE says RUNNING you are done - go back to the main menu and choose 3 ^(Status^) to see the live status.
echo If it says STOPPED, copy everything shown above and send it for diagnosis.
pause & goto BACK

:UNINSTALL
call :NEEDADMIN
if errorlevel 1 goto BACK
"%BT%" uninstall
pause & goto BACK

:RESTART
call :NEEDADMIN
if errorlevel 1 goto BACK
"%BT%" restart --config "%CFG%"
pause & goto BACK

:SVC
call :NEEDADMIN
if errorlevel 1 goto BACK
set "A="
set /p A="start or stop : "
if /i "%A%"=="start" "%BT%" start --config "%CFG%"
if /i "%A%"=="stop" "%BT%" stop
pause & goto BACK

:MAINT
call :NEEDADMIN
if errorlevel 1 goto BACK
set "A="
set /p A="on or off : "
"%BT%" maintenance %A% --config "%CFG%"
pause & goto BACK

:ROLLBACK
call :NEEDADMIN
if errorlevel 1 goto BACK
rem v2.4: one update path - the release updater (restores program files, config.ini, holds and tray settings)
if exist "%~dp0Update-BatteryTelemetry.ps1" (
  powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0Update-BatteryTelemetry.ps1" -Rollback
) else (
  "%BT%" update --rollback --config "%CFG%"
)
pause & goto BACK

:UPDATE
call :NEEDADMIN
if errorlevel 1 goto BACK
echo.
echo Drag the UNZIPPED release folder ^(the one with Update.cmd^) onto this window, or type its path:
set "SRC="
set /p SRC="Path: "
set "SRC=%SRC:"=%"
if "%SRC%"=="" goto BACK
if exist "%SRC%\Update-BatteryTelemetry.ps1" (
  powershell -NoProfile -ExecutionPolicy Bypass -File "%SRC%\Update-BatteryTelemetry.ps1"
) else (
  echo No Update-BatteryTelemetry.ps1 there - replacing only the program file ^(no config backup^).
  "%BT%" update "%SRC%" --config "%CFG%"
)
pause & goto BACK

rem ---- daily -------------------------------------------------------------------
:MERGELOGS
echo.
echo Merge the records of another log folder ^(for example the fallback folder
echo %%ProgramData%%\BatteryTelemetry\logs_fallback^) into the data folder. Nothing is deleted.
set "SRC="
set /p SRC="Folder: "
set "SRC=%SRC:"=%"
if "%SRC%"=="" goto BACK
"%BT%" merge-logs "%SRC%" --dry-run --config "%CFG%"
set "OK="
set /p OK="Do it for real? (y/n) [n]: "
if /i "%OK%"=="y" "%BT%" merge-logs "%SRC%" --config "%CFG%"
pause & goto BACK

:APPLET
call :GETPATH log LOGDIR
start "" "%TRAY%" --data "%LOGDIR%"
goto BACK

:HOLD
echo.
echo MANUAL SWITCH.  A held plug is put in that state and then NO automatic rule
echo ^(smart charging, always-on, emergency, sleep^) touches it until you set it back to auto.
echo Same as the taskbar icon's right-click menu.
"%BT%" plug-hold status --config "%CFG%"
echo.
set "PN="
set "PM="
set /p PN="Plug number (1 or 2, empty = back): "
if "%PN%"=="" goto BACK
set /p PM="on / off / auto : "
"%BT%" plug-hold %PN% %PM% --config "%CFG%"
pause & goto BACK

:PAUSE
echo.
echo Pause the always-on enforcement ^(use this when you turn the socket off on purpose^).
echo It resumes by itself when the time is up ^(max 1440 minutes^).  Type 0 to resume now.
set "M="
set /p M="Minutes [60]: "
if "%M%"=="" set "M=60"
if "%M%"=="0" ("%BT%" keepon resume --config "%CFG%" & pause & goto BACK)
"%BT%" keepon pause %M% --config "%CFG%"
pause & goto BACK

:SETKEY
echo.
echo Examples:  SMART_CHARGING_AUTOMATION.turn_off_above 80
echo            SMART_PLUG_2.name Always-On Socket
echo            VISUALIZER.cost_per_kwh 8.25
echo            PATHS.export_directory D:\BatteryExports
set "K="
set "V="
set /p K="Section.key : "
set /p V="New value   : "
"%BT%" config set "%K%" "%V%" --config "%CFG%"
pause & goto BACK

:REPORT
call :GETPATH export EXPDIR
"%BT%" report --config "%CFG%"
echo Open the CSV in Excel / LibreOffice.  It is in: %EXPDIR%
pause & goto BACK

rem ---- one-time: plug key ----------------------------------------------------------
rem  tuya_cloud.py --print-key writes ONLY the key to stdout; it is piped straight into
rem  `plug-enable`, which tests it against the plug and saves it in config.ini.  The key
rem  is never displayed and nothing else is written to disk.
:GETKEY
set "N=%~2"
if /i not "%~1"=="getkey" set "N="
if "%N%"=="" set /p N="Plug number (1 or 2) [2]: "
if "%N%"=="" set "N=2"
call :GETCFG SMART_PLUG_%N%.device_id DEVID
if "%DEVID%"=="" ( echo Could not read SMART_PLUG_%N%.device_id from config.ini & pause & goto BACK )
echo Plug %N% device id: %DEVID%
call :FINDPY
if errorlevel 1 ( pause & goto BACK )
echo.
echo ------------------------------------------------------------------
echo  You will be asked for your Tuya IoT Platform credentials ^(Access ID, Access Secret,
echo  region - India = in^).  The secret is typed hidden and is NOT saved.
echo  Where to find them: README.md, section "Getting a plug key".
echo ------------------------------------------------------------------
%PY% "%HERE%tuya_cloud.py" --print-key %DEVID% | "%BT%" plug-enable %N% --config "%CFG%"
if errorlevel 1 ( echo. & echo Nothing was changed.  See README.md - Troubleshooting. ) else ( echo. & echo Done.  Menu 1 ^(Set up^) then 2 ^(Health check^) confirms both plugs. )
pause & goto BACK

rem ---- one-time: cloud history -----------------------------------------------------------
:CLOUD
call :FINDPY
if errorlevel 1 ( pause & goto BACK )
call :GETPATH export EXPDIR
call :GETCFG SMART_PLUG_1.device_id ID1
call :GETCFG SMART_PLUG_2.device_id ID2
echo.
echo ==============================================================================
echo  IMPORT CLOUD HISTORY  -  downloads your Smart Life / Tuya statistics and device logs
echo  and merges them into the local data so the dashboard shows them (Energy and
echo  Cloud history tabs).
echo   - internet is used ONLY by tuya_cloud.py for this download
echo   - credentials are typed into the script and are NOT stored ^(unless you say yes^)
echo   - do NOT use "Clear power data" in the app before this
echo   - files are written to: %EXPDIR%
echo ==============================================================================
set "BT_EXPORT_DIR=%EXPDIR%"
if not exist "%EXPDIR%" mkdir "%EXPDIR%"
%PY% "%HERE%tuya_cloud.py" --output-dir "%EXPDIR%" --plug1-id "%ID1%" --plug2-id "%ID2%"
if errorlevel 1 ( echo. & echo The download did not finish - nothing was imported. & pause & goto BACK )
rem newest export_* folder
set "LAST="
for /f "delims=" %%D in ('dir /b /ad /o-n "%EXPDIR%\export_*" 2^>nul') do ( if not defined LAST set "LAST=%%D" )
if not defined LAST ( echo No export folder found in %EXPDIR% & pause & goto BACK )
set "XD=%EXPDIR%\%LAST%"
echo.
echo Export folder: %XD%
rem the import needs the service stopped (no racing writes); remember to start it again
set "WASRUN=0"
"%BT%" status --config "%CFG%" 2>nul | findstr /c:"Daemon  : alive" >nul && set "WASRUN=1"
if "%WASRUN%"=="1" (
  if "%ADMIN%"=="1" (
    echo Pausing the monitoring service for the import...
    "%BT%" stop --config "%CFG%" >nul 2>&1
    call :WAITSTOP
    if errorlevel 1 (
      echo The monitoring service did not stop in time - nothing was imported.  Stop it first: menu 6 ^(Service^), then 1 ^(Start or stop^).
      pause & goto BACK
    )
  ) else (
    echo The monitoring service is running.  To import safely run this option from an Administrator window.
    echo ^(The files stay in %XD% - you can import them later.^)
    pause & goto BACK
  )
)
rem the service was stopped above and confirmed STOPPED by Windows: the import may go ahead even though status.json
rem still looks fresh for a few minutes
set "IMPF="
if "%WASRUN%"=="1" set "IMPF=--force"
for %%P in (1 2) do if exist "%XD%\bt_history_plug%%P.json" "%BT%" import "%XD%\bt_history_plug%%P.json" --config "%CFG%" %IMPF%
if exist "%XD%\bt_cloudstats.json" "%BT%" import-cloud "%XD%\bt_cloudstats.json" --config "%CFG%"
if "%WASRUN%"=="1" (
  echo Starting the monitoring service again...
  "%BT%" start --config "%CFG%"
)
echo.
echo Done.  Open the dashboard ^(menu 2^) - tabs "Energy and cost" and "Cloud history".
echo The exported CSV files in %XD% hold NO keys; keep or delete them as you like.
pause & goto BACK

:WAITSTOP
rem wait up to ~60 s until Windows reports the service STOPPED (stop is graceful, not instant)
set "WS=0"
:WAITSTOP1
sc query BatteryTelemetry >"%TEMP%\bt_sc.txt" 2>&1
if errorlevel 1 exit /b 0
findstr /c:"STOPPED" "%TEMP%\bt_sc.txt" >nul && exit /b 0
set /a WS+=1
if %WS% GEQ 30 exit /b 1
timeout /t 2 /nobreak >nul
goto WAITSTOP1

rem ---- CLEAN START: remove an older installation ---------------------------------------------
rem  Run it ONCE from the NEW folder (not from inside the old one), as administrator.
rem  1 stop+remove the service, kill stray battery programs, remove autostart/link handler
rem  2 repair permissions of the old folder (old versions could lock you out of it)
rem  3 save its config.ini (contains plug keys) to the Desktop
rem  4 rename the old folder to BatteryTelemetry_OLD  (NOTHING is deleted)
rem  5 optionally copy the old history into the new data folder
:RESET
call :NEEDADMIN
if errorlevel 1 goto BACK
set "TARGET=%~2"
if /i not "%~1"=="reset" set "TARGET="
if "%TARGET%"=="" set "TARGET=C:\Program Files\BatteryTelemetry"
set "BACKUP=%USERPROFILE%\Desktop\BatteryTelemetry_config_BACKUP.ini"
if /i "%TARGET%"=="%HERE%" goto RESET_SAME
if /i "%TARGET%\"=="%HERE%" goto RESET_SAME
echo.
echo  Old folder : %TARGET%
echo  Backup file: %BACKUP%
echo  Run this from the NEW folder.  Nothing is deleted.
echo.
set "OK="
set /p OK="Continue? (y/n) [n]: "
if /i not "%OK%"=="y" goto BACK
echo [1/7] Stopping and removing the service, stopping stray battery programs...
sc stop BatteryTelemetry >nul 2>&1
timeout /t 3 /nobreak >nul
sc delete BatteryTelemetry >nul 2>&1
taskkill /f /im battery_tray.exe >nul 2>&1
taskkill /f /im battery_telemetry.exe >nul 2>&1
sc stop BatteryGuard >nul 2>&1
sc config BatteryGuard start= disabled >nul 2>&1
echo      done.
echo [2/7] Removing autostart entries and the dashboard link handler...
reg delete "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Run" /v BatteryTelemetryTray /f >nul 2>&1
reg delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v BatteryTelemetryTray /f >nul 2>&1
reg delete "HKLM\SOFTWARE\Classes\batterytelemetry" /f >nul 2>&1
schtasks /Delete /TN BatteryTelemetry /F >nul 2>&1
echo      done.
if not exist "%TARGET%\" (
  echo [3/7] Old folder not found - nothing to repair, back up or rename.
  goto RESET_END
)
echo [3/7] Taking ownership and repairing permissions ^(can take a minute^)...
takeown /f "%TARGET%" /r /d y >nul 2>&1
icacls "%TARGET%" /reset /t /c /q >nul 2>&1
echo      done.
echo [4/7] Saving your config.ini ^(it contains your plug keys - keep it private^)...
if exist "%TARGET%\config.ini" (
  copy /y "%TARGET%\config.ini" "%BACKUP%" >nul
  if errorlevel 1 ( echo      !! COULD NOT COPY config.ini - stop here and ask for help. & pause & goto BACK )
  echo      saved to %BACKUP%
) else (
  echo      no config.ini in the old folder.
)
echo [5/7] Renaming the old folder...
for %%I in ("%TARGET%") do set "PARENT=%%~dpI"
set "OLDNAME=BatteryTelemetry_OLD"
if exist "%PARENT%%OLDNAME%" set "OLDNAME=BatteryTelemetry_OLD_%RANDOM%"
ren "%TARGET%" "%OLDNAME%"
if errorlevel 1 (
  echo      !! Could not rename the folder ^(something still has a file open^).
  echo         Close File Explorer windows showing it, reboot, and run this again.
  pause & goto BACK
)
echo      the old folder is now: %PARENT%%OLDNAME%   ^(delete it whenever you like^)
echo [6/7] Old history ^(optional^)...
if not exist "%PARENT%%OLDNAME%\logs\" ( echo      the old folder has no logs folder. & goto RESET_END )
set "CP="
set /p CP="Copy the old history into this version's data folder? (y/n) [y]: "
if /i "%CP%"=="n" goto RESET_END
call :GETPATH log NEWLOGS
robocopy "%PARENT%%OLDNAME%\logs" "%NEWLOGS%" /E /XO /R:1 /W:1 /XF live.js status.json running.marker *.tmp STOP /NFL /NDL /NJH /NJS >nul
echo      copied to %NEWLOGS%
:RESET_END
echo [7/7] Finished.
echo.
echo NEXT: copy %BACKUP%
echo       over the config.ini in THIS folder ^(replace^), then run menu 1 ^(Set up^), then 3 ^(Install the service^).
echo       See README.md - "Clean start".
echo.
pause & goto BACK

:RESET_SAME
echo.
echo  The folder to clean is the SAME folder this script runs from.
echo  Put the NEW version in a different folder first ^(for example your Downloads folder^), then run this from there.
echo.
pause & goto BACK
