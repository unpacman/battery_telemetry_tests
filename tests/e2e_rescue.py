#!/usr/bin/env python3
"""v2.2.2 LAN rescue: a plug that moved to another address is found (scan + device id/key identification), used, and a
wrong-key device is never adopted or commanded.  Run: python3 tests/e2e_rescue.py [debug-exe]"""
import json, os, re, shutil, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_rescue_")
BATT = os.path.join(W, "batt.txt"); ST1, ST2 = os.path.join(W, "p1.json"), os.path.join(W, "p2.json")
P1, P2, KEY = 17341, 17342, "0123456789abcdef"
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
    p = subprocess.Popen([EXE, "run", "--config", CFG], env=dict(os.environ, BT_MOCK_BATTERY=BATT, BT_TEST_RESCUE_HOSTS="127.0.0.1", BT_TEST_RESCUE_AFTER="4", BT_TEST_RESCUE_EVERY="8"), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); procs.append(p); return p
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

    print("== L1 plug 1 configured at the wrong address (127.0.0.2); it really lives at 127.0.0.1")
    fresh("l1"); t = open(CFG).read().replace("ip_address = 127.0.0.1", "ip_address = 127.0.0.2", 1); open(CFG, "w").write(t)
    mset(ST1, relay=False); setbatt(10, ac=False, ch=False); d = daemon()
    check("BT-N306 'found' logged", wait(lambda: "found at 127.0.0.1 instead of the configured 127.0.0.2" in dlog(), 40), dlog()[-600:])
    check("charger switched ON at 10 % through the rescued address", wait(lambda: relay(ST1) is True, 40), str(ctl(ST1)))
    check("plug 2 untouched (no commands)", len(ctl(ST2)) == 0, str(ctl(ST2)))
    check("config.ini not rewritten", "127.0.0.2" in open(CFG).read())
    check("alert pushed", "plug address changed" in open(os.path.join(LOGS, "alerts.jsonl")).read())
    stop(d)

    print("== L2 a device that answers on the port but has the WRONG key is never adopted or commanded")
    fresh("l2"); t = open(CFG).read().replace("ip_address = 127.0.0.1", "ip_address = 127.0.0.2", 1).replace("local_key = " + KEY, "local_key = ZZZZZZZZZZZZZZZZ", 1); open(CFG, "w").write(t)
    mset(ST1, relay=False); setbatt(10, ac=False, ch=False); d = daemon(); time.sleep(25)
    check("not adopted", "found at" not in dlog())
    check("'was not found' logged", "was not found on the" in dlog(), dlog()[-500:])
    check("the mock plug got no control command", len(ctl(ST1)) == 0 and relay(ST1) is False, str(ctl(ST1)))
    stop(d)

    print("== L3 plug_rescue = false disables it")
    fresh("l3"); t = open(CFG).read().replace("ip_address = 127.0.0.1", "ip_address = 127.0.0.2", 1).replace("[ARCHIVAL]", "[NETWORK]\nplug_rescue = false\n[ARCHIVAL]"); open(CFG, "w").write(t)
    mset(ST1, relay=False); setbatt(50, ac=False, ch=False); d = daemon(); time.sleep(15)
    check("no rescue activity", "[BT-N306]" not in dlog(), dlog()[-300:])
    stop(d)
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
print(f"\nRESULT: {ok} passed, {bad} failed   (workdir {W})"); sys.exit(1 if bad else 0)
