# Battery Telemetry v2.4.0 — release report

**Update instructions:** README.md section 0 inside the release folder (short version: unzip, double-click `Update.cmd`, press U).
**What changed:** CHANGELOG.md inside the release folder.

## 1. Provenance
| | |
|---|---|
| Version | 2.4.0 |
| Source | github.com/unpacman/battery_telemetry_tests, branch `release/v2.4.0`, commit `b8fdd83a2f00185b8d2ffbce35b71dc34716681ada3402f287032e6e15d9de59` (full history on `dev`; untouched 2.3.0 baseline on `main` / `baseline/v2.3.0`) |
| Built by | GitHub Actions run `48609455921` on a GitHub-hosted **windows-latest** runner, target `x86_64-pc-windows-gnu` (same as 2.3.0), release profile |
| Package | `BatteryTelemetry_v2.4.0.zip`, SHA-256 `98d1ba324033d842e86e419f5720df74935a98d58c1a4879887be98ead44a9cf` — 11 files; `SHA256SUMS.txt` inside lists every file plus the commit, toolchain and run |
| Same bytes as tested | The zip was built once in the `windows` job; the `windows-upgrade` job installed exactly that artifact; the `publish` job re-checked its SHA-256 before publishing. Nothing was rebuilt afterwards. |

## 2. What was tested, where, with what result
| Suite | Environment | Result |
|---|---|---|
| Unit tests (incl. Always-On state machine with a 60 000-step randomized invariant test, config migration, link parsing) | Windows runner (native MSVC host) and Linux | 152 + 25 passed, 0 failed (Windows run 48609455921; same on Linux) |
| Release build + smoke (`--version`, `check-config`, `explain`, `config migrate --dry-run`) | Windows runner | pass |
| PowerShell scripts parse under PowerShell 7 **and Windows PowerShell 5.1** | Windows runner | pass |
| **Real Windows service test** (`tests/windows_upgrade_test.ps1`): v2.3.0 installed as a real service under the Service Control Manager → tampered package refused → dry run changes nothing → update to 2.4.0 with Windows PowerShell 5.1 → config migrated, every other line unchanged, holds kept, backup complete → Always-On: found-OFF restored once, power-cut/unreachable then restored → service process killed: SCM restarts it, BT-I002, enforcement resumes → intentional stop respected for 20 s → Hold OFF respected, Automatic restores → planted per-user link association removed → **dashboard Apply through the real Windows link handler changes config.ini and the service confirms** → link handed to battery_telemetry.exe forwarded and applied → manual rollback (config byte-identical) → forced failed update rolls back by itself → final update | Windows runner, mock plugs on 127.0.0.1 | **48 passed, 0 failed** (run 48609455921) |
| 18 end-to-end suites (real daemon binary vs mock Tuya 3.3/3.5 plugs): core, failsafe (47), keep-on (30), holds (30), network isolation (51), hostile plug (48), fast response, resume, rescue, maintenance, fallback folder, backfill (2), cloud exporter (32), menu, **Always-On v2.4 (27 incl. a simulated hung log drive)**, **dashboard (127, Chromium)** | Linux runner | **all 18 suites passed** (run 48609455921): 24 · 47 · 30 · 30 · 51 · 48 · all · 32 · 17 · 9 · all · all · 14 · 3 · 32 · all · 27 · 127 |
| Your real dashboard and data (rendered from a read-only copy of your `exports`/`logs`) | sandbox, Chrome | reviewed page by page; findings fixed (CHANGELOG) |

**Resource use, same Windows runner, idle 60 s, mock plugs** (lower is better):
| | 2.3.0 | 2.4.0 |
|---|---|---|
| CPU time (three runs) | 78.1 / 93.8 / 140.6 ms/min | 31.2 / 15.6 / 46.9 ms/min — about 3–6× less |
| Private memory | 1.7 MB | 2.1 MB |
| Threads / handles | 6 / 156 | 9 / 157 (disk, ctl and log-writer threads) |
| Dashboard tab open: file reads | live.js 64 KB + 2 files every 5 s (≈1.1 GB/day) | live_now.js 0.4 KB every 5 s; live.js once per new cycle |

## 3. Defects found and fixed (evidence)
* **Engine stall 2026-12-06 09:41 (BT-E904)** — all disk work ran on the control thread; a gap scan over the plug files on the
  failing D: drive was due when the stall began. *Cause inferred from timing (not reproducible without the drive).* Fixed
  structurally; proven by an e2e test that hangs the disk thread for 25 s while the Always-On Socket and the charger are
  switched correctly.
* **False "watchdog forced the charger ON" 2026-12-08 07:31 (BT-C209)** — reproduced by reading the log sequence; fixed (charger polled
  at once when a threshold is crossed between polls).
* **Dashboard Apply never reached the service** (no Apply in your whole daemon.log) — per-user link association / exe
  without link handling / spawn with invalid console handles / strict parser. Fixed; verified on Windows end-to-end.
* **`--version` started the daemon.** Fixed.
* **Always-On Socket** only acted on a successful poll that showed OFF; now one supervisor with reconnect backoff, verify
  poll, switch backoff, default-on, migration.
* Dashboard: frozen history without notice, overlapping energy bars, misleading colour key, wrong switch markers in
  Explorer, unnormalised wheel, alert flood (re-announced gaps on every restart), empty tiles.

## 4. Not verified (needs your laptop) — honest list
* Real plugs, your Wi-Fi/repeater behaviour and the plug-rescue/alias path on your adapter.
* Real hibernate/resume and boot timing; the failing drive itself.
* Tray icon rendering/DPI and the new tray tooltip/menu lines (built and unit-tested; not looked at on a real desktop).
* Your browser's own link prompt ("Open Battery Telemetry?"): the Windows side is verified; tick "Always allow" once.
* SmartScreen on the unsigned exes.
* The updater against **your** installed folder: it was tested against a faithful v2.3.0 install on Windows, and it
  pre-flights the new program against your real config.ini before changing anything (and rolls back on any failure).

## 5. After updating — what to watch (2 minutes)
Overview health row all green; hover the tray icon (no ⚠ line); change one setting in the dashboard (for example the stop
level 75 → 76 → 75): it should say "✔ applied" within ~3 s. If anything looks wrong, `Update.cmd` → R restores 2.3.0.
