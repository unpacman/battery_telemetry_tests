# Developer guide (v2.6.2)

## 1. Layout
`src/` Rust (one crate, two binaries: `battery_telemetry` = service+CLI, `battery_tray` = applet) · `assets/dashboard.html` single-file SPA (embedded with `include_str!`) · `config.ini` (template) · `tools/tuya_cloud.py` (optional cloud tool, shipped as is) · `scripts/` (menu, updater, packaging) · `tests/` (e2e suites, `tuya_mock.py` mock plug, `mock_tuya_cloud.py`, Windows SCM test) · `.github/workflows/ci.yml` (the only build: Windows + Linux runners).

## 2. Module map
config/cfgedit (parse, validate, live edit, migrate) · engine (poll loop, smart charging, manual holds; no file I/O) · keepon (Always-On supervisor) · workers (disk + ctl threads) · tuya/plug (protocol 3.3/3.4/3.5 LAN client) · battery (+ IOCTL charge-rate) · storage/records/logger (binary monthly files) · status/live (service→UI files) · control (UI→service file channel) · settings (whitelist + schema) · export/history/cloud (CSV/JSON, dashboard builder, imports) · archive · netwatch (LAN readiness) · ops (install, update, protocol handler, doctor) · service/win (Windows API) · tray_main/tray_gui/icon (applet) · errcodes (BT-Xnnn).

## 2a-8. v2.6.0 laptop telemetry & power flow (hw.rs, hwnative.rs)

| Piece | Where | Notes |
|---|---|---|
| hw thread | `hw::spawn` (5 s loop) | tails today's OHM CSV (`Tail`: header from the top, then only appended bytes, ≤ 4 MB per call), fills gaps from native sources, publishes `hw::LATEST`, appends completed minutes; picks up `control/hw_job.req` (import / archive / cancel) and the daily automatic import (first run 10 min after start; `BT_TEST_HW_IMPORT_DELAY` in debug builds); `ohm_directory = auto` → `find_ohm_dir()` (running OpenHardwareMonitor.exe) |
| CSV parsing | `ColMap` from OHM's two header lines (sensor ids + names), so any hardware/OHM version maps by name; `parse_time` handles MM/dd vs dd/MM using the file's date; glitches (> 400 W, > 100 %, > 150 °C) dropped | |
| Store | `logs/hw_YYYY_MM.bin`: 8-byte magic + 30-byte records (ts, flags, 12 × u16 fixed-point; 0xFFFF = missing); one writer (`STORE_LOCK` serialises live appends and job merges); `merge` keeps existing minutes | flags: OHM, native GPU, native CPU, imported |
| Import | `hw::import`: sources = loose daily CSVs + members of any *.zip in the OHM folder (own zip reader: central directory + streaming raw inflate with miniz_oxide, no temp files); per-source key in `control/hw_import.json` → resumable, duplicate-free; background thread priority | |
| Archives | `hw::archive_months`: closed months older than `archive_after_days` → 7z a -mx=9 + 7z t; zip members extracted month by month to a temp folder next to the archive; loose CSVs deleted only with `archive_delete_originals` | |
| Dashboard data | `hw::dashboard_json`: last 3 days per minute, last 60 days per 10 min, older hourly (max fields keep maxima); `hw::info_json` for Data & archives | |
| Native | `hwnative::Nvml` (nvml.dll via LoadLibrary: power, utilisation, temperature), `hwnative::Emi` (PDH `\Energy Meter(*)\Power`, mW, RAPL_*_PKG/PP0/PP1/DRAM) | `native_gpu = auto` uses NVML only when OHM gives no GPU value (Optimus wake) |
| Flow model | `hw::flow(chain, eff, ac, charging, batt_mw, charger, socket, latest)` → JSON with kinds; in status.json, live.js and live_now.js (`flow`); ring columns 8–11 = laptop, cpu, gpu, others | |
| Tray | `logic::menu_lines` (pure, tested) builds the header; `apply_menu_theme` uses uxtheme ordinals 135/136 with [VISUALIZER] theme | |

## 2a-9. v2.6.0 dashboard data on demand (export.rs view_*)

| Piece | Notes |
|---|---|
| `export::dashboard_session` | one pass over all months (one month in memory): overview rows (bucket averages, `OvAcc`, keeps every state change; newest `OV_FULL_DAYS` raw), exact per-day plug energy, month manifest; new session id; writes the newest hist + hw month |
| `exports\view\<sid>_<hist/hw>_YYYY_MM.js` | `window.BT_VIEW(sid, kind, "YYYY-MM", data)`; written atomically (`.part` → rename) |
| request path | page → `batterytelemetry://view?s=<sid>&k=hist/hw&m=YYYY-MM[,…]` (≤ 4 months, strict `settings::parse_view`, no token: it can only write view files of the current session) → `battery_tray.exe --apply` → `battery_telemetry.exe view --sid --kind --months` (refuses a stale session) |
| cleanup | `view_new_session` empties the folder (view files only); the service's daily housekeeping removes view files older than 24 h |
| page | `wantView(key, window)` from every range bar: spans ≤ 62 days load the overlapping months ± margin; `composeHist` / `composeHw` splice loaded months into the overview; LRU keeps 5 months per kind; `GAP(t)` knows which ranges are full resolution; `kwhRange` uses full data where loaded, else the per-day table + edges |
| hw sources | `hw::merge_latest` / `merge_minute`: native first, OHM fills; per-field source in `flow.parts.src` |

## 2a-7. v2.5.0 battery health (health.rs)

**Principle: say what kind of number it is.** Every value the analysis emits carries a kind: *reported* (read from
the fuel gauge / driver: design and full-charge capacity, cycles, voltage, rate), *derived* (arithmetic on reported
values: health % = full ÷ design), *estimated* (a statistic from many observations, always with n and a range or a
confidence level), *predicted* (an extrapolation, always with an approximate 95 % range and a reliability grade) or
*assessment* (the replacement-readiness verdict, which lists its reasons). The dashboard, the CLI text report and the
JSON use the same labels.

