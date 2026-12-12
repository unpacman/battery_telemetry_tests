# Release report — v2.6.0 (2026-12-12)

Built and tested only on GitHub-hosted runners (Windows: unit tests, clippy, release build, smoke incl. a dashboard
built on Windows; Windows service upgrade test v2.3.0 → v2.6.0 under the real SCM; Linux: unit tests + all e2e
suites). Nothing was compiled or tested on the user's PC.

## What changed (summary; details in CHANGELOG.md)

- Power flow as wired (Mains → Always-On Socket → Laptop Charger → Laptop ⇄ Battery, other devices as a branch),
  correct in every plug state; clickable plug states with confirmation (manual hold).
- Laptop component power: native readings first (NVIDIA NVML, Windows Energy Meter), Open Hardware Monitor fills
  gaps; per-value source; own per-minute history; import of OpenHardwareMonitor.zip + daily CSVs (resumable, no
  duplicates); optional monthly 7-Zip archives of loose CSVs (delete only after a tested archive and import).
- Dashboard redesign: Laptop and Data & archives pages, plugs side by side, other devices, balanced layouts, readable
  long periods, live battery icon, previous battery pack history, check feedback, optional accent style.
- History loads as used: overview embedded; full-resolution months written for the open dashboard run only
  (`exports\view\`, replaced on each open, leftovers removed after a day); exact per-day energy table; full cloud
  history of a device on demand.
- "Check the numbers yourself" (worked calculations with live readings) and a guide to power/current/energy/cost.
- Manual steps with real Windows commands and Copy buttons; `export csv --from/--to` streamed per month.
- Compact themed tray menu with V/A per plug, other devices and laptop draw.
- Housekeeping: dashboard view leftovers and cloud-fetch scratch folders (> 14 days) removed daily.
- Personal packages carry the user's [TELEMETRY] choices into the installed config.ini (`config migrate
  --sections-from`, used by the updater only for PERSONAL builds; config.ini is still never replaced).

## Measured (Windows CI, service idle)

| | CPU | working set | private |
|---|---|---|---|
| v2.3.0 | 93.8 ms/min | 9.0 MB | 1.8 MB |
| v2.6.0 | 15.6 ms/min | 14.0 MB | 6.7 MB |

Dashboard file for the user's data: 4.0 MB (v2.5) → about 1.1 MB.

## Not verifiable on CI (needs the user's laptop)

- NVML and Energy Meter readings on the real hardware (`battery_telemetry telemetry probe` shows what is available).
- Tray menu theme on the user's Windows build; protocol prompt behaviour of the user's browser for view links.
- The real OHM import of 532 zipped days (the parser was tested on a real 2026-12-07 file: 8397 rows, 0 rejected).
- Monthly OHM archiving runs ≥ 45 days after a month closes, so the first archive is expected in February 2027.

## Open items for the user

- Optional: delete the old v2.4.0 GitHub release and tag (pre-scrub history); the proxy refuses this for Claude.
