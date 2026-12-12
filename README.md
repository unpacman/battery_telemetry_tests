# Battery & Smart-Plug Telemetry — user guide (v2.6.2)

> **Updating from 2.x?** See section 0 below: double-click `Update.cmd` — backup, migration and automatic rollback included.

Windows 10 x64, nothing to install except the two programs in this folder. **No Python is needed to run or monitor** (Python is used only, once, by the optional "cloud history" download).

| File | What it is |
|---|---|
| `battery_telemetry.exe` | The **monitoring service** (`BatteryTelemetry`, starts at boot before login) and the command-line tool. No window, **opens no network port**. |
| `battery_tray.exe` | The **taskbar battery icon** (per user). Presentation only; if it exits, monitoring continues. |
| `config.ini` | Every setting, commented. Edits apply live within one cycle; a bad edit is refused and the old values stay. |
| `BatteryTelemetry_Menu.bat` | **The one script** for everything below (double-click). |
| `tuya_cloud.py` | Optional: fetches a plug's key and your Smart Life history (standard-library Python only). |
| `Update.cmd` | **Safe update** to this version (U) or back to the previous one (R) — section 0. `Update-BatteryTelemetry.ps1` does the work. |
| `CHANGELOG.md` | What changed in each version. |
| `DEVELOPER.md` | Architecture, data formats, tests, error-code table. |
| `SHA256SUMS.txt` | Checksum of every file, plus which source commit, toolchain and test run produced them. |

What it does: logs battery + two Tuya plugs every 30 s · **smart charging** of plug 1 (charger ON at ≤ 15 %, OFF at ≥ 75 %, emergency ≤ 5 %, 60 s debounce) · **Always-On Socket** plug 2 (on by default; polled every 60 s, switched back ON in the same cycle if found OFF and re-checked 10 s later; reconnects with backoff when unreachable) · manual **hold ON / OFF** per plug · **battery health** (capacity history, degradation rate with confidence, projections with ranges, anomalies, optional checks) · live dashboard · quarterly 7-Zip archive of old months.

---
## 0. Updating an existing installation (2.x → 2.6.2)

About **5 minutes of your time**, one administrator prompt, no typing of commands.
The monitoring service is stopped for roughly **10–30 seconds**; the plugs simply stay as they are during that time.
Everything is backed up first, and a failed update **puts the old version back by itself**.

---

### What you need

