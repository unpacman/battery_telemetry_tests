# Battery & Smart-Plug Telemetry — user guide (v2.4.0)

> **Updating from 2.x?** Read `UPDATE.md` and double-click `Update.cmd` — backup, migration and automatic rollback included.

Windows 10 x64, nothing to install except the two programs in this folder. **No Python is needed to run or monitor** (Python is used only, once, by the optional "cloud history" download).

| File | What it is |
|---|---|
| `battery_telemetry.exe` | The **monitoring service** (`BatteryTelemetry`, starts at boot before login) and the command-line tool. No window, **opens no network port**. |
| `battery_tray.exe` | The **taskbar battery icon** (per user). Presentation only; if it exits, monitoring continues. |
| `config.ini` | Every setting, commented. Edits apply live within one cycle; a bad edit is refused and the old values stay. |
| `BatteryTelemetry_Menu.bat` | **The one script** for everything below (double-click). |
| `tuya_cloud.py` | Optional: fetches a plug's key and your Smart Life history (standard-library Python only). |
| `Update.cmd` / `Rollback.cmd` | **Safe update** to this version and the way back (see `UPDATE.md`). `Update-BatteryTelemetry.ps1` does the work. |
| `UPDATE.md` · `CHANGELOG.md` | Step-by-step update guide · what changed in each version. |
| `DEVELOPER.md` | Architecture, data formats, tests, error-code table. |
| `BUILDINFO.json` · `SHA256SUMS.txt` | Which source commit, toolchain and test run produced these files · checksums of every file. |

What it does: logs battery + two Tuya plugs every 30 s · **smart charging** of plug 1 (charger ON at ≤ 15 %, OFF at ≥ 75 %, emergency ≤ 5 %, 60 s debounce) · **Always-On Socket** plug 2 (on by default; polled every 60 s, switched back ON in the same cycle if found OFF and re-checked 10 s later; reconnects with backoff when unreachable) · manual **hold ON / OFF** per plug · live dashboard · quarterly 7-Zip archive of old months.

---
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
Number = battery %. Hover for details (charge/discharge in mAh/h, plugs, "not checked yet" before the first reading). Right-click: **Open dashboard**, **Open settings**, per-plug **Manual switch** (Automatic / Hold ON / Hold OFF), **Restart service**, **Fetch missing plug history now**, **Open control menu (administrator)** (UAC prompt, no hunting for the .bat), **Edit config.ini**, Pause always-on, notification levels, Exit.
**Manual switch:** a held plug is put into that state at once and *no automatic rule touches it* (smart charging, always-on) until you set it back to Automatic. Holds survive restarts and never expire. If the charger is held OFF and the battery gets critical you get an alert but the hold is respected. CLI: `battery_telemetry.exe plug-hold 1 off|on|auto`.

## 3. Dashboard (menu 2, or taskbar → Open dashboard)
A single HTML page written to your export folder; it needs **no server** and works offline. Tabs: **Overview** (live), **Battery**, **Plugs**, **Energy & cost**, **Cloud history**, **Explorer** (with Compare and saved views), **Alerts** (history of everything the service raised), **Settings**. Hover over *anything* for an explanation; `?` opens the guide; digits **1–8** switch tabs, **R** refresh, **T** theme, **W** wheel mode.
Graphs: hover = exact values (tooltip follows with a short grace period so it does not vanish on small moves) · **click** pins point A, click again pins B and the table shows B − A and the time between · wheel zooms (the time axis shows finer ticks, down to seconds), drag pans, Shift+drag zooms to a box, double-click resets · legend chips toggle lines (double-click isolates; remembered) · **Fit Y**; export as **PNG, PNG 2× (titled, white background), SVG (vector), CSV, TSV (copy to Excel), JSON, copy-to-clipboard, or Print/PDF** · every graph has a "How to read this chart" explainer · related graphs zoom together · live graphs have a window picker (5 min … all).
**Settings tab:** change any option, *Apply* hands the change to the service (validated, all-or-nothing). Your browser may ask once to open the `batterytelemetry:` link – allow it. IPs, keys, device ids and paths are deliberately not changeable from the page (edit `config.ini`).
Live updates can be switched off there; the page then shows stored history only.

