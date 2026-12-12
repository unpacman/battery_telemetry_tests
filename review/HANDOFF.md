# Battery Telemetry — handoff (state after v2.6.0, 2026-12-12)

**Repo:** github.com/unpacman/battery_telemetry_tests (public; SHA-256 object format → CI uses a manual `git clone`).
Branches: `main` = `dev` = `v26` = latest (v2.6.0 + report) · `release/vX.Y.Z` = release triggers (publish job →
`dist` branch + GitHub Release) · `dist` = published zips with provenance.

**Installed on the user's PC:** v2.6.0 (updated 2026-12-12 13:45 IST from the personal package; backup of 2.5.0 in
`C:\ProgramData\BatteryTelemetry\backups\20261212_134548_v2.5.0`). Program `C:\Program Files\BatteryTelemetry`,
data `D:\Files\Tools\BatteryTelemetry\{logs,exports,archives}`, Open Hardware Monitor
`D:\Files\Tools\openhardwaremonitor-v0.9.6\OpenHardwareMonitor` (incl. OpenHardwareMonitor.zip, 532 days).

**Where things are:** source `src/` (v2.6 additions: `hw.rs` laptop telemetry/flow, `hwnative.rs` NVML + Energy Meter,
`export.rs` view_* on-demand data) · dashboard `assets/dashboard.html` · updater `scripts/Update-BatteryTelemetry.ps1`
· CI `.github/workflows/ci.yml` · e2e `tests/*.py` (`e2e_hw.py`, `e2e_view.py` new) · reports `review/`.

**Constraints (user):** never build/test on the user's PC (failing disk) · never touch the installed program except
through the updater · no secrets in the repo or public zips; personal zips (real config) only to the project's
`release` folder, never pushed · conserve Claude usage: builds and tests on GitHub runners.

**Proxy facts:** run/job logs readable via `gh api`; artifact zips are NOT downloadable → published zips are read from
the `dist` branch; Windows dashboard screenshots are printed base64 into the windows job log (`B64|name|chunk`).
Tag pushes and release/tag/settings API writes are refused.

## Personal package
`/home/claude/work/personal_zip.py <ci zip> <user config> <linux debug exe of same commit> <out>`: user's config,
migrated, [TELEMETRY] set to: explicit OHM folder, `archive_ohm = true`, `archive_delete_originals = true`. The
updater passes `--sections-from <package config.ini>` for PERSONAL packages, so missing sections arrive with the
user's choices; the installed config.ini is never replaced.

## Not verifiable off the laptop
NVML / Energy Meter on the real hardware, the full OHM zip import, tray menu theming, browser prompt for
`batterytelemetry://view` links, first OHM archive (February 2027).

## Open
- Optional for the user: delete the old v2.4.0 GitHub release and tag (pre-scrub history).

## If resuming
Read this file, `review/RELEASE_REPORT_v2.6.0.md`, `CHANGELOG.md`, and `git log --oneline -30`; check CI with
`gh run list -R unpacman/battery_telemetry_tests -L 5`.
