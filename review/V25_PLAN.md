# v2.5 plan & checklist (branch `v25`; resume from here)

User brief (2026-12-11): battery-health diagnostics + history, complete dashboard redesign, much better live view,
whole-app review, performance, rigorous iterative testing, autonomous delivery. PC is offline: cloud only.

## Data facts (from the user's real files)
* Battery reports design 47 310 mWh, full 41 870 mWh (≈88.5 %), voltage, rate, remaining. **No cycle count.**
* Nothing about capacity was persisted before v2.5 (battery_*.bin = pct+flags only; daemon.log: pct + voltage).
* Windows battery report (`powercfg /batteryreport /xml`): History entries (LocalStartDate, LocalEndDate, DesignCapacity,
  FullChargeCapacity, CycleCount, BatteryChanged, Active/Cs Ac/Dc times + energies), RecentUsage (ChargeCapacity,
  FullChargeCapacity, Ac, Duration, EntryType), EnergyDrains. Attributes or child elements → tolerant parser.

## Checklist
- [x] health.rs: store (logs/battery_health.jsonl, typed records, dedupe, compaction), stats (Theil-Sen + Kendall CI,
      OLS PI, MAD/Hampel, breakpoint/BIC, step detection), analysis report (measured / estimated / predicted labels),
      Windows report parser + import, sessions (energy integration → capacity estimate), rest-drain, IR estimate
- [x] synthetic-data unit tests (linear, accelerating, step/recalibration, noise, gaps, outliers, battery change, flat)
- [x] engine: daily/changed snapshots, session tracker, resume drain, health tests (request file → state machine →
      result record), fast sampling only during an IR test, weekly auto-import of the Windows report
- [x] CLI: `health report|import-report|test <name>|export`; tray menu items; action links
- [x] dashboard redesign (new shell, IA: Live · Health · History · Energy · Plugs · Activity · Settings) + new live view
- [x] dashboard e2e rewritten for the new DOM; health e2e with mock battery detail
- [ ] review pass (config, tray, menus, persistence, perf); docs; CI green; release v2.5.0 + report

## Notes
* No automatic weekly Windows-report import (kept user-initiated as the brief asks).
* Repo is public (2026-12-12); personal zip with the user's real config.ini is built locally and never pushed.
