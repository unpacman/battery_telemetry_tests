# Changelog

## 2.6.2 — 2026-12-12

**Fixes**
- Open Hardware Monitor import: every day whose CSV decompresses to more than 512 KB failed with "inflate error Buf"
  after part of it was read (325 of 532 days on the first real import). The zip reader now treats "output buffer
  full" as progress, not as an error, and reports a genuinely truncated member as damaged. Press *Import history
  now* once after updating: the missing minutes are added, nothing is duplicated.
- Graphs no longer draw lines across periods without data when showing long periods: the overview now carries an
  explicit break at every real gap (before, averaged points up to three buckets apart were joined — the "ghost"
  traces). Zooming into a history graph now loads full detail for what is on screen.
- Tables: headings of number columns are right-aligned like their values (they appeared shifted against their
  headings on the Battery health page and elsewhere).
- Text encoding: daemon.log now starts with a UTF-8 byte-order mark (an older log, or one with crash garbage, is
  rotated to daemon.log.1 once), so ≤ ≥ ⚠ – show correctly in every editor; a log end damaged by a crash is noted;
  CSV downloads carry a byte-order mark for Excel; the updater reads program output as UTF-8.

**New**
- Open buttons wherever a file or folder is mentioned (Data & archives, Settings, Alerts, Tools menu): daemon.log,
  ALERT.txt, data, exports, archives, program, config.ini, Open Hardware Monitor and update-backup folders. Taskbar
  → Tools → *Open daemon.log*. Links name a place, never a path.
- Settings → **Appearance & fonts**: theme, accent style and separate fonts for text, headings, numbers, monospace,
  charts and the taskbar icon. Each picker shows the original default, suggestions, tech/cyberpunk fonts found on this
  PC, every installed font (with search), and a custom name that is checked for availability; every option is shown
  in its own typeface. Restore one part or all fonts.
- CPU power source explained: Windows offers no CPU-power counter on this laptop; Open Hardware Monitor reads the
  CPU's RAPL energy counter through a kernel driver (WinRing0, which Microsoft Defender lists as vulnerable), so this
  program does not do the same. The value is labelled as the CPU's own report.
- Adapter efficiency documented: 0.88 = DoE Level VI minimum average efficiency for 49–250 W adapters; not adjusted
  for age because no official figure exists.

## 2.6.1 — 2026-12-12

Fixes for what came up on the first day with 2.6.0, and the same kind of problem looked for everywhere else.

- Cloud import from the control menu (Cloud tools › Import): the menu stopped the service, but the plug-history import
  still refused ("the monitoring service is running") because status.json stays fresh for up to 3 minutes after a
  stop. A service that Windows reports as stopped now counts as stopped for `import`, `maint repair` and `maint merge`;
  the menu also passes `--force` once it has confirmed the stop itself.
- Commands for PowerShell: the dashboard's Manual steps now have a *Command Prompt | PowerShell / Terminal* switch
  (PowerShell needs `&` in front of a quoted program path and `$env:USERPROFILE`); the choice is remembered. README and
  `explain` say how to run the commands in either window.
- Updater: program output is read as UTF-8 (no more "Γëñ" / "ΓÇó" for ≤ / •); the health check waits up to 45 s for
  the plugs and reports "not answered yet (normal in the first minute)" instead of a bare `online=False`.

## 2.6.0 — 2026-12-12

**Power flow & laptop telemetry** (new)
- Power flow drawn as wired: Mains → Always-On Socket → Laptop Charger → Laptop ⇄ Battery, with the other devices on
  the socket as a branch. Correct in every state (charger OFF → laptop on battery while mains and socket stay ON;
  socket OFF → nothing downstream has power). Configurable for plugs on separate sockets ([TELEMETRY] topology).
- Laptop draw and component breakdown: CPU cores, integrated graphics, CPU uncore, memory, NVIDIA GPU (reported by the
  chips) and rest of system (derived). On battery the total is the battery's own reading; on AC an estimate from the
  charger plug and adapter efficiency. Every value is labelled.
- Open Hardware Monitor integration: live values from its CSV log (only new bytes are read), automatic folder detection
  (`ohm_directory = auto`), one-off and daily import of its history including `OpenHardwareMonitor.zip` (read directly,
  nothing extracted), resumable and duplicate-free, background priority. Own per-minute store (`hw_YYYY_MM.bin`).
