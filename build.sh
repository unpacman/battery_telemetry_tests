#!/usr/bin/env bash
# Build everything: tests, then BOTH Windows 10 x64 executables, then the distributable folder.
#   battery_telemetry.exe   console/service daemon + CLI (also the Windows service entry point)
#   battery_tray.exe        lightweight per-user taskbar applet (GUI subsystem, no console)
# Linux host cross-compiling for Windows (needs mingw-w64).  If `rustup target add x86_64-pc-windows-gnu`
# works on your host, drop the -Zbuild-std bits.  `panic_unwind` is required: the release profile uses
# panic="unwind" so a panic inside one task is contained (catch_unwind) instead of killing the service.
set -euo pipefail
cd "$(dirname "$0")"
cargo test
if rustup target list --installed | grep -q x86_64-pc-windows-gnu; then
  cargo build --release --target x86_64-pc-windows-gnu
else
  RUSTC_BOOTSTRAP=1 cargo build --release --target x86_64-pc-windows-gnu -Zbuild-std=std,panic_unwind
fi
R=target/x86_64-pc-windows-gnu/release
# FLAT package: 2 exes, config, ONE script, optional cloud tool, 3 markdown files, checksums.
OUT=dist/battery_telemetry; rm -rf "$OUT"; mkdir -p "$OUT"
cp "$R/battery_telemetry.exe" "$R/battery_tray.exe" "$OUT/"
cp config.ini README.md DEVELOPER.md GEMINI_PROMPT.md "$OUT/"
cp tools/tuya_smartlife_exporter.py "$OUT/tuya_cloud.py"
sed "s/\r$//; s/$/\r/" scripts/BatteryTelemetry_Menu.bat > "$OUT/BatteryTelemetry_Menu.bat"   # batch files MUST be CRLF
( cd "$OUT" && sha256sum *.exe tuya_cloud.py > SHA256SUMS.txt )
mkdir -p out && ( cd dist && rm -f ../out/battery_telemetry_windows_x64.zip && zip -qr ../out/battery_telemetry_windows_x64.zip battery_telemetry )
ls -la "$OUT"
