#!/usr/bin/env python3
"""verify / verify --repair / merge-logs CLI and the low-disk alert (BT-S404)."""
import os, struct, subprocess, sys, tempfile, time
EXE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target", "debug", "battery_telemetry")
w = tempfile.mkdtemp(prefix="bt_maint_"); logs = os.path.join(w, "logs"); other = os.path.join(w, "other"); os.makedirs(logs); os.makedirs(other)
cfg = os.path.join(w, "config.ini")
open(cfg, "w").write(f"[DAEMON]\npolling_interval_seconds = 30\nlog_directory = {logs}\nlow_disk_space_mb = 500\n[LAPTOP_BATTERY]\nenabled = true\n[SMART_PLUG_1]\nenabled = false\n[SMART_PLUG_2]\nenabled = false\n")
ok = True
def check(n, c, x=""):
    global ok; ok &= bool(c); print(("  PASS " if c else "  FAIL ") + n + (" " + str(x)[-300:] if (x and not c) else ""))
def cli(*a, env=None): return subprocess.run([EXE, *a, "--config", cfg], capture_output=True, text=True, timeout=60, env=env)
def rec(ts, pct=50): return struct.pack("<IBB", ts, pct, 0)
def month(ts): t = time.localtime(ts); return f"{t.tm_year:04d}_{t.tm_mon:02d}"
t0 = 1_793_000_000; name = f"battery_{month(t0)}.bin"
open(os.path.join(logs, name), "wb").write(rec(t0 + 10) + rec(t0 + 5) + rec(t0 + 5) + rec(t0 + 20) + b"\x01\x02")
r = cli("verify"); check("verify reports problems (exit 1)", r.returncode == 1 and "PROBLEM" in r.stdout, r.stdout + r.stderr)
check("verify names the file and the issue kinds", name in r.stdout and "duplicate" in r.stdout and "out-of-order" in r.stdout and "stray" in r.stdout, r.stdout)
r = cli("verify", "--repair"); check("verify --repair ok", r.returncode == 0 and "REPAIRED" in r.stdout, r.stdout + r.stderr)
check("original kept as .pre-repair", any("pre-repair" in f for f in os.listdir(logs)), os.listdir(logs))
r = cli("verify"); check("verify clean after repair (exit 0)", r.returncode == 0 and "consistent" in r.stdout, r.stdout)
data = open(os.path.join(logs, name), "rb").read(); check("repaired file: 3 sorted unique records", len(data) == 18 and [struct.unpack("<I", data[i:i+4])[0] for i in range(0, 18, 6)] == [t0 + 5, t0 + 10, t0 + 20])
open(os.path.join(other, name), "wb").write(rec(t0 + 7) + rec(t0 + 10) + rec(t0 + 30))
r = cli("merge-logs", other, "--dry-run"); check("merge dry-run reports +2 and changes nothing", "+2" in r.stdout and len(open(os.path.join(logs, name), "rb").read()) == 18, r.stdout + r.stderr)
r = cli("merge-logs", other); check("merge adds 2 records", r.returncode == 0 and "+2" in r.stdout, r.stdout + r.stderr)
check("destination now has 5 records, source untouched", len(open(os.path.join(logs, name), "rb").read()) == 30 and len(open(os.path.join(other, name), "rb").read()) == 18)
check("merge is idempotent", "+0" in cli("merge-logs", other).stdout)
check("merge refuses same folder", cli("merge-logs", logs).returncode != 0)
# low disk alert
bf = os.path.join(w, "b"); open(bf, "w").write("50 1 1 0")
env = dict(os.environ, BT_MOCK_BATTERY=bf, BT_TEST_FREE_BYTES=str(100 * 1024 * 1024))
p = subprocess.Popen([EXE, "run", "--config", cfg], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
lg = os.path.join(logs, "daemon.log"); t = time.time()
while time.time() - t < 20 and not (os.path.exists(lg) and "BT-S404" in open(lg, errors="replace").read()): time.sleep(0.3)
check("BT-S404 logged when free space < limit", os.path.exists(lg) and "BT-S404" in open(lg, errors="replace").read())
al = os.path.join(logs, "alerts.jsonl"); alerts = [f for f in os.listdir(logs) if "alert" in f]
check("an alert record was written", any("low disk" in open(os.path.join(logs, f), errors="replace").read().lower() for f in alerts), alerts)
p.terminate(); p.wait(10)
print("RESULT:", "ALL PASS" if ok else "FAILED"); sys.exit(0 if ok else 1)
