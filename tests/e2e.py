#!/usr/bin/env python3
"""End-to-end test: real daemon binary (Linux build) + tinytuya-based mock plugs + mock battery.
Run:  python3 tests/e2e.py [path/to/battery_telemetry]
"""
import json, os, signal, struct, subprocess, sys, tempfile, time, shutil

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_e2e_")
LOGS = os.path.join(W, "logs"); os.makedirs(LOGS)
BATT = os.path.join(W, "batt.txt")
ST1, ST2 = os.path.join(W, "p1.json"), os.path.join(W, "p2.json")
PORT1, PORT2 = 17101, 17102
ok = fail = 0
procs = []

def check(name, cond, extra=""):
    global ok, fail
    print(("  PASS " if cond else "  FAIL ") + name + (f"  [{extra}]" if extra and not cond else ""), flush=True)
    ok += cond; fail += (not cond)

def setbatt(pct, ac=False, ch=False): open(BATT, "w").write(f"{pct} {int(ac)} {int(ch)} 0")
def mock(ver, port, st, extra=()):
    p = subprocess.Popen([sys.executable, os.path.join(ROOT, "tests/tuya_mock.py"), "--version", ver, "--port", str(port), "--state", st, *extra],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); procs.append(p); return p
def mstate(st): return json.load(open(st))
def mset(st, **kw):
    d = mstate(st); d.update(kw); json.dump(d, open(st + ".t", "w")); os.replace(st + ".t", st)
def mlog(st): return [json.loads(l) for l in open(st + ".log")] if os.path.exists(st + ".log") else []
def wait(cond, t=15, step=0.2):
    end = time.time() + t
    while time.time() < end:
        if cond(): return True
        time.sleep(step)
    return cond()

def write_cfg(plug2=True):
    c = f"""[DAEMON]
polling_interval_seconds = 1
flush_interval_minutes = 0
log_directory = {LOGS}
status_log_interval_minutes = 0
plug_poll_budget_ms = 3000
[TRAY_ICON]
enabled = false
[SMART_PLUG_1]
enabled = true
name = Test Charger
ip_address = 127.0.0.1
port = {PORT1}
device_id = mockdevice0001
local_key = 0123456789abcdef
protocol_version = auto
timeout_seconds = 1.0
[SMART_PLUG_2]
enabled = {'true' if plug2 else 'false'}
name = Test Peripheral
ip_address = 127.0.0.1
port = {PORT2}
device_id = mockdevice0002
local_key = 0123456789abcdef
protocol_version = 3.3
timeout_seconds = 1.0
[SMART_CHARGING_AUTOMATION]
enabled = true
target_plug = 1
turn_on_below = 15
turn_off_above = 75
emergency_on_below = 5
min_switch_interval_seconds = 4
command_timeout_seconds = 2
retry_attempts = 2
retry_delay_seconds = 1
verify_delay_seconds = 0
notify_on_failure = false
[ARCHIVAL]
auto_archive = false
"""
    open(os.path.join(W, "config.ini"), "w").write(c)

