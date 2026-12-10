#!/usr/bin/env python3
"""backfill run: a stub exporter produces history files; the CLI must hand them to the inbox; the service merges them."""
import os, sys, json, time, glob, subprocess
exec(compile(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "e2e_backfill.py")).read().split("try:\n    mock(P1")[0], "h", "exec"))
stub = os.path.join(W, "stub_exporter.py")
open(stub, "w").write('''import sys, json, os, time
a = sys.argv; out = a[a.index("--output-dir") + 1]; os.makedirs(out, exist_ok=True)
t = int(time.time()) - 3000
json.dump({"schema": "bt-history-v1", "plug": 2, "records": [{"ts": t + i * 30, "relay": True, "voltage_v": 230, "current_ma": 100, "power_w": 23} for i in range(10)]}, open(os.path.join(out, "bt_history_plug2.json"), "w"))
''')
try:
    mock(P1, ST1); mock(P2, ST2); time.sleep(1.5)
    fresh("c1")
    open(CFG, "a").write("[BACKFILL]\nenabled = true\nmin_gap_seconds = 60\nmax_age_days = 30\nauto_fetch = true\n")
    cred = os.path.join(W, "cred.json"); open(cred, "w").write("{}")
    now = int(time.time()); base = now - 7200
    seed = [rec(base + i * 30) for i in range(20)] + [rec(base + 600 + 900 + i * 30) for i in range(10)]
    open(month_file(base, 2), "wb").write(b"".join(seed))
    d = daemon(); time.sleep(4)
    r = subprocess.run([EXE, "backfill", "run", "--config", CFG, "--force", "--quiet", "--script", stub, "--python", sys.executable, "--credentials", cred], capture_output=True, text=True, timeout=60)
    check("backfill run exit 0", r.returncode == 0, f"{r.returncode} {r.stdout[-300:]} {r.stderr[-300:]}")
    check("ingested and moved to done", wait(lambda: glob.glob(os.path.join(LOGS, "backfill_inbox", "done", "*bt_history_plug2.json")), 20), os.popen(f"ls -R {LOGS}/backfill_inbox").read())
    r2 = subprocess.run([EXE, "backfill", "run", "--config", CFG, "--quiet", "--script", stub, "--python", sys.executable], capture_output=True, text=True, timeout=60)
    check("no credentials, quiet -> exit 3 silently", r2.returncode == 3 and r2.stdout.strip() == "", f"{r2.returncode} {r2.stdout[-200:]}")
    stop(d)
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
print(f"\n{ok} passed, {bad} failed"); sys.exit(1 if bad else 0)
