# Battery Telemetry v2.4 — handoff (state at the end of the 2026-12-10 session)

**Repo:** github.com/unpacman/battery_telemetry_tests (private, SHA-256 object format → CI uses a manual `git clone`, not
`actions/checkout`). Branches: `main` = untouched v2.3.0 baseline · `baseline/v2.3.0` = same (tags cannot be pushed through
the session proxy) · `dev` = all v2.4 work · `release/v2.4.0` = release trigger (publish job → `dist` branch + GitHub Release).

**Where things are:** source `src/` · dashboard `assets/dashboard.html` · updater `scripts/Update-BatteryTelemetry.ps1`
(+ `Update.cmd`) · packaging `scripts/package.ps1` (exactly 11 files) · CI `.github/workflows/ci.yml` · Windows real-SCM
test `tests/windows_upgrade_test.ps1` · e2e `tests/*.py` (mock plug `tests/tuya_mock.py`).

**Constraints (user):** never build/test on the user's PC (failing disk) · never touch `C:\Program Files\BatteryTelemetry`
except through the documented update · real plugs 192.168.1.25 / .13 never contacted by tests · local keys never committed
(repo `config.ini` has placeholders; unit-test fixtures use fake keys).

**Proxy facts:** Actions runs/jobs/job-logs readable via `gh api`; artifact zips are NOT downloadable (blob host blocked) →
the publish job pushes the tested zip to the `dist` branch, which `git fetch` can read. Tag pushes are refused.

## Done (see CHANGELOG.md 2.4.0 for the user-facing list)
F-01 `--version` started the daemon · F-02/F-03 engine I/O split (disk/ctl/logwriter threads, deadline-bounded polls) ·
Always-On supervisor `keepon.rs` · keep_on default ON for the non-charger plug + `config migrate` · charger polled at once on a
threshold crossing · F-04 dashboard Apply (link parsing, exe forwarding with null stdio, stale HKCU association removal,
`apply_last.txt`) · updater/rollback · 11-file package · dashboard UX (health strip, scrollbars, normalised wheel, Explorer
order, history bar + rebuild action, grouped bars, alerts grouping, disk-friendly live polling).

## Verification evidence
* Windows runner (real SCM, Windows PowerShell 5.1): `windows_upgrade_test.ps1` — install 2.3.0 service → update → Always-On
  restore / power-cut / crash-restart / intentional stop / holds → dashboard link via the Windows shell → rollback → forced
  auto-rollback → final update. Idle CPU 2.3.0 ≈ 140 ms/min vs 2.4.0 ≈ 47 ms/min (60 s samples, mock plugs).
* Linux runner: all 18 e2e suites against the real daemon + mock plugs; dashboard Playwright suite 127 checks.
* Unit tests: 152 + 25 (Windows-native and Linux).

## Not verifiable off the user's laptop
Real plugs and Wi-Fi/repeater behaviour, real hibernate/resume, the failing drive itself, tray rendering/DPI, SmartScreen.

## If resuming
Read this file and `git log --oneline -30` on `dev`; check the latest CI run with
`gh api repos/unpacman/battery_telemetry_tests/actions/runs --jq '.workflow_runs[0]'`.