env = dict(os.environ, BT_MOCK_BATTERY=BATT)
def start_daemon():
    p = subprocess.Popen([EXE, "run", "--config", os.path.join(W, "config.ini")], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    procs.append(p); return p
def stop_daemon(p):
    open(os.path.join(LOGS, "STOP"), "w").close()
    try: p.wait(10); return True
    except subprocess.TimeoutExpired: p.kill(); return False

def recs(stream, n):
    out = []
    for f in sorted(os.listdir(LOGS)):
        if f.startswith(stream + "_") and f.endswith(".bin"):
            b = open(os.path.join(LOGS, f), "rb").read()
            for i in range(0, len(b) - n + 1, n): out.append(b[i:i + n])
    return out
def plug_recs(s): return [struct.unpack("<IHHHIH", r) for r in recs(s, 16)]
def batt_recs(): return [struct.unpack("<IBB", r) for r in recs("battery", 6)]
def dlog(): return open(os.path.join(LOGS, "daemon.log"), errors="replace").read()

try:
    mock("3.5", PORT1, ST1); mock("3.3", PORT2, ST2, ("--unmetered",)); time.sleep(3.5)
    write_cfg(); print(os.listdir(LOGS))
    print("== 1. high battery → relay OFF (>=75%), bit0 mirrors relay")
    setbatt(80, ac=True, ch=True); mset(ST1, relay=True)
    d = start_daemon()
    check("daemon starts and logs a banner", wait(lambda: os.path.exists(os.path.join(LOGS, "daemon.log")) and "starting up" in dlog(), 8))
    check("plug switched OFF at 80%", wait(lambda: not mstate(ST1)["relay"], 15), dlog()[-600:])
    check("protocol auto-detected as 3.5", "3.5" in dlog())
    time.sleep(2.5)
    p1 = plug_recs("plug1")
    check("plug1 records written", len(p1) >= 3, str(len(p1)))
    check("plug1 bit0 records both ON and OFF history", any(r[5] & 1 for r in p1) and not (p1[-1][5] & 1), str([r[5] for r in p1][-6:]))
    p2 = plug_recs("plug2")
    check("plug2 unmetered: NA sentinels + NOMETER flag", p2 and all(r[1] == 0xFFFF and r[5] & 4 for r in p2), str(p2[:2]))
    b = batt_recs()
    check("battery records carry pct/flags", b and b[-1][1] == 80 and b[-1][2] & 1, str(b[-1:]))

    print("== 2. low battery → relay ON (<=15%) after debounce")
    setbatt(14, ac=False)
    check("plug switched ON at 14%", wait(lambda: mstate(ST1)["relay"], 15), dlog()[-500:])

    print("== 3. in-band: no flapping at 40%")
    setbatt(40, ac=True, ch=True); n0 = len([e for e in mlog(ST1) if e["ev"] == "control"]); time.sleep(6)
    check("no control commands in hysteresis band", len([e for e in mlog(ST1) if e["ev"] == "control"]) == n0)

    print("== 4. external change (manual toggle) is detected and logged")
    mset(ST1, relay=False); time.sleep(3)
    check("external relay change noticed", "external" in dlog().lower() or "changed" in dlog().lower(), dlog()[-400:])

    print("== 5. emergency ≤5% bypasses debounce")
    setbatt(80, ac=True); wait(lambda: not mstate(ST1)["relay"], 10); time.sleep(0.5)
    setbatt(4, ac=False)
    t0 = time.time()
    check("emergency ON within 3 s of switch-OFF", wait(lambda: mstate(ST1)["relay"], 6) and time.time() - t0 < 4)

    print("== 6. plug unreachable (Wi-Fi drop): offline sentinels, battery logging continues")
    nb = len(batt_recs()); mset(ST1, mode="drop"); time.sleep(5)
    p1 = plug_recs("plug1")
    check("offline record written (flag 2, NA values)", any(r[5] & 2 and r[1] == 0xFFFF for r in p1[-8:]), str(p1[-3:]))
    check("battery kept logging while plug down", len(batt_recs()) >= nb + 3)
    mset(ST1, mode="silent"); time.sleep(5)
    check("silent plug (timeout) doesn't stall cycle", len(batt_recs()) >= nb + 6, f"{len(batt_recs())-nb} cycles in ~10s")
    mset(ST1, mode="normal"); time.sleep(8)
    p1 = plug_recs("plug1")
    check("plug recovers → online record", not (p1[-1][5] & 2), str(p1[-1]))

    print("== 7. crash recovery: SIGKILL + torn tail record")
    d.kill(); d.wait(); time.sleep(0.3)
    fn = [f for f in os.listdir(LOGS) if f.startswith("plug1_")][0]
    sz = os.path.getsize(os.path.join(LOGS, fn))
    with open(os.path.join(LOGS, fn), "ab") as f: f.write(b"\xAA\xBB\xCC\xDD\xEE")
    d = start_daemon(); time.sleep(4)
    check("stray bytes healed (file size multiple of 16)", os.path.getsize(os.path.join(LOGS, fn)) % 16 == 0)
    check("heal logged", "Healed" in dlog())

    print("== 8. graceful stop + records intact")
    check("graceful stop within 10 s", stop_daemon(d))
    check("clean shutdown logged", "Shutdown" in dlog() or "stopp" in dlog().lower() or "Exited" in dlog(), dlog()[-300:])
    for s, n in (("battery", 6), ("plug1", 16), ("plug2", 16)):
        for f in os.listdir(LOGS):
            if f.startswith(s + "_"): check(f"{f} size aligned", os.path.getsize(os.path.join(LOGS, f)) % n == 0)

    print("== 9. export / dashboard / config check")
    cfgp = os.path.join(W, "config.ini")
    r = subprocess.run([EXE, "export", "csv", os.path.join(W, "o.csv"), "--config", cfgp], capture_output=True, text=True)
    lines = open(os.path.join(W, "o.csv")).read().splitlines()
    check("csv export has header + rows with equal columns", len(lines) > 10 and len({l.count(',') for l in lines}) == 1, r.stderr)
    EXPD = os.path.join(W, "exp")
    r = subprocess.run([EXE, "dashboard", "--no-open", "--config", cfgp, "--export-dir", EXPD], capture_output=True, text=True)
    html = open(os.path.join(EXPD, "dashboard.html")).read()
    check("dashboard.html embeds data (flag --export-dir honoured)", "/*__BOOT__*/null" not in html and '"cols"' in html)
    json.dump({"html": os.path.join(EXPD, "dashboard.html")}, open(os.path.join(W, "dash.json"), "w"))
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
print(f"\nRESULT: {ok} passed, {fail} failed   (workdir {W})")
sys.exit(1 if fail else 0)