| Piece | Where | Notes |
|---|---|---|
| Store | `logs/battery_health.jsonl`, `health::Db` (disk thread, loaded lazily) | append-only typed records: `snap` (driver capacity; on change ≥ 10 min apart or daily), `win` (Windows battery-report History entry), `sess` (charge/discharge session: Δ%, integrated energy from the gauge's rate, remaining-capacity ends, gap seconds), `rest` (asleep/off on battery), `ir` (resistance estimate), `test` (diagnostic result). Corrupt or physically impossible lines are skipped and counted; a torn last line is repaired by the next append. Compacted in place above 3 MiB (one snapshot per day after 60 days; bounded session/rest/ir/test lists) |
| Tracker | `health::Tracker` (engine thread, pure, no I/O) | fed every cycle from the reading the engine already takes; emits records to the disk thread. Sessions need ≥ 5 % and ≥ 10 min; gaps > 3 polls are not integrated; a sleep > 30 min ends a session |
| Analysis | `health::analyse` (disk thread) → `logs/health.js` | re-run only when records changed (≤ once a minute, immediately for test results); `health::VERSION` → `live_now.js` `health.v` so the page refetches only on change |
| Statistics | `health::stats` | daily series (driver preferred over Windows entries); Hampel outliers (excluded, reported); step detection (gauge recalibrations / sudden drops, from first-difference noise); Theil–Sen slope with Sen's distribution-free 95 % interval (O(N) selections; series > 400 points are binned to medians); two-segment breakpoint by BIC (Δ > 6) → accelerating / slowing / steady; projection from the recent segment with threshold dates (most likely, early via the steeper CI bound, late via the shallower one, widened by level uncertainty), horizons at 6/12/24 months, plus a √time calendar-ageing alternative; data-quality score (days, span, coverage, scatter, consistency) |
| Estimates | from `sess`/`ir`/`rest` | usable capacity = energy ÷ Δ% (discharges ≥ 15 %), gauge consistency = energy ÷ Δremaining, runtime at the median on-battery draw, pack resistance ΔV/ΔI at ≥ 300 mA load steps, standby drain %/day |
| Diagnostics | `control/health_test.req` (one word) ← dashboard link `a=health&t=…` (tray `--apply`), tray menu, CLI `health test` | `snapshot`, `import` (`powercfg /batteryreport /xml` into control/, parsed, deleted; tests read `BT_TEST_BATTERY_REPORT`), `capacity` (armed until the next qualifying discharge, 14-day expiry), `resistance` (thread sampling every 2 s for 10 min on battery; test hook `BT_TEST_IR_SECS`), `cancel`. None of them loads the battery |
| CLI | `battery_telemetry health [report|json|import [xml]|test <name>]` | report/json analyse locally (read-only) |

Test hooks (debug builds only): `BT_TEST_HEALTH_MIN_SESSION=<secs>`, `BT_TEST_IR_SECS=<secs>`; Linux mock:
`BT_MOCK_BATT_DETAIL` (`rate_mw voltage_mv cap_mwh full_mwh design_mwh cycles`).

## 2a-6. v2.4.0 architecture (threads and ownership)
| Thread | Owns / does | Never does |
|---|---|---|
| `engine` (engine.rs) | battery read (Win32), plug polls on detached `poll1/poll2` threads with a hard deadline (budget + `POLL_GRACE` 2 s; a stuck poll is left running and that plug skipped until it returns), smart charging, manual holds, Always-On (`keepon.rs`), switch threads, LAN gate/rescue glue, publishing *requests* | open a file; wait on a lock a file-writing thread holds |
| `disk` (workers.rs `Disk`) | `Storage` (single writer of the .bin files), status.json, live.js (sample ring), live_now.js, cliff.json, running.marker, alerts from the engine (`workers::offload`, `status::OFFLOAD`), backfill ingest + gap scan (`impl DiskCtx` in engine.rs), free-space check. Bounded queue (2048); full ⇒ job dropped and counted. `Health.busy_since` lets the engine report a stuck drive (BT-S406, `DISK_STUCK` 120 s; test hook `BT_TEST_DISK_STALL=<after>:<secs>`, `BT_TEST_DISK_STUCK_SECS`) | decide anything |
| `ctl` (workers.rs `spawn_ctl`) | every 1 s: `settings_request.json` (`live::Requests`), config.ini (`ConfigWatcher`, 250 ms race guard), control.json signature, poll_now.req → `Event::Ctl(Ctl::…)` | switch plugs |
| `logwriter` (logger.rs) | daemon.log writes + rotation once `start_async()` ran (service/daemon only; CLI stays synchronous). Queue 4096, drops counted (BT-S405). `logger::flush()` at engine stop | — |

control.json is read once synchronously in `engine::start` so holds are known before the first decision. `live::Ui`
(last Apply result + config error) is the only state shared between ctl, disk and the engine pulse; its lock is held only to
copy/assign. `keepon.rs` is pure (time passed in): `observe(Observation, Ctx, now) -> Vec<Note>`, `decide()`, `next_poll()`;
the engine pulls the next tick forward to `next_poll()` (reconnect 15 s → 30 s → interval; verify 10 s after a restore).
`config.rs`: a `SMART_PLUG_n` section without `keep_on` ⇒ `keep_on = (n != target_plug)`. `config migrate` writes it.
Updater: `scripts/Update-BatteryTelemetry.ps1` (+ `Update.cmd`: U = update, R = roll back), packaging `scripts/package.ps1`,
CI `.github/workflows/ci.yml`, Windows SCM test `tests/windows_upgrade_test.ps1`, e2e `tests/e2e_alwayson.py`.

## 2a-5. v2.3.0 (backfill design notes)
* `backfill.rs`: pure `find_gaps` (holes between consecutive non-offline records), `scan`, persisted `control/backfill_pending.json` (`combine` keeps tries), `window` (local dates ±1 h).
* Engine: `backfill_tick` ingests `backfill_inbox` every cycle (age ≥ 3 s, `.part` ignored), re-scans every 10 min. The engine is the only writer: `storage.close()` before `history::merge`.
* `history::merge` is idempotent: same-ts real record wins, OFFLINE placeholder replaced by real data, imported record within `NEAR_SECS` of a real one skipped, placeholders within `COVER_SECS` of fresh data dropped.
* `main.rs backfill run`: runs `tuya_cloud.py` (exporter) with the user's credentials file, copies `bt_history_plug*.json` / `bt_cloudstats.json` into the inbox via `.part`+rename. Exit codes 3 no credentials, 4 no script, 5 no python, 6 fetch failed, 7 no files. Tray: timer `TIMER_BACKFILL` (quiet run) and menu item `ID_BACKFILL` (interactive console).
* Tests: `tests/e2e_backfill.py`, `tests/e2e_backfill_cli.py`, unit tests in `backfill.rs` and `history.rs`.

## 2a-4. v2.2.4
* `rescue::order_by_mac` (uses `netwatch::arp_lookup`) orders scan results MAC-match first; `identify` (id+key) remains the gate.

## 2a-3. v2.2.3 additions (design notes)
* `cliff.rs`: `observe_suspend(before, after)` (pre-suspend % kept in `Shared::suspend_pct`, written by `handle_suspend`, compared at the first battery read after `Event::Resume`), `learned` margin (persisted by the engine in `control/cliff.json`, `load_learned/save_learned`, expires after 21 days, fades 2 per clean cycle), `MAX_MARGIN` 15.
* `netwatch`: `RepairState.rounds/total_resets` (FAST_ROUNDS 3, SLOW_ROUND 30 min, MAX_RESETS 3), BT-N308 adapter snapshot in the helper loop.

## 2a-2. v2.2.2 additions (design notes)
* `rescue.rs`: pure `scan_hosts`, `alias_plan`, `alias_obsolete`; `scan_open` (TCP connect, 48 threads, 400 ms) and `identify` (status query with the plug's id+key; `probe_version` when the protocol is auto). Engine glue in `engine.rs`: `rescue_tick` (trigger: plug offline >= 90 s, or gate closed/degraded >= 90 s and plug not online, or an override awaiting revert; per-plug spacing 300 s), worker thread `rescue_worker` -> `Event::PlugFound` -> `on_plug_found` (rewrites `Shared::cfg` with the new `ip`, resets plug/charger state; `ov[]`/`base_ip[]` are re-applied in `reload_config`; a user edit of the address wins).
* Alias: `try_alias` / `remove_alias` / `cleanup_stale_alias` (marker `control/lan_alias.json`), `alias_maintenance` every 30 s. Windows only (`netsh interface ipv4 add|delete address ... skipassource=true store=active`).
* `netwatch::lan_ready` ignores `rescue::is_virtual` adapters. `logzip::redact` masks key values in text files.
* Test hooks (debug builds): `BT_TEST_RESCUE_HOSTS` (comma list replaces the subnet scan, also enables rescue on Linux), `BT_TEST_RESCUE_AFTER`, `BT_TEST_RESCUE_EVERY`. Tests: `tests/e2e_rescue.py` (L1-L3), unit tests in rescue/logzip.

## 2a-1. v2.2.1 additions (design notes)
* `cliff.rs`: pure gauge-cliff detector; `engine` feeds it every valid sample, `cliff::effective()` gives the on/emergency levels used by `smart_charge`, the BT-C209 watchdog and `handle_suspend` (margin also in `Shared::cliff_margin`). Margin resets when AC is seen.
* `service.rs` watchdog: wall-clock gap > 30 s between its 5 s ticks (or a Resume event) restarts the baseline instead of raising BT-E904.
* `plug::set_and_verify`: `is_net_down()` errors (WSA 10050/10051/10065) do not consume `retry_attempts`; wait up to `NET_WAIT_SECS`. `on_switch_done` clears backoff for them (BT-C212). Gate generation change clears `fails/last_fail`.
* `charging::decide` adopts the actual plug state into `last_commanded` after reporting an external change.
* `logzip.rs` + `logs-zip [--reveal]` CLI + tray menu id 43; own deflate via `miniz_oxide`, hand-written ZIP container; tmp-then-rename.
* Tests: `tests/e2e_resume.py` (R1–R5), unit tests in cliff/charging/plug/logzip.

## 2a. v2.2.0 additions (design notes)
* **Menu** (`scripts/BatteryTelemetry_Menu.bat`): 10 top-level entries (Set up, Dashboard, Status, Manual control, Configuration, Service, Update, Data, Cloud tools, Advanced) with sub-menus `:M_*`; actions end with `goto BACK`, which returns to the sub-menu named in `RET`. The direct sub-commands `reset`, `getkey`, `cloud`, `dashboard` are unchanged. The exe's CLI commands are unchanged; only menu numbers changed. Interactive navigation cannot be driven under Wine (`set /p` does not read redirected input there), so it is covered by the static test.
* **Fast lane** (`engine::fast_lane`, every 1 s): watches `control/control.json`, `control/settings_request.json`, **config.ini** (via `ConfigWatcher::changed`) and `control/poll_now.req`; any change forces the next full cycle immediately. Config hand-edit, CLI `config set` and dashboard Apply therefore share one reload path (`reload_config`, race-guarded by two identical reads 250 ms apart).
* **Action links**: `batterytelemetry://action?n=<nonce>&a=menu|config|logs|poll` (`settings::parse_action`, fixed enum, nonce-checked in `tray_main::apply::handle_action`; `poll` drops `poll_now.req`). The tray performs UAC elevation with ShellExecuteW `runas`.
* **Charger watchdogs** (`engine::watchdogs`): stateless low-battery check (BT-C209), wedged switch thread guard (BT-E905), diagnostics BT-C210; hold release resets `ChargerState`.
* **Log folder fallback** (`engine::start`, BT-S403; `log_override` keeps the fallback across config reloads; test env `BT_FALLBACK_LOG_DIR`).
* **maint.rs**: `verify [--repair]`, `merge-logs`, `free_bytes` (Windows GetDiskFreeSpaceExW; Linux `df`, test override `BT_TEST_FREE_BYTES`); low-disk alert in `engine::disk_check` (BT-S404, 10-min check, 6-h alert throttle); `cfgedit::apply` keeps `.bak` + `.bak.1..9`.
* **export::thin**: dashboard history thinning (>150k rows: last 14 days full resolution, older in 5 min..6 h buckets; state changes always kept; `meta.thin` tells the page, which widens gap detection with `GAP()`).
* **live.js / live_now.js** carry `config_error` (last rejected config.ini edit) for the dashboard banner.
* **live.js** now carries `alerts` (last 100) for the Alerts tab.

## 3. Data flow (no listening port anywhere)
```
battery + plugs --engine--> logs\*.bin (history)      logs\status.json, alerts.jsonl
                      \--> logs\live.js  window.BT_LIVE={...}  --<script> reload--> dashboard.html
dashboard Settings "Apply" -> batterytelemetry://apply?n=NONCE&id=ID&s=KEY=VAL... -> battery_tray.exe --apply
      TRAY.* -> %APPDATA%\BatteryTelemetry\tray.ini ; other keys -> logs\control\settings_request.json
      CONTROL.plugN_hold -> logs\control\control.json
service (each cycle) validates request: nonce (constant time), id replay, age<=10 min, whitelist+range, all-or-nothing,
      re-parse by cfgedit, writes config.ini, reports `apply` in live.js
```
`live.js` ring: last 720 samples `[t,pct,rate_mw,w1,w2,v1,v2,rate_mah]`. mAh rate = mW*1000/mV. Whitelist excludes IPs, keys, ids, paths, seven_zip, delete_after_archive, log_directory.

### 3b. Latency design (v2.1.1)
`engine::run` wakes at most every `FAST_LANE` (1 s). Between full cycles it calls `fast_lane()`: two `metadata()` calls compare the (mtime,len) of `control/control.json` and `control/settings_request.json`; a change pulls the next full cycle forward (and marks a newly held plug "poll now"). Every `PULSE` (5 s) it also writes `live_now.js` (`window.BT_NOW`: nonce, ts, battery, per-plug relay/hold/online, last `apply`). The dashboard loads live.js + tray_live.js + live_now.js in parallel (single-flight) and `mergeNow()` overlays the newer fields when the nonce matches. The tray applet has a 1 s watcher timer (mtime of tray.ini and status.json). `live::write_replace` retries the rename (Windows sharing violations) and falls back to an in-place write. `ops::refresh_registrations` re-points the HKLM Run value and the `batterytelemetry:` handler at the current log folder on every service start.
Dashboard rule: never assign `innerHTML` in a live-refresh path unless through `setHTML()` (skips identical markup), because replacing an element under the pointer kills its tooltip; `revalidateTip()` re-resolves the element under the pointer after each refresh.

## 4. File formats
`battery_YYYY_MM.bin` 6 B `<IBB`; `plugN_YYYY_MM.bin` 16 B `<IHHHIH` (ts, V*10, mA, W*10, Wh, flags RELAY=1 OFFLINE=2 NOMETER=4; 0xFFFF = n/a). `control.json`: `{keep_on_pause_until, hold1:"on|off", hold2}` (<=4 KB, garbage = defaults, pause <= 24 h, holds have no expiry). Cloud: `bt_cloudstats.json` (`bt-cloudstats-v1`, 10-hex device refs) and `bt_history_plugN.json` (`bt-history-v1`); `import`/`import-cloud` need the service stopped and keep backups.

## 5. Dashboard internals
Boot data is injected at `/*__BOOT__*/null` (`<` escaped). Chart library (canvas): `mkChart/plot/paint/drawBase/drawOverlay`; offscreen base layer + overlay for cheap hover; min/max envelope down-sampling; view windows; groups share zoom; pins A/B; legend toggles persisted in localStorage (try/catch); readout table; per-chart explainers; keyboard control. `decorate()` auto-adds tooltips. Test hooks: `window.__bt`. Keep every new control tooltipped (`data-tip`), a test enforces it.

## 6. Paths
Flag > env > config.ini > default; code in `config.rs` (`env_path`, `expand_env`) and `main.rs` (`apply_path_flags`).

## 7. Build
The build is CI (`.github/workflows/ci.yml`): Windows runner, `cargo build --release --target x86_64-pc-windows-gnu`, then `scripts/package.ps1`. Locally: `cargo test` and `cargo build` (any OS) for the e2e suites; `cargo build --release` on Windows for a native build.

## 8. Tests (run with a debug build: `cargo build`)
v2.5.0: `health::tests` validate the statistics against independently generated synthetic datasets (deterministic
PRNG): linear fade recovered within its CI, CI coverage over 40 seeds, accelerating fade with breakpoint date,
40 % missing days + wild outliers, a gauge recalibration step, a flat battery (no projection), too little data
(says so), a battery change, the user's real figures (no cycle count), record round-trip and corrupt lines, torn last
line, compaction bound over 3 years of 5-minute snapshots, Windows-report parsing (attribute and element forms),
sessions/capacity check, sleep gaps, resistance from load steps, and a speed bound. `tests/e2e_health.py` (33 checks)
drives the real daemon: snapshot, Windows-report import, capacity check from a real discharge, resistance check,
cancel, unknown request, corrupt store, CLI. The Windows CI smoke step imports a report fixture and analyses it with
the shipped exe. CI also runs nightly (dev) and cancels superseded runs.
v2.2.0 adds `tests/menu_check.py` (static check of the 10-entry menu: unique labels, every goto/call resolves, each sub-menu's options, README menu map and no stale two-digit menu numbers in the docs/messages), `tests/e2e_maint.py` (verify/merge-logs/low disk), `tests/e2e_fallback.py` (unusable log folder), F8 (settings parity) in `tests/e2e_fast.py`, and export/Alerts/action-button checks in `tests/dashboard_e2e.py`.
`cargo test` (134 unit/fuzz tests) · `python3 tests/e2e.py` (24) · `e2e_failsafe.py` (47) · `e2e_keepon.py` (30) · `e2e_net_isolation.py` (51) · `hostile_plug.py` (48) · `plug_enable.py` · `e2e_hold.py` (30) · `e2e_fast.py` (17, response time with 30/60 s poll intervals) · `exporter_e2e.py` (32) · `dashboard_e2e.py` (88, Playwright Chromium: tooltips on every control, charts zoom/pan/pin/legend, settings apply, hold, XSS, phone width, no JS errors). All passed at release. Mocks: `tools/tuya_mock.py`, `tests/mock_tuya_cloud.py`; `BT_MOCK_BATTERY`, `BT_MOCK_BATT_DETAIL` for non-Windows.

## 9. Security model
No listener; LAN only; keys masked in logs; exporter hides secret input, redacts `local_key` from raw snapshots, `--print-key` writes only the key to stdout; settings channel as in §3; exes unsigned (checksums); logs/archives never auto-deleted; clean-start renames instead of deleting. Residual risks: any local user able to write `logs\control\` can request whitelisted changes only if they know the per-run nonce (readable from live.js, which is intended for a single-user laptop); the nonce is a replay/CSRF guard, not a privilege boundary.

## 10. Error codes

_Generated by `battery_telemetry.exe explain --markdown` — do not edit by hand._

Look a code up any time: `battery_telemetry.exe explain BT-P103`.

## BT-P101 — Plug network error

- **Cause:** TCP connect/read/write to the plug failed (refused, unreachable, reset). Plug unplugged, Wi-Fi down, wrong IP (DHCP changed), or router isolating clients.
- **Fix:** ping the plug IP; check the router's DHCP reservation; power-cycle the plug; run `battery_telemetry.exe doctor`.
- **Meanwhile (failsafe):** Battery logging continues; plug records are written as OFFLINE; charger decisions pause (last relay state kept); popup after 10 min if this is the charger plug.

## BT-P102 — Plug timeout

- **Cause:** The plug accepted the connection but did not answer within timeout_seconds / the poll budget (weak Wi-Fi, plug busy).
- **Fix:** raise [SMART_PLUG_n] timeout_seconds (e.g. 3), improve Wi-Fi, or retry; a single timeout is harmless.
- **Meanwhile (failsafe):** Same as BT-P101; one slow plug never delays the 30 s cycle or the other plug (hard per-cycle budget).

## BT-P103 — Plug authentication/decrypt failed

- **Cause:** Wrong local_key or wrong protocol_version, or the key was rotated (plug re-added in the Smart Life app).
- **Fix:** re-fetch the local key (Tuya IoT console / `python -m tinytuya wizard`), update with `config set SMART_PLUG_1.local_key ...`; set protocol_version = auto.
- **Meanwhile (failsafe):** Same as BT-P101.

## BT-P104 — Plug protocol error

- **Cause:** Malformed/unexpected frame (bad length, checksum, wrong command). Usually a version mismatch, a non-Tuya device at that IP, or line noise.
- **Fix:** set protocol_version = auto; verify the IP really is the plug (`battery_telemetry.exe plug 1 status`).
- **Meanwhile (failsafe):** Same as BT-P101.

## BT-P105 — Plug reported an error

- **Cause:** The device answered with an error payload (e.g. 'data unvalid', unsupported DP).
- **Fix:** check dp_switch/dp_* ids in config.ini for this plug model; the daemon retries 'device22' mode automatically.
- **Meanwhile (failsafe):** Same as BT-P101.

## BT-P106 — Protocol auto-detect failed

- **Cause:** None of 3.5/3.4/3.3 produced a valid status (wrong key, plug offline, or the plug uses a different protocol).
- **Fix:** fix connectivity/key first, then retry; pin protocol_version once known.
- **Meanwhile (failsafe):** Same as BT-P101; detection is retried every cycle.

## BT-P107 — Plug IP rejected

- **Cause:** ip_address is not a literal LAN address (loopback / 10.x / 172.16-31.x / 192.168.x / 169.254.x / fe80:: / fc00::). Public addresses and host names are refused so a bad edit can never send traffic to the internet.
- **Fix:** use the plug's LAN IP; only if you truly need otherwise set allow_non_lan_ip = true in that [SMART_PLUG_n] section.
- **Meanwhile (failsafe):** That plug is skipped; everything else runs.

## BT-C201 — Charger switch failed after all retries

- **Cause:** set ON/OFF did not verify after retry_attempts (plug unreachable or not obeying).
- **Fix:** check the plug manually (button/app); see the preceding BT-P1xx lines for why.
- **Meanwhile (failsafe):** Telemetry continues; the decision is retried on a later cycle (debounce applies, emergency bypasses it). Popup shown; emergency popup is forced.

## BT-C202 — Plug state differs after command

- **Cause:** The command was acknowledged but a read-back shows the other state (someone toggled it, a schedule/automation in the Smart Life app, or a stuck relay).
- **Fix:** disable app-side schedules/automations for the charger plug; check the plug's physical switch.
- **Meanwhile (failsafe):** The daemon re-enforces on the next evaluation.

## BT-C203 — Relay changed outside the daemon

- **Cause:** The relay flipped without a command from this daemon (manual press, app, schedule).
- **Fix:** informational; if unwanted remove the other controller. Make sure the old BatteryGuard service is disabled (`migrate`).
- **Meanwhile (failsafe):** State is logged and enforcement continues.

## BT-K301 — config.ini edit rejected

- **Cause:** A live edit failed validation (e.g. turn_on_below >= turn_off_above) or could not be read consistently.
- **Fix:** the message says which key; fix it and save again. `config.ini.bak` holds the previous version.
- **Meanwhile (failsafe):** Previous settings stay active — nothing is interrupted.

## BT-K310 — Dashboard settings request refused

- **Cause:** A change sent from the dashboard Settings tab was not applied: unknown key, value out of range, an invalid combination (e.g. ON threshold above OFF threshold), an oversized or garbled request file.
- **Fix:** the message names the key; correct the value in the Settings tab and press Apply again (or edit config.ini directly).
- **Meanwhile (failsafe):** Nothing was changed (all-or-nothing); the previous settings stay active.

## BT-K311 — Dashboard settings request not trusted

- **Cause:** The request carried a wrong, old or repeated security token (the token changes every time the service starts), or was older than 10 minutes.
- **Fix:** reload the dashboard page (it picks up the current token) and press Apply again. If you did not press Apply, something else tried to change your settings - nothing was changed.
- **Meanwhile (failsafe):** Nothing was changed.

## BT-K302 — config.ini unreadable at startup

- **Cause:** File missing, unreadable, over 1 MiB or invalid at launch.
- **Fix:** run `battery_telemetry.exe check-config`; restore `config.ini.bak`.
- **Meanwhile (failsafe):** The daemon does not start (exit code 2) and shows a popup when started from the task.

## BT-K303 — Plug enabled but not configured

- **Cause:** enabled = true while device_id/local_key are placeholders (<...>) or the key is not 16 characters.
- **Fix:** enter real credentials (`battery_telemetry.exe setup`) or set enabled = false.
- **Meanwhile (failsafe):** That plug is skipped; everything else runs.

## BT-K304 — keep_on conflicts with smart charging

- **Cause:** [SMART_PLUG_n] keep_on = true on the plug that smart charging uses as its target: the charger logic must switch it OFF at the upper threshold, keep-on would switch it straight back ON.
- **Fix:** set keep_on = false on the charger plug, or set target_plug to the other plug.
- **Meanwhile (failsafe):** The edit is rejected; the previous valid settings stay active.

## BT-C204 — Keep-on switched a plug back ON

- **Cause:** A keep_on plug was found with its relay OFF (physical button, app timer/automation, power-on state, or a deliberate shut-off).
- **Fix:** Nothing to do. For a deliberate shut-off: `battery_telemetry keepon pause 60`. Also set the plug's app 'Relay Status' to On.
- **Meanwhile (failsafe):** Switched back ON in the same cycle it is found OFF, then re-checked 10 s later; battery logging and charging are unaffected.

## BT-C205 — Keep-on could not switch the plug ON

- **Cause:** The plug is reachable only intermittently or ignores the command (offline, wrong key, relay fault).
- **Fix:** `battery_telemetry plug 2 status`, check Wi-Fi/power; `explain BT-P101`/`BT-P103`.
- **Meanwhile (failsafe):** Retried automatically: the first 3 attempts at the next polls, then with growing pauses (30 s, 1, 2, 4 min, at most every 5 min); alert after 3 failures in a row. Never a tight retry loop.

## BT-C206 — Plug keeps being switched OFF

- **Cause:** Keep-on had to re-enable the plug 4+ times within 30 minutes: another controller is switching it OFF (plug button, Smart Life schedule/countdown/automation/Energy Save).
- **Fix:** Remove the competing timer/automation in the app, or pause keep-on while you work: `battery_telemetry keepon pause 60`.
- **Meanwhile (failsafe):** Enforcement continues (the alert is informational).

## BT-I003 — Keep-on paused / resumed

- **Cause:** A pause was requested with `keepon pause` (control.json) or has expired.
- **Fix:** `battery_telemetry keepon status` shows the state; `keepon resume` ends the pause early.
- **Meanwhile (failsafe):** While paused, the plug is polled and logged normally but not re-enabled. A pause never lasts more than 24 h.

## BT-I004 — Manual plug hold set / released

- **Cause:** A plug was put under manual control (tray menu, dashboard, `plug-hold`) or returned to automatic.
- **Fix:** `battery_telemetry plug-hold status` shows the holds; `plug-hold <1|2> auto` releases one.
- **Meanwhile (failsafe):** While held, smart charging and keep-on never touch that plug; the plug is still polled and logged. A hold has no expiry and survives restarts. If the battery becomes critical while the charger plug is held OFF you get an alert (nothing is overridden).

## BT-C209 — Low-battery watchdog forced the charger ON

- **Cause:** The laptop was running on battery at or below the 'turn on' level, the charger plug was OFF and no manual hold was set, yet the normal smart-charging rules had not switched it ON (stale debounce/backoff, interrupted command, ...).
- **Fix:** Nothing needed: the watchdog switched the plug ON. If it keeps happening, keep logs\daemon.log (look for BT-C210 and BT-E905 just before it) and report it.
- **Meanwhile (failsafe):** The watchdog retries at most every 20 s and never overrides a manual hold.

## BT-C210 — Battery crossed a threshold between charger polls

- **Cause:** The battery reached the 'turn on' (or 'turn off') level while the charger plug was not due for polling, or a switch command to it is still running.
- **Fix:** Nothing to do: since v2.4 the charger is polled immediately (≈1 s) and the decision is made on that fresh reading. If 'is waiting' repeats for minutes, check the Wi-Fi/LAN gate (BT-N3xx) and the plug.
- **Meanwhile (failsafe):** The low-battery watchdog (BT-C209) still acts if the normal path has not switched the plug ON within 15 s.

## BT-E905 — A plug switch command never reported back

- **Cause:** A switch worker thread was still running 75 s after it started (for example a hung network socket across sleep/resume).
- **Fix:** Nothing to do: the service forgot the stuck command so the plug can be switched again.
- **Meanwhile (failsafe):** Without this the plug could stay blocked until the stuck thread finally ended.

## BT-C211 — Battery gauge dropped unrealistically fast

- **Cause:** On battery power the percentage fell far faster than any normal discharge (for example 20 % to 6 % across a sleep). Batteries held at 100 % for long periods often over-report their charge, then the reading collapses.
- **Fix:** Nothing to do: a safety margin is added to the start-charging and emergency levels until the charger is connected again. If it happens often, avoid holding the battery at 100 % (use the 75 % limit) and consider a battery re-calibration.
- **Meanwhile (failsafe):** Charging starts earlier than configured so Windows' own critical-battery action does not get there first.

## BT-C212 — Charger switch postponed: network not ready

- **Cause:** A command to the charger plug failed only because Windows had no usable network yet (typically the first seconds after resume from sleep: os error 10051).
- **Fix:** Nothing to do: it is retried automatically as soon as the LAN is confirmed. It does not count as a plug failure and raises no alert.
- **Meanwhile (failsafe):** The command is retried without backoff.

## BT-I006 — Watchdog baseline reset after sleep

- **Cause:** The service watchdog saw the wall clock jump (sleep/hibernate or a clock change) and restarted its timer instead of treating the frozen time as a hung engine.
- **Fix:** Nothing to do.
- **Meanwhile (failsafe):** Without this, the service would have restarted itself (BT-E904) right after every long sleep.

## BT-N306 — Plug rescue: looking for / found a plug on another address

- **Cause:** A plug stayed unreachable for 90+ seconds (for example the Wi-Fi repeater lost its uplink and started giving out different addresses, or the router handed the plug a new IP). The service scanned the laptop's own subnet and identified the plug by its device id and local key.
- **Fix:** Nothing needed: the plug is used at its new address (config.ini is not changed) until the configured address answers again. To stop it for good, give the plug a fixed/reserved address in the router. 'was not found' means the plug is off, out of Wi-Fi range, or on another network.
- **Meanwhile (failsafe):** Disable with [NETWORK] plug_rescue = false.

## BT-N307 — Temporary secondary IP address

- **Cause:** The laptop's network address is in a different subnet than the configured plug addresses (typically the repeater is acting as DHCP server), so the plugs cannot be reached. The service added a temporary secondary address on the adapter inside the plugs' subnet.
- **Fix:** Nothing needed: it is never used for internet traffic and is removed automatically when the laptop is back on the plugs' subnet or the service restarts. Disable with [NETWORK] rescue_alias = false.
- **Meanwhile (failsafe):** If the plugs really moved to the new subnet, BT-N306 finds them there instead.

## BT-N308 — Network state snapshot

- **Cause:** The LAN is not ready (or the plugs' subnet is not connected). The log line lists every network adapter with its state and IPv4 address(es), plus the configured plug addresses, so the cause (no address, wrong subnet, adapter down) is visible. Repeats at most every 5 minutes.
- **Fix:** Read it: an address like 192.168.0.x while the plugs are 192.168.1.x means another DHCP server (e.g. a repeater) answered; 169.254.x.x means no DHCP answer at all.
- **Meanwhile (failsafe):** BT-N306/BT-N307 (plug rescue) and the Wi-Fi auto-repair keep working on it.

## BT-B600 — Gaps in the plug history

- **Cause:** Between two real plug records there is a hole longer than [BACKFILL] min_gap_seconds (a network outage, the service being stopped, a plug unreachable). The plugs keep no history themselves; the Tuya cloud does.
- **Fix:** Nothing needed if the tray fetcher is set up (tuya_cloud.py + your saved credentials file): it fetches exactly the gap window automatically. Otherwise use the tray menu 'Fetch missing plug history now' once internet is back.
- **Meanwhile (failsafe):** Gaps are listed in control\backfill_pending.json; each gap is tried at most 3 times, then left alone.

## BT-B601 — Backfill data merged

- **Cause:** A history/statistics file from the fetcher was found in backfill_inbox and merged: new records added, duplicates skipped, 'offline' placeholders replaced by real data.
- **Fix:** Nothing to do. The file was moved to backfill_inbox\done (never deleted); importing the same or an overlapping window again changes nothing.
- **Meanwhile (failsafe):** Not an error - informational.

## BT-B602 — Backfill file rejected or merge failed

- **Cause:** The file in backfill_inbox is not a valid bt-history-v1 / bt-cloudstats-v1 file (or is too large), or the merge could not write.
- **Fix:** A rejected file is moved to backfill_inbox\rejected (kept). Check backfill_run.log in the logs folder, re-run the fetch; a failed merge is retried automatically.
- **Meanwhile (failsafe):** Live recording is unaffected.

## BT-I005 — Tray/link registrations refreshed

- **Cause:** At service start the tray autostart or the `batterytelemetry:` link handler pointed at a different log folder or program location than the current configuration (log_directory was changed after install).
- **Fix:** Nothing to do - the service rewrote them. If it says FAILED, run the menu's Install option once as administrator.
- **Meanwhile (failsafe):** Until corrected, dashboard Apply and the tray would have used the old folder.

## BT-C207 — Held plug was in the wrong state

- **Cause:** A plug under manual hold was found in the opposite state (someone pressed its button, the app toggled it, or power was restored).
- **Fix:** Nothing to do — the hold re-applies itself. To stop holding: `plug-hold <n> auto`.
- **Meanwhile (failsafe):** The held state is re-sent at the next poll of that plug.

## BT-C208 — Manual hold could not be applied

- **Cause:** The plug did not accept the held state (offline, wrong key, relay fault).
- **Fix:** `battery_telemetry plug <n> status`, check Wi-Fi/power; `explain BT-P101`/`BT-P103`.
- **Meanwhile (failsafe):** Retried at every poll of that plug.

## BT-K305 — Both plugs point at the same device

- **Cause:** SMART_PLUG_1 and SMART_PLUG_2 share ip:port, device_id or mac, so a command for one would reach the other.
- **Fix:** give each plug its own ip_address / device_id / mac (`doctor` shows what answers where).
- **Meanwhile (failsafe):** The edit is rejected; previous valid settings stay active.

## BT-P108 — Wrong device at the plug's IP

- **Cause:** The MAC answering at the plug's IP differs from `mac` in config.ini: the router gave the IP to another device (often the other plug).
- **Fix:** set DHCP reservations for both plugs, correct ip_address, run `doctor`.
- **Meanwhile (failsafe):** That plug is neither polled nor commanded (so nothing can reach the wrong device); the other plug is unaffected; an alert is raised.

## BT-N301 — Waiting for the LAN

- **Cause:** After boot, a service restart or wake from sleep/hibernate the network adapter is not yet connected to a LAN that contains a configured plug (internet is NOT required).
- **Fix:** usually nothing: it connects by itself. Persisting: check Wi-Fi is enabled and the router is up; `battery_telemetry status`.
- **Meanwhile (failsafe):** No plug traffic, no error spam; battery logging continues; plug records are written as OFFLINE (= not measured).

## BT-N302 — Still no LAN after 2 minutes

- **Cause:** The adapter is down, has no IPv4 address (DHCP), or is on a different subnet than the plugs.
- **Fix:** auto-repair is already trying (BT-N305). Check the router/Wi-Fi password; for a different subnet fix ip_address.
- **Meanwhile (failsafe):** An alert is shown once; plug control starts the moment the LAN is confirmed (BT-N303).

## BT-N303 — LAN confirmed

- **Cause:** The adapter is up with an address on the plugs' subnet (2 consecutive checks).
- **Fix:** none (informational).
- **Meanwhile (failsafe):** Plug communication starts; charger and keep-on are re-enforced immediately.

## BT-N304 — LAN gate opened anyway (degraded)

- **Cause:** [NETWORK] max_wait_seconds elapsed without confirmation; the gate fails OPEN so a wrong heuristic can never block charging or always-on control.
- **Fix:** check why the adapter/subnet check fails (`doctor`); set [NETWORK] wait_for_lan = false to disable the gate.
- **Meanwhile (failsafe):** Plugs are polled normally; errors are expected until the network is really up.

## BT-N305 — Network auto-repair step

- **Cause:** While waiting for the LAN the helper renewed the IP address, started the WLAN AutoConfig service, or restarted the Wi-Fi adapter.
- **Fix:** none; disable with [NETWORK] auto_repair = false.
- **Meanwhile (failsafe):** Escalating and rate-limited (one step per 40 s, repeated every 5 minutes); only built-in tools, validated adapter names.

## BT-V701 — Service install/control failed

- **Cause:** Not elevated, or the Service Control Manager refused.
- **Fix:** run from an Administrator prompt (the menu elevates for you).
- **Meanwhile (failsafe):** Nothing is changed.

## BT-V702 — Program folder writable by ordinary users

- **Cause:** A LocalSystem service runs from a folder that ordinary users can modify. On a single-user PC this is harmless; on a shared PC another user could replace the exe.
- **Fix:** move the folder under C:\Program Files (its default permissions are already admin-write / user-read). `secure` never changes permissions any more.
- **Meanwhile (failsafe):** Informational only: install and monitoring proceed normally.

## BT-E904 — Engine stalled (watchdog)

- **Cause:** The engine completed no cycle for max(5 min, 10 ticks) — e.g. a hung disk call.
- **Fix:** see daemon.log just before the stall.
- **Meanwhile (failsafe):** The service exits with an error and Windows restarts it (5 s / 15 s / 60 s); the restart is detected as BT-I002.

## BT-I002 — Previous run did not end cleanly

- **Cause:** running.marker was found at start: crash, power loss, BSOD or killed process.
- **Fix:** none; see the preceding log lines for the cause.
- **Meanwhile (failsafe):** Plug states are re-enforced immediately; an alert tells you in the tray.

## BT-S401 — Data write failed

- **Cause:** Appending to a .bin file failed (disk full, folder removed, permission, AV lock).
- **Fix:** free disk space / check the logs folder permissions (`doctor` tests write access).
- **Meanwhile (failsafe):** Each stream fails independently and the error is logged; the engine keeps polling and charging; the write is retried every cycle.

## BT-S403 — Log folder unusable - using fallback folder

- **Cause:** The configured log folder could not be created or written at start (drive not mounted yet, permission, disk removed).
- **Fix:** make the configured folder available again and restart the service; the fallback data can be copied over afterwards (never overwrite: compare first).
- **Meanwhile (failsafe):** Monitoring and charging continue; data is written to %ProgramData%\BatteryTelemetry\logs_fallback instead of being lost.

## BT-S404 — Low disk space

- **Cause:** The drive holding the log folder has less free space than `low_disk_space_mb` (default 500 MB).
- **Fix:** free space on that drive, or move the log folder (see README: changing locations). Archives are never deleted automatically.
- **Meanwhile (failsafe):** Logging continues until the disk is really full (then BT-S401); the alert repeats at most every 6 hours.

## BT-S405 — Log lines dropped

- **Cause:** The log drive did not keep up (very slow or failing disk, antivirus lock) and more than 4096 log lines were waiting to be written.
- **Fix:** Check the drive holding the log folder (SMART status, free space); consider moving the log folder to a healthier drive.
- **Meanwhile (failsafe):** Monitoring, smart charging and the Always-On Socket are not affected: log writing happens on its own thread since v2.4. The number of dropped lines is written once the drive answers again.

## BT-S406 — Log drive not responding

- **Cause:** A write to the log folder has not completed for 2 minutes (the drive is hung, failing, or a network/USB drive disappeared).
- **Fix:** Check the drive (Event Viewer → System for disk errors, SMART status). If it keeps happening, move the log folder to another drive (README: changing locations).
- **Meanwhile (failsafe):** Smart charging and the Always-On Socket keep running (they never wait for the disk since v2.4). Records, status.json and live.js are not updated until the drive answers; the tray may show 'service not responding' meanwhile.

## BT-C213 — Always-On Socket reachable again

- **Cause:** A keep-on plug answered again after being unreachable (power cut, Wi-Fi outage, router restart).
- **Fix:** Nothing to do. If the plug's power-on state left it OFF it is switched back ON in the same cycle (BT-C204).
- **Meanwhile (failsafe):** While unreachable it is retried with backoff: 15 s, 30 s, then every poll interval.

## BT-S402 — Torn record repaired

- **Cause:** A file ended with a partial record (power cut / crash mid-write). The stray bytes were truncated at startup.
- **Fix:** none — informational. At most one record is lost.
- **Meanwhile (failsafe):** n/a

## BT-A501 — Archive failed

- **Cause:** 7-Zip/tar returned an error or the integrity test failed.
- **Fix:** run `battery_telemetry.exe archive --all` in a console to see the details; check disk space/7-Zip install.
- **Meanwhile (failsafe):** Originals are NEVER deleted unless the archive verified; logging is unaffected.

## BT-U601 — Tray icon problem

- **Cause:** Shell_NotifyIcon failed (Explorer not running yet / restarting).
- **Fix:** none usually — the icon is re-added when Explorer announces itself; restart the app if it never appears.
- **Meanwhile (failsafe):** Logging and charging are independent of the tray.

## BT-S407 — Battery-health data not written

- **Cause:** battery_health.jsonl or health.js in the log folder could not be written (drive full, read-only or failing).
- **Fix:** Check free space and the log drive. Monitoring and charging are unaffected; the health page shows the last saved analysis until writing works again.
- **Meanwhile (failsafe):** Battery monitoring, smart charging and the Always-On Socket keep working; new health records are lost while the drive refuses writes.

## BT-W720 — Unknown battery-health request ignored

- **Cause:** control\health_test.req contained a name that is not a known diagnostic.
- **Fix:** Use the dashboard Health page, the tray menu (Battery health), or `battery_telemetry health test snapshot|import|capacity|resistance|cancel`.
- **Meanwhile (failsafe):** Nothing else is affected.

## BT-S408 — Laptop telemetry history not written

- **Cause:** hw_YYYY_MM.bin in the log folder could not be written (drive full, read-only or failing).
- **Fix:** Check free space and the log drive.
- **Meanwhile (failsafe):** Live component readings still show; minutes are lost while the drive refuses writes.

## BT-S409 — Laptop telemetry thread recovered

- **Cause:** An unexpected internal error in the laptop-telemetry reader (Open Hardware Monitor log parsing or a native source).
- **Fix:** Nothing to do if it is rare; if it repeats, create a logs ZIP and report it.
- **Meanwhile (failsafe):** The thread restarts its loop at once; battery, plugs and charging are unaffected.

## BT-W721 — Unknown laptop-telemetry request ignored

- **Cause:** control\hw_job.req contained something other than import, archive or cancel.
- **Fix:** Use the dashboard (Data & archives) or `battery_telemetry telemetry import|archive|cancel`.
- **Meanwhile (failsafe):** Nothing else is affected.

## BT-W701 — Pre-sleep plug OFF failed

- **Cause:** The plug could not be switched OFF within Windows' short suspend window.
- **Fix:** see BT-P1xx; the post-wake check re-enforces the correct state.
- **Meanwhile (failsafe):** Sleep proceeds normally.

## BT-W702 — Battery status unavailable

- **Cause:** GetSystemPowerStatus failed or reported unknown (desktop PC / no battery).
- **Fix:** none on desktops; on laptops check the battery driver.
- **Meanwhile (failsafe):** Records are written with the UNKNOWN flag; smart charging pauses; plug logging continues.

## BT-W703 — System clock out of range

- **Cause:** The Windows clock reads before 2020 or after 2100 (dead CMOS/RTC battery, clock not yet synced after boot, wild clock change).
- **Fix:** let Windows sync time (Settings → Time & language → Sync now); replace the RTC battery if it recurs.
- **Meanwhile (failsafe):** Records stamped with the bad time are skipped (no bogus month files); smart charging does not depend on the clock and keeps working.

## BT-E901 — Internal error recovered

- **Cause:** A bug triggered a panic inside one cycle; it was caught and the engine continued.
- **Fix:** please report the log lines around it (they include the panic location).
- **Meanwhile (failsafe):** The next cycle runs normally.

## BT-E902 — Repeated internal errors

- **Cause:** Several consecutive cycles panicked.
- **Fix:** report the log; as a workaround `maintenance on`, then update/rollback.
- **Meanwhile (failsafe):** Each cycle is still attempted; a popup is shown once.

## BT-E903 — Switch thread crashed

- **Cause:** The background thread that commands the plug panicked.
- **Fix:** report the log.
- **Meanwhile (failsafe):** The 'switching' state is cleared so polling and later switches continue.

## BT-I001 — Already running

- **Cause:** Another instance holds the single-instance mutex (possibly in another Windows session).
- **Fix:** `battery_telemetry.exe stop` (current session) or sign out the other session.
- **Meanwhile (failsafe):** The first instance is unaffected.

## BT-M801 — Maintenance mode active

- **Cause:** A MAINTENANCE file exists next to config.ini (made by `maintenance on` / `update`).
- **Fix:** `battery_telemetry.exe maintenance off` when your work is done.
- **Meanwhile (failsafe):** The daemon deliberately refuses to start.

## BT-M802 — Update refused

- **Cause:** The new binary failed verification (does not run, wrong hash, rejects the config).
- **Fix:** re-download the build; compare `battery_telemetry.exe hash <file>` with the published SHA-256.
- **Meanwhile (failsafe):** Nothing was changed.

