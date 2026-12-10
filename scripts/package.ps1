<#
  Assemble the release package from the exes CI just built and tested (never from anything else).
  Flat layout, 11 files:  2 exes · config.ini (template for new installs; an existing config.ini is never replaced)
  · BatteryTelemetry_Menu.bat · Update.cmd + Update-BatteryTelemetry.ps1 · tuya_cloud.py (optional cloud tool)
  · README.md · CHANGELOG.md · DEVELOPER.md · SHA256SUMS.txt (checksums + build provenance header).
#>
param(
  [Parameter(Mandatory)][string]$ExeDir,
  [Parameter(Mandatory)][string]$Out,
  [string]$Repo = (Get-Location).Path,
  [string]$TestSummary = ''
)
$ErrorActionPreference = 'Stop'
$ver = ((& (Join-Path $ExeDir 'battery_telemetry.exe') version) -replace '^battery_telemetry\s*', '').Trim()
$commit = (& git -C $Repo rev-parse HEAD).Trim()
$name = "BatteryTelemetry_v$ver"
$dir = Join-Path $Out $name
Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $dir | Out-Null

Copy-Item (Join-Path $ExeDir 'battery_telemetry.exe'), (Join-Path $ExeDir 'battery_tray.exe') $dir
Copy-Item (Join-Path $Repo 'config.ini') (Join-Path $dir 'config.ini')
Copy-Item (Join-Path $Repo 'tools\tuya_cloud.py') $dir
foreach ($d in 'README.md', 'DEVELOPER.md', 'CHANGELOG.md') { if (Test-Path (Join-Path $Repo $d)) { Copy-Item (Join-Path $Repo $d) $dir } }
Copy-Item (Join-Path $Repo 'scripts\Update-BatteryTelemetry.ps1') $dir
# batch files MUST be CRLF
foreach ($b in @(@('scripts\BatteryTelemetry_Menu.bat', 'BatteryTelemetry_Menu.bat'), @('scripts\Update.cmd', 'Update.cmd'))) {
  $t = [IO.File]::ReadAllText((Join-Path $Repo $b[0])) -replace "`r`n", "`n" -replace "`n", "`r`n"
  [IO.File]::WriteAllText((Join-Path $dir $b[1]), $t, [Text.Encoding]::ASCII)
}
# secrets guard: the template must not contain a real-looking key
$cfg = Get-Content (Join-Path $dir 'config.ini') -Raw
if ($cfg -match '(?m)^\s*local_key\s*=\s*(?!<)[^\s;]{16}\s*$') { throw 'config.ini template contains a local key - refusing to package' }

$rustc = (& rustc -V).Trim(); $cargo = (& cargo -V).Trim()
# PROVENANCE lives in the checksum file (one file fewer): '#' lines are ignored by every sha256 checker and the updater.
$head = @(
  "# Battery Telemetry $ver - SHA-256 of every file in this folder",
  "# source commit : $commit",
  "# built (UTC)   : $((Get-Date).ToUniversalTime().ToString('yyyy-MM-dd HH:mm:ss'))  target x86_64-pc-windows-gnu, release (opt-level s, lto, static CRT)",
  "# toolchain     : $rustc / $cargo",
  "# runner        : $([Environment]::OSVersion.VersionString) $env:ImageOS $env:ImageVersion",
  "# workflow run  : $env:GITHUB_RUN_ID attempt $env:GITHUB_RUN_ATTEMPT",
  "# tests         : $TestSummary"
)
$lines = Get-ChildItem $dir -File | Where-Object Name -ne 'SHA256SUMS.txt' | Sort-Object Name | ForEach-Object { '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name }
[IO.File]::WriteAllLines((Join-Path $dir 'SHA256SUMS.txt'), [string[]]($head + $lines))
$n = (Get-ChildItem $dir -File).Count
if ($n -ne 11) { throw "package should contain exactly 11 files, has $n" }

$zip = Join-Path $Out "$name.zip"
Remove-Item $zip -Force -ErrorAction SilentlyContinue
Compress-Archive -Path $dir -DestinationPath $zip
$zh = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
Write-Host "PACKAGE $zip"
Write-Host "PACKAGE_SHA256 $zh"
Get-Content (Join-Path $dir 'SHA256SUMS.txt') | ForEach-Object { Write-Host "SUM $_" }
"name=$name" | Out-File -Append -Encoding utf8 $env:GITHUB_OUTPUT
"zip=$zip" | Out-File -Append -Encoding utf8 $env:GITHUB_OUTPUT
"dir=$dir" | Out-File -Append -Encoding utf8 $env:GITHUB_OUTPUT
"sha=$zh" | Out-File -Append -Encoding utf8 $env:GITHUB_OUTPUT
