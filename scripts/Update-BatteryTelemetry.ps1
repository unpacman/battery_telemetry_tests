<#
.SYNOPSIS
  Safely update an installed Battery Telemetry (v2.x) to the version in this folder, with backup and automatic rollback.

.DESCRIPTION
  Run it through Update.cmd (it asks for administrator rights once).  What it does, in order:
    1. Verifies every file of this package against SHA256SUMS.txt (refuses on any mismatch).
    2. Finds the installed copy (from the Windows service, else C:\Program Files\BatteryTelemetry).
    3. Pre-flight with the NEW program: it must run and must accept your existing config.ini.  Nothing is changed yet.
    4. Backs up the whole program folder (incl. config.ini), the control files (holds, keep-on pause, learned gauge
       margin, backfill state) and your tray settings to %ProgramData%\BatteryTelemetry\backups\<timestamp>\.
    5. Stops the tray applet and the service (the plugs simply keep their current state for these seconds).
    6. Copies the new program files.  config.ini is NEVER replaced: it is migrated in place (`config migrate`,
       which only adds missing lines such as an explicit keep_on = true for the Always-On Socket; a backup is kept).
    7. Re-registers the service (crash recovery, tray autostart, dashboard link handler) and starts it.
    8. Health check: the service must be running the new version and publishing fresh status within 90 s.
    9. Restarts the tray applet for you (not elevated).
  If anything in steps 6-8 fails, the previous version is restored automatically (step 10) and started again.

.PARAMETER DryRun          Do steps 1-3 and show what would happen; change nothing.
.PARAMETER InstallDir      Override the detected program folder.
.PARAMETER BackupRoot      Where backups go (default %ProgramData%\BatteryTelemetry\backups).
.PARAMETER NoTray          Do not restart the tray applet afterwards (CI / remote sessions).
.PARAMETER Yes             Do not ask for confirmation.
.PARAMETER TestFailHealth  TEST ONLY: pretend the health check failed, to exercise the automatic rollback.
.PARAMETER Rollback        Restore the most recent backup (or -Backup <folder>) instead of updating (Update.cmd -> R does this).
.PARAMETER Backup          With -Rollback: the backup folder to restore.
#>
[CmdletBinding()]
param(
  [switch]$DryRun,
  [string]$InstallDir = "",
  [string]$BackupRoot = "",
  [switch]$NoTray,
  [switch]$Yes,
  [switch]$TestFailHealth,
  [switch]$Rollback,
  [string]$Backup = ""
)
Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
$ServiceName = 'BatteryTelemetry'
$Pkg = $PSScriptRoot
# A PERSONAL package (SHA256SUMS.txt says so) carries the user's own config.ini: sections the installed config.ini does
# not have yet (for example [TELEMETRY]) are taken from it instead of the defaults.  The installed config.ini is still
# never replaced.
$SectionsFrom = @()
$PkgSums = Join-Path $Pkg 'SHA256SUMS.txt'
if ((Test-Path -LiteralPath $PkgSums) -and (Test-Path -LiteralPath (Join-Path $Pkg 'config.ini')) -and (Select-String -LiteralPath $PkgSums -Pattern 'PERSONAL BUILD' -SimpleMatch -Quiet)) {
  $SectionsFrom = @('--sections-from', (Join-Path $Pkg 'config.ini'))
}
$ProgramFiles = @('battery_telemetry.exe', 'battery_tray.exe', 'BatteryTelemetry_Menu.bat', 'tuya_cloud.py', 'README.md', 'DEVELOPER.md', 'CHANGELOG.md', 'SHA256SUMS.txt', 'Update.cmd', 'Update-BatteryTelemetry.ps1')
# Files earlier versions left in the program folder that this version no longer uses.  They are in the backup, then
# removed, so the folder holds only what the current version needs (rollback restores them).
$Obsolete = @('GEMINI_PROMPT.md', 'UPDATE.md', 'BUILDINFO.json', 'Rollback.cmd', 'Rollback-BatteryTelemetry.ps1', 'config.template.ini', 'battery_telemetry.exe.old', 'battery_tray.exe.old', 'build.sh')
if (-not $BackupRoot) { $BackupRoot = Join-Path $env:ProgramData 'BatteryTelemetry\backups' }

