# Prompt for Gemini (Antigravity) — paste everything below the line into a new agent session

---

You are helping me verify and finish rolling out a native Windows program on **this Windows 10 x64 laptop**. Work step by step, run the commands yourself in an **elevated PowerShell/terminal** where needed, and write everything you observe into `VERIFICATION_REPORT.md` in the program folder. Do not guess: if a step fails, record the exact command and output, then continue with the next independent step.

## Context
- Folder: `C:\Program Files\BatteryTelemetry\` (if I put it elsewhere use that path everywhere). It contains `battery_telemetry.exe` (service + CLI), `battery_tray.exe` (taskbar applet), `config.ini`, `BatteryTelemetry_Menu.bat` (the control menu: 10 entries with sub-menus, see the Menu map in README.md §5), `tuya_cloud.py`, `README.md`, `DEVELOPER.md`, `SHA256SUMS.txt`. **Read README.md and DEVELOPER.md first.** Every problem has a code like `BT-N301`; look it up with `battery_telemetry.exe explain BT-N301` and quote the code in the report.
- Design: the **`BatteryTelemetry` Windows service** (LocalSystem, Automatic, starts before login, auto-restarts after crashes) logs the laptop battery + two Tuya plugs every 30 s, does smart charging on plug 1 (Wipro DSP1100 charger plug, 192.168.1.25: ON ≤15 %, OFF ≥75 %, emergency ≤5 %), and keeps plug 2 (Helea 10A "Always-On Socket", 192.168.1.13) **always ON** (polled every 60 s, switched back ON if found OFF). It waits for the LAN before talking to plugs (slow Wi-Fi card). `battery_tray.exe` is a separate per-user applet. The daemon opens **no listening port**.
- **Plug 2's local key is NOT available yet.** That is expected: plug 2 ships with `enabled = false`, and everything else must still be completed. Work in two parts: **Part A (tasks 1–10, 13–16, 18–19) needs no plug-2 key and must be fully finished first**; **Part B (tasks 11–12, 17b) needs the key** and is done when I have it (or skipped, clearly marked "DEFERRED – key missing", without blocking the report). With plug 2 disabled the service must run normally for plug 1, battery logging, applet and network gate — verify that explicitly. Never enable plug 2 with `--force` and never invent or guess a key.
- Physical setup: plug 2 sits behind a **mechanical switch** I flip by hand when I want it off (cuts power → plug disappears from Wi-Fi; the service must NOT fight that, only log the outage/alert after 10 min and resume cleanly when power returns). The plug also has its own push-button/app toggle; those DO get re-enabled within ~1 min unless I use the applet's Pause.
- An OLD Python service **BatteryGuard** (NSSM) may still control plug 1. It must be stopped/disabled first.

## Hard rules
1. Never edit `local_key`, `device_id` or `ip_address` in `config.ini` unless I explicitly give new ones. Never print a full `local_key` anywhere (mask it) and never put it in the report.
2. Never ask me for, store or print my Tuya cloud Access ID/Secret — I type them myself into the scripts. Never keep `devices.json`/`tinytuya.json`/`snapshot.json`.
3. Never change folder/file permissions (no `icacls /reset`, no `/inheritance`), never add Defender exclusions. Do not disable antivirus/SmartScreen. If Windows blocks the unsigned exes, stop and tell me what the prompt says.
4. Do not delete anything under `logs\` or `archives\`. Only stop+disable the old BatteryGuard (do not delete it).
5. Do not kill processes other than `battery_telemetry.exe` / `battery_tray.exe`. Prefer `battery_telemetry.exe stop`.
6. Before any step that toggles a plug, sleeps/hibernates the PC, disables Wi-Fi or restarts the service, tell me in one line and wait for my "go". Always restore settings afterwards (thresholds 15/75/5, Wi-Fi enabled, always-on pause cleared).
7. If something is ambiguous or risky, stop and ask. Do not open any firewall port — the program needs none.

## Tasks (PASS/FAIL + evidence for each)

**1. Sanity.** `version`, `check-config`, Windows version, `powercfg /a` (Modern Standby S0 vs S3). Compare `battery_telemetry.exe hash <exe>` of both exes with `SHA256SUMS.txt`.

**2. Retire the old service.** `battery_telemetry.exe migrate`; verify `sc query BatteryGuard` STOPPED and DISABLED.

**3. Permissions (read-only check — do NOT run `icacls /reset` or change ACLs).** Under `C:\Program Files\BatteryTelemetry` default inherited permissions apply (Administrators/SYSTEM full, Users read & execute). Confirm with `icacls .` and `icacls config.ini` that you can read both as a normal user and that `battery_telemetry.exe` is readable by SYSTEM. `secure` may be run; it only lets Users write `logs\control`. If anything is locked out, stop and tell me; do not improvise ACL changes.

**4. Health check.** `doctor`: every line OK (7-Zip WARN allowed). Plug 2 "not configured/disabled (no key)" is EXPECTED in Part A and is not a failure; confirm `check-config` reports plug 2 disabled and that nothing tries to contact 192.168.1.13 while it is disabled (`netstat`/log).

**5. Plug control (ask first).** `plug 1 status/off/status/on/status`; record protocol, relay, V/mA/W.

**6. Install the service.** Elevated: `battery_telemetry.exe install`. Then `sc qc BatteryTelemetry` (AUTO_START, LocalSystem, quoted path), `sc qfailure BatteryTelemetry` (**record whether the recovery actions 5 s/15 s/60 s were really set** — this was never verified on real Windows), `sc query BatteryTelemetry`, `battery_telemetry.exe status` (heartbeat age, plugs). `reg query HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Run /v BatteryTelemetryTray`. Check `logs\daemon.log` for `[BT-N303] LAN confirmed`.

**7. Pre-login boot + crash recovery (ask first; I must be present).** (a) Reboot; at the **login screen, before signing in**, wait 2 min from another device or later via the log: `logs\daemon.log` must show the service started, `BT-N301/N302` (if Wi-Fi was slow) then `BT-N303`, plug reads, with **no** burst of plug-error lines. (b) Kill the service process hard (`taskkill /F /PID <pid from status>`) and confirm SCM restarts it within ~60 s, log shows `[BT-I002]` and an alert. (c) Optionally (only if I agree) test a forced power-off/BSOD equivalent by holding the power button, then confirm the same after boot.

**8. Applet.** Confirm `battery_tray.exe` started at sign-in (Task Manager). Screenshot the notification area (expand ^; drag the icon out). Check: number legible at my display scale (tell me the scale), green on AC charging / white-or-dark on battery matching taskbar theme / red ≤ 20 %, tooltip (percentage, time left, both plugs), right-click menu (dashboard, data folder, pause always-on, notification toggles, edit levels, exit). Switch Windows between light and dark taskbar theme and report whether the digit colour follows. Exit via menu: confirm the **service keeps running**. Kill the applet with `taskkill /F /IM battery_tray.exe`: service unaffected. Start it again. Check its resource use after 10 min (`Get-Process battery_tray | Select Name,CPU,WorkingSet64,PrivateMemorySize64,Handles,Threads`; target a few MB, CPU ≈ 0).

**9. Notifications.** Edit `%APPDATA%\BatteryTelemetry\tray.ini`: `notify_power_change = true`, `notify_full = <current%+2>` ; unplug/replug the charger and confirm balloons appear once each (not repeatedly); restore the file afterwards. Stop the service (`battery_telemetry.exe stop`): within ~3 min the tooltip must show `monitoring service not responding`; start it again.

**10. Smart charging (ask first).** Note battery % N. Temporarily `config set SMART_CHARGING_AUTOMATION.turn_off_above <N-1>` so plug 1 should switch OFF within ~1 min (or the mirrored test with turn_on_below if N ≤ 15). Capture the switch + verification log lines, then **restore 75/15** and confirm correct state.

**11. [PART B – needs key] Always-on plug 2 (after task 12).** `plug 2 off` → within ~60 s the log must show `[BT-C205]` and the relay ON again. Then `keepon pause 3`: switch plug 2 off, confirm it stays OFF for the pause, `[BT-I003]` on resume and it turns back ON. Confirm the pause from the applet menu works as a normal user. Confirm that nothing in the log ever shows a command sent to plug 1 because of plug 2 or vice versa. Then the **mechanical-switch test** (I flip it, you watch): switch OFF → plug 2 goes unreachable, records show OFFLINE, NO command storm and no fight; after ~10 min one alert naming plug 2 only; switch ON → plug returns (Relay Status = On makes it start ON), `BT-C205` only if it came back OFF; plug 1 unaffected throughout.

**12. [PART B – needs key] Plug 2 key.** Read README.md §1 ("Getting a plug's key"). `ping 192.168.1.13`, `arp -a 192.168.1.13` must show `50-8a-06-98-25-17`. Walk me through menu **9 › 1** (Cloud tools › Get a plug's local key) for plug 2 (I type credentials). When `plug-enable 2` succeeds: `doctor` (both plugs answer, MAC match), `plug 2 status` (metered, V/mA/W), 3 cycles of plug 2 records. Walk me through the app settings in PLUG2_SETUP.md §B (Relay status = On, offline notification, remove timers/automations). If I do not have the key yet: mark 11, 12 and 17b DEFERRED, write the exact remaining steps for me into the report, and make sure the system is left in a good running state without plug 2.

**13. Wi-Fi / network gate (ask first).** (a) Disable the Wi-Fi adapter for 90 s (`netsh interface set interface "<name>" disable/enable`): the log must show `BT-N301`, **no repeated plug-error lines**, battery lines continue, then `BT-N303` and plug reads resume, keep-on re-checks plug 2. (b) Sleep (`rundll32.exe powrprof.dll,SetSuspendState 0,1,0`) and hibernate (`shutdown /h`): after wake read the log: was there a sleep pre-OFF line for plug 1, a resume line, the gate closing then `BT-N303`, then re-enforcement — report timestamps and whether the wake gate worked while Wi-Fi was still reconnecting. If no "going to sleep" line appears, say that this machine uses Modern Standby.

**14. Plug isolation (ask first).** Unplug plug 1 (or block 192.168.1.25 in the router): confirm an alert about plug 1 only after ~10 min, plug 2 keeps its 60 s cadence and keep-on during the outage, and plug 1 recovers by itself. Repeat the logic with plug 2 unreachable while plug 1 keeps charging control.

**15. Error handling.** `explain` lists all codes. Temporarily (ask first, record the original!) `config set SMART_PLUG_1.ip_address 8.8.8.8` → refused with `BT-P107`, `netstat -ano | findstr 8.8.8.8` empty; restore. Try a config where both plugs share an IP → `BT-K305`; restore.

**16. Network exposure.** `netstat -ano | findstr <service pid>`: the service must have **no LISTENING sockets**, only short-lived connections to 192.168.1.25/.13:6668. Same for `battery_tray.exe` (no sockets at all).

**17. History import (plug 1 now; plug 2 after its key exists).** Read README.md §1 and §3. Run menu **9 › 2** (Cloud tools › Import Smart Life / Tuya history) of `BatteryTelemetry_Menu.bat` interactively (I type credentials; do not ask me to paste them). Report how many days the cloud actually returned per plug, the dry-run numbers, and after the merge `battery_telemetry.exe report C:\Temp\r.csv` plus `export csv`. Check one day's kWh against the app. If the cloud returns nothing, say so honestly.

**18. Update + maintenance.** `maintenance on` (service stopped, plug left ON) → `run` refuses → `maintenance off`. `update` from a copy of the folder, confirm both exes replaced and `*.old` exist, then `update --rollback`; a fake exe must be refused.

**19. Uninstall/reinstall.** `uninstall` removes service + applet autostart, keeps data; `install` again.

**19b. GO-LIVE (last step of Part A).** Only when everything in Part A passed (or failures are explained and I agree): ensure the service is installed and RUNNING, applet running, `doctor` clean, charging thresholds back to 15/75/5, always-on pause cleared, `logs\daemon.log` free of repeating errors for 10 min, plug 1 charging control demonstrably working. Then tell me plainly: "READY – plug 2 pending key" and list the Part B steps I still owe (get the key via menu 9 › 1, then tasks 11/12/17b). When I provide the key later, run Part B and the final `doctor`.

**20. Report.** Finish `VERIFICATION_REPORT.md`: PASS/FAIL/DEFERRED table for 1–19b, key log excerpts (masked), screenshot names, resource numbers, `sc qfailure` output, and a list of anything surprising. Paste the table and every FAIL/surprise back to me in chat plus the last 150 lines of `logs\daemon.log`.

Start with task 1 and tell me when you reach a step that needs my "go".


## Additional checks for v2.1.0 (PASS/FAIL + evidence each)
A. **Dashboard:** menu 2. Hover tooltips exist on buttons/settings/graphs; graphs zoom (wheel), pan (drag), click twice pins A/B with a difference table; legend chips toggle lines. Report any console error (F12).
B. **mAh rate:** the tray tooltip and the Battery tab show charge/discharge mAh/h while on/off the charger. If it says n/a, report the output of `powercfg /batteryreport` capacity data.
C. **Manual switch:** tray right-click → plug 1 → Hold OFF (tell me first; restore Automatic afterwards). Confirm the plug stays OFF at battery <15 % logic is not tested – only that status shows "held". Then Automatic.
D. **Restart service:** tray → Restart service; confirm the UAC prompt appears only if needed and `status` shows a fresh heartbeat.
E. **Settings Apply:** dashboard Settings → change `[SMART_CHARGING_AUTOMATION]` debounce by 1 s, Apply, confirm the browser's `batterytelemetry:` prompt and that `config.ini` changed; set it back.
F. **Paths:** `battery_telemetry.exe paths`; set `BT_EXPORT_DIR` to a test folder for one dashboard export; unset.
G. **Clean start:** only if I ask; menu 10 › 1 (Advanced › Clean start) renames, never deletes.
