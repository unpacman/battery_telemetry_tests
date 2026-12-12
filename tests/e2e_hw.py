#!/usr/bin/env python3
"""v2.6 laptop telemetry + power flow, end to end against the REAL daemon (mock battery, fake Open Hardware Monitor).
Run: python3 tests/e2e_hw.py [debug-exe]

W1 a live OHM log (rows appended every second) → live_now.js flow.parts.cpu_w / gpu_w follow it
W2 power-flow model on battery: laptop draw = battery discharge (reported); rest = total − parts (derived)
W3 history import: zip member (deflated) + loose CSV → per-minute store; a second import adds nothing
W4 automatic daily import runs by itself (test delay) ; job status reported in live_now.js
W5 CLI telemetry status / probe ; unknown request ignored (BT-W721)
"""
import json, os, shutil, subprocess, sys, tempfile, time, zipfile, datetime

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_hw_")
LOGS, OHM = os.path.join(W, "logs"), os.path.join(W, "ohm")
os.makedirs(os.path.join(LOGS, "control")); os.makedirs(OHM)
BATT, DET, CFG = (os.path.join(W, n) for n in ("batt.txt", "detail.txt", "config.ini"))
ok = bad = 0
IDS = ",/intelcpu/0/load/0,/intelcpu/0/temperature/0,/intelcpu/0/power/0,/intelcpu/0/power/1,/intelcpu/0/power/2,/intelcpu/0/power/3,/nvidiagpu/0/temperature/0,/nvidiagpu/0/load/0,/nvidiagpu/0/power/0"
NAMES = 'Time,"CPU Total","CPU Package","CPU Package","CPU Cores","CPU Graphics","CPU DRAM","GPU Core","GPU Core","GPU Power"'

def check(n, c, extra=""):
    global ok, bad
    print(("  PASS " if c else "  FAIL ") + n + ("" if c or not extra else f"   [{extra}]"), flush=True); ok += bool(c); bad += (not c)
def wr(p, t): open(p + ".t", "w").write(t); os.replace(p + ".t", p)
def wait(c, t=25, s=0.3):
    end = time.time() + t
    while time.time() < end:
        try:
            if c(): return True
        except Exception: pass
        time.sleep(s)
    try: return c()
    except Exception: return False
def now_js():
    t = open(os.path.join(LOGS, "live_now.js")).read(); return json.loads(t[len("window.BT_NOW="):].rstrip().rstrip(";"))
def row(t, pkg, gpu): return f"{t.strftime('%m/%d/%Y %H:%M:%S')},35,70,{pkg},{pkg*0.8:.2f},0.4,2.1,55,12,{gpu}"
def day_csv(d, n):
    s = IDS + "\n" + NAMES + "\n"
    t0 = datetime.datetime(d.year, d.month, d.day, 10, 0, 0)
    for i in range(n): s += row(t0 + datetime.timedelta(seconds=i), 15.0, 5.0) + "\n"
    return s

today = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None)
y1, y2 = today - datetime.timedelta(days=2), today - datetime.timedelta(days=1)
with zipfile.ZipFile(os.path.join(OHM, "OpenHardwareMonitor.zip"), "w", zipfile.ZIP_DEFLATED) as z:
    z.writestr(f"OpenHardwareMonitorLog-{y1:%Y-%m-%d}.csv", day_csv(y1, 600))
open(os.path.join(OHM, f"OpenHardwareMonitorLog-{y2:%Y-%m-%d}.csv"), "w").write(day_csv(y2, 300))
live_csv = os.path.join(OHM, f"OpenHardwareMonitorLog-{today:%Y-%m-%d}.csv")
open(live_csv, "w").write(IDS + "\n" + NAMES + "\n")