- Native readings first: NVIDIA NVML (GPU) and Windows Energy Meter counters (CPU, where available); Open Hardware
  Monitor only fills what they do not cover. Every live value names its source. `telemetry probe` shows what this
  laptop offers. NVML is polled on battery only while Open Hardware Monitor runs (a sleeping Optimus GPU stays asleep).
- Optional monthly 7-Zip archives of the loose raw CSVs (`archives\ohm\OHM_YYYY-MM.7z`, tested); with
  `archive_delete_originals = true` a CSV is deleted only after its archive tested OK and the day is imported. Days that
  are only inside OpenHardwareMonitor.zip stay there (no second copy).
- Other devices on the Always-On Socket: live, history, energy, cost, charger ON vs OFF.

**Dashboard**
- New Laptop and Data & archives pages (with a Manual steps guide); plugs side by side; clickable plug states with
  confirmation; laptop breakdown panel; collision-free labels on the charge track; fluid multi-column layouts that use
  wide windows; readable long periods (min–max band + average line; dense switch events as ticks); current and voltage
  hidden by default on plug charts (one click to show); live battery icon in the side bar and browser tab; previous
  battery pack history on the Battery health page; battery checks confirm when their result is stored (or say why
  not); a repeated battery-report import says “nothing new”; the theme is shared with the taskbar menu.