* The release folder **`BatteryTelemetry_v2.6.2`** (from `BatteryTelemetry_v2.6.2.zip`, or your personal `BatteryTelemetry_v2.6.2_PERSONAL.zip`, which also carries your own settings).
  Where to get it:
  * it was copied for you to `D:\Files\Test Bench\claude-sessions\my_claude_workshop\battery_telemetry_system\release\`, **or**
  * GitHub → `unpacman/battery_telemetry_tests` → **Releases** → `v2.6.1` → `BatteryTelemetry_v2.6.2.zip` (public zip: placeholders instead of your plug keys).
* Administrator rights (Windows asks once).
* Nothing else: no Python, no compiler, no command line.

### What is kept, what changes

| Kept exactly as it is | Changed |
|---|---|
| `config.ini` (all your settings, plug keys, IPs) — it is **never replaced**. Only missing parts are **added**: `keep_on = true` for the Always-On Socket, and the `[TELEMETRY]` section (from a personal package: your own choices; otherwise the defaults). A copy of the old file stays as `config.ini.bak`. | `battery_telemetry.exe`, `battery_tray.exe` |
| All data: logs, plug history, imported cloud history, archives, exports in `D:\Files\Tools\BatteryTelemetry` — the update does not touch that folder except reading it. | `BatteryTelemetry_Menu.bat`, `tuya_cloud.py`, the documents |
| Manual holds, keep-on pause, learned battery-gauge margin, backfill state (`logs\control\*.json`) | New: `Update.cmd`, `Update-BatteryTelemetry.ps1`, `CHANGELOG.md`. Removed (kept in the backup): files older versions left behind that are no longer used — `GEMINI_PROMPT.md`, `*.exe.old`. A leftover `MAINTENANCE` flag is cleared; an old *BatteryGuard* service, if still installed, is stopped and disabled. |
| Taskbar icon settings (`%APPDATA%\BatteryTelemetry\tray.ini`), saved Tuya cloud credentials | Service registration is refreshed (same name, same start-at-boot, same crash recovery) |

**Backup location:** `C:\ProgramData\BatteryTelemetry\backups\<date_time>_v<old version>\` — the complete old program folder (including `config.ini`), the control files, your tray settings and a log of the update (`update.log`).

---

### Step by step

1. **Unzip.** Right-click the zip → *Extract All…* → choose a normal folder, for example
   `D:\Files\Tools\BatteryTelemetry_v2.6.2`. Do **not** extract it into `C:\Program Files\BatteryTelemetry` itself.

2. **Start the update.** Open the extracted folder and double-click **`Update.cmd`** and press **U**. Click **Yes** in the Windows prompt.
   *(If Windows SmartScreen says "Windows protected your PC": More info → Run anyway. The files are unsigned; step 3 of the
   updater checks every file's SHA-256 checksum before using it.)*

3. **Read the summary and type `Y`.** Before changing anything the window shows:
   * every package file verified,
   * your installed folder, settings file and data folder,
   * "OK" from the **new** program reading your **existing** `config.ini`,
   * what the config migration will add (for example `would set [TELEMETRY] section added …`, or "nothing to change").

   If you answer anything other than Y, nothing is changed.

4. **Wait about a minute.** The window shows steps 4/9 … 9/9: backup → stop → copy → migrate → register and start →
   health check → taskbar icon. It ends with a green line:
   `Updated 2.6.1 -> 2.6.2.  Backup kept at: C:\ProgramData\BatteryTelemetry\backups\…`
   Press a key to close the window.

   If it ends in red with **"UPDATE FAILED … Rolling back automatically"**, the old version has been put back and started
   again — nothing else to do now; keep the `update.log` from the backup folder for diagnosis.

### Checking that everything works (2 minutes)

1. **Taskbar icon** is back. Hover it: battery %, both plugs, and no ⚠ line.
   *Step 8/9 may show the plugs as `online=False`: the health check runs seconds after the start, before the plugs have
   answered. They appear within a minute.*
2. **Dashboard** (tray → *Open dashboard*): the row of five items on *Live* should all be green:
   *Service running · v2.6.2*, *Network ready*, *Charging / On battery …*, ***Always-On Socket protected***, *Data recording OK*.
   Hover any item for an explanation.
3. **Always-On Socket test** (optional, 1 minute): switch the Always-On Socket OFF with its own button or in the Smart Life app.
   Within its poll interval (60 s with your settings) the dashboard item turns amber *"Restoring the Always-On Socket"*
   and the plug switches back ON; 10 seconds later it is re-checked. `daemon.log` shows `[BT-C204] … switching it back ON`
   and `Plug 2 is back ON (keep-on verified; re-checking in 10 s)`.
   *To switch it off on purpose:* tray → the plug's menu → **Hold OFF** (and back to **Automatic** later), or use the plug's
   physical switch as before.
4. **Laptop telemetry** (v2.6): about 10 minutes after the start the Open Hardware Monitor history import runs by itself;
   *Data & archives* shows its progress. On *Data & archives → Manual steps*, copy the `telemetry probe` command into
   Command Prompt to see which native readings (NVIDIA, Windows Energy Meter) your laptop offers.
5. **Status from the menu** (optional): `BatteryTelemetry_Menu.bat` → *Status*.

### Going back to the previous version

Double-click **`Update.cmd`** (in the release folder, or in `C:\Program Files\BatteryTelemetry`), click **Yes**, press **R**, then `Y`.
It restores the program folder **including your previous `config.ini`**, the control files and the tray settings from the
newest backup, re-registers and starts the service, and checks it is running the old version.
To restore an older backup: `Update.cmd -Rollback -Backup "C:\ProgramData\BatteryTelemetry\backups\<folder>"`.

**By hand, if even that is impossible:** `services.msc` → stop *BatteryTelemetry*; copy everything from
`<backup>\program\` over `C:\Program Files\BatteryTelemetry\`; start the service again.

### Optional extras

* **Dry run** (shows steps 1–3, changes nothing): `Update.cmd -DryRun`.
* The update can also be started from the control menu: `BatteryTelemetry_Menu.bat` → *Update* → *1* and drag the
  release folder onto the window.
* Older backups are never deleted automatically; delete old folders in `C:\ProgramData\BatteryTelemetry\backups` whenever
  you like.

### Troubleshooting the update

| Message | Meaning / what to do |
|---|---|
| `checksum mismatch for …` | The download or unzip is damaged. Delete the folder, unzip again (or download again). Nothing was changed. |
| `the new version rejects your config.ini` | The text below says which line. Nothing was changed. Fix that line (Notepad as administrator) and run `Update.cmd` again. |
| `No installed Battery Telemetry found` | The service is not installed. For a first installation use `BatteryTelemetry_Menu.bat` → *Set up*. |
| `the new version did not report healthy within 90 s` → rolled back | Keep `update.log` and `D:\Files\Tools\BatteryTelemetry\logs\daemon.log` and report them. The old version is running. |
| The window closes immediately | Right-click `Update.cmd` → *Run as administrator*. |
| Taskbar icon missing after the update | It starts at the next sign-in, or start `C:\Program Files\BatteryTelemetry\battery_tray.exe`. Monitoring does not depend on it. |

## 1. Clean start (novice step-by-step)

Use this for a first install **and** to wipe an older/broken install. Nothing in your data is deleted; old folders are renamed.

1. Unzip this package to a **new, different** folder, e.g. `C:\Users\<you>\Downloads\BatteryTelemetry_new`.
2. Open that folder, right-click `BatteryTelemetry_Menu.bat` → **Run as administrator** → *Yes* in the Windows prompt. (If Windows SmartScreen says "unknown publisher": the programs are unsigned. Click *More info → Run anyway* only after comparing `SHA256SUMS.txt` with `battery_telemetry.exe hash battery_telemetry.exe`.)
3. Type **5** + Enter (*Clean start: remove an OLDER install*). Press Enter to accept the default old folder (`C:\Program Files\BatteryTelemetry`) or type its path; answer **y**. It will: stop and remove the old service, stop stray battery programs, remove old autostart/link entries, repair the old folder's permissions, **save your old `config.ini` to your Desktop** (`BatteryTelemetry_config_BACKUP.ini`, contains plug keys – keep it private), rename the old folder to `BatteryTelemetry_OLD`, and offer to copy the old history (answer **y**).
4. Copy the Desktop backup over the `config.ini` in the **new** folder (replace). *No old config? Edit `config.ini` later in step 6.*
5. Move the new folder to its final place, **recommended** `C:\Program Files\BatteryTelemetry` (default permissions there already protect the program). Run the menu as administrator from there.
6. Menu **1 › 1** (Set up › Setup wizard) or **5 › 1** (Configuration › Edit `config.ini`): check plug IPs, device ids and keys. Menu **1 › 2** (Health check): fix every FAIL.
7. Menu **1 › 3** (Set up › Install the service). It starts now and at every boot; the taskbar icon starts at every sign-in.
8. Menu **2** opens the dashboard.

Getting a plug's key (plug 2): menu **9 › 1** (Cloud tools › Get a plug's local key; needs Python 3 from python.org, tick "Add to PATH"). Type your Tuya cloud Access ID/Secret when asked (they are not saved unless you say yes). Optional history: menu **9 › 2** (Import Smart Life / Tuya history).

---
## 2. Taskbar icon
Number = battery %. Hover for details (charge/discharge in mAh/h, plugs, "not checked yet" before the first reading). Right-click (themed like the dashboard: Settings → Dashboard → appearance): the live readings at the top — battery %, rate and watts; each plug with W, V and A; other devices on the Always-On Socket; the laptop's draw with CPU and GPU — click one to open the dashboard. Then **Open dashboard**, one submenu per plug (Automatic / Hold ON / Hold OFF; *Pause protection* for the Always-On Socket), **Battery health ▸**, **Tools ▸** (settings, data folder, config.ini, control menu, fetch missing plug history, import laptop history, logs ZIP, restart service), **Notifications ▸**, Exit.
**Manual switch:** a held plug is put into that state at once and *no automatic rule touches it* (smart charging, always-on) until you set it back to Automatic. Holds survive restarts and never expire. If the charger is held OFF and the battery gets critical you get an alert but the hold is respected. CLI: `battery_telemetry.exe plug-hold 1 off|on|auto`.

## 3. Dashboard (menu 2, or taskbar → Open dashboard)
A single HTML page written to your export folder; it needs **no server** and works offline. **Appearance & fonts** — Settings → Appearance & fonts: a separate font for text, headings, numbers, monospace, charts and the taskbar icon (each picker shows the original default, suggestions, tech-style fonts installed on this PC, all installed fonts with search, or a custom name that is checked; every option is previewed in its own typeface; restore one or all), the theme (auto / dark / light) and accent style (off / subtle / full: thin cyan-magenta accent lines and angled tile corners; full adds a deep-blue dark palette, a faint grid and a soft glow on the main live numbers). Static styling only, no animation.

Pages (side bar; keys **1–9**, **0**, **S**): **Live** · **Battery health** · **Battery history** · **Plugs** · **Laptop** · **Energy & cost** · **Cloud history** · **Explorer** (Compare, saved views) · **Alerts** · **Data & archives** · **Settings**. The side bar's battery and the browser tab show the live charge level. Hover over *anything* for an explanation; `?` opens the guide; **R** refresh, **T** theme, **W** wheel mode.

**Live** — one instrument panel: the charge level on a 0–100 % track with the smart-charging window (labels move below the bar when they would overlap); time remaining with a load-aware range; **what the automation does next and roughly when**; the **power flow** as it is wired — *Mains → Always-On Socket → Laptop Charger → Laptop ⇄ Battery*, with **Other devices** on the Always-On Socket as a branch (socket reading − charger reading). The plug states in the flow and on the plug cards are **clickable**: you are asked first, and switching from there sets the same manual hold as the taskbar menu (Automatic brings the rules back). Click **Laptop** for its live breakdown — CPU cores, integrated graphics, CPU uncore, memory, NVIDIA GPU and *rest of system* — each tagged *reported* (read from the chip) or *derived* (calculated). On battery the laptop's draw is the battery's own discharge reading; on AC it is estimated as charger-plug power × adapter efficiency − battery charging power. The display has no power sensor, so it is part of *rest of system*. Also: current session, freshness markers, status strip, plug cards with V and A, change ticker, alerts, live graphs (including laptop draw and other devices).

**Laptop** — component power (CPU package, cores, integrated graphics, memory, NVIDIA GPU), loads and temperatures over any period, next to the charger and battery level, plus a per-day table of the **whole** history. The service reads the hardware itself first (NVIDIA NVML for the GPU, Windows Energy Meter counters for the CPU where the laptop has them); Open Hardware Monitor fills in whatever those do not cover (loads, temperatures, CPU power on laptops without the counters) and supplies the history from before v2.6 — imported once from `OpenHardwareMonitor.zip` and the daily CSVs, then every day automatically. Each value on the Live page says where it came from. Stored in the app's own compact per-minute history (`logs\hw_YYYY_MM.bin`, ≈1.3 MB per month); older periods are shown as hourly averages with one-second peaks kept.

**Check the numbers yourself** — under the power flow on the Live page: every figure worked out with the readings of that moment (volts × amps vs watts and the power factor, socket − charger, the laptop estimate, energy left and time left, energy and cost per hour), plus the rules that connect power, current, energy and cost. The Guide (top bar) explains the same relations with examples.

**How much history the page loads** — the dashboard file contains an overview of all history (averages that keep every switch and offline period, the newest 3 days in full detail). When a page shows up to about two months, the full-resolution months for that period (plus a margin) are loaded on demand: the newest month is prepared when the dashboard opens, older months are prepared by the taskbar app when the page asks for them (Windows may ask once to allow “Battery Telemetry” links). These detail files live in `exports\view\` only for that dashboard run: opening the dashboard again replaces them, and the service removes leftovers after a day. Totals such as energy are always computed from every reading.

**Plugs** — the two plugs side by side on wide windows (stacked on narrow ones), each with totals, one chart (power shown; current and voltage one click away on the legend) and its switch events, then **Other devices on the Always-On Socket**: average, peak, energy and cost, average with the charger ON vs OFF, and a chart against laptop charging. Long periods are drawn as a soft min–max band with the average as the line, and many switch events as ticks along the top edge, so “All” stays readable.

**Data & archives** — what is stored and where it comes from (battery & plugs, capacity history and battery packs, laptop components, raw Open Hardware Monitor logs, cloud), the import and archive jobs with progress, and the **Manual steps** guide: every Windows command that may be needed, with this installation's real paths and a Copy button.

**Battery health** — what the battery is worth today and where it is going. Every battery pack the Windows report knows about keeps its history: the previous pack is drawn in grey on the capacity chart and summarised under *Battery packs*; trends and projections use the current pack only. Every figure is tagged **Reported** (read from the battery), **Derived** (simple arithmetic, e.g. full ÷ design), **Estimated** (computed from many observations, with a range or confidence), **Predicted** (an extrapolation, always with a range and a reliability grade) or **Assessment** (a judgement that lists its reasons). It shows: health % now · replacement readiness (Healthy / Plan ahead / Prepare a replacement / Replace soon) · data-quality score · capacity over time (3 months … all data) with the projection band and energy-based estimates · degradation rate overall and over 30/90/180/365 days with 95 % ranges · when degradation began and whether it sped up · comparisons with a week, month, 3/6 months and a year ago · dates when 80 / 70 / 60 % are likely, with ranges · usable capacity measured from your own discharges, runtime, pack resistance, standby drain · events (gauge recalibrations, battery change), milestones and anomalies · **Diagnostics**.

**Diagnostics** (Health page, taskbar → *Battery health ▸*, or `battery_telemetry health test <name>`). None of them charges, discharges or loads the battery — they only observe normal use:
| Check | What it does |
|---|---|
| Quick check | Reads the battery now and refreshes the analysis. |
| Import Windows battery report | Runs `powercfg /batteryreport` once and imports the capacity history Windows has kept since setup — the fastest way to get a long history. Run it once after updating; repeat any time (duplicates are ignored). |
| Capacity check | Measures the energy of your **next normal discharge of 15 % or more** and estimates the usable capacity independently of the battery's own figure. Expires after 14 days. |
| Resistance check | 10 minutes of 2-second readings while on battery; estimates pack resistance from natural load changes. Rising resistance over months is a sign of ageing. |
| Cancel | Stops a running capacity or resistance check. |

The page reads the service's analysis (`logs\health.js`), which is recalculated only when new battery data arrives. History is stored in `logs\battery_health.jsonl` (a few hundred bytes a day; compacted automatically). This laptop's battery does not report a cycle count, so cycle-based figures are shown as unavailable rather than guessed.

Graphs: hover = exact values · **click** pins point A, click again pins B (difference and time between) · wheel zooms, drag pans, Shift+drag zooms to a box, double-click resets · scrollbars under/next to the graph · legend chips toggle lines · **Fit Y** · export as PNG, SVG, CSV, TSV, JSON, clipboard or Print/PDF · related graphs zoom together.
**Settings page:** change any option; *Apply* hands it to the service (validated, all-or-nothing). Your browser may ask once to open the `batterytelemetry:` link – allow it. IPs, keys, device ids and paths are deliberately not changeable from the page (edit `config.ini`).

## 4. Where things are (all configurable)
Precedence: **command-line flag > environment variable > `config.ini` > default.** `%VAR%` is expanded.
| What | Flag | Env var | `config.ini` | Default |
|---|---|---|---|---|
| Config file | `--config` | `BT_CONFIG` | – | next to the exe |
| Logs / live data | `--log-dir` | `BT_LOG_DIR` | `[DAEMON] log_directory` | `logs\` next to the exe |
| Service log `daemon.log` (+ `daemon.log.1…` older), alerts `ALERT.txt` | – | – | inside the log folder | open them from taskbar → Tools → *Open daemon.log*, the dashboard's Tools ▾ menu, or the *Open* / *Show in folder* buttons on Data & archives |
| Archives | `--archive-dir` | `BT_ARCHIVE_DIR` | `[ARCHIVAL] archive_directory` | `archives\` |
| Exports, dashboard, reports | `--export-dir` | `BT_EXPORT_DIR` | `[PATHS] export_directory` | `%USERPROFILE%\BatteryTelemetry_Exports` |
| Dashboard detail files of the open page | – | – | (inside the export folder) `view\` | replaced at every dashboard open; leftovers removed after a day |
| Open Hardware Monitor logs (read only) | – | – | `[TELEMETRY] ohm_directory` | `auto` = folder of the running OpenHardwareMonitor.exe |
| Laptop component history | – | – | (inside the log folder) `hw_YYYY_MM.bin` | ≈1.3 MB per month |
| Monthly Open Hardware Monitor archives | – | – | `[ARCHIVAL] archive_directory` + `\ohm\` | `OHM_YYYY-MM.7z` |
`battery_telemetry.exe paths` (menu **8 › 4**, Data › Folders) prints the effective folders; scripts can use `paths --get log|archive|export`. Log-directory changes need a service restart (menu **6 › 2**).

## 5. Everyday commands
In **Command Prompt**: `"C:\Program Files\BatteryTelemetry\battery_telemetry.exe" <cmd>`; in **PowerShell / Terminal** put `&` in front: `& "C:\Program Files\BatteryTelemetry\battery_telemetry.exe" <cmd>` (and write `%USERPROFILE%` as `$env:USERPROFILE`). Commands that stop/start the service or import while it is stopped need a window opened *as administrator*. The dashboard's *Data & archives → Manual steps* shows every command ready to copy for either window.

`battery_telemetry.exe <cmd>`: `status` · `start` / `stop` / `restart` · `plug <1|2> [on|off|status]` · `plug-hold` · `keepon pause <min>|resume` · `config list|get|set|edit` · `doctor` · `report` · `export csv|json [file] [--from YYYY-MM] [--to YYYY-MM]` · `archive --all` · `import` / `import-cloud` · `cloud` · `health [report|json|import [file]|test <name>]` · `telemetry [status|probe|import|archive|cancel]` · `dashboard [--tab <page>] [--out file]` · `view` (used by the dashboard) · `config migrate [--dry-run] [--sections-from file]` · `maintenance on|off` · `update <exe|dir>` / `--rollback` · `explain BT-Xnnn` · `help`.
**Menu map** (type the number, then the sub-menu number): **1** Set up (1 wizard · 2 health check · 3 install service) · **2** Dashboard · **3** Status (offers the health check) · **4** Manual control (1 hold a plug ON/OFF/auto · 2 pause always-on) · **5** Configuration (1 edit config.ini · 2 set one value) · **6** Service (1 start/stop · 2 restart · 3 maintenance · 4 taskbar icon · 5 uninstall) · **7** Update (1 update · 2 roll back) · **8** Data (1 daily report · 2 archive now · 3 verify/repair · 4 folders · 5 battery-health report · 6 import the Windows battery report · 7 laptop telemetry status · 8 import Open Hardware Monitor history · 9 archive closed OHM months · P probe native sources) · **9** Cloud tools (1 get a plug key · 2 import history) · **10** Advanced (1 clean start · 2 merge another log folder). Items marked [admin] need *Run as administrator*; the tray menu and the dashboard's Tools ▾ open the menu elevated for you.

## 6. Troubleshooting
| Symptom | What to do |
|---|---|
| Plug shows *not checked yet* | Normal for the first seconds. After that it shows ON/OFF or OFFLINE. |
| Dashboard Apply / hold buttons seem slow or show "No confirmation" | Since v2.1.1 the service reacts within about 1–3 s. If you still get the message: allow the browser prompt (tick "Always allow"), check the LIVE pill at the top, and confirm the service is running (menu **3**, Status). |
| Plug OFFLINE | Menu **1 › 2** (Health check); check IP (router reservation), Wi-Fi, key; for plug 2 the mechanical switch cuts its power on purpose. `battery_telemetry.exe plug 2 status` tests directly. |
| Plug 2 keeps turning ON after I switched it off | The Always-On rule. Use manual **Hold OFF** (tray) or `keepon pause 60`; the physical switch on the plug cuts its power as before. |
| Dashboard shows *Always-On Socket unreachable* | The plug does not answer (power, Wi-Fi). Nothing to do: it is retried after 15 s, 30 s, then every poll interval and switched ON as soon as it answers (BT-C213). |
| Dashboard shows *Log drive not responding* (BT-S406) | The drive holding the logs stopped answering. Charging and the Always-On Socket keep working; check the drive (Event Viewer → System, SMART status) or move the log folder. |
| Dashboard "Live updates off / service stopped" | Service not running: menu **3** (Status), then **1 › 3** (install) or **6 › 1** (start). |
| "Apply" does nothing | Allow the `batterytelemetry:` link prompt; check that the service runs; a rejected value shows its reason in the page. |
| Can't write to a folder | Use a path you own, set `BT_LOG_DIR` / `BT_EXPORT_DIR`, run menu **8 › 4** (Folders). |
| Any message with `BT-Xnnn` | `battery_telemetry.exe explain BT-Xnnn` (full table in DEVELOPER.md). |
| Laptop page empty / *no component readings* | Start Open Hardware Monitor with *Options → Log Sensors*, or check `ohm_directory` under [TELEMETRY]; *Data & archives* shows which sources are in use. |
| *Loading full detail…* never finishes, then “averages are shown” | Windows asked whether to open “Battery Telemetry” and it was refused or the page is from an older dashboard run: reopen the dashboard from the taskbar icon and allow the link. The averages shown meanwhile are correct; energy totals are always exact. |
| Laptop draw shown with ≈ | On AC it is an estimate (charger plug × adapter efficiency − battery charging). Open *Check the numbers yourself* on Live to see the arithmetic; adjust `charger_efficiency` in Settings → Laptop telemetry if needed. |
| Log files | `<logs>\daemon.log` (rotating) and `<logs>\ALERT.txt`. |

## 7. Security in short
No listening port or pipe; plug traffic stays on your LAN; plug keys are never logged (masked) and never leave `config.ini`; Tuya cloud credentials are never stored by the programs; settings changes from the dashboard are authenticated by a per-run secret, replay-proof, range-checked and whitelisted; the exes are unsigned (verify the checksums); logs and archives are never deleted automatically. The only automatic removals are the program's own temporary files (dashboard detail files after a day, cloud-fetch scratch folders after 14 days) and — only if you set `archive_delete_originals = true` — loose Open Hardware Monitor CSVs that are already imported and safely in a tested 7-Zip archive. The dashboard's `view` links can only make the program write detail files for the open page; they need no token because they change nothing else. Details in DEVELOPER.md §9.

## 8. Verification status — honest
**2.6.0:** see `CHANGELOG.md` and `RELEASE_REPORT_v2.6.0.md`. Verified on GitHub-hosted runners: Windows unit tests and
release build, a dashboard built on Windows (real Windows paths, rendered in Edge), the service update from 2.3.0
under the real Service Control Manager (idle CPU 15.6 ms/min vs 93.8 ms/min for 2.3.0), and on Linux every e2e suite
including laptop telemetry (live Open Hardware Monitor log, imports from zip and CSV, power-flow arithmetic) and the
on-demand dashboard data. The CSV parser was checked on one of your real Open Hardware Monitor files. **Not verified
on your laptop:** NVML / Energy Meter readings on your hardware, the import of all 532 zipped days, the taskbar
menu's theme, the browser prompt for view links, the first monthly archive (due February 2027).

**2.5.0:** see `CHANGELOG.md` and the release report. The battery-health statistics are validated against synthetic
datasets with known answers (unit tests, run on Windows and Linux CI); the health service path, diagnostics and the
redesigned dashboard are tested end to end against the real daemon with a mock battery on Linux CI, and the Windows
CI imports a battery-report fixture with the shipped exe. **Not verified on your laptop:** what your battery driver
reports over weeks (capacity updates, rate), `powercfg /batteryreport` on your machine, and real discharges for the
capacity/resistance checks — the first real results appear as you use the laptop.

**2.4.0:** see `CHANGELOG.md` and the test report delivered with this release. Verified on GitHub-hosted Windows runners:
native unit tests, the shipped-target release build, and the real Windows service under the Service Control Manager
(install, update from 2.3.0, Always-On recovery, crash restart, intentional stop, holds, rollback, automatic rollback).
Verified on Linux CI: every e2e suite against mock plugs. **Not verified on your laptop** (needs the real hardware): real
plugs, real hibernate/resume, the real Wi-Fi adapter repair, the failing drive itself, DPI/rendering of the tray icon.

Verified on Linux with the real daemon against mock Tuya 3.3/3.4/3.5 plugs and mock Tuya cloud, Chromium for the dashboard, and the Windows exes under Wine for install/start/stop/uninstall. See DEVELOPER.md §8 for counts.
**Not verified on a real Windows PC (2.3.0):** the tray timer and "Fetch missing plug history now" console; `tuya_cloud.py` run against your real account for a gap window; how much history and which time resolution the Tuya cloud really returns for an outage; the Wine smoke test could not run in the build container. The gap detection, merge and no-duplicate behaviour are tested end to end against the real daemon with mock plugs.

**Not verified on a real Windows PC (2.2.2):** the plug rescue and the temporary address against your real repeater/router setup (tested only with mock plugs on Linux; the exact netsh behaviour, adapter names and ARP checks on Windows are untested); that the outage was caused by the repeater's DHCP (inferred: daemon.log was missing from the ZIP).

**Not verified on a real Windows PC (2.2.1):** that the gauge collapse is really caused by the 100 % hold (inferred from the logs' pattern, not proven); real sleep/resume timing of the watchdog and the network wait; the tray ZIP item and Explorer reveal; and everything below.

**Not verified on a real Windows PC:** the new tray items (admin menu via UAC, Edit config.ini) and the dashboard action links; the hold → Automatic fix (the exact original cause was inferred, not reproduced - the defences are tested against mocks; if it ever recurs please keep `daemon.log` around the time and look for BT-C209/BT-C210/BT-E905); taskbar icon rendering at your DPI; the battery charge-rate (mAh) reading on your hardware (falls back to "n/a"); service recovery actions, UAC and SDDL rights for "Restart service"; the `batterytelemetry:` link prompt in your browser; real sleep/hibernate events; Wi-Fi repair on a real adapter; the Tuya cloud download against a real account; SmartScreen on the unsigned exes.
