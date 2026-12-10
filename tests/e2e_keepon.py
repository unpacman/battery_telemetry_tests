#!/usr/bin/env python3
"""Always-on (keep_on) + per-plug poll interval, against the REAL daemon and mock plugs.
Run: python3 tests/e2e_keepon.py [debug-exe]"""
import json, os, re, shutil, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_ko_")
BATT = os.path.join(W, "batt.txt"); ST1, ST2 = os.path.join(W, "p1.json"), os.path.join(W, "p2.json")
P1, P2, KEY = 17301, 17302, "0123456789abcdef"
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

try:
    mock(P1, ST1); mock(P2, ST2); time.sleep(1.5)

    print("== K1 per-plug interval: plug2 every 5 s while plug1 every 1 s; relay ON is left alone")
    fresh("k1"); d = daemon(); time.sleep(16)
    n1, n2 = len(qry(ST1)), len(qry(ST2))
    check("plug 1 polled about every second", n1 >= 12, str(n1))
    check("plug 2 polled about every 5 s (3..5 polls in 16 s)", 3 <= n2 <= 5, str(n2))
    check("no control commands while relay is ON", not ctl(ST2))
    check("banner announces KEEP-ON + interval", "KEEP-ON" in dlog() and "every 5s" in dlog())
    stop(d)
    nb = sum(os.path.getsize(os.path.join(LOGS, f)) // 6 for f in os.listdir(LOGS) if f.startswith("battery_") and f.endswith(".bin"))
    check("battery records stay at the 1 s global cadence (16 s run -> 12..20 records)", 12 <= nb <= 20, str(nb))

    print("== K2 relay found OFF -> switched ON within one poll, exactly once")
    fresh("k2"); d = daemon(); time.sleep(3)
    t0 = time.time(); mset(ST2, relay=False)
    check("turned back ON within 10 s", wait(lambda: len(ctl(ST2)) >= 1 and json.load(open(ST2))["relay"] is True, 10), str(ctl(ST2)))
    dt = time.time() - t0; time.sleep(8)
    check("exactly one control command", len(ctl(ST2)) == 1, str(len(ctl(ST2))))
    check("BT-C204 logged", "[BT-C204]" in dlog())
    check("charger plug 1 never touched by keep-on", not ctl(ST1))
    stop(d)

    print("== K3 pause / resume via CLI (control.json)")
    fresh("k3"); d = daemon(); time.sleep(3)
    r = cli("keepon", "pause", "5"); check("pause accepted", r.returncode == 0 and "paused" in r.stdout.lower(), r.stdout + r.stderr)
    time.sleep(2); mset(ST2, relay=False); time.sleep(13)
    check("stays OFF while paused", json.load(open(ST2))["relay"] is False and not ctl(ST2))
    check("pause logged BT-I003", "[BT-I003]" in dlog())
    check("status shows PAUSED", "PAUSED" in cli("keepon", "status").stdout)
    cli("keepon", "resume")
    check("re-enabled after resume", wait(lambda: json.load(open(ST2))["relay"] is True, 12))
    check("bad pause args rejected", cli("keepon", "pause", "abc").returncode != 0 and cli("keepon", "pause", "0").returncode != 0)
    stop(d)

    print("== K4 flapping (something keeps switching it OFF) -> alert BT-C206, enforcement continues")
    fresh("k4", p2extra="poll_seconds = 5\nkeep_on = true"); d = daemon(); time.sleep(2)
    for i in range(5):
        mset(ST2, relay=False); wait(lambda: json.load(open(ST2))["relay"] is True, 9); time.sleep(0.3)
    a = open(os.path.join(LOGS, "ALERT.txt")).read() if os.path.exists(os.path.join(LOGS, "ALERT.txt")) else ""
    check("flap alert raised with BT-C206", "BT-C206" in a, a[-200:])
    check("still enforcing (relay ON)", json.load(open(ST2))["relay"] is True)
    stop(d)

    print("== K5 plug 2 offline then back: no crash, enforced after recovery, charging unaffected")
    fresh("k5"); d = daemon(); time.sleep(3)
    mset(ST2, mode="drop", relay=False); time.sleep(8)
    mset(ST1, relay=False); setbatt(10, ac=False, ch=False)
    check("charger plug 1 switches ON at 10% while plug 2 is down", wait(lambda: len(ctl(ST1)) >= 1, 10), str(ctl(ST1)))
    check("daemon alive", d.poll() is None)
    mset(ST2, mode="normal")
    check("plug 2 enforced ON after it returns", wait(lambda: json.load(open(ST2))["relay"] is True, 12))
    check("offline/online logged", "unreachable" in dlog() and "back online" in dlog())
    stop(d)

    print("== K6 plug ignores ON commands -> BT-C205, alert after 3, daemon healthy, self-recovers")
    fresh("k6"); d = daemon(); time.sleep(2)
    mset(ST2, mode="ignore", relay=False); time.sleep(20)
    check("BT-C205 logged", "[BT-C205]" in dlog())
    a = open(os.path.join(LOGS, "ALERT.txt")).read() if os.path.exists(os.path.join(LOGS, "ALERT.txt")) else ""
    check("alert after repeated failures", "BT-C205" in a, a[-200:])
    check("bounded command rate (<= 12 in 20 s)", len(ctl(ST2)) <= 12, str(len(ctl(ST2))))
    mset(ST2, mode="normal")
    check("self-recovers when plug obeys again", wait(lambda: json.load(open(ST2))["relay"] is True, 12))
    check("daemon alive", d.poll() is None); stop(d)

    print("== K7 config safety")
    fresh("k7", p2extra="keep_on = true\npoll_seconds = 60", target=2)
    r = cli("check-config"); check("keep_on on the charger target is rejected with BT-K304", r.returncode != 0 and "BT-K304" in (r.stdout + r.stderr), r.stdout + r.stderr)
    fresh("k7b", p2extra="keep_on = true\npoll_seconds = 1")
    d = daemon(); time.sleep(3); stop(d)
    check("poll_seconds = 1 is clamped to 5 (banner)", "every 5s" in dlog(), dlog()[-300:])
    fresh("k7c", p2extra="keep_on = true\npoll_seconds = 5"); d = daemon(); time.sleep(2)
    # live reload of an invalid edit must not disturb running enforcement
    open(CFG, "a").write("\n[SMART_CHARGING_AUTOMATION]\ntarget_plug = 2\n")
    time.sleep(4); mset(ST2, relay=False)
    check("running daemon keeps enforcing after a rejected (conflicting) live edit", wait(lambda: json.load(open(ST2))["relay"] is True, 12))
    check("rejection logged", "BT-K304" in dlog() or "rejected" in dlog().lower(), dlog()[-300:])
    stop(d)
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
print(f"\nRESULT: {ok} passed, {bad} failed   (workdir {W})"); sys.exit(1 if bad else 0)
