//! Stable error-code catalogue.
//!
//! Every warning/error the daemon logs for an operational problem carries a code
//! like `[BT-P103]` so a log line can be looked up without guessing:
//!
//!     battery_telemetry.exe explain BT-P103      (one code)
//!     battery_telemetry.exe explain              (all codes)
//!
//! The table in DEVELOPER.md section 10 is GENERATED from this table (`explain --markdown`), so
//! the docs can never drift from the code.  To add a code: add a row here, use the
//! code in the log message, rebuild; the docs/test below keep it honest.
//!
//! Letter after "BT-": P plug/network · C charging · K config · S storage ·
//! A archive · U tray/UI · W Windows/power · E engine/internal · M maintenance/ops · I instance.

pub struct Code {
    pub code: &'static str,
    pub title: &'static str,
    pub cause: &'static str,
    pub fix: &'static str,
    /// What keeps working while this condition persists (the failsafe behaviour).
    pub meanwhile: &'static str,
}

pub const TABLE: &[Code] = &[
    Code { code: "BT-P101", title: "Plug network error", cause: "TCP connect/read/write to the plug failed (refused, unreachable, reset). Plug unplugged, Wi-Fi down, wrong IP (DHCP changed), or router isolating clients.",
        fix: "ping the plug IP; check the router's DHCP reservation; power-cycle the plug; run `battery_telemetry.exe doctor`.", meanwhile: "Battery logging continues; plug records are written as OFFLINE; charger decisions pause (last relay state kept); popup after 10 min if this is the charger plug." },
    Code { code: "BT-P102", title: "Plug timeout", cause: "The plug accepted the connection but did not answer within timeout_seconds / the poll budget (weak Wi-Fi, plug busy).",
        fix: "raise [SMART_PLUG_n] timeout_seconds (e.g. 3), improve Wi-Fi, or retry; a single timeout is harmless.", meanwhile: "Same as BT-P101; one slow plug never delays the 30 s cycle or the other plug (hard per-cycle budget)." },
    Code { code: "BT-P103", title: "Plug authentication/decrypt failed", cause: "Wrong local_key or wrong protocol_version, or the key was rotated (plug re-added in the Smart Life app).",
        fix: "re-fetch the local key (Tuya IoT console / `python -m tinytuya wizard`), update with `config set SMART_PLUG_1.local_key ...`; set protocol_version = auto.", meanwhile: "Same as BT-P101." },
    Code { code: "BT-P104", title: "Plug protocol error", cause: "Malformed/unexpected frame (bad length, checksum, wrong command). Usually a version mismatch, a non-Tuya device at that IP, or line noise.",
        fix: "set protocol_version = auto; verify the IP really is the plug (`battery_telemetry.exe plug 1 status`).", meanwhile: "Same as BT-P101." },
    Code { code: "BT-P105", title: "Plug reported an error", cause: "The device answered with an error payload (e.g. 'data unvalid', unsupported DP).",
        fix: "check dp_switch/dp_* ids in config.ini for this plug model; the daemon retries 'device22' mode automatically.", meanwhile: "Same as BT-P101." },
    Code { code: "BT-P106", title: "Protocol auto-detect failed", cause: "None of 3.5/3.4/3.3 produced a valid status (wrong key, plug offline, or the plug uses a different protocol).",
        fix: "fix connectivity/key first, then retry; pin protocol_version once known.", meanwhile: "Same as BT-P101; detection is retried every cycle." },
    Code { code: "BT-P107", title: "Plug IP rejected", cause: "ip_address is not a literal LAN address (loopback / 10.x / 172.16-31.x / 192.168.x / 169.254.x / fe80:: / fc00::). Public addresses and host names are refused so a bad edit can never send traffic to the internet.",
        fix: "use the plug's LAN IP; only if you truly need otherwise set allow_non_lan_ip = true in that [SMART_PLUG_n] section.", meanwhile: "That plug is skipped; everything else runs." },
    Code { code: "BT-C201", title: "Charger switch failed after all retries", cause: "set ON/OFF did not verify after retry_attempts (plug unreachable or not obeying).",
        fix: "check the plug manually (button/app); see the preceding BT-P1xx lines for why.", meanwhile: "Telemetry continues; the decision is retried on a later cycle (debounce applies, emergency bypasses it). Popup shown; emergency popup is forced." },
    Code { code: "BT-C202", title: "Plug state differs after command", cause: "The command was acknowledged but a read-back shows the other state (someone toggled it, a schedule/automation in the Smart Life app, or a stuck relay).",
        fix: "disable app-side schedules/automations for the charger plug; check the plug's physical switch.", meanwhile: "The daemon re-enforces on the next evaluation." },
    Code { code: "BT-C203", title: "Relay changed outside the daemon", cause: "The relay flipped without a command from this daemon (manual press, app, schedule).",
        fix: "informational; if unwanted remove the other controller. Make sure the old BatteryGuard service is disabled (`migrate`).", meanwhile: "State is logged and enforcement continues." },
    Code { code: "BT-K301", title: "config.ini edit rejected", cause: "A live edit failed validation (e.g. turn_on_below >= turn_off_above) or could not be read consistently.",
        fix: "the message says which key; fix it and save again. `config.ini.bak` holds the previous version.", meanwhile: "Previous settings stay active — nothing is interrupted." },
    Code { code: "BT-K310", title: "Dashboard settings request refused", cause: "A change sent from the dashboard Settings tab was not applied: unknown key, value out of range, an invalid combination (e.g. ON threshold above OFF threshold), an oversized or garbled request file.",
        fix: "the message names the key; correct the value in the Settings tab and press Apply again (or edit config.ini directly).", meanwhile: "Nothing was changed (all-or-nothing); the previous settings stay active." },
    Code { code: "BT-K311", title: "Dashboard settings request not trusted", cause: "The request carried a wrong, old or repeated security token (the token changes every time the service starts), or was older than 10 minutes.",
        fix: "reload the dashboard page (it picks up the current token) and press Apply again. If you did not press Apply, something else tried to change your settings - nothing was changed.", meanwhile: "Nothing was changed." },
    Code { code: "BT-K302", title: "config.ini unreadable at startup", cause: "File missing, unreadable, over 1 MiB or invalid at launch.",
        fix: "run `battery_telemetry.exe check-config`; restore `config.ini.bak`.", meanwhile: "The daemon does not start (exit code 2) and shows a popup when started from the task." },
    Code { code: "BT-K303", title: "Plug enabled but not configured", cause: "enabled = true while device_id/local_key are placeholders (<...>) or the key is not 16 characters.",
        fix: "enter real credentials (`battery_telemetry.exe setup`) or set enabled = false.", meanwhile: "That plug is skipped; everything else runs." },
    Code { code: "BT-K304", title: "keep_on conflicts with smart charging", cause: "[SMART_PLUG_n] keep_on = true on the plug that smart charging uses as its target: the charger logic must switch it OFF at the upper threshold, keep-on would switch it straight back ON.",
        fix: "set keep_on = false on the charger plug, or set target_plug to the other plug.", meanwhile: "The edit is rejected; the previous valid settings stay active." },
    Code { code: "BT-C204", title: "Keep-on switched a plug back ON", cause: "A keep_on plug was found with its relay OFF (physical button, app timer/automation, power-on state, or a deliberate shut-off).",
        fix: "Nothing to do. For a deliberate shut-off: `battery_telemetry keepon pause 60`. Also set the plug's app 'Relay Status' to On.", meanwhile: "Switched back ON in the same cycle it is found OFF, then re-checked 10 s later; battery logging and charging are unaffected." },
    Code { code: "BT-C205", title: "Keep-on could not switch the plug ON", cause: "The plug is reachable only intermittently or ignores the command (offline, wrong key, relay fault).",
        fix: "`battery_telemetry plug 2 status`, check Wi-Fi/power; `explain BT-P101`/`BT-P103`.", meanwhile: "Retried automatically: the first 3 attempts at the next polls, then with growing pauses (30 s, 1, 2, 4 min, at most every 5 min); alert after 3 failures in a row. Never a tight retry loop." },
    Code { code: "BT-C206", title: "Plug keeps being switched OFF", cause: "Keep-on had to re-enable the plug 4+ times within 30 minutes: another controller is switching it OFF (plug button, Smart Life schedule/countdown/automation/Energy Save).",
        fix: "Remove the competing timer/automation in the app, or pause keep-on while you work: `battery_telemetry keepon pause 60`.", meanwhile: "Enforcement continues (the alert is informational)." },
    Code { code: "BT-I003", title: "Keep-on paused / resumed", cause: "A pause was requested with `keepon pause` (control.json) or has expired.",
        fix: "`battery_telemetry keepon status` shows the state; `keepon resume` ends the pause early.", meanwhile: "While paused, the plug is polled and logged normally but not re-enabled. A pause never lasts more than 24 h." },
    Code { code: "BT-I004", title: "Manual plug hold set / released", cause: "A plug was put under manual control (tray menu, dashboard, `plug-hold`) or returned to automatic.",
        fix: "`battery_telemetry plug-hold status` shows the holds; `plug-hold <1|2> auto` releases one.", meanwhile: "While held, smart charging and keep-on never touch that plug; the plug is still polled and logged. A hold has no expiry and survives restarts. If the battery becomes critical while the charger plug is held OFF you get an alert (nothing is overridden)." },
    Code { code: "BT-C209", title: "Low-battery watchdog forced the charger ON", cause: "The laptop was running on battery at or below the 'turn on' level, the charger plug was OFF and no manual hold was set, yet the normal smart-charging rules had not switched it ON (stale debounce/backoff, interrupted command, ...).",
        fix: "Nothing needed: the watchdog switched the plug ON. If it keeps happening, keep logs\\daemon.log (look for BT-C210 and BT-E905 just before it) and report it.", meanwhile: "The watchdog retries at most every 20 s and never overrides a manual hold." },
    Code { code: "BT-C210", title: "Battery crossed a threshold between charger polls", cause: "The battery reached the 'turn on' (or 'turn off') level while the charger plug was not due for polling, or a switch command to it is still running.",
        fix: "Nothing to do: since v2.4 the charger is polled immediately (≈1 s) and the decision is made on that fresh reading. If 'is waiting' repeats for minutes, check the Wi-Fi/LAN gate (BT-N3xx) and the plug.", meanwhile: "The low-battery watchdog (BT-C209) still acts if the normal path has not switched the plug ON within 15 s." },
    Code { code: "BT-E905", title: "A plug switch command never reported back", cause: "A switch worker thread was still running 75 s after it started (for example a hung network socket across sleep/resume).",
        fix: "Nothing to do: the service forgot the stuck command so the plug can be switched again.", meanwhile: "Without this the plug could stay blocked until the stuck thread finally ended." },
    Code { code: "BT-C211", title: "Battery gauge dropped unrealistically fast", cause: "On battery power the percentage fell far faster than any normal discharge (for example 20 % to 6 % across a sleep). Batteries held at 100 % for long periods often over-report their charge, then the reading collapses.",
        fix: "Nothing to do: a safety margin is added to the start-charging and emergency levels until the charger is connected again. If it happens often, avoid holding the battery at 100 % (use the 75 % limit) and consider a battery re-calibration.", meanwhile: "Charging starts earlier than configured so Windows' own critical-battery action does not get there first." },
    Code { code: "BT-C212", title: "Charger switch postponed: network not ready", cause: "A command to the charger plug failed only because Windows had no usable network yet (typically the first seconds after resume from sleep: os error 10051).",
        fix: "Nothing to do: it is retried automatically as soon as the LAN is confirmed. It does not count as a plug failure and raises no alert.", meanwhile: "The command is retried without backoff." },
    Code { code: "BT-I006", title: "Watchdog baseline reset after sleep", cause: "The service watchdog saw the wall clock jump (sleep/hibernate or a clock change) and restarted its timer instead of treating the frozen time as a hung engine.",
        fix: "Nothing to do.", meanwhile: "Without this, the service would have restarted itself (BT-E904) right after every long sleep." },
    Code { code: "BT-N306", title: "Plug rescue: looking for / found a plug on another address", cause: "A plug stayed unreachable for 90+ seconds (for example the Wi-Fi repeater lost its uplink and started giving out different addresses, or the router handed the plug a new IP). The service scanned the laptop's own subnet and identified the plug by its device id and local key.",
        fix: "Nothing needed: the plug is used at its new address (config.ini is not changed) until the configured address answers again. To stop it for good, give the plug a fixed/reserved address in the router. 'was not found' means the plug is off, out of Wi-Fi range, or on another network.", meanwhile: "Disable with [NETWORK] plug_rescue = false." },
    Code { code: "BT-N307", title: "Temporary secondary IP address", cause: "The laptop's network address is in a different subnet than the configured plug addresses (typically the repeater is acting as DHCP server), so the plugs cannot be reached. The service added a temporary secondary address on the adapter inside the plugs' subnet.",
        fix: "Nothing needed: it is never used for internet traffic and is removed automatically when the laptop is back on the plugs' subnet or the service restarts. Disable with [NETWORK] rescue_alias = false.", meanwhile: "If the plugs really moved to the new subnet, BT-N306 finds them there instead." },
    Code { code: "BT-N308", title: "Network state snapshot", cause: "The LAN is not ready (or the plugs' subnet is not connected). The log line lists every network adapter with its state and IPv4 address(es), plus the configured plug addresses, so the cause (no address, wrong subnet, adapter down) is visible. Repeats at most every 5 minutes.",
        fix: "Read it: an address like 192.168.0.x while the plugs are 192.168.1.x means another DHCP server (e.g. a repeater) answered; 169.254.x.x means no DHCP answer at all.", meanwhile: "BT-N306/BT-N307 (plug rescue) and the Wi-Fi auto-repair keep working on it." },
    Code { code: "BT-B600", title: "Gaps in the plug history", cause: "Between two real plug records there is a hole longer than [BACKFILL] min_gap_seconds (a network outage, the service being stopped, a plug unreachable). The plugs keep no history themselves; the Tuya cloud does.",
        fix: "Nothing needed if the tray fetcher is set up (tuya_cloud.py + your saved credentials file): it fetches exactly the gap window automatically. Otherwise use the tray menu 'Fetch missing plug history now' once internet is back.", meanwhile: "Gaps are listed in control\\backfill_pending.json; each gap is tried at most 3 times, then left alone." },
    Code { code: "BT-B601", title: "Backfill data merged", cause: "A history/statistics file from the fetcher was found in backfill_inbox and merged: new records added, duplicates skipped, 'offline' placeholders replaced by real data.",
        fix: "Nothing to do. The file was moved to backfill_inbox\\done (never deleted); importing the same or an overlapping window again changes nothing.", meanwhile: "Not an error - informational." },
    Code { code: "BT-B602", title: "Backfill file rejected or merge failed", cause: "The file in backfill_inbox is not a valid bt-history-v1 / bt-cloudstats-v1 file (or is too large), or the merge could not write.",
        fix: "A rejected file is moved to backfill_inbox\\rejected (kept). Check backfill_run.log in the logs folder, re-run the fetch; a failed merge is retried automatically.", meanwhile: "Live recording is unaffected." },
    Code { code: "BT-I005", title: "Tray/link registrations refreshed", cause: "At service start the tray autostart or the `batterytelemetry:` link handler pointed at a different log folder or program location than the current configuration (log_directory was changed after install).",
        fix: "Nothing to do - the service rewrote them. If it says FAILED, run the menu's Install option once as administrator.", meanwhile: "Until corrected, dashboard Apply and the tray would have used the old folder." },
    Code { code: "BT-C207", title: "Held plug was in the wrong state", cause: "A plug under manual hold was found in the opposite state (someone pressed its button, the app toggled it, or power was restored).",
        fix: "Nothing to do — the hold re-applies itself. To stop holding: `plug-hold <n> auto`.", meanwhile: "The held state is re-sent at the next poll of that plug." },
    Code { code: "BT-C208", title: "Manual hold could not be applied", cause: "The plug did not accept the held state (offline, wrong key, relay fault).",
        fix: "`battery_telemetry plug <n> status`, check Wi-Fi/power; `explain BT-P101`/`BT-P103`.", meanwhile: "Retried at every poll of that plug." },
    Code { code: "BT-K305", title: "Both plugs point at the same device", cause: "SMART_PLUG_1 and SMART_PLUG_2 share ip:port, device_id or mac, so a command for one would reach the other.",
        fix: "give each plug its own ip_address / device_id / mac (`doctor` shows what answers where).", meanwhile: "The edit is rejected; previous valid settings stay active." },
    Code { code: "BT-P108", title: "Wrong device at the plug's IP", cause: "The MAC answering at the plug's IP differs from `mac` in config.ini: the router gave the IP to another device (often the other plug).",
        fix: "set DHCP reservations for both plugs, correct ip_address, run `doctor`.", meanwhile: "That plug is neither polled nor commanded (so nothing can reach the wrong device); the other plug is unaffected; an alert is raised." },
    Code { code: "BT-N301", title: "Waiting for the LAN", cause: "After boot, a service restart or wake from sleep/hibernate the network adapter is not yet connected to a LAN that contains a configured plug (internet is NOT required).",
        fix: "usually nothing: it connects by itself. Persisting: check Wi-Fi is enabled and the router is up; `battery_telemetry status`.", meanwhile: "No plug traffic, no error spam; battery logging continues; plug records are written as OFFLINE (= not measured)." },
    Code { code: "BT-N302", title: "Still no LAN after 2 minutes", cause: "The adapter is down, has no IPv4 address (DHCP), or is on a different subnet than the plugs.",
        fix: "auto-repair is already trying (BT-N305). Check the router/Wi-Fi password; for a different subnet fix ip_address.", meanwhile: "An alert is shown once; plug control starts the moment the LAN is confirmed (BT-N303)." },
    Code { code: "BT-N303", title: "LAN confirmed", cause: "The adapter is up with an address on the plugs' subnet (2 consecutive checks).",
        fix: "none (informational).", meanwhile: "Plug communication starts; charger and keep-on are re-enforced immediately." },
    Code { code: "BT-N304", title: "LAN gate opened anyway (degraded)", cause: "[NETWORK] max_wait_seconds elapsed without confirmation; the gate fails OPEN so a wrong heuristic can never block charging or always-on control.",
        fix: "check why the adapter/subnet check fails (`doctor`); set [NETWORK] wait_for_lan = false to disable the gate.", meanwhile: "Plugs are polled normally; errors are expected until the network is really up." },
    Code { code: "BT-N305", title: "Network auto-repair step", cause: "While waiting for the LAN the helper renewed the IP address, started the WLAN AutoConfig service, or restarted the Wi-Fi adapter.",
        fix: "none; disable with [NETWORK] auto_repair = false.", meanwhile: "Escalating and rate-limited (one step per 40 s, repeated every 5 minutes); only built-in tools, validated adapter names." },
    Code { code: "BT-V701", title: "Service install/control failed", cause: "Not elevated, or the Service Control Manager refused.", fix: "run from an Administrator prompt (the menu elevates for you).", meanwhile: "Nothing is changed." },
    Code { code: "BT-V702", title: "Program folder writable by ordinary users", cause: "A LocalSystem service runs from a folder that ordinary users can modify. On a single-user PC this is harmless; on a shared PC another user could replace the exe.", fix: "move the folder under C:\\Program Files (its default permissions are already admin-write / user-read). `secure` never changes permissions any more.", meanwhile: "Informational only: install and monitoring proceed normally." },
    Code { code: "BT-E904", title: "Engine stalled (watchdog)", cause: "The engine completed no cycle for max(5 min, 10 ticks) — e.g. a hung disk call.", fix: "see daemon.log just before the stall.", meanwhile: "The service exits with an error and Windows restarts it (5 s / 15 s / 60 s); the restart is detected as BT-I002." },
    Code { code: "BT-I002", title: "Previous run did not end cleanly", cause: "running.marker was found at start: crash, power loss, BSOD or killed process.", fix: "none; see the preceding log lines for the cause.", meanwhile: "Plug states are re-enforced immediately; an alert tells you in the tray." },
    Code { code: "BT-S401", title: "Data write failed", cause: "Appending to a .bin file failed (disk full, folder removed, permission, AV lock).",
        fix: "free disk space / check the logs folder permissions (`doctor` tests write access).", meanwhile: "Each stream fails independently and the error is logged; the engine keeps polling and charging; the write is retried every cycle." },
    Code { code: "BT-S403", title: "Log folder unusable - using fallback folder", cause: "The configured log folder could not be created or written at start (drive not mounted yet, permission, disk removed).",
        fix: "make the configured folder available again and restart the service; the fallback data can be copied over afterwards (never overwrite: compare first).", meanwhile: "Monitoring and charging continue; data is written to %ProgramData%\\BatteryTelemetry\\logs_fallback instead of being lost." },
    Code { code: "BT-S404", title: "Low disk space", cause: "The drive holding the log folder has less free space than `low_disk_space_mb` (default 500 MB).",
        fix: "free space on that drive, or move the log folder (see README: changing locations). Archives are never deleted automatically.", meanwhile: "Logging continues until the disk is really full (then BT-S401); the alert repeats at most every 6 hours." },
    Code { code: "BT-S405", title: "Log lines dropped", cause: "The log drive did not keep up (very slow or failing disk, antivirus lock) and more than 4096 log lines were waiting to be written.",
        fix: "Check the drive holding the log folder (SMART status, free space); consider moving the log folder to a healthier drive.", meanwhile: "Monitoring, smart charging and the Always-On Socket are not affected: log writing happens on its own thread since v2.4. The number of dropped lines is written once the drive answers again." },
    Code { code: "BT-S406", title: "Log drive not responding", cause: "A write to the log folder has not completed for 2 minutes (the drive is hung, failing, or a network/USB drive disappeared).",
        fix: "Check the drive (Event Viewer → System for disk errors, SMART status). If it keeps happening, move the log folder to another drive (README: changing locations).", meanwhile: "Smart charging and the Always-On Socket keep running (they never wait for the disk since v2.4). Records, status.json and live.js are not updated until the drive answers; the tray may show 'service not responding' meanwhile." },
    Code { code: "BT-C213", title: "Always-On Socket reachable again", cause: "A keep-on plug answered again after being unreachable (power cut, Wi-Fi outage, router restart).",
        fix: "Nothing to do. If the plug's power-on state left it OFF it is switched back ON in the same cycle (BT-C204).", meanwhile: "While unreachable it is retried with backoff: 15 s, 30 s, then every poll interval." },
    Code { code: "BT-S402", title: "Torn record repaired", cause: "A file ended with a partial record (power cut / crash mid-write). The stray bytes were truncated at startup.",
        fix: "none — informational. At most one record is lost.", meanwhile: "n/a" },
    Code { code: "BT-A501", title: "Archive failed", cause: "7-Zip/tar returned an error or the integrity test failed.",
        fix: "run `battery_telemetry.exe archive --all` in a console to see the details; check disk space/7-Zip install.", meanwhile: "Originals are NEVER deleted unless the archive verified; logging is unaffected." },
    Code { code: "BT-U601", title: "Tray icon problem", cause: "Shell_NotifyIcon failed (Explorer not running yet / restarting).",
        fix: "none usually — the icon is re-added when Explorer announces itself; restart the app if it never appears.", meanwhile: "Logging and charging are independent of the tray." },
    Code { code: "BT-S407", title: "Battery-health data not written", cause: "battery_health.jsonl or health.js in the log folder could not be written (drive full, read-only or failing).",
           fix: "Check free space and the log drive. Monitoring and charging are unaffected; the health page shows the last saved analysis until writing works again.", meanwhile: "Battery monitoring, smart charging and the Always-On Socket keep working; new health records are lost while the drive refuses writes." },
    Code { code: "BT-W720", title: "Unknown battery-health request ignored", cause: "control\\health_test.req contained a name that is not a known diagnostic.",
           fix: "Use the dashboard Health page, the tray menu (Battery health), or `battery_telemetry health test snapshot|import|capacity|resistance|cancel`.", meanwhile: "Nothing else is affected." },
    Code { code: "BT-S408", title: "Laptop telemetry history not written", cause: "hw_YYYY_MM.bin in the log folder could not be written (drive full, read-only or failing).",
           fix: "Check free space and the log drive.", meanwhile: "Live component readings still show; minutes are lost while the drive refuses writes." },
    Code { code: "BT-S409", title: "Laptop telemetry thread recovered", cause: "An unexpected internal error in the laptop-telemetry reader (Open Hardware Monitor log parsing or a native source).",
           fix: "Nothing to do if it is rare; if it repeats, create a logs ZIP and report it.", meanwhile: "The thread restarts its loop at once; battery, plugs and charging are unaffected." },
    Code { code: "BT-W721", title: "Unknown laptop-telemetry request ignored", cause: "control\\hw_job.req contained something other than import, archive or cancel.",
           fix: "Use the dashboard (Data & archives) or `battery_telemetry telemetry import|archive|cancel`.", meanwhile: "Nothing else is affected." },
    Code { code: "BT-W701", title: "Pre-sleep plug OFF failed", cause: "The plug could not be switched OFF within Windows' short suspend window.",
        fix: "see BT-P1xx; the post-wake check re-enforces the correct state.", meanwhile: "Sleep proceeds normally." },
    Code { code: "BT-W702", title: "Battery status unavailable", cause: "GetSystemPowerStatus failed or reported unknown (desktop PC / no battery).",
        fix: "none on desktops; on laptops check the battery driver.", meanwhile: "Records are written with the UNKNOWN flag; smart charging pauses; plug logging continues." },
    Code { code: "BT-W703", title: "System clock out of range", cause: "The Windows clock reads before 2020 or after 2100 (dead CMOS/RTC battery, clock not yet synced after boot, wild clock change).",
        fix: "let Windows sync time (Settings → Time & language → Sync now); replace the RTC battery if it recurs.", meanwhile: "Records stamped with the bad time are skipped (no bogus month files); smart charging does not depend on the clock and keeps working." },
    Code { code: "BT-E901", title: "Internal error recovered", cause: "A bug triggered a panic inside one cycle; it was caught and the engine continued.",
        fix: "please report the log lines around it (they include the panic location).", meanwhile: "The next cycle runs normally." },
    Code { code: "BT-E902", title: "Repeated internal errors", cause: "Several consecutive cycles panicked.",
        fix: "report the log; as a workaround `maintenance on`, then update/rollback.", meanwhile: "Each cycle is still attempted; a popup is shown once." },
    Code { code: "BT-E903", title: "Switch thread crashed", cause: "The background thread that commands the plug panicked.",
        fix: "report the log.", meanwhile: "The 'switching' state is cleared so polling and later switches continue." },
    Code { code: "BT-I001", title: "Already running", cause: "Another instance holds the single-instance mutex (possibly in another Windows session).",
        fix: "`battery_telemetry.exe stop` (current session) or sign out the other session.", meanwhile: "The first instance is unaffected." },
    Code { code: "BT-M801", title: "Maintenance mode active", cause: "A MAINTENANCE file exists next to config.ini (made by `maintenance on` / `update`).",
        fix: "`battery_telemetry.exe maintenance off` when your work is done.", meanwhile: "The daemon deliberately refuses to start." },
    Code { code: "BT-M802", title: "Update refused", cause: "The new binary failed verification (does not run, wrong hash, rejects the config).",
        fix: "re-download the build; compare `battery_telemetry.exe hash <file>` with the published SHA-256.", meanwhile: "Nothing was changed." },
];

