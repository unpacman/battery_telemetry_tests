# Battery Telemetry 2.5.0 — release report (2026-12-12)

**Package:** `BatteryTelemetry_v2.5.0.zip` (GitHub release v2.5.0 and the `dist` branch)
- **SHA-256:** `7a962da59ee7b6c228cd06199bc3b7e71f50e077a304851e89d8a22c838745e0`
- **Built from:** commit `682fb4f4…`, CI run 48881634009 (branch `release/v2.5.0`), toolchain rustc 1.100.1, x86_64-pc-windows-gnu.

The public package's `config.ini` is a template with placeholder device identifiers. The personal package (delivered privately, never uploaded) is byte-identical except for `config.ini` (your configuration) and its checksum line.

## What is new
- **Battery health:** recording, analysis, diagnostics, CLI and the tray menu. See CHANGELOG.md 2.5.0 and DEVELOPER.md §2a-7.
- **Dashboard redesign:** new visual system and navigation, a new Live page, a new Battery health page.

## Evidence (all run on GitHub-hosted runners)

| Check | Result |
|---|---|
| Windows unit tests (native) | 171 + 26 passed (includes 18 battery-health statistics tests on synthetic datasets) |
| Windows release build + smoke (shipped exe: version, config check, migrate dry run, health import of a battery-report fixture + analysis) | passed |
| Windows upgrade test under the real Service Control Manager (2.3.0 → 2.5.0: backup, migration, Always-On, holds, crash recovery, rollback, automatic rollback) | 48/48 |
| Linux e2e suites against the real daemon with mock plugs/battery | 18/18 suites, among them: `e2e_health` 33/33, `dashboard_e2e` 130/130 (headless Chromium), `e2e_alwayson` 27/27 |
| Same suite on the `v25` branch (run 48878129493) | all green |

## Performance (Windows runner, service idle, 60 s sample)
- **Run 48881634009:** 2.3.0 31.2 ms CPU/min vs 2.5.0 31.2 ms/min; private memory 1.7 MB vs 2.1 MB; threads 6 vs 9.
- **Run 48878129493:** 62.5 vs 125 ms/min. The Windows clock ticks in 15.6 ms steps, so one 60 s sample is coarse. Two runs give no evidence of a regression.
- **Health analysis:** re-runs only when data changes. Five years of daily data takes 0.05 s in a debug build.

## Not verified (needs your laptop)
- What your battery driver reports over weeks: capacity updates, and power while discharging.
- `powercfg /batteryreport` on your machine (it is the source of the one-click import).
- Real discharges for the capacity and resistance checks.
- How the redesigned pages look at your DPI.

## Housekeeping
- The repo is public. The device IDs, MAC addresses and LAN IP were removed from all branches and history.
- **Still open:** the old **v2.4.0 release and tag** still point at the pre-scrub history; the old v2.4.0 zip contains the two device IDs and MACs, never the keys. Delete both on GitHub when convenient: Releases → v2.4.0 → Delete, then Tags → v2.4.0 → Delete.
