#!/usr/bin/env python3
"""v2.2.1 regressions: hold->automatic at low/emergency battery (CLI/tray and dashboard paths), gauge-cliff margin,
external-change warning de-duplication, logs ZIP.  Run: python3 tests/e2e_resume.py [debug-exe]"""
import json, os, re, shutil, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_resume_")
BATT = os.path.join(W, "batt.txt"); ST1, ST2 = os.path.join(W, "p1.json"), os.path.join(W, "p2.json")
P1, P2, KEY = 17331, 17332, "0123456789abcdef"
ok = bad = 0; procs = []; LOGS = CFG = None

def check(n, c, extra=""):
    global ok, bad
    print(("  PASS " if c else "  FAIL ") + n + ("" if c or not extra else f"   [{extra}]"), flush=True); ok += bool(c); bad += (not c)
def setbatt(p, ac=True, ch=True): open(BATT, "w").write(f"{p} {int(ac)} {int(ch)} 0")
def mock(port, st, ver="3.5"):
    procs.append(subprocess.Popen([sys.executable, os.path.join(ROOT, "tests/tuya_mock.py"), "--version", ver, "--port", str(port), "--state", st], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
def mset(st, **kw):
    d = json.load(open(st)); d.update(kw); json.dump(d, open(st + ".t", "w")); os.replace(st + ".t", st)
def mlog(st): return [json.loads(l) for l in open(st + ".log")] if os.path.exists(st + ".log") else []
def ctl(st): return [e for e in mlog(st) if e["ev"] == "control"]
def qry(st): return [e for e in mlog(st) if e["ev"] == "query"]
def wait(c, t=20, s=0.2):
    end = time.time() + t
    while time.time() < end:
        if c(): return True
        time.sleep(s)
    return c()
def cfg_text(logs, p2extra="poll_seconds = 5\nkeep_on = true", target=1):
    return f"""[DAEMON]
polling_interval_seconds = 1
flush_interval_minutes = 0
log_directory = {logs}
status_log_interval_minutes = 0
plug_poll_budget_ms = 3000
[SMART_PLUG_1]
enabled = true
name = Charger
ip_address = 127.0.0.1
port = {P1}
device_id = mockdevice0001
local_key = {KEY}
protocol_version = 3.5
timeout_seconds = 1.0
[SMART_PLUG_2]
enabled = true
name = Always-On Socket
ip_address = 127.0.0.1
port = {P2}
device_id = mockdevice0002
local_key = {KEY}
protocol_version = 3.5
timeout_seconds = 1.0
{p2extra}
[SMART_CHARGING_AUTOMATION]
enabled = true
target_plug = {target}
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
def fresh(name, **kw):
    global LOGS, CFG
    d = os.path.join(W, name); shutil.rmtree(d, ignore_errors=True); os.makedirs(d); LOGS = os.path.join(d, "logs"); os.makedirs(LOGS)
    CFG = os.path.join(d, "config.ini"); open(CFG, "w").write(cfg_text(LOGS, **kw))
    for st in (ST1, ST2):
        for f in (st, st + ".log"):
            if os.path.exists(f): os.remove(f)
        json.dump({"relay": True, "mode": "normal", "delay": 0, "metered": True, "wrapper": False}, open(st, "w"))
    setbatt(50)
def daemon():
    p = subprocess.Popen([EXE, "run", "--config", CFG], env=dict(os.environ, BT_MOCK_BATTERY=BATT), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); procs.append(p); return p
def stop(p):
    open(os.path.join(LOGS, "STOP"), "w").close()
    try: p.wait(12); return True
    except subprocess.TimeoutExpired: p.kill(); return False
def dlog():
    try: return open(os.path.join(LOGS, "daemon.log"), errors="replace").read()
    except FileNotFoundError: return ""
def cli(*a): return subprocess.run([EXE, *a, "--config", CFG], capture_output=True, text=True, timeout=30)

def relay(st): return json.load(open(st))["relay"]
def alert(): 
    f = os.path.join(LOGS, "ALERT.txt"); return open(f, errors="replace").read() if os.path.exists(f) else ""
def live():
    t = open(os.path.join(LOGS, "live.js"), errors="replace").read(); return json.loads(t[t.index("{"):t.rindex("}") + 1])
def status(): return json.load(open(os.path.join(LOGS, "status.json")))

try:
    mock(P1, ST1); mock(P2, ST2); time.sleep(1.5)

    print("== R1 hold OFF, battery falls to 12 % while held, release via CLI (tray path): charger must come ON")
    fresh("r1"); d = daemon(); time.sleep(3)
    cli("plug-hold", "1", "off"); wait(lambda: relay(ST1) is False, 10)
    setbatt(40, ac=False, ch=False); time.sleep(3); setbatt(30, ac=False, ch=False); time.sleep(3); setbatt(12, ac=False, ch=False); time.sleep(4)
    check("still OFF while held", relay(ST1) is False)
    cli("plug-hold", "1", "auto")
    check("released: plug ON at 12 %", wait(lambda: relay(ST1) is True, 12), str(ctl(ST1)))
    time.sleep(8)
    check("external-change warning not spammed", dlog().count("External state change") <= 1, str(dlog().count("External state change")))
    stop(d)

    print("== R2 hold OFF at 4 %, release via dashboard request: emergency ON")
    fresh("r2"); d = daemon(); time.sleep(3)
    os.makedirs(os.path.join(LOGS, "control"), exist_ok=True)
    nonce = live()["nonce"]
    def req(i, sets): json.dump({"n": nonce, "id": i, "ts": int(time.time()), "set": sets}, open(os.path.join(LOGS, "control", "settings_request.json"), "w"))
    req(1, [["CONTROL.plug1_hold", "off"]]); wait(lambda: relay(ST1) is False, 12)
    setbatt(4, ac=False, ch=False); time.sleep(3)
    req(2, [["CONTROL.plug1_hold", "auto"]])
    check("released: plug ON at 4 %", wait(lambda: relay(ST1) is True, 14), str(ctl(ST1)))
    stop(d)

    print("== R3 gauge cliff 40 % -> 24 % in seconds: margin raises the start level above 24 %")
    fresh("r3"); mset(ST1, relay=False); setbatt(40, ac=False, ch=False); d = daemon(); time.sleep(4)
    check("deadband: still OFF at 40 %", relay(ST1) is False)
    setbatt(24, ac=False, ch=False)
    check("BT-C211 logged", wait(lambda: "[BT-C211]" in dlog(), 8), dlog()[-400:])
    check("charger ON at 24 % because of the margin", wait(lambda: relay(ST1) is True, 12), str(ctl(ST1)))
    setbatt(30, ac=True, ch=True); time.sleep(4)
    cj = os.path.join(LOGS, "control", "cliff.json")
    check("learned margin saved for later cycles", os.path.exists(cj) and json.load(open(cj)).get("learned", 0) >= 10, open(cj).read() if os.path.exists(cj) else "missing")
    stop(d)

    print("== R4 normal discharge does NOT trigger the cliff guard")
    fresh("r4"); mset(ST1, relay=False); setbatt(60, ac=False, ch=False); d = daemon(); time.sleep(3)
    setbatt(59, ac=False, ch=False); time.sleep(3); setbatt(57, ac=False, ch=False); time.sleep(3)
    check("no BT-C211", "[BT-C211]" not in dlog())
    stop(d)

    print("== R5 logs ZIP")
    import zipfile
    fresh("r5"); d = daemon(); time.sleep(4); stop(d)
    open(os.path.join(LOGS, "secret_note.json"), "w").write('{"local_key": "ABCDEF0123456789"}')
    r = cli("logs-zip"); check("exit 0", r.returncode == 0, r.stdout + r.stderr)
    zs = [f for f in os.listdir(LOGS) if f.startswith("BatteryTelemetry_logs_") and f.endswith(".zip")]
    check("one zip, inside the logs folder", len(zs) == 1, str(zs))
    z = zipfile.ZipFile(os.path.join(LOGS, zs[0]))
    check("zip is valid", z.testzip() is None)
    names = z.namelist()
    check("contains daemon.log", "daemon.log" in names, str(names))
    check("text file with a key is included but masked", "secret_note.json" in names and b"****" in z.read("secret_note.json"))
    check("no key text anywhere", all(b"ABCDEF0123456789" not in z.read(n) for n in names))
    time.sleep(1.1); cli("logs-zip")
    z2 = [f for f in os.listdir(LOGS) if f.endswith(".zip")]
    z2n = zipfile.ZipFile(os.path.join(LOGS, sorted(z2)[-1])).namelist()
    check("second zip does not contain the first", len(z2) == 2 and not any(n.endswith(".zip") for n in z2n), str(z2n))
    check("nothing deleted", os.path.exists(os.path.join(LOGS, "daemon.log")))
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
print(f"\nRESULT: {ok} passed, {bad} failed   (workdir {W})"); sys.exit(1 if bad else 0)
