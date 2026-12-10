#!/usr/bin/env python3
"""MANUAL PLUG HOLD (tray/CLI/dashboard switch) against the REAL daemon and mock plugs.
Run: python3 tests/e2e_hold.py [debug-exe]"""
import json, os, re, shutil, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_hold_")
BATT = os.path.join(W, "batt.txt"); ST1, ST2 = os.path.join(W, "p1.json"), os.path.join(W, "p2.json")
P1, P2, KEY = 17311, 17312, "0123456789abcdef"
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

    print("== H1 hold the CHARGER plug OFF: smart charging must leave it alone (even at 10 %)")
    fresh("h1"); d = daemon(); time.sleep(3)
    r = cli("plug-hold", "1", "off"); check("CLI accepted", r.returncode == 0 and "held OFF" in r.stdout, r.stdout + r.stderr)
    check("plug 1 switched OFF right away", wait(lambda: relay(ST1) is False, 10))
    n = len(ctl(ST1)); setbatt(10, ac=False, ch=False); time.sleep(10)
    check("no further commands at 10 % (smart charging ignores a held plug)", len(ctl(ST1)) == n and relay(ST1) is False, str(ctl(ST1)))
    check("BT-I004 logged", "[BT-I004]" in dlog())
    check("status.json shows hold=off", wait(lambda: any(p["hold"] == "off" for p in status()["plugs"] if p["index"] == 1), 8), str(status()["plugs"]))
    check("live.js shows hold=off", any(p["hold"] == "off" for p in live()["plugs"] if p["index"] == 1))
    setbatt(4, ac=False, ch=False); time.sleep(5)
    check("critical battery + held OFF => alert (not an override)", "held OFF" in alert() and relay(ST1) is False, alert()[-250:])
    cli("plug-hold", "1", "auto")
    check("back to automatic: smart charging turns it ON at 4 %", wait(lambda: relay(ST1) is True, 12), str(ctl(ST1)))
    check("status hold=auto again", wait(lambda: all(p["hold"] == "auto" for p in status()["plugs"]), 8))
    stop(d)

    print("== H2 hold the charger plug ON: not switched OFF at 90 %")
    fresh("h2"); setbatt(50); d = daemon(); time.sleep(3)
    cli("plug-hold", "1", "on"); setbatt(90, ac=True, ch=True); time.sleep(10)
    check("stays ON at 90 %", relay(ST1) is True and not any(e.get("on") is False for e in ctl(ST1)), str(ctl(ST1)))
    cli("plug-hold", "1", "auto")
    check("automatic again: switched OFF at 90 % (>= 75)", wait(lambda: relay(ST1) is False, 14), str(ctl(ST1)))
    stop(d)

    print("== H3 hold the keep-on plug OFF: keep-on must not re-enable it; auto => it does")
    fresh("h3"); d = daemon(); time.sleep(3)
    cli("plug-hold", "2", "off")
    check("plug 2 turned OFF", wait(lambda: relay(ST2) is False, 10))
    time.sleep(14)
    check("still OFF after 14 s (keep-on stands down)", relay(ST2) is False)
    check("no BT-C204 while held", "[BT-C204]" not in dlog())
    cli("plug-hold", "2", "auto")
    check("keep-on re-enables after release", wait(lambda: relay(ST2) is True, 14))
    stop(d)

    print("== H4 external flip of a held plug is corrected (BT-C207)")
    fresh("h4"); d = daemon(); time.sleep(3)
    cli("plug-hold", "2", "off"); wait(lambda: relay(ST2) is False, 10); time.sleep(1)
    mset(ST2, relay=True)
    check("held state restored", wait(lambda: relay(ST2) is False, 14))
    check("BT-C207 logged", "[BT-C207]" in dlog())
    stop(d)

    print("== H5 hold survives a daemon restart; holds and keepon pause do not clobber each other")
    fresh("h5"); d = daemon(); time.sleep(3)
    cli("plug-hold", "2", "off"); wait(lambda: relay(ST2) is False, 10)
    cli("keepon", "pause", "5")
    c = json.load(open(os.path.join(LOGS, "control", "control.json")))
    check("control.json keeps hold2 and the pause", c.get("hold2") == "off" and c.get("keep_on_pause_until", 0) > 0, str(c))
    cli("keepon", "resume")
    c = json.load(open(os.path.join(LOGS, "control", "control.json")))
    check("resume keeps the hold", c.get("hold2") == "off", str(c))
    stop(d); mset(ST2, relay=True)
    d = daemon()
    check("after restart the held state is applied again", wait(lambda: relay(ST2) is False, 15))
    out = cli("plug-hold", "status").stdout
    check("status command lists the hold", "HELD OFF" in out and "automatic" in out, out)
    stop(d)

    print("== H6 hold via the dashboard settings channel (CONTROL.* pseudo-keys, nonce protected)")
    fresh("h6"); d = daemon(); time.sleep(3)
    nonce = live()["nonce"]
    def req(i, sets, n=None):
        json.dump({"n": n or nonce, "id": i, "ts": int(time.time()), "set": sets}, open(os.path.join(LOGS, "control", "settings_request.json"), "w"))
    os.makedirs(os.path.join(LOGS, "control"), exist_ok=True)
    req(1, [["CONTROL.plug2_hold", "off"]])
    check("plug 2 held OFF through the request", wait(lambda: relay(ST2) is False, 12), str(live().get("apply")))
    check("apply result ok", wait(lambda: live().get("apply", {}).get("ok") is True, 8), str(live().get("apply")))
    check("config.ini untouched (no CONTROL key written)", "CONTROL" not in open(CFG).read() and "plug2_hold" not in open(CFG).read())
    req(2, [["CONTROL.plug2_hold", "maybe"]]); time.sleep(4)
    check("invalid value refused", live().get("apply", {}).get("ok") is False and relay(ST2) is False, str(live().get("apply")))
    req(3, [["CONTROL.plug2_hold", "auto"]], n="wrongnonce"); time.sleep(4)
    check("wrong nonce refused, hold unchanged", live().get("apply", {}).get("ok") is False and relay(ST2) is False)
    req(4, [["CONTROL.plug2_hold", "auto"]])
    check("auto via request releases it (keep-on turns it ON)", wait(lambda: relay(ST2) is True, 15))
    stop(d)

    print("== H7 bad CLI usage")
    fresh("h7")
    check("plug 3 rejected", cli("plug-hold", "3", "on").returncode != 0)
    check("bad mode rejected", cli("plug-hold", "1", "maybe").returncode != 0)
    check("no args = status, exit 0", cli("plug-hold").returncode == 0)
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
print(f"\nRESULT: {ok} passed, {bad} failed   (workdir {W})"); sys.exit(1 if bad else 0)