open(CFG, "w").write(f"""[DAEMON]
polling_interval_seconds = 2
flush_interval_minutes = 0
log_directory = {LOGS}
status_log_interval_minutes = 0
[SMART_PLUG_1]
enabled = false
[SMART_PLUG_2]
enabled = false
[SMART_CHARGING_AUTOMATION]
enabled = false
[NETWORK]
wait_for_lan = false
[TELEMETRY]
ohm_directory = {OHM}
native_gpu = off
native_cpu = false
""")
wr(BATT, "60 0 0 0"); wr(DET, "-40000 11500 25000 41870 47310 0")
env = dict(os.environ, BT_MOCK_BATTERY=BATT, BT_MOCK_BATT_DETAIL=DET, BT_NO_DIALOGS="1", BT_TZ_OFFSET_SECS="0", BT_TEST_HW_IMPORT_DELAY="8")
d = subprocess.Popen([EXE, "run", "--console", "--config", CFG], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
stop = False
import threading
def writer():
    with open(live_csv, "a") as f:
        while not stop:
            f.write(row(datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None), 22.0, 9.0) + "\n"); f.flush(); time.sleep(1)
th = threading.Thread(target=writer, daemon=True); th.start()
try:
    print("W1 live")
    check("live component values reach live_now.js", wait(lambda: now_js()["flow"]["parts"]["cpu_w"] == 22.0), str(now_js().get("flow", {}).get("parts")))
    p = now_js()["flow"]["parts"]
    check("GPU / DRAM / cores follow the log", p["gpu_w"] == 9.0 and p["dram_w"] == 2.1 and abs(p["cores_w"] - 17.6) < 0.05, str(p))
    check("source named", p["source"] == "Open Hardware Monitor")
    print("W2 power flow on battery")
    f = now_js()["flow"]
    check("laptop draw = battery discharge (reported)", f["laptop"]["w"] == 40.0 and f["laptop"]["kind"] == "reported" and f["laptop"]["on_battery"], str(f["laptop"]))
    check("rest of system = 40 − 22 − 2.1 − 9 (derived)", abs(f["parts"]["rest_w"] - (40 - 22 - 2.1 - 9)) < 0.11, str(f["parts"]))
    check("no plugs → others unknown, not invented", f["others"]["w"] is None)
    print("W4 automatic import")
    check("automatic import finished", wait(lambda: (now_js()["hw"]["job"] or {}).get("finished") is not None, 40), str(now_js().get("hw")))
    j = now_js()["hw"]["job"]
    check("import read zip + loose file (2 days, 15 minutes)", j["done"] == 2 and j["added"] == 15, str(j))
    print("W3 re-import")
    wr(os.path.join(LOGS, "control", "hw_job.req"), "import")
    check("second import adds nothing", wait(lambda: "already imported" in (now_js()["hw"]["job"] or {}).get("summary", ""), 20), str(now_js()["hw"]["job"]))
    check("live minutes are being stored too", wait(lambda: any(n.startswith("hw_") for n in os.listdir(LOGS)) and os.path.getsize(os.path.join(LOGS, [n for n in os.listdir(LOGS) if n.startswith("hw_")][-1])) > 8 + 15 * 30, 90), str(os.listdir(LOGS)))
    print("W5 CLI")
    out = subprocess.run([EXE, "telemetry", "status", "--config", CFG], env=env, capture_output=True, text=True, timeout=30)
    check("telemetry status", out.returncode == 0 and "Stored laptop telemetry" in out.stdout and "days available: 2" in out.stdout, out.stdout + out.stderr)
    out = subprocess.run([EXE, "telemetry", "probe", "--config", CFG], env=env, capture_output=True, text=True, timeout=30)
    check("telemetry probe prints JSON", out.returncode == 0 and "nvml" in out.stdout, out.stdout)
    wr(os.path.join(LOGS, "control", "hw_job.req"), "format c:")
    check("unknown request logged BT-W721", wait(lambda: "BT-W721" in open(os.path.join(LOGS, "daemon.log"), errors="replace").read(), 20))
finally:
    stop = True
    d.terminate()
    try: d.wait(10)
    except Exception: d.kill()
print(f"\n{ok} passed, {bad} failed")
shutil.rmtree(W, ignore_errors=True)
sys.exit(1 if bad else 0)
