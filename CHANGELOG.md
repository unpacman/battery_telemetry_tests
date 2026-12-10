# Changelog

## 2.4.0 — 2026-12-10

### Why this release
Two defects were found in the real `daemon.log` of the installed 2.3.0, and the Always-On Socket needed one owner:

* **2026-12-06 09:41 — engine stall (BT-E904) while the laptop was awake.** The engine thread did all file work itself
  (records, status files, log lines, the 10-minute backfill gap scan over every plug file, backfill merges). The stall
  started right when a gap scan was due, on a drive that is known to be failing. *Cause inferred from timing, not
  reproduced.* While the engine is stuck **nothing** runs: no smart charging, no Always-On enforcement, until Windows
  restarts the service ~5 minutes later.
* **2026-12-08 07:31 — false "safety watchdog forced the charger ON" alarm (BT-C209).** The battery crossed the
  start-charging level between two charger polls; smart charging waited for the next poll and the watchdog acted first.
  The laptop was protected, but the alarm said the rules had failed.

### Architecture
* **The engine thread does no file I/O any more.** Three threads, one job each:
  `engine` (battery, plug polls, charging and Always-On decisions, switch threads) ·
  `disk` (every write to the log folder, backfill gap scan and merges, free-space check; bounded queue) ·
  `ctl` (reads control.json, dashboard settings requests, poll-now requests and config.ini; delivers them as events).
  A slow or hung log drive now delays or drops *logging* (BT-S405/BT-S406) but cannot stop charging or the Always-On Socket.
* **Asynchronous logger** (`logwriter` thread, bounded queue, dropped-line counter).
* **Plug polls have a hard deadline.** A poll stuck in the operating system (ARP lookup, socket) is abandoned after
  budget + 2 s and that plug is skipped until the stuck call returns — never two polls of one plug at a time.
* **One Always-On supervisor** (`keepon.rs`, pure state machine, 11 unit tests incl. a randomized invariant test) replaces
  the logic previously spread over three engine functions. Removed duplicated counters (`keepon_fails`, `interventions`).

### Always-On Socket
* **Enabled by default**: a plug section without a `keep_on` line is always-on unless it is the smart-charging target.
  Only an explicit `keep_on = false` disables it. `config migrate` (run by the updater) writes the line explicitly.
* **Found OFF → switched back ON in the same cycle, then re-checked 10 s later** (catches a plug switched straight off again).
* **Unreachable → reconnect with backoff** 15 s, 30 s, then every poll interval (no reconnect storm); when it answers
  again with its relay OFF (power-cut "power-on state") it is switched ON on that very poll. New note BT-C213.
* **Switch failures back off** (next polls, then 30 s, 1, 2, 4, 5 min) instead of retrying at every poll; one alert.
* Respects a manual hold, a keep-on pause (≤ 24 h) and `keep_on = false`; returning a hold to Automatic re-evaluates at once.
* State published in `status.json` / `live.js` (`always_on`: on · restoring · unreachable · held · paused · disabled).

### Smart charging
* When the battery crosses a threshold between charger polls the charger is **polled immediately** (≈ 1 s) and decided on
  that fresh reading; the watchdog (BT-C209) waits 15 s for this before acting. Removes the false alarm; the safety net stays.

### Dashboard, tray, menu
* **System-health strip** at the top of *Overview*: service, network, charging intent (with the effective threshold and
  gauge margin), Always-On state, log drive. Colour + words, every item explained on hover, `aria-live` for screen readers.
* Plug cards show the Always-On state. Chart toolbars: the eight export buttons are grouped in one **Export ▾** menu
  (keyboard and screen-reader friendly). Reduced-motion preference honoured.
* Tray: the tooltip warns when the Always-On Socket is unreachable or being restored; the plug's menu entry shows its state.
* Menu *Update* / *Roll back* now use the release updater (one update path).

### Installation and updates
* **`Update.cmd`**: verifies every file's SHA-256, pre-flights the new program against your `config.ini`, backs up the
  program folder + control files + tray settings, stops, copies, migrates `config.ini` in place, re-registers and starts the
  service, health-checks it (version + fresh status within 90 s), restarts the tray as the signed-in user, and **rolls back
  automatically** on any failure. `-DryRun` changes nothing. **`Rollback.cmd`** restores the newest (or a chosen) backup.
* `battery_telemetry config migrate [--dry-run]` (idempotent, keeps `config.ini.bak`).

### Fixes
* `battery_telemetry --version` / `--help` **started the daemon** instead of printing (the flag parser dropped them).
* New error codes documented: BT-S405 (log lines dropped), BT-S406 (log drive not responding), BT-C213 (Always-On Socket
  reachable again); BT-C204/C205/C210 texts updated to the new behaviour.

### Build and test infrastructure
* GitHub Actions: native Windows unit tests, clippy, release build for the shipped target `x86_64-pc-windows-gnu`, smoke,
  packaging with `BUILDINFO.json` (commit, toolchain, runner, run id, exe hashes) and `SHA256SUMS.txt`.
* **Real Windows service test**: CI installs the v2.3.0 baseline as a Windows service, updates it with the package
  (Windows PowerShell 5.1), and tests Always-On recovery, SCM crash restart, intentional stop, holds, manual rollback,
  automatic rollback and a tampered package (`tests/windows_upgrade_test.ps1`).
* New e2e suite `tests/e2e_alwayson.py` (6 scenarios incl. a simulated hung log drive); all previous suites kept.