- History loads as it is used: the page embeds an overview of everything; full-resolution months for the period on
  screen (plus a margin) are written for that dashboard run only (`exports\view\`, replaced on every open, leftovers
  removed after a day) and loaded on demand; at most a few months are held in memory. The page is ~4× smaller.
  Energy totals stay exact (per-day table computed from every reading).
- “Check the numbers yourself” on Live: each power-flow figure worked out with the current readings; the Guide explains
  power, current, energy, cost, battery Wh, health and the derived figures with examples.
- Data & archives → Manual steps: real Windows commands with this installation's paths and Copy buttons.
- One layout system: balanced tile rows, numbers that scale with their tile, equal-height columns, no overflow.
- Optional tech accent style (Settings → Dashboard → Accent style: off / subtle / full); static, no animation.
- Plug tiles show offline time instead of sample counts (independent of resolution).

**Housekeeping**
- Daily: removes dashboard detail files older than a day and cloud-fetch scratch folders (`logs\backfill_work`) older
  than 14 days; each fetch removes its own scratch folder once its results are handed over.

**Taskbar menu**
- Compact and themed (follows the dashboard's appearance setting): live readings with W, V and A per plug, other
  devices and laptop draw; plug submenus; Tools and Notifications grouped; Always-On state in one word.

**Engineering**
- New codes BT-S408, BT-S409, BT-W721. `config migrate` adds the [TELEMETRY] section. Control menu: battery-health and
  laptop-telemetry options. CI: `e2e_hw` (live OHM, flow model, imports, CLI).

## 2.5.0 — 2026-12-12

**Battery health** (new)
- Capacity history is now recorded: the battery driver's full-charge and design capacity (daily / on change), charge
  and discharge sessions with energy counted from the battery's own power readings, standby drain across sleep, and
  pack-resistance estimates — in one small file, `logs\battery_health.jsonl`, compacted automatically.
- Analysis: health %, degradation rate (robust Theil–Sen with 95 % range) overall and per window, onset of
  degradation, acceleration / slowing (two-segment test), projections to 80 / 70 / 60 % and at 6 / 12 / 24 months
  with ranges and a reliability grade, alternative √time ageing model, usable capacity measured from your own
  discharges, gauge consistency, runtime, anomalies (outliers, gauge recalibrations, sudden drops, battery change,
  high standby drain, rapid decline) and a data-quality score. Every figure is labelled reported / derived /
  estimated / predicted / assessment; nothing predicted is shown as a fact.
- Diagnostics, all passive: quick check, import of the Windows battery report (capacity history since setup),
  capacity check over your next discharge, 10-minute resistance check, cancel. From the dashboard, the taskbar menu
  (*Battery health ▸*) and `battery_telemetry health`.
- New codes BT-S407 (health data not written), BT-W720 (unknown health request).

**Dashboard redesign**
- New visual system and grouped navigation (Now · Battery · Power · Analysis · System; keys 1–9).
- New **Live** page: charge track with the smart-charging window, load-aware time-remaining range, *next automation
  action and when*, power-flow diagram, current session, per-panel freshness, change ticker, alerts. Battery figures
  refresh every 5 s (the 5-second status file now carries rate/voltage/charge); graphs redraw only when new data
  arrived, so zoom and pins are never reset.
- New **Battery health** page (above). All other pages adopt the new design.

**Engineering**
- CI: battery-health e2e suite on Linux, battery-report import + analysis with the shipped exe on Windows, nightly
  regression run, superseded runs cancelled automatically.
- Repository published; device identifiers in the example configuration replaced by placeholders (your installed
  `config.ini` is never replaced by an update).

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

### Dashboard Apply (settings from the dashboard) — fixed
* Your `daemon.log` shows that no dashboard Apply had ever reached the service. Causes addressed: a per-user association of
  the `batterytelemetry:` link type (an old "Open with" choice) sent links to **battery_telemetry.exe**, which did not
  understand them; and the tray refused the `batterytelemetry://apply/?…` form some browsers produce.
  Now: links are parsed in every form browsers use; `battery_telemetry.exe` forwards a link it receives to the tray handler;
  `Update.cmd` (and the menu's Install) remove stale per-user associations (exported to the backup first); every link leaves
  a one-line record in `logs\control\apply_last.txt`. Verified on Windows: a link opened through the Windows shell changes
  `config.ini` and the service confirms it.

### Dashboard, tray, menu
* **System-health strip** at the top of *Overview*: service, network, charging intent (with the effective threshold and
  gauge margin), Always-On state, log drive. Colour + words, every item explained on hover, `aria-live` for screen readers.
* Plug cards show the Always-On state. Chart toolbars: the eight export buttons are grouped in one **Export ▾** menu
  (keyboard and screen-reader friendly). Reduced-motion preference honoured.
* **Charts:** a time scrollbar under every chart (drag to pan, drag an end to zoom, click beside it to page) and a value
  scrollbar after a vertical zoom (**Alt+wheel**). Wheel and touchpad input is normalised (one notch ≈ 15 %, touchpads
  proportional instead of racing), **Ctrl+wheel** is 4× finer, and the header selector offers zoom fine / normal / fast or
  page scrolling. PageUp/PageDown page through time. Double-click resets time and value zoom.
* **Explorer** (stacked): Battery → Laptop Charger (power, then voltage/current) → Always-On Socket; each chart marks only
  its own plug's switches and outages (the battery chart shows the charger's).
* **History pages** say when their data ends and offer **Update history** (the tray rebuilds the page; it reloads itself).
* **Energy:** bars of the different series stand side by side instead of hiding each other; the misleading colour key was removed.
* **Overview:** tiles the battery cannot fill (e.g. charge cycles) are hidden; the old Automation line is replaced by the health strip.
* **Alerts:** repeated alerts are grouped with a count (your 100 entries → 15 distinct), level filter and search. The
  service no longer re-announces old history gaps after every restart.
* **Lighter on the disk:** the page reads the 0.4 KB `live_now.js` every 5 s and the 60 KB `live.js` only when the service
  wrote a new cycle — about 1 GB/day fewer reads while a dashboard tab is open.
* Tray: the tooltip warns when the Always-On Socket is unreachable or being restored; the plug's menu entry shows its state.
* Menu *Update* / *Roll back* now use the release updater (one update path).

### Installation and updates
* **`Update.cmd`** (choose U): verifies every file's SHA-256, pre-flights the new program against your `config.ini`, backs up the
  program folder + control files + tray settings, stops, copies, migrates `config.ini` in place, re-registers and starts the
  service, health-checks it (version + fresh status within 90 s), restarts the tray as the signed-in user, and **rolls back
  automatically** on any failure. `-DryRun` changes nothing. choosing **R** restores the newest (or a chosen) backup.
* `battery_telemetry config migrate [--dry-run]` (idempotent, keeps `config.ini.bak`).

### Fixes
* `battery_telemetry --version` / `--help` **started the daemon** instead of printing (the flag parser dropped them).
* New error codes documented: BT-S405 (log lines dropped), BT-S406 (log drive not responding), BT-C213 (Always-On Socket
  reachable again); BT-C204/C205/C210 texts updated to the new behaviour.

### Build and test infrastructure
* GitHub Actions: native Windows unit tests, clippy, release build for the shipped target `x86_64-pc-windows-gnu`, smoke,
  packaging into an 11-file folder whose `SHA256SUMS.txt` also records commit, toolchain, runner and run id.
* **Real Windows service test**: CI installs the v2.3.0 baseline as a Windows service, updates it with the package
  (Windows PowerShell 5.1), and tests Always-On recovery, SCM crash restart, intentional stop, holds, manual rollback,
  automatic rollback and a tampered package (`tests/windows_upgrade_test.ps1`).
* New e2e suite `tests/e2e_alwayson.py` (6 scenarios incl. a simulated hung log drive); all previous suites kept.

---
# Earlier versions (moved here from the README in 2.4.0)

## 2.3.0 (automatic history catch-up after a network outage)
While the network is down the plugs cannot be read, so the plug logs only hold "offline" placeholders for that time. The plugs themselves keep no history, but the Tuya cloud does. From 2.3.0:
* **The service finds the holes** (no real record for longer than `[BACKFILL] min_gap_seconds`, default 3 min) and lists them in `control\backfill_pending.json`. This needs no internet and no credentials.
* **The taskbar icon fetches them automatically.** 2 minutes after sign-in and then every 10 minutes it runs `battery_telemetry backfill run --quiet`. When there is nothing to fetch, no internet, or no saved credentials, it exits at once and silently; after a failure it waits 30 minutes. Each gap is tried at most 3 times.
* **Manual button:** right-click the taskbar icon → **Fetch missing plug history now**. It opens a console window, asks for your Tuya Access ID/Secret only if no credentials file exists yet (and offers to save it), fetches just the gap window, and stays open until you press Enter.
* **One-time setup for the automatic part:** run the manual button once and answer *y* to saving the credentials. They are stored in `%APPDATA%\BatteryTelemetry\tuya_config.json` (or give another file with `BT_TUYA_CONFIG`). Without it the automatic run does nothing.
* **No duplicates, ever.** The service merges what the fetcher drops into `<logs>\backfill_inbox`: records at the same time or within 10 s of a real record are skipped, "offline" placeholders covered by real data are replaced, and the monthly file is rewritten atomically after a one-time `.pre-import` backup. Importing the same or an overlapping window again changes nothing. Handled files move to `backfill_inbox\done` (invalid ones to `rejected`); nothing is deleted.
* Settings (`[BACKFILL]`, also in the dashboard): `enabled`, `min_gap_seconds`, `max_age_days`, `auto_fetch`. Errors/notes: `BT-B600`, `BT-B601`, `BT-B602`. Command line: `battery_telemetry backfill status` / `backfill run [--force] [--interactive]`.
* Limits: the cloud only keeps limited history and its granularity can be coarser than the live 1-minute samples; the fetched samples are marked as ordinary records. Not yet verified on a real Windows machine with real credentials (see section 8).

## 2.2.4
* **Plug rescue uses the MAC address first.** When the plug rescue scans the local network, hosts whose MAC address equals the one in `config.ini` (`mac =` under each plug) are tried first, then the rest. Every candidate is still confirmed with the plug's device id and key before it is used, so a wrong or spoofed MAC can never make the service command another device. Without a `mac` setting nothing changes.

## 2.2.3 (from the full daemon.log of the 2026-11-20 outage)
* **Gauge snap on hibernate.** In your log, hibernating at 20-30 % on battery resumed at 6-7 % in 5 of 8 cases (11-13, 11-14, 11-15, 11-16, 11-20): below roughly 30 % this battery's percentage cannot be trusted. The service now compares the percentage before sleep/hibernate with the first one after wake; a drop of 4+ points is treated as a gauge snap (BT-C211) and a **remembered safety margin** (up to +15 points) is added to the start-charging level (15 % becomes up to 30 %) and the emergency level (5 % becomes up to 12 %). The margin is kept across charge cycles and restarts (`control/cliff.json`) and fades by 2 points after each clean discharge cycle (gone after 21 days without a snap). If you prefer a fixed rule, set *Turn on below* to about 30 in Settings: the real charge at "15 %" on this pack is already close to empty.
* **Wi-Fi repair no longer loops.** During the outage the adapter was disabled/enabled every 5 minutes for 4+ hours (about 50 times). Now at most 3 adapter restarts per outage, and after 3 rounds the escalation slows to once per 30 minutes.
* **Network snapshot (BT-N308).** While the LAN is not ready the log lists every adapter with its state and IPv4 address and the configured plug addresses (every 5 minutes), so a future outage shows immediately whether the laptop got a different subnet, an APIPA 169.254.x.x address or nothing.
* Not changed: with the plug unreachable the 75 % stop limit cannot be enforced (in the outage the laptop charged to 100 %). That is physical: no software can switch a plug it cannot reach.

## 2.2.2 (network outage: plugs unreachable)
Prompted by the overnight outage of 2026-11-20 (the Wi-Fi repeater lost its link to the main router; both plugs "timed out" from about 03:56 for hours). The router's MAC-address reservation only protects you while the plugs get their address FROM THE ROUTER; if the repeater hands out addresses, the laptop and/or plugs end up on different subnets than the addresses in `config.ini`.
* **Plug rescue (BT-N306).** If a plug stays unreachable for 90 s (or the laptop's network does not match the plug addresses), the service scans the laptop's own connected private subnet and asks every host that accepts the plug port for its status using *that plug's* device id and key. Only the real plug can answer, so no other device is ever commanded. A plug found at a new address is used from then on; `config.ini` is never rewritten, the configured address is re-tested every ~10 minutes to switch back, and the dashboard alert list tells you. Setting: `[NETWORK] plug_rescue` (default on; also in the dashboard Settings).
* **Temporary extra address (BT-N307).** If the laptop is on a different subnet than the plugs and the plugs did not move (they kept their old lease), the service adds a *temporary secondary* IP address on the Wi-Fi/Ethernet adapter inside the plugs' subnet (`netsh ... skipassource=true store=active`: never used for internet traffic, gone after a reboot) and removes it again as soon as the laptop has a real address there or the service restarts. Setting: `[NETWORK] rescue_alias` (default on).
* **Virtual adapters ignored.** VMware/VirtualBox/Hyper-V/Bluetooth adapters no longer count when deciding whether the LAN is ready (your log blamed "VMware Network Adapter VMnet1" for a Wi-Fi problem).
* **Logs ZIP fix.** The ZIP left out `daemon.log` because it contains the word `local_key` in messages. Now text files are included with the key *values* masked (`****`); only binary files that mention a key are left out.
* What this cannot do: if the repeater has no working DHCP at all and the laptop gets no address (169.254.x.x), or a plug is unpowered or out of Wi-Fi range, nothing can reach it; the existing Wi-Fi auto-repair keeps trying. Giving the plugs fixed addresses is only possible on the main router.

## 2.2.1 (automatic trigger, emergency and lower-limit fixes)
Found by reading your `daemon.log` of 2026-11-14/17. **Hold → Automatic itself worked** (BT-I004 appears, the plug is judged again); the plug was not switched ON in time because of these, now fixed:
* **Battery gauge "cliff".** After long holds at 100 % the percentage collapsed (for example 20 % → 6 % across a sleep), so 15 % / 5 % were jumped over and Windows hibernated first. The service now notices an unrealistically fast drop (BT-C211) and adds a safety margin (up to +10 points) to the start-charging and emergency levels until the charger is connected again.
* **False service restarts after sleep (BT-E904).** The watchdog counted the sleeping time as "engine hung", killed the service and with it any plug command in progress. It is now sleep-aware (BT-I006 note in the log).
* **Network not ready after resume.** For ~20 s after wake Windows has no network (os error 10051); the 3 attempts were burnt, a backoff started and a false "plug unreachable" alert was raised. Such failures no longer count: the command waits for the network (up to 60 s) and is retried at once when the LAN is confirmed (BT-C212); backoff is cleared when the LAN opens.
* **Pre-sleep (unchanged).** Before sleep/hibernate the charger plug is switched OFF (never ON), so the laptop is not charged while it is off. Only at or below the emergency level is it left ON.
* **"External state change" spam.** The service now adopts the observed plug state after reporting it once.
* **Create logs ZIP.** Tray right-click → *Create logs ZIP (in the logs folder)*, or `battery_telemetry.exe logs-zip`. One `BatteryTelemetry_logs_<date>_<time>.zip` is written into the logs folder only (never elsewhere; nothing deleted; earlier ZIPs and archives are not re-packed; files mentioning a device key and config.ini are left out). Send that file for diagnosis.
* The status line in `daemon.log` now also shows the battery voltage.

## 2.2.0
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

## 2.1.1 (response time and dashboard polish)
* **Instant control.** The service now checks for dashboard/tray commands every second (before: once per 30–60 s poll cycle). Settings, Hold ON/OFF/Automatic take effect and are confirmed in about 1–3 s; the tray icon notices changed settings/state within a second.
* **Live pulse.** `live_now.js` (tiny) is refreshed every 5 s with battery %, relays, holds and the last Apply result, so *Refresh* shows current values (the full graph data still updates every poll cycle).
* **Calmer dashboard.** Tooltips no longer vanish or blink when the page refreshes; live ticks no longer rebuild history graphs (your zoom/pins stay); *Refresh* shows progress and confirms; overlapping reloads are merged.
* **Self-healing registrations.** If you change `log_directory` after installing, the service rewrites the tray autostart and the `batterytelemetry:` link handler at its next start so they point at the new folder (log code BT-I005).