function Say([string]$m, [string]$c = 'Gray') { Write-Host $m -ForegroundColor $c }
function Step([string]$m) { Say ''; Say ('== ' + $m) 'Cyan' }
function Fail([string]$m) { throw [System.Exception]::new($m) }

function Test-Admin {
  $p = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
  return $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Get-InstalledDir {
  if ($InstallDir) { return (Resolve-Path -LiteralPath $InstallDir).Path }
  $svc = Get-CimInstance Win32_Service -Filter "Name='$ServiceName'" -ErrorAction SilentlyContinue
  if ($svc -and $svc.PathName) {
    $m = [regex]::Match($svc.PathName, '^\s*"([^"]+)"|^\s*(\S+)')
    $exe = if ($m.Groups[1].Success) { $m.Groups[1].Value } else { $m.Groups[2].Value }
    if (Test-Path -LiteralPath $exe) { return (Split-Path -Parent $exe) }
  }
  $def = Join-Path $env:ProgramFiles 'BatteryTelemetry'
  if (Test-Path -LiteralPath (Join-Path $def 'battery_telemetry.exe')) { return $def }
  return $null
}

# The programs print UTF-8; read their output as UTF-8 (otherwise symbols such as <= >= and bullets arrive garbled).
try { [Console]::OutputEncoding = [Text.Encoding]::UTF8 } catch { }

function Invoke-Exe([string]$exe, [string[]]$a) {
  # Windows PowerShell 5.1 turns a native program's stderr into terminating errors under 'Stop': run them under 'Continue'.
  $old = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  try { $out = & $exe @a 2>&1 | ForEach-Object { "$_" } | Out-String; return @{ Code = $LASTEXITCODE; Out = $out.Trim() } }
  finally { $ErrorActionPreference = $old }
}

function Wait-ServiceState([string]$state, [int]$sec) {
  $end = (Get-Date).AddSeconds($sec)
  while ((Get-Date) -lt $end) {
    $s = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
    if ($s -and $s.Status.ToString() -eq $state) { return $true }
    if (-not $s -and $state -eq 'Stopped') { return $true }
    Start-Sleep -Milliseconds 500
  }
  return $false
}

function Stop-Everything([string]$dir) {
  Get-Process -Name battery_tray -ErrorAction SilentlyContinue | Where-Object { $_.Path -and ($_.Path -like (Join-Path $dir '*')) } | ForEach-Object {
    Say "   stopping tray applet (pid $($_.Id))"; Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue }
  $s = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
  if ($s -and $s.Status -ne 'Stopped') {
    Say "   stopping service $ServiceName"
    Stop-Service -Name $ServiceName -Force -ErrorAction SilentlyContinue
    if (-not (Wait-ServiceState 'Stopped' 40)) { Say '   service did not stop in 40 s - ending its process' 'Yellow' }
  }
  Get-Process -Name battery_telemetry -ErrorAction SilentlyContinue | Where-Object { $_.Path -and ($_.Path -like (Join-Path $dir '*')) } | ForEach-Object {
    Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue }
  Start-Sleep -Milliseconds 800
}

function Read-Status([string]$logDir) {
  $p = Join-Path $logDir 'status.json'
  if (-not (Test-Path -LiteralPath $p)) { return $null }
  try { return (Get-Content -LiteralPath $p -Raw -Encoding UTF8 | ConvertFrom-Json) } catch { return $null }
}

function Test-Health([string]$dir, [string]$logDir, [string]$wantVersion, [int]$sec) {
  $end = (Get-Date).AddSeconds($sec)
  $t0 = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
  while ((Get-Date) -lt $end) {
    $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
    $st = Read-Status $logDir
    if ($svc -and $svc.Status -eq 'Running' -and $st -and $st.version -eq $wantVersion -and [int64]$st.ts -ge ($t0 - 5) -and $st.mode -eq 'service') { return $true }
    Start-Sleep -Seconds 2
  }
  return $false
}

function Start-TrayAsUser([string]$dir, [string]$logDir) {
  # The tray must run as the signed-in user, NOT elevated: a one-shot interactive task does exactly that.
  $tray = Join-Path $dir 'battery_tray.exe'
  if (-not (Test-Path -LiteralPath $tray)) { return }
  $user = (Get-CimInstance Win32_ComputerSystem).UserName
  if (-not $user) { Say '   no interactive user signed in - the tray applet starts at the next sign-in' 'Yellow'; return }
  $tn = 'BatteryTelemetry_TrayRestart_' + [guid]::NewGuid().ToString('N').Substring(0, 8)
  $tr = '"' + $tray + '" --data "' + $logDir + '"'
  $null = Invoke-Exe 'schtasks.exe' @('/Create', '/TN', $tn, '/TR', $tr, '/SC', 'ONCE', '/ST', '00:00', '/RU', $user, '/IT', '/RL', 'LIMITED', '/F')
  $null = Invoke-Exe 'schtasks.exe' @('/Run', '/TN', $tn)
  Start-Sleep -Seconds 2
  $null = Invoke-Exe 'schtasks.exe' @('/Delete', '/TN', $tn, '/F')
  Say "   tray applet started for $user"
}

function Restore-Backup([string]$bk, [string]$dir) {
  Say '   restoring the previous program folder from the backup' 'Yellow'
  Stop-Everything $dir
  $src = Join-Path $bk 'program'
  $rc = (Invoke-Exe 'robocopy.exe' @($src, $dir, '/MIR', '/R:2', '/W:1', '/NFL', '/NDL', '/NJH', '/NJS', '/NP')).Code
  if ($rc -ge 8) { Fail "robocopy restore failed (code $rc) - restore $src by hand" }
  $ctl = Join-Path $bk 'control'
  $man = Get-Content -LiteralPath (Join-Path $bk 'manifest.json') -Raw | ConvertFrom-Json
  if ((Test-Path -LiteralPath $ctl) -and $man.log_dir) {
    $dst = Join-Path $man.log_dir 'control'
    Get-ChildItem -LiteralPath $ctl -File | ForEach-Object { Copy-Item -LiteralPath $_.FullName -Destination $dst -Force }
  }
  $exe = Join-Path $dir 'battery_telemetry.exe'
  $r = Invoke-Exe $exe @('install', '--config', (Join-Path $dir 'config.ini'))
  Say ($r.Out -replace '(?m)^', '   ')
}

# ─────────────────────────────────────────────────────────────────────────────
$logFile = $null
try {
  Say "Battery Telemetry updater" 'White'
  if (-not (Test-Admin)) { Fail 'Administrator rights are needed. Start Update.cmd (it asks for them), not this script directly.' }

  if ($Rollback) {
    Step 'Rollback: choosing the backup'
    if (-not $Backup) {
      $Backup = Get-ChildItem -LiteralPath $BackupRoot -Directory -ErrorAction SilentlyContinue | Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName 'manifest.json') } |
        Sort-Object Name -Descending | Select-Object -First 1 -ExpandProperty FullName
    }
    if (-not $Backup -or -not (Test-Path -LiteralPath (Join-Path $Backup 'manifest.json'))) { Fail "no backup found in $BackupRoot (backups are made by Update.cmd from v2.4 on)" }
    $man = Get-Content -LiteralPath (Join-Path $Backup 'manifest.json') -Raw | ConvertFrom-Json
    Say "   backup : $Backup"
    Say "   restores version $($man.old_version) into $($man.install_dir) (settings, holds and tray settings as they were before the update)"
    if (-not $Yes) { $a = Read-Host 'Roll back now? [Y/n]'; if ($a -and $a -notmatch '^[Yy]') { Say 'Cancelled.'; exit 1 } }
    Restore-Backup $Backup $man.install_dir
    if (Test-Path -LiteralPath (Join-Path $Backup 'tray.ini')) { Copy-Item -LiteralPath (Join-Path $Backup 'tray.ini') -Destination (Join-Path $env:APPDATA 'BatteryTelemetry\tray.ini') -Force -ErrorAction SilentlyContinue }
    if (Test-Health $man.install_dir $man.log_dir $man.old_version 90) { Say "Rolled back: version $($man.old_version) is running." 'Green' }
    else { Fail "files restored, but the service did not report healthy within 90 s" }
    if (-not $NoTray) { Start-TrayAsUser $man.install_dir $man.log_dir }
    exit 0
  }

  Step '1/9 Checking this package'
  $sums = Join-Path $Pkg 'SHA256SUMS.txt'
  if (-not (Test-Path -LiteralPath $sums)) { Fail "SHA256SUMS.txt missing in $Pkg - incomplete download" }
  $n = 0
  foreach ($line in Get-Content -LiteralPath $sums) {
    if ($line -notmatch '^([0-9a-fA-F]{64})\s+\*?(.+)$') { continue }
    $f = Join-Path $Pkg $matches[2].Trim()
    if (-not (Test-Path -LiteralPath $f)) { Fail "package file missing: $($matches[2])" }
    $h = (Get-FileHash -LiteralPath $f -Algorithm SHA256).Hash.ToLower()
    if ($h -ne $matches[1].ToLower()) { Fail "checksum mismatch for $($matches[2]) - re-download the package" }
    $n++
  }
  if ($n -lt 3) { Fail 'SHA256SUMS.txt lists too few files' }
  # Verified files only: drop the "downloaded from the internet" mark so Windows does not show a security prompt
  # for the tray applet at every sign-in (it is copied into Program Files with the mark otherwise).
  Get-ChildItem -LiteralPath $Pkg -File | Unblock-File -ErrorAction SilentlyContinue
  $newExe = Join-Path $Pkg 'battery_telemetry.exe'
  $r = Invoke-Exe $newExe @('version')
  if ($r.Code -ne 0 -or $r.Out -notmatch '^battery_telemetry (\S+)') { Fail "the new program does not run: $($r.Out)" }
  $newVer = $matches[1]
  Say "   $n files verified; new version $newVer"

  Step '2/9 Finding the installed copy'
  $dir = Get-InstalledDir
  if (-not $dir) { Fail 'No installed Battery Telemetry found (no service, nothing in Program Files). For a first install use the menu: BatteryTelemetry_Menu.bat -> Set up.' }
  $oldExe = Join-Path $dir 'battery_telemetry.exe'
  $cfg = Join-Path $dir 'config.ini'
  if (-not (Test-Path -LiteralPath $cfg)) { Fail "config.ini not found in $dir" }
  $oldVer = (Invoke-Exe $oldExe @('version')).Out -replace '^battery_telemetry\s*', ''
  $logDir = (Invoke-Exe $newExe @('paths', '--get', 'log', '--config', $cfg)).Out
  Say "   installed: $dir  (version $oldVer)"
  Say "   settings : $cfg"
  Say "   data     : $logDir"
  if ([IO.Path]::GetFullPath($dir).TrimEnd('\') -eq [IO.Path]::GetFullPath($Pkg).TrimEnd('\')) { Fail 'Run the updater from the downloaded package folder, not from the installed folder.' }

  Step '3/9 Pre-flight with the new program (nothing changed yet)'
  $r = Invoke-Exe $newExe @('check-config', '--config', $cfg)
  if ($r.Code -ne 0) { Fail "the new version rejects your config.ini:`n$($r.Out)" }
  Say ($r.Out -replace '(?m)^', '   ')
  $r = Invoke-Exe $newExe (@('config', 'migrate', '--dry-run', '--config', $cfg) + $SectionsFrom)
  if ($r.Code -ne 0) { Fail "config migration check failed:`n$($r.Out)" }
  Say ($r.Out -replace '(?m)^', '   ')
  if ($DryRun) { Say ''; Say 'Dry run: nothing was changed.' 'Green'; exit 0 }
  if (-not $Yes) {
    $a = Read-Host "`nUpdate $oldVer -> $newVer now? The service stops for about 10-30 seconds. [Y/n]"
    if ($a -and $a -notmatch '^[Yy]') { Say 'Cancelled - nothing was changed.'; exit 1 }
  }

  Step '4/9 Backing up'
  $ts = Get-Date -Format 'yyyyMMdd_HHmmss'
  $bk = Join-Path $BackupRoot ("{0}_v{1}" -f $ts, $oldVer)
  New-Item -ItemType Directory -Force -Path (Join-Path $bk 'program') | Out-Null
  $logFile = Join-Path $bk 'update.log'
  Start-Transcript -LiteralPath $logFile -Append | Out-Null
  $rc = (Invoke-Exe 'robocopy.exe' @($dir, (Join-Path $bk 'program'), '/E', '/R:2', '/W:1', '/NFL', '/NDL', '/NJH', '/NJS', '/NP')).Code
  if ($rc -ge 8) { Fail "backup of the program folder failed (robocopy $rc) - nothing was changed" }
  $ctlSrc = Join-Path $logDir 'control'
  if (Test-Path -LiteralPath $ctlSrc) {
    New-Item -ItemType Directory -Force -Path (Join-Path $bk 'control') | Out-Null
    Get-ChildItem -LiteralPath $ctlSrc -File -Filter *.json | ForEach-Object { Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $bk 'control') }
  }
  $trayIni = Join-Path $env:APPDATA 'BatteryTelemetry\tray.ini'
  if (Test-Path -LiteralPath $trayIni) { Copy-Item -LiteralPath $trayIni -Destination (Join-Path $bk 'tray.ini') }
  $wasRunning = [bool](Get-Service -Name $ServiceName -ErrorAction SilentlyContinue | Where-Object { $_.Status -eq 'Running' })
  $manifest = [ordered]@{ created = (Get-Date).ToString('s'); old_version = $oldVer; new_version = $newVer; install_dir = $dir; log_dir = $logDir; config = $cfg; service_was_running = $wasRunning
    old_hashes = @{} }
  Get-ChildItem -LiteralPath (Join-Path $bk 'program') -File | ForEach-Object { $manifest.old_hashes[$_.Name] = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLower() }
  $manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $bk 'manifest.json') -Encoding UTF8
  Say "   backup: $bk"

  $changed = $false
  try {
    Step '5/9 Stopping the tray applet and the service'
    Stop-Everything $dir

    Step '6/9 Installing the new program files'
    $changed = $true
    foreach ($f in $ProgramFiles) {
      $s = Join-Path $Pkg $f
      if (Test-Path -LiteralPath $s) { Copy-Item -LiteralPath $s -Destination (Join-Path $dir $f) -Force }
    }
    foreach ($f in $Obsolete) {
      $o = Join-Path $dir $f
      if (Test-Path -LiteralPath $o) { Remove-Item -LiteralPath $o -Force; Say "   removed obsolete $f (kept in the backup)" }
    }
    # a MAINTENANCE flag left by an earlier manual update would stop the new service from starting
    $mf = Join-Path $dir 'MAINTENANCE'
    if (Test-Path -LiteralPath $mf) { Move-Item -LiteralPath $mf -Destination (Join-Path $bk 'MAINTENANCE.was-set') -Force; Say '   cleared a leftover maintenance flag (kept in the backup)' }
    foreach ($f in $ProgramFiles + @('battery_telemetry.exe', 'battery_tray.exe')) {
      $s = Join-Path $Pkg $f; $d = Join-Path $dir $f
      if ((Test-Path -LiteralPath $s) -and ((Get-FileHash -LiteralPath $s).Hash -ne (Get-FileHash -LiteralPath $d).Hash)) { Fail "copy verification failed for $f" }
    }
    $r = Invoke-Exe (Join-Path $dir 'battery_telemetry.exe') (@('config', 'migrate', '--config', $cfg) + $SectionsFrom)
    if ($r.Code -ne 0) { Fail "config migration failed:`n$($r.Out)" }
    Say ($r.Out -replace '(?m)^', '   ')

    Step '7/9 Registering and starting the service'
    # A per-user association of the batterytelemetry: link type (an "Open with" choice, or a registration by an early
    # build) overrides the correct machine-wide handler and made dashboard Apply fail.  Export it into the backup, remove it.
    foreach ($k in @('Software\Classes\batterytelemetry', 'Software\Microsoft\Windows\Shell\Associations\UrlAssociations\batterytelemetry')) {
      if (Test-Path -LiteralPath ("HKCU:\" + $k)) {
        $null = Invoke-Exe 'reg.exe' @('export', ("HKCU\" + $k), (Join-Path $bk (($k -replace '\\', '_') + '.reg')), '/y')
        Remove-Item -LiteralPath ("HKCU:\" + $k) -Recurse -Force -ErrorAction SilentlyContinue
        Say "   removed a per-user override of the dashboard link handler (HKCU\$k; exported to the backup)"
      }
    }
    # the pre-Rust BatteryGuard (NSSM) service must never run next to this one: stop + disable it if it still exists
    $r = Invoke-Exe (Join-Path $dir 'battery_telemetry.exe') @('migrate')
    if ($r.Out -match 'found service') { Say ($r.Out -replace '(?m)^', '   ') }
    $r = Invoke-Exe (Join-Path $dir 'battery_telemetry.exe') @('install', '--config', $cfg)
    Say ($r.Out -replace '(?m)^', '   ')
    if ($r.Code -ne 0) { Fail "service registration failed" }

    Step '8/9 Health check (up to 90 s)'
    $ok = Test-Health $dir $logDir $newVer 90
    if ($TestFailHealth) { Say '   TEST: forcing a failed health check' 'Yellow'; $ok = $false }
    if (-not $ok) { Fail "the new version did not report healthy within 90 s" }
    $st = Read-Status $logDir
    # plugs answer a few seconds after the start (network wait, first poll): give them up to 45 s before reporting
    $end = (Get-Date).AddSeconds(45)
    while ((Get-Date) -lt $end -and @($st.plugs | Where-Object { -not $_.online }).Count -gt 0) { Start-Sleep -Seconds 3; $n = Read-Status $logDir; if ($n) { $st = $n } }
    Say "   service running $($st.version); battery valid=$($st.battery.valid)"
    foreach ($p in $st.plugs) {
      if ($p.online) { $rs = if ($p.relay) { 'ON' } else { 'OFF' }; Say ("   plug {0} '{1}': online, {2}, hold={3}" -f $p.index, $p.name, $rs, $p.hold) }
      else { Say ("   plug {0} '{1}': not answered yet (normal in the first minute after a start; the taskbar icon and dashboard show it as soon as it answers)" -f $p.index, $p.name) 'Yellow' }
    }
  } catch {
    $why = $_.Exception.Message
    Say ''; Say "UPDATE FAILED: $why" 'Red'
    if ($changed) {
      Step '10 Rolling back automatically'
      try {
        Restore-Backup $bk $dir
        if (Test-Health $dir $logDir $oldVer 90) { Say "   previous version $oldVer is running again." 'Green' }
        else { Say "   previous files restored, but the service did not report healthy - see README section 0 (Troubleshooting the update)" 'Yellow' }
      } catch { Say "   ROLLBACK ERROR: $($_.Exception.Message). Run Update.cmd from $Pkg and choose R." 'Red' }
    }
    Say "Log of this run: $logFile"
    exit 2
  }

  Step '9/9 Tray applet'
  if (-not $NoTray) { Start-TrayAsUser $dir $logDir } else { Say '   skipped (-NoTray)' }
  Say ''; Say "Updated $oldVer -> $newVer.  Backup kept at: $bk" 'Green'
  Say 'To undo: run Update.cmd again (here or in the program folder) and choose R.'
  exit 0
} catch {
  Say ''; Say "Stopped: $($_.Exception.Message)" 'Red'
  Say 'Nothing was changed on your installation.' 'Yellow'
  exit 1
} finally {
  if ($logFile) { try { Stop-Transcript | Out-Null } catch {} }
}