pub fn find(code: &str) -> Option<&'static Code> {
    let c = code.trim().to_ascii_uppercase();
    TABLE.iter().find(|x| x.code == c)
}

pub fn render(c: &Code) -> String {
    format!("{}  {}\n  Cause     : {}\n  Fix       : {}\n  Meanwhile : {}\n", c.code, c.title, c.cause, c.fix, c.meanwhile)
}

pub fn markdown() -> String {
    let mut s = String::from("# Error codes\n\n_Generated by `battery_telemetry.exe explain --markdown` — do not edit by hand._\n\nLook a code up any time: `battery_telemetry.exe explain BT-P103`.\n\n");
    for c in TABLE {
        s.push_str(&format!("## {} — {}\n\n- **Cause:** {}\n- **Fix:** {}\n- **Meanwhile (failsafe):** {}\n\n", c.code, c.title, c.cause, c.fix, c.meanwhile));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codes_are_unique_and_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for c in TABLE {
            assert!(seen.insert(c.code), "duplicate {}", c.code);
            assert!(c.code.starts_with("BT-") && c.code.len() == 7, "{}", c.code);
            assert!(!c.cause.is_empty() && !c.fix.is_empty() && !c.meanwhile.is_empty());
        }
    }
    #[test]
    fn every_code_used_in_source_exists_in_table() {
        // Scan the sources for "BT-Xnnn" literals; each must be documented.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.extension().map(|x| x != "rs").unwrap_or(true) || p.ends_with("errcodes.rs") { continue; }
            let t = std::fs::read_to_string(&p).unwrap();
            let b = t.as_bytes();
            for i in 0..b.len().saturating_sub(7) {
                if &b[i..i + 3] == b"BT-" && b[i + 3].is_ascii_uppercase() && b[i + 4..i + 7].iter().all(|c| c.is_ascii_digit()) {
                    let code = &t[i..i + 7];
                    assert!(find(code).is_some(), "{} used in {} but not in errcodes::TABLE", code, p.display());
                }
            }
        }
    }
    #[test]
    fn lookup_is_case_insensitive() {
        assert!(find("bt-p103").is_some());
        assert!(find("nope").is_none());
    }
}
