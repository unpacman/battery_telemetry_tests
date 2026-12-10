# Updating Battery Telemetry to v2.4.0

About **5 minutes of your time**, one administrator prompt, no typing of commands.
The monitoring service is stopped for roughly **10–30 seconds**; the plugs simply stay as they are during that time.
Everything is backed up first, and a failed update **puts the old version back by itself**.

---

## What you need

* The release folder **`BatteryTelemetry_v2.4.0`** (from the ZIP `BatteryTelemetry_v2.4.0.zip`).
  Where to get it:
  * it was copied for you to `D:\Files\Test Bench\claude-sessions\my_claude_workshop\battery_telemetry_system\release\`, **or**
  * GitHub → `unpacman/battery_telemetry_tests` → **Releases** → `v2.4.0` → `BatteryTelemetry_v2.4.0.zip`.
* Administrator rights (Windows asks once).
* Nothing else: no Python, no compiler, no command line.

## What is kept, what changes

| Kept exactly as it is | Changed |
|---|---|
| `config.ini` (all your settings, plug keys, IPs) — it is **never replaced**; at most one line `keep_on = true` is **added** to the Always-On Socket's section if it is missing (a copy of the old file stays as `config.ini.bak`). | `battery_telemetry.exe`, `battery_tray.exe` |
| All data: logs, plug history, imported cloud history, archives, exports in `D:\Files\Tools\BatteryTelemetry` — the update does not touch that folder except reading it. | `BatteryTelemetry_Menu.bat`, `tuya_cloud.py`, the documents |
| Manual holds, keep-on pause, learned battery-gauge margin, backfill state (`logs\control\*.json`) | New: `Update.cmd`, `Rollback.cmd`, `Update-BatteryTelemetry.ps1`, `CHANGELOG.md`, `UPDATE.md`, `BUILDINFO.json`, `config.template.ini` (a fresh template for reference; your `config.ini` is the one in use) |
| Taskbar icon settings (`%APPDATA%\BatteryTelemetry\tray.ini`), saved Tuya cloud credentials | Service registration is refreshed (same name, same start-at-boot, same crash recovery) |

**Backup location:** `C:\ProgramData\BatteryTelemetry\backups\<date_time>_v2.3.0\` — the complete old program folder (including `config.ini`), the control files, your tray settings and a log of the update (`update.log`).

---

## Step by step

1. **Unzip.** Right-click `BatteryTelemetry_v2.4.0.zip` → *Extract All…* → choose a normal folder, for example
   `D:\Files\Tools\BatteryTelemetry_v2.4.0`. Do **not** extract it into `C:\Program Files\BatteryTelemetry` itself.

2. **Start the update.** Open the extracted folder and double-click **`Update.cmd`**. Click **Yes** in the Windows prompt.
   *(If Windows SmartScreen says "Windows protected your PC": More info → Run anyway. The files are unsigned; step 3 of the
   updater checks every file's SHA-256 checksum before using it.)*

3. **Read the summary and type `Y`.** Before changing anything the window shows:
   * every package file verified,
   * your installed folder, settings file and data folder,
   * "OK" from the **new** program reading your **existing** `config.ini`,
   * what the config migration will add (normally `would set SMART_PLUG_2.keep_on = true`, or "nothing to change").

   If you answer anything other than Y, nothing is changed.

4. **Wait about a minute.** The window shows steps 4/9 … 9/9: backup → stop → copy → migrate → register and start →
   health check → taskbar icon. It ends with a green line:
   `Updated 2.3.0 -> 2.4.0.  Backup kept at: C:\ProgramData\BatteryTelemetry\backups\…`
   Press a key to close the window.

   If it ends in red with **"UPDATE FAILED … Rolling back automatically"**, the old version has been put back and started
   again — nothing else to do now; keep the `update.log` from the backup folder for diagnosis.

## Checking that everything works (2 minutes)

1. **Taskbar icon** is back. Hover it: battery %, both plugs, and no ⚠ line.
2. **Dashboard** (tray → *Open dashboard*): the new row of five items at the top of *Overview* should all be green:
   *Service running · v2.4.0*, *Network ready*, *Charging / On battery …*, ***Always-On Socket protected***, *Data recording OK*.
   Hover any item for an explanation.
3. **Always-On Socket test** (optional, 1 minute): switch the Always-On Socket OFF with its own button or in the Smart Life app.
   Within its poll interval (60 s with your settings) the dashboard item turns amber *"Restoring the Always-On Socket"*
   and the plug switches back ON; 10 seconds later it is re-checked. `daemon.log` shows `[BT-C204] … switching it back ON`
   and `Plug 2 is back ON (keep-on verified; re-checking in 10 s)`.
   *To switch it off on purpose:* tray → the plug's menu → **Hold OFF** (and back to **Automatic** later), or use the plug's
   physical switch as before.
4. **Status from the menu** (optional): `BatteryTelemetry_Menu.bat` → *Status*.

## Going back to the previous version

Double-click **`Rollback.cmd`** (in the release folder, or in `C:\Program Files\BatteryTelemetry`), click **Yes**, type `Y`.
It restores the program folder **including your previous `config.ini`**, the control files and the tray settings from the
newest backup, re-registers and starts the service, and checks it is running the old version.
To restore an older backup: `Rollback.cmd -Backup "C:\ProgramData\BatteryTelemetry\backups\<folder>"`.

**By hand, if even that is impossible:** `services.msc` → stop *BatteryTelemetry*; copy everything from
`<backup>\program\` over `C:\Program Files\BatteryTelemetry\`; start the service again.

## Optional extras

* **Dry run** (shows steps 1–3, changes nothing): `Update.cmd -DryRun`.
* The update can also be started from the control menu: `BatteryTelemetry_Menu.bat` → *Update* → *1* and drag the
  release folder onto the window.
* Older backups are never deleted automatically; delete old folders in `C:\ProgramData\BatteryTelemetry\backups` whenever
  you like.

## Troubleshooting the update

| Message | Meaning / what to do |
|---|---|
| `checksum mismatch for …` | The download or unzip is damaged. Delete the folder, unzip again (or download again). Nothing was changed. |
| `the new version rejects your config.ini` | The text below says which line. Nothing was changed. Fix that line (Notepad as administrator) and run `Update.cmd` again. |
| `No installed Battery Telemetry found` | The service is not installed. For a first installation use `BatteryTelemetry_Menu.bat` → *Set up*. |
| `the new version did not report healthy within 90 s` → rolled back | Keep `update.log` and `D:\Files\Tools\BatteryTelemetry\logs\daemon.log` and report them. The old version is running. |
| The window closes immediately | Right-click `Update.cmd` → *Run as administrator*. |
| Taskbar icon missing after the update | It starts at the next sign-in, or start `C:\Program Files\BatteryTelemetry\battery_tray.exe`. Monitoring does not depend on it. |
