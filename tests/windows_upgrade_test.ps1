<#
  Windows-only end-to-end test of the real service under the real Service Control Manager, run by CI on a throw-away
  GitHub Windows runner (never on the user's PC).  Mock Tuya plugs on 127.0.0.1 only.

  -OldDir   folder with the v2.3.0 baseline exes (built from tag baseline-v2.3.0)
  -PkgDir   the unzipped v2.4 release package (with Update.cmd / Update-BatteryTelemetry.ps1 / SHA256SUMS.txt)
#>
param([Parameter(Mandatory)][string]$OldDir, [Parameter(Mandatory)][string]$PkgDir, [string]$Repo = (Get-Location).Path)
$ErrorActionPreference = 'Continue'
$script:ok = 0; $script:bad = 0
$Inst = Join-Path $env:ProgramFiles 'BatteryTelemetry'
$Data = 'C:\bt_data'; $Logs = Join-Path $Data 'logs'
$St1 = Join-Path $Data 'p1.json'; $St2 = Join-Path $Data 'p2.json'
$Key = '0123456789abcdef'
$NewVer = ((& (Join-Path $PkgDir 'battery_telemetry.exe') version) -replace '^battery_telemetry\s*', '').Trim()
$OldVer = ((& (Join-Path $OldDir 'battery_telemetry.exe') version 2>$null) -replace '^battery_telemetry\s*', '').Trim()
if (-not $OldVer) { $OldVer = '2.3.0' }  # v2.3.0's `version` works; `--version` did not (F-01)

function Check([string]$name, [bool]$cond, [string]$extra = '') {
  if ($cond) { $script:ok++; Write-Host "  PASS $name" } else { $script:bad++; Write-Host "  FAIL $name   [$extra]" -ForegroundColor Red }
}
function Section([string]$t) { Write-Host ''; Write-Host "== $t" -ForegroundColor Cyan }
function Status { try { Get-Content (Join-Path $Logs 'status.json') -Raw | ConvertFrom-Json } catch { $null } }
function WaitFor([scriptblock]$c, [int]$sec) { $end = (Get-Date).AddSeconds($sec); while ((Get-Date) -lt $end) { if (& $c) { return $true }; Start-Sleep -Milliseconds 500 }; return [bool](& $c) }
function Relay([string]$st) { (Get-Content $st -Raw | ConvertFrom-Json).relay }
function MSet([string]$st, [hashtable]$kv) { $d = Get-Content $st -Raw | ConvertFrom-Json; foreach ($k in $kv.Keys) { $d.$k = $kv[$k] }; $d | ConvertTo-Json | Set-Content "$st.t"; Move-Item -Force "$st.t" $st }
function Controls([string]$st) { if (Test-Path "$st.log") { @(Get-Content "$st.log" | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.ev -eq 'control' }).Count } else { 0 } }
function Svc { Get-Service BatteryTelemetry -ErrorAction SilentlyContinue }
function SvcPid { (Get-CimInstance Win32_Service -Filter "Name='BatteryTelemetry'").ProcessId }
function Fresh([int]$sec) { $t = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds(); WaitFor { $s = Status; $s -and [int64]$s.ts -ge ($t - 2) } $sec }
function RunUpdate([string[]]$a) {
  # Windows PowerShell 5.1 (the version on the target laptop), exactly as Update.cmd runs it
  $out = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PkgDir 'Update-BatteryTelemetry.ps1') @a 2>&1 | Out-String
  return @{ Code = $LASTEXITCODE; Out = $out }
}
function Sample([string]$label, [int]$secs) {
  $p = Get-Process -Id (SvcPid) -ErrorAction SilentlyContinue
  if (-not $p) { return $null }
  $c0 = $p.TotalProcessorTime.TotalMilliseconds; Start-Sleep -Seconds $secs; $p.Refresh()
  $r = [ordered]@{ label = $label; cpu_ms_per_min = [math]::Round(($p.TotalProcessorTime.TotalMilliseconds - $c0) * 60 / $secs, 1); working_set_kb = [int]($p.WorkingSet64 / 1KB); private_kb = [int]($p.PrivateMemorySize64 / 1KB); threads = $p.Threads.Count; handles = $p.HandleCount }
  Write-Host ("  METRIC {0}: cpu {1} ms/min, WS {2} KB, private {3} KB, threads {4}, handles {5}" -f $r.label, $r.cpu_ms_per_min, $r.working_set_kb, $r.private_kb, $r.threads, $r.handles)
  return $r
}