## 4. Where things are (all configurable)
Precedence: **command-line flag > environment variable > `config.ini` > default.** `%VAR%` is expanded.
| What | Flag | Env var | `config.ini` | Default |
|---|---|---|---|---|
| Config file | `--config` | `BT_CONFIG` | – | next to the exe |
| Logs / live data | `--log-dir` | `BT_LOG_DIR` | `[DAEMON] log_directory` | `logs\` next to the exe |
| Archives | `--archive-dir` | `BT_ARCHIVE_DIR` | `[ARCHIVAL] archive_directory` | `archives\` |
| Exports, dashboard, reports | `--export-dir` | `BT_EXPORT_DIR` | `[PATHS] export_directory` | `%USERPROFILE%\BatteryTelemetry_Exports` |
`battery_telemetry.exe paths` (menu **8 › 4**, Data › Folders) prints the effective folders; scripts can use `paths --get log|archive|export`. Log-directory changes need a service restart (menu **6 › 2**).

## 5. Everyday commands
`battery_telemetry.exe <cmd>`: `status` · `start` / `stop` / `restart` · `plug <1|2> [on|off|status]` · `plug-hold` · `keepon pause <min>|resume` · `config list|get|set|edit` · `doctor` · `report` · `export csv|json` · `archive --all` · `import` / `import-cloud` · `cloud` · `dashboard [--tab settings] [--out file]` · `maintenance on|off` · `update <exe|dir>` / `--rollback` · `explain BT-Xnnn` · `help`.
**Menu map** (type the number, then the sub-menu number): **1** Set up (1 wizard · 2 health check · 3 install service) · **2** Dashboard · **3** Status (offers the health check) · **4** Manual control (1 hold a plug ON/OFF/auto · 2 pause always-on) · **5** Configuration (1 edit config.ini · 2 set one value) · **6** Service (1 start/stop · 2 restart · 3 maintenance · 4 taskbar icon · 5 uninstall) · **7** Update (1 update · 2 roll back) · **8** Data (1 daily report · 2 archive now · 3 verify/repair · 4 folders) · **9** Cloud tools (1 get a plug key · 2 import history) · **10** Advanced (1 clean start · 2 merge another log folder). Items marked [admin] need *Run as administrator*; the tray menu and the dashboard's Tools ▾ open the menu elevated for you.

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
| Log files | `<logs>\daemon.log` (rotating) and `<logs>\ALERT.txt`. |

## 6a-00000. What is new in 2.4.0 (reliability: nothing can stall charging or the Always-On Socket)
* **A slow or failing log drive can no longer freeze the service.** File writes, log lines and the history gap scan run on
  their own threads; plug control never waits for the disk (cause of the 2026-12-06 stall, inferred). New codes BT-S405/S406.
* **Always-On Socket: one supervisor, on by default.** Found OFF → back ON in the same cycle and re-checked 10 s later;
  unreachable → retried with backoff and switched ON the moment it answers; failing switches back off instead of hammering
  the plug. Holds, pauses and `keep_on = false` are respected. Its state is shown in the dashboard and the tray.
* **Smart charging reacts at once** when the battery crosses a threshold between charger polls (no more false
  "watchdog forced the charger ON" alarm like on 2026-12-08).
* **Dashboard:** a health row at the top of *Overview* tells you at a glance whether anything is wrong; chart exports are
  grouped under one *Export* button.
* **Update.cmd / Rollback.cmd** with backup, config migration, health check and automatic rollback (see `UPDATE.md`).
* Fixed: `battery_telemetry --version` started the service instead of printing the version.

## 6a-0000. What is new in 2.3.0 (automatic history catch-up after a network outage)
While the network is down the plugs cannot be read, so the plug logs only hold "offline" placeholders for that time. The plugs themselves keep no history, but the Tuya cloud does. From 2.3.0:
* **The service finds the holes** (no real record for longer than `[BACKFILL] min_gap_seconds`, default 3 min) and lists them in `control\backfill_pending.json`. This needs no internet and no credentials.
* **The taskbar icon fetches them automatically.** 2 minutes after sign-in and then every 10 minutes it runs `battery_telemetry backfill run --quiet`. When there is nothing to fetch, no internet, or no saved credentials, it exits at once and silently; after a failure it waits 30 minutes. Each gap is tried at most 3 times.
* **Manual button:** right-click the taskbar icon → **Fetch missing plug history now**. It opens a console window, asks for your Tuya Access ID/Secret only if no credentials file exists yet (and offers to save it), fetches just the gap window, and stays open until you press Enter.
* **One-time setup for the automatic part:** run the manual button once and answer *y* to saving the credentials. They are stored in `%APPDATA%\BatteryTelemetry\tuya_config.json` (or give another file with `BT_TUYA_CONFIG`). Without it the automatic run does nothing.
* **No duplicates, ever.** The service merges what the fetcher drops into `<logs>\backfill_inbox`: records at the same time or within 10 s of a real record are skipped, "offline" placeholders covered by real data are replaced, and the monthly file is rewritten atomically after a one-time `.pre-import` backup. Importing the same or an overlapping window again changes nothing. Handled files move to `backfill_inbox\done` (invalid ones to `rejected`); nothing is deleted.
* Settings (`[BACKFILL]`, also in the dashboard): `enabled`, `min_gap_seconds`, `max_age_days`, `auto_fetch`. Errors/notes: `BT-B600`, `BT-B601`, `BT-B602`. Command line: `battery_telemetry backfill status` / `backfill run [--force] [--interactive]`.
* Limits: the cloud only keeps limited history and its granularity can be coarser than the live 1-minute samples; the fetched samples are marked as ordinary records. Not yet verified on a real Windows machine with real credentials (see section 8).

## 6a-000. What is new in 2.2.4
* **Plug rescue uses the MAC address first.** When the plug rescue scans the local network, hosts whose MAC address equals the one in `config.ini` (`mac =` under each plug) are tried first, then the rest. Every candidate is still confirmed with the plug's device id and key before it is used, so a wrong or spoofed MAC can never make the service command another device. Without a `mac` setting nothing changes.

## 6a-00. What is new in 2.2.3 (from the full daemon.log of the 2026-11-20 outage)
* **Gauge snap on hibernate.** In your log, hibernating at 20-30 % on battery resumed at 6-7 % in 5 of 8 cases (11-13, 11-14, 11-15, 11-16, 11-20): below roughly 30 % this battery's percentage cannot be trusted. The service now compares the percentage before sleep/hibernate with the first one after wake; a drop of 4+ points is treated as a gauge snap (BT-C211) and a **remembered safety margin** (up to +15 points) is added to the start-charging level (15 % becomes up to 30 %) and the emergency level (5 % becomes up to 12 %). The margin is kept across charge cycles and restarts (`control/cliff.json`) and fades by 2 points after each clean discharge cycle (gone after 21 days without a snap). If you prefer a fixed rule, set *Turn on below* to about 30 in Settings: the real charge at "15 %" on this pack is already close to empty.
* **Wi-Fi repair no longer loops.** During the outage the adapter was disabled/enabled every 5 minutes for 4+ hours (about 50 times). Now at most 3 adapter restarts per outage, and after 3 rounds the escalation slows to once per 30 minutes.
* **Network snapshot (BT-N308).** While the LAN is not ready the log lists every adapter with its state and IPv4 address and the configured plug addresses (every 5 minutes), so a future outage shows immediately whether the laptop got a different subnet, an APIPA 169.254.x.x address or nothing.
* Not changed: with the plug unreachable the 75 % stop limit cannot be enforced (in the outage the laptop charged to 100 %). That is physical: no software can switch a plug it cannot reach.

## 6a-0. What is new in 2.2.2 (network outage: plugs unreachable)
Prompted by the overnight outage of 2026-11-20 (the Wi-Fi repeater lost its link to the main router; both plugs "timed out" from about 03:56 for hours). The router's MAC-address reservation only protects you while the plugs get their address FROM THE ROUTER; if the repeater hands out addresses, the laptop and/or plugs end up on different subnets than the addresses in `config.ini`.
* **Plug rescue (BT-N306).** If a plug stays unreachable for 90 s (or the laptop's network does not match the plug addresses), the service scans the laptop's own connected private subnet and asks every host that accepts the plug port for its status using *that plug's* device id and key. Only the real plug can answer, so no other device is ever commanded. A plug found at a new address is used from then on; `config.ini` is never rewritten, the configured address is re-tested every ~10 minutes to switch back, and the dashboard alert list tells you. Setting: `[NETWORK] plug_rescue` (default on; also in the dashboard Settings).
* **Temporary extra address (BT-N307).** If the laptop is on a different subnet than the plugs and the plugs did not move (they kept their old lease), the service adds a *temporary secondary* IP address on the Wi-Fi/Ethernet adapter inside the plugs' subnet (`netsh ... skipassource=true store=active`: never used for internet traffic, gone after a reboot) and removes it again as soon as the laptop has a real address there or the service restarts. Setting: `[NETWORK] rescue_alias` (default on).
* **Virtual adapters ignored.** VMware/VirtualBox/Hyper-V/Bluetooth adapters no longer count when deciding whether the LAN is ready (your log blamed "VMware Network Adapter VMnet1" for a Wi-Fi problem).
* **Logs ZIP fix.** The ZIP left out `daemon.log` because it contains the word `local_key` in messages. Now text files are included with the key *values* masked (`****`); only binary files that mention a key are left out.
* What this cannot do: if the repeater has no working DHCP at all and the laptop gets no address (169.254.x.x), or a plug is unpowered or out of Wi-Fi range, nothing can reach it; the existing Wi-Fi auto-repair keeps trying. Giving the plugs fixed addresses is only possible on the main router.

## 6a-1. What is new in 2.2.1 (automatic trigger, emergency and lower-limit fixes)
Found by reading your `daemon.log` of 2026-11-14/17. **Hold → Automatic itself worked** (BT-I004 appears, the plug is judged again); the plug was not switched ON in time because of these, now fixed:
* **Battery gauge "cliff".** After long holds at 100 % the percentage collapsed (for example 20 % → 6 % across a sleep), so 15 % / 5 % were jumped over and Windows hibernated first. The service now notices an unrealistically fast drop (BT-C211) and adds a safety margin (up to +10 points) to the start-charging and emergency levels until the charger is connected again.
* **False service restarts after sleep (BT-E904).** The watchdog counted the sleeping time as "engine hung", killed the service and with it any plug command in progress. It is now sleep-aware (BT-I006 note in the log).
* **Network not ready after resume.** For ~20 s after wake Windows has no network (os error 10051); the 3 attempts were burnt, a backoff started and a false "plug unreachable" alert was raised. Such failures no longer count: the command waits for the network (up to 60 s) and is retried at once when the LAN is confirmed (BT-C212); backoff is cleared when the LAN opens.
* **Pre-sleep (unchanged).** Before sleep/hibernate the charger plug is switched OFF (never ON), so the laptop is not charged while it is off. Only at or below the emergency level is it left ON.
* **"External state change" spam.** The service now adopts the observed plug state after reporting it once.
* **Create logs ZIP.** Tray right-click → *Create logs ZIP (in the logs folder)*, or `battery_telemetry.exe logs-zip`. One `BatteryTelemetry_logs_<date>_<time>.zip` is written into the logs folder only (never elsewhere; nothing deleted; earlier ZIPs and archives are not re-packed; files mentioning a device key and config.ini are left out). Send that file for diagnosis.
* The status line in `daemon.log` now also shows the battery voltage.

## 6a. What is new in 2.2.0
* **Same behaviour whichever way you change a setting.** Editing `config.ini` by hand, the menu (`config set`, wizard) and the dashboard's Apply are now all noticed by the service within about 1–2 s and logged the same way ("Config updated/reloaded"); a bad edit is rejected with BT-K301 and the previous settings stay active. (Dashboard Apply still excludes IPs, keys, device ids and paths on purpose: edit `config.ini` for those, via **Tools ▾ → Edit config.ini**.)
* **A shorter menu.** The 27 numbered options became 10 entries with short sub-menus (see the Menu map in §5). The command-line commands (`battery_telemetry.exe ...`) are unchanged, so scripts keep working; only the *menu numbers* changed.
* **Tools without hunting.** Tray right-click and the dashboard's **Tools ▾** open the control menu as administrator (Windows asks for permission), `config.ini` in Notepad, or the logs folder. **Poll now** (dashboard) reads battery and plugs immediately. These links carry only a fixed action name plus the per-run token; no paths or commands.
* **Alerts tab** with the last 100 alerts. **More export forms** for every graph (see §3).
* **Charger safety hardening (hold → Automatic bug).** After a manual hold is released the smart-charging state is reset, and an independent low-battery watchdog (BT-C209) switches the charger ON if the battery is at or below the lower limit on battery power while the charger plug is OFF, even if the normal state machine is stuck. A switch command that hangs for more than 75 s is forgotten (BT-E905) so the plug is never blocked, and BT-C210 explains in the log why a low battery was not acted on.
* **Compare mode and saved views (Explorer).** *Compare* puts two periods side by side (key figures with differences, plus the battery curves of both laid over each other by elapsed time). *Save view* bookmarks the Explorer mode and period (kept in your browser).
* **A page that stays fast.** Data older than 14 days is shown in 5-minute (or coarser) steps when the history is large; every switch and offline period is kept, the files on disk are complete, and a note in the page says so. A simulated year of 30-second data went from a 65 MB page to 9 MB (opens in about half a second).
* **Data safety tools.** `battery_telemetry verify` checks every data file (torn tails, duplicates, out-of-order or impossible timestamps); `verify --repair` fixes them (service stopped, original kept as `.pre-repair`). `merge-logs <folder>` folds another log folder (e.g. the BT-S403 fallback) into the data folder without overwriting or deleting anything. Menu **8 › 3** (Verify / repair) and **10 › 2** (Merge another log folder).
* **Low disk space alert** (`low_disk_space_mb`, default 500, BT-S404) and **rotating config backups** (`config.ini.bak` newest ... `config.ini.bak.9` oldest).
* **A broken config.ini is shown in the dashboard** (red banner with the reason; previous settings stay active; cleared when you fix the file). Settings has a read-only "Fixed in config.ini" card (plug addresses/keys, folders, archiving) with Edit/Menu buttons.
* **Idle cost** (Linux, plugs disabled, release build): about 0.13 % of one core, 3.3 MB RAM.
* **Unusable log folder no longer stops monitoring.** If the configured folder cannot be created/written at start (e.g. a drive not mounted yet) the service uses `%ProgramData%\BatteryTelemetry\logs_fallback` and logs BT-S403; nothing is lost and nothing is overwritten.

## 6b. What is new in 2.1.1 (response time and dashboard polish)
* **Instant control.** The service now checks for dashboard/tray commands every second (before: once per 30–60 s poll cycle). Settings, Hold ON/OFF/Automatic take effect and are confirmed in about 1–3 s; the tray icon notices changed settings/state within a second.
* **Live pulse.** `live_now.js` (tiny) is refreshed every 5 s with battery %, relays, holds and the last Apply result, so *Refresh* shows current values (the full graph data still updates every poll cycle).
* **Calmer dashboard.** Tooltips no longer vanish or blink when the page refreshes; live ticks no longer rebuild history graphs (your zoom/pins stay); *Refresh* shows progress and confirms; overlapping reloads are merged.
* **Self-healing registrations.** If you change `log_directory` after installing, the service rewrites the tray autostart and the `batterytelemetry:` link handler at its next start so they point at the new folder (log code BT-I005).

## 7. Security in short
No listening port or pipe; plug traffic stays on your LAN; plug keys are never logged (masked) and never leave `config.ini`; Tuya cloud credentials are never stored by the programs; settings changes from the dashboard are authenticated by a per-run secret, replay-proof, range-checked and whitelisted; the exes are unsigned (verify the checksums); logs and archives are never deleted automatically. Details in DEVELOPER.md §9.

## 8. Verification status — honest
**2.4.0:** see `CHANGELOG.md` and the test report delivered with this release. Verified on GitHub-hosted Windows runners:
native unit tests, the shipped-target release build, and the real Windows service under the Service Control Manager
(install, update from 2.3.0, Always-On recovery, crash restart, intentional stop, holds, rollback, automatic rollback).
Verified on Linux CI: every e2e suite against mock plugs. **Not verified on your laptop** (needs the real hardware): real
plugs, real hibernate/resume, the real Wi-Fi adapter repair, the failing drive itself, DPI/rendering of the tray icon.

Verified on Linux with the real daemon against mock Tuya 3.3/3.4/3.5 plugs and mock Tuya cloud, Chromium for the dashboard, and the Windows exes under Wine for install/start/stop/uninstall. See DEVELOPER.md §8 for counts.
**Not verified on a real Windows PC (2.3.0):** the tray timer and "Fetch missing plug history now" console; `tuya_cloud.py` run against your real account for a gap window; how much history and which time resolution the Tuya cloud really returns for an outage; the Wine smoke test could not run in the build container. The gap detection, merge and no-duplicate behaviour are tested end to end against the real daemon with mock plugs.

**Not verified on a real Windows PC (2.2.2):** the plug rescue and the temporary address against your real repeater/router setup (tested only with mock plugs on Linux; the exact netsh behaviour, adapter names and ARP checks on Windows are untested); that the outage was caused by the repeater's DHCP (inferred: daemon.log was missing from the ZIP).\n\n**Not verified on a real Windows PC (2.2.1):** that the gauge collapse is really caused by the 100 % hold (inferred from the logs' pattern, not proven); real sleep/resume timing of the watchdog and the network wait; the tray ZIP item and Explorer reveal; and everything below.

**Not verified on a real Windows PC:** the new tray items (admin menu via UAC, Edit config.ini) and the dashboard action links; the hold → Automatic fix (the exact original cause was inferred, not reproduced - the defences are tested against mocks; if it ever recurs please keep `daemon.log` around the time and look for BT-C209/BT-C210/BT-E905); taskbar icon rendering at your DPI; the battery charge-rate (mAh) reading on your hardware (falls back to "n/a"); service recovery actions, UAC and SDDL rights for "Restart service"; the `batterytelemetry:` link prompt in your browser; real sleep/hibernate events; Wi-Fi repair on a real adapter; the Tuya cloud download against a real account; SmartScreen on the unsigned exes.
