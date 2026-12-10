#!/usr/bin/env python3
"""Unusable configured log folder -> the daemon starts anyway and writes to the fallback folder (BT-S403)."""
import os, subprocess, sys, tempfile, time
EXE = os.path.join(os.path.dirname(__file__), "..", "target", "debug", "battery_telemetry")
w = tempfile.mkdtemp(prefix="bt_fb_"); fb = os.path.join(w, "fallback"); bad = "/proc/nonexistent/logs"
cfg = os.path.join(w, "config.ini")
open(cfg, "w").write(f"[DAEMON]\npolling_interval_seconds = 30\nlog_directory = {bad}\n[PLUG_1]\nenabled = false\n[PLUG_2]\nenabled = false\n")
ok = True
def check(n, c, x=""):
    global ok; ok &= bool(c); print(("  PASS " if c else "  FAIL ") + n + (" " + x if (x and not c) else ""))
env = dict(os.environ, BT_FALLBACK_LOG_DIR=fb, BT_MOCK_BATTERY=os.path.join(w, "b"))
open(env["BT_MOCK_BATTERY"], "w").write("50 1 1 0")
p = subprocess.Popen([EXE, "run", "--config", cfg], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
t0 = time.time()
while time.time() - t0 < 15 and not os.path.exists(os.path.join(fb, "live.js")): time.sleep(0.3)
check("daemon started and wrote live.js into the fallback folder", os.path.exists(os.path.join(fb, "live.js")))
time.sleep(1); p.terminate()
try: out = p.communicate(timeout=10)[0]
except Exception: p.kill(); out = ""
check("BT-S403 reported", "BT-S403" in out or "BT-S403" in open(os.path.join(fb, "daemon.log")).read() if os.path.exists(os.path.join(fb, "daemon.log")) else "BT-S403" in out, out[-300:])
print("RESULT:", "ALL PASS" if ok else "FAILED"); sys.exit(0 if ok else 1)