$cfgText = @"
[DAEMON]
polling_interval_seconds = 5
log_directory = $Logs
status_log_interval_minutes = 1
plug_poll_budget_ms = 3000
[SMART_PLUG_1]
enabled = true
name = Laptop Charger
ip_address = 127.0.0.1
port = 17501
device_id = mockdevice0001
local_key = $Key
protocol_version = 3.5
timeout_seconds = 1.5
[SMART_PLUG_2]
enabled = true
name = Always-On Socket
ip_address = 127.0.0.1
port = 17502
device_id = mockdevice0002
local_key = $Key
protocol_version = 3.3
timeout_seconds = 1.5
poll_seconds = 10
[SMART_CHARGING_AUTOMATION]
enabled = true
target_plug = 1
turn_on_below = 20
turn_off_above = 75
emergency_on_below = 15
[NETWORK]
wait_for_lan = false
plug_rescue = false
rescue_alias = false
auto_repair = false
[BACKFILL]
enabled = false
[ARCHIVAL]
auto_archive = false
"@

$mocks = @()
try {
  Section "Setup: v$OldVer installed as a real Windows service, mock plugs on loopback"
  New-Item -ItemType Directory -Force -Path $Inst, (Join-Path $Logs 'control') | Out-Null
  Copy-Item (Join-Path $OldDir '*.exe') $Inst -Force
  Copy-Item (Join-Path $Repo 'scripts\BatteryTelemetry_Menu.bat') $Inst -Force
  Set-Content -Path (Join-Path $Inst 'config.ini') -Value $cfgText -Encoding ASCII   # v2.3-style: plug 2 has NO keep_on line
  '{"keep_on_pause_until":0,"hold1":"on"}' | Set-Content (Join-Path $Logs 'control\control.json') -Encoding ASCII
  foreach ($st in @($St1, $St2)) { '{"relay": true, "mode": "normal", "delay": 0, "metered": true, "wrapper": false}' | Set-Content $st -Encoding ASCII }
  $mocks += Start-Process python -ArgumentList @((Join-Path $Repo 'tests\tuya_mock.py'), '--version', '3.5', '--port', '17501', '--id', 'mockdevice0001', '--state', $St1) -PassThru -WindowStyle Hidden
  $mocks += Start-Process python -ArgumentList @((Join-Path $Repo 'tests\tuya_mock.py'), '--version', '3.3', '--port', '17502', '--id', 'mockdevice0002', '--state', $St2) -PassThru -WindowStyle Hidden
  Start-Sleep 3
  $cfgHashBefore = (Get-FileHash (Join-Path $Inst 'config.ini')).Hash
  $r = & (Join-Path $Inst 'battery_telemetry.exe') install --config (Join-Path $Inst 'config.ini') 2>&1 | Out-String
  Write-Host $r
  Check "v$OldVer service installed and running" (WaitFor { (Svc).Status -eq 'Running' } 30) "$r"
  Check "v$OldVer publishes status.json in service mode" (WaitFor { $s = Status; $s -and $s.version -eq $OldVer -and $s.mode -eq 'service' } 60) "$(Status | ConvertTo-Json -Depth 4)"
  $q = & sc.exe qfailure BatteryTelemetry | Out-String
  Check 'crash recovery actions registered (RESTART)' ($q -match 'RESTART') $q
  $before = Sample "v$OldVer idle" 60

  Section "Baseline behaviour of v${OldVer}: plug 2 without a keep_on line is NOT protected"
  MSet $St2 @{ relay = $false }
  Start-Sleep 25
  Check "v$OldVer leaves plug 2 OFF (the gap v2.4 closes)" ((Relay $St2) -eq $false)
  MSet $St2 @{ relay = $true }

  Section 'Plant the reported problem: a per-user association sends dashboard links to battery_telemetry.exe'
  $hk = 'HKCU:\Software\Classes\batterytelemetry\shell\open\command'
  New-Item -Path $hk -Force | Out-Null
  Set-ItemProperty -Path 'HKCU:\Software\Classes\batterytelemetry' -Name '(default)' -Value 'URL:Battery Telemetry'
  New-ItemProperty -Path 'HKCU:\Software\Classes\batterytelemetry' -Name 'URL Protocol' -Value '' -Force | Out-Null
  Set-ItemProperty -Path $hk -Name '(default)' -Value ('"' + (Join-Path $Inst 'battery_telemetry.exe') + '" "%1"')
  Check 'stale per-user handler planted' (Test-Path $hk)

  Section 'Tampered package is refused before anything changes'
  $badPkg = Join-Path $env:TEMP "bt_badpkg"; Remove-Item $badPkg -Recurse -Force -ErrorAction SilentlyContinue
  Copy-Item $PkgDir $badPkg -Recurse
  Add-Content (Join-Path $badPkg "README.md") 'tampered'
  $out = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $badPkg "Update-BatteryTelemetry.ps1") -Yes -NoTray 2>&1 | Out-String
  Check 'tampered package: exit 1, checksum mismatch reported' ($LASTEXITCODE -eq 1 -and $out -match 'checksum mismatch') $out
  Check 'tampered package: installed version untouched and running' ((Status).version -eq $OldVer -and (Svc).Status -eq 'Running')

  Section 'Dry run changes nothing'
  $u = RunUpdate @('-DryRun', '-NoTray')
  Check 'dry run exit 0 and shows the keep_on migration' ($u.Code -eq 0 -and $u.Out -match 'would set SMART_PLUG_2.keep_on = true') $u.Out
  Check 'dry run left config.ini byte-identical' ((Get-FileHash (Join-Path $Inst 'config.ini')).Hash -eq $cfgHashBefore)

  Section "Update v$OldVer -> v$NewVer (Windows PowerShell 5.1)"
  $u = RunUpdate @('-Yes', '-NoTray')
  Write-Host $u.Out
  Check 'updater exit code 0' ($u.Code -eq 0) "code $($u.Code)"
  Check "service now runs v$NewVer" (WaitFor { $s = Status; $s -and $s.version -eq $NewVer -and $s.mode -eq 'service' } 30)
  $cfgNew = Get-Content (Join-Path $Inst 'config.ini') -Raw
  Check 'config.ini migrated: keep_on = true added for plug 2' ($cfgNew -match '(?ms)\[SMART_PLUG_2\].*keep_on = true')
  $strip = { param($t) ($t -split "`r?`n" | Where-Object { $_ -notmatch '^keep_on = true$' -and $_.Trim() -ne '' }) -join "`n" }
  Check 'v2.6 [TELEMETRY] section appended by the migration' ($cfgNew -match '(?m)^\[TELEMETRY\]' -and $cfgNew -match '(?m)^ohm_directory = auto')
  $before = ($cfgNew -split '\r?\n\[TELEMETRY\]')[0]
  Check 'every other config line unchanged' ((& $strip $before) -eq (& $strip $cfgText))
  Check 'config.ini.bak kept' (Test-Path (Join-Path $Inst 'config.ini.bak'))
  Check 'manual hold (plug 1 held ON) preserved' (((Status).plugs | Where-Object index -eq 1).hold -eq 'on' -or (Get-Content (Join-Path $Logs 'control\control.json') -Raw) -match '"hold1":"on"')
  $bk = Get-ChildItem (Join-Path $env:ProgramData 'BatteryTelemetry\backups') -Directory | Sort-Object Name -Descending | Select-Object -First 1
  Check 'backup folder with manifest, old exes and control files' ($bk -and (Test-Path (Join-Path $bk.FullName 'manifest.json')) -and (Test-Path (Join-Path $bk.FullName 'program\battery_telemetry.exe')) -and (Test-Path (Join-Path $bk.FullName 'control\control.json')))
  $q = & sc.exe qfailure BatteryTelemetry | Out-String
  Check 'crash recovery actions still registered after update' ($q -match 'RESTART') $q
  Check 'status.json reports the Always-On state for plug 2' (WaitFor { (((Status).plugs | Where-Object index -eq 2).always_on) -in @('on', 'restoring') } 30) "$((Status).plugs | ConvertTo-Json)"
  $after = Sample "v$NewVer idle" 60

  Section 'Dashboard Apply through the real Windows link handler'
  Check 'updater removed the stale per-user link override' (-not (Test-Path 'HKCU:\Software\Classes\batterytelemetry'))
  function Nonce { $t = Get-Content (Join-Path $Logs 'live.js') -Raw; ($t.Substring($t.IndexOf('{')).TrimEnd(";`r`n ") | ConvertFrom-Json).nonce }
  function CfgHas([string]$re) { (Get-Content (Join-Path $Inst 'config.ini') -Raw) -match $re }
  $u = "batterytelemetry://apply/?n=$(Nonce)&id=$([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds())&s=SMART_CHARGING_AUTOMATION.turn_off_above%3D80"
  Start-Process $u
  Check 'link opened by Windows (shell -> HKLM handler -> tray) applies the setting' (WaitFor { CfgHas '(?m)^turn_off_above\s*=\s*80' } 30) (Get-Content (Join-Path $Inst 'config.ini') -Raw)
  Check 'service reports the Apply as accepted (live.js apply.ok)' (WaitFor { $t = Get-Content (Join-Path $Logs 'live.js') -Raw; $t -match '"apply":\{[^}]*"ok":true' } 20)
  $u2 = "batterytelemetry://apply?n=$(Nonce)&id=$([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds())&s=SMART_CHARGING_AUTOMATION.turn_off_above%3D75"
  $al = Join-Path $Logs 'control\apply_last.txt'
  Write-Host ('  apply_last after link 1: ' + ((Get-Content $al -Raw -ErrorAction SilentlyContinue) -replace "`r?`n", ' | '))
  $env:BT_NO_DIALOGS = '1'   # a refused link must not leave a dialog waiting for a click on an unattended runner
  $p = Start-Process -FilePath (Join-Path $Inst 'battery_telemetry.exe') -ArgumentList ('"' + $u2 + '"') -PassThru
  if (-not $p.WaitForExit(20000)) { Write-Host '  forwarder did not exit within 20 s'; Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue } else { Write-Host "  forwarder exit code: $($p.ExitCode)" }
  $ok2 = WaitFor { CfgHas '(?m)^turn_off_above\s*=\s*75' } 30
  Write-Host ('  apply_last after link 2: ' + ((Get-Content $al -Raw -ErrorAction SilentlyContinue) -replace "`r?`n", ' | '))
  Get-Process battery_tray -ErrorAction SilentlyContinue | ForEach-Object { Write-Host "  tray process still running: pid $($_.Id) $($_.Path)" }
  Check 'a link handed to battery_telemetry.exe is forwarded and applied too' $ok2
  Check 'every link leaves a record in control\apply_last.txt' (Test-Path $al)

  Section 'Always-On Socket on Windows: found OFF -> restored'
  $c0 = Controls $St2
  MSet $St2 @{ relay = $false }
  Check 'restored ON within 20 s' (WaitFor { (Relay $St2) -eq $true } 20)
  Start-Sleep 15
  Check 'exactly one restore command (no duplicate switching)' ((Controls $St2) - $c0 -eq 1) "$((Controls $St2) - $c0)"
  $log = Get-Content (Join-Path $Logs 'daemon.log') -Raw
  Check 'BT-C204 logged' ($log -match 'BT-C204')

  Section 'Always-On Socket: unreachable (power cut) -> back with relay OFF -> restored'
  MSet $St2 @{ mode = 'drop'; relay = $false }
  Start-Sleep 30
  MSet $St2 @{ mode = 'normal' }
  $t = Get-Date
  Check 'restored within 40 s of coming back' (WaitFor { (Relay $St2) -eq $true } 40) "$(((Get-Date) - $t).TotalSeconds) s"

  Section 'Service process killed -> SCM restarts it, enforcement resumes'
  $pid1 = SvcPid
  Stop-Process -Id $pid1 -Force
  Check 'SCM restarted the service (new process)' (WaitFor { $p = SvcPid; $p -and $p -ne 0 -and $p -ne $pid1 -and (Svc).Status -eq 'Running' } 60) "pid $pid1 -> $(SvcPid)"
  Check 'fresh status after restart' (Fresh 45)
  Check 'unclean stop detected (BT-I002)' ((Get-Content (Join-Path $Logs 'daemon.log') -Raw) -match 'BT-I002')
  MSet $St2 @{ relay = $false }
  Check 'Always-On works again after the crash restart' (WaitFor { (Relay $St2) -eq $true } 30)

  Section 'Intentional stop is respected (no self-restart, no fight)'
  Stop-Service BatteryTelemetry -Force
  Check 'service stopped' (WaitFor { (Svc).Status -eq 'Stopped' } 30)
  Start-Sleep 20
  Check 'still stopped 20 s later (recovery does not fight an intentional stop)' ((Svc).Status -eq 'Stopped')
  Check 'clean shutdown left no running.marker' (-not (Test-Path (Join-Path $Logs 'running.marker')))
  Start-Service BatteryTelemetry
  Check 'started again' (WaitFor { (Svc).Status -eq 'Running' } 30)
  Check 'no BT-I002 for the clean stop' (Fresh 45)

  Section 'Manual hold OFF on the Always-On Socket is respected, Automatic restores'
  $exe = Join-Path $Inst 'battery_telemetry.exe'
  & $exe plug-hold 2 off --config (Join-Path $Inst 'config.ini') | Out-Null
  Check 'held OFF -> switched off' (WaitFor { (Relay $St2) -eq $false } 20)
  Start-Sleep 25
  Check 'stays OFF while held' ((Relay $St2) -eq $false)
  & $exe plug-hold 2 auto --config (Join-Path $Inst 'config.ini') | Out-Null
  Check 'Automatic -> restored within 15 s' (WaitFor { (Relay $St2) -eq $true } 15)
  & $exe plug-hold 1 auto --config (Join-Path $Inst 'config.ini') | Out-Null

  Section 'CLI on Windows'
  $v = & $exe --version 2>&1 | Out-String
  Check '--version prints the version and exits (F-01)' ($v -match "battery_telemetry $NewVer") $v
  $e = & $exe explain BT-S406 2>&1 | Out-String
  Check 'new error code documented (explain BT-S406)' ($e -match 'Log drive not responding') $e

  Section 'Manual rollback (Update.cmd -> R)'
  $u = RunUpdate @('-Rollback', '-Yes', '-NoTray')
  Write-Host $u.Out
  Check 'rollback exit 0' ($u.Code -eq 0) "code $($u.Code)"
  Check "v$OldVer running again" (WaitFor { $s = Status; $s -and $s.version -eq $OldVer } 30)
  Check 'config.ini restored byte-identical to before the update' ((Get-FileHash (Join-Path $Inst 'config.ini')).Hash -eq $cfgHashBefore)

  Section 'Failed update rolls back by itself'
  $u = RunUpdate @('-Yes', '-NoTray', '-TestFailHealth')
  Write-Host $u.Out
  Check 'updater reports failure (exit 2)' ($u.Code -eq 2) "code $($u.Code)"
  Check "automatic rollback left v$OldVer running" (WaitFor { $s = Status; $s -and $s.version -eq $OldVer -and (Svc).Status -eq 'Running' } 60)
  Check 'config.ini back to the original' ((Get-FileHash (Join-Path $Inst 'config.ini')).Hash -eq $cfgHashBefore)

  Section 'Final update'
  $u = RunUpdate @('-Yes', '-NoTray')
  Check "final state: v$NewVer running" ($u.Code -eq 0 -and (WaitFor { (Status).version -eq $NewVer } 30)) $u.Out
  @{ before = $before; after = $after } | ConvertTo-Json | Set-Content (Join-Path $Repo 'windows_metrics.json')
} finally {
  & (Join-Path $Inst 'battery_telemetry.exe') uninstall 2>&1 | Out-Null
  foreach ($m in $mocks) { Stop-Process -Id $m.Id -Force -ErrorAction SilentlyContinue }
  Write-Host ''
  Write-Host "$($script:ok) passed, $($script:bad) failed"
  if ($script:bad) { exit 1 } else { exit 0 }
}
