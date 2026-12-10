#!/usr/bin/env python3
"""v2.4 Always-On Socket recovery + engine/disk isolation, against the REAL daemon and mock plugs (loopback only).
Run: python3 tests/e2e_alwayson.py [debug-exe]

A1 keep_on line missing -> plug 2 is always-on by default (and the charger plug is not)
A2 plug unreachable with relay OFF after it returns (power cut) -> restored within one backoff step, no reconnect storm
A3 a restore is verified by a fast re-poll (≈10 s, not the 60 s interval)
A4 plug acks but never switches -> attempts back off (bounded count), BT-C205 alert exactly once
A5 manual hold OFF is respected for its whole duration; back to automatic -> restored within seconds
A6 the log drive hangs (disk thread stalled 25 s) -> the Always-On Socket AND smart charging still act; BT-S406 logged
"""
import json, os, shutil, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_ao_")
BATT = os.path.join(W, "batt.txt"); ST1, ST2 = os.path.join(W, "p1.json"), os.path.join(W, "p2.json")
P1, P2, KEY = 17401, 17402, "0123456789abcdef"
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
def conns(st): return [e for e in mlog(st) if e["ev"] in ("query", "control", "connect", "drop")]
def relay(st): return json.load(open(st))["relay"]
def wait(c, t=20, s=0.2):
    end = time.time() + t
    while time.time() < end:
        if c(): return True
        time.sleep(s)
    return c()

def cfg_text(logs, p2extra):
    return f"""[DAEMON]
polling_interval_seconds = 1
flush_interval_minutes = 0
log_directory = {logs}
status_log_interval_minutes = 0
plug_poll_budget_ms = 2500
[SMART_PLUG_1]
enabled = true
name = Charger
ip_address = 127.0.0.1
port = {P1}
device_id = mockdevice0001
local_key = {KEY}
protocol_version = 3.5
timeout_seconds = 1.0
poll_seconds = 5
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
[NETWORK]
wait_for_lan = false
plug_rescue = false
[BACKFILL]
enabled = false
[ARCHIVAL]
auto_archive = false
"""
def fresh(name, p2extra="poll_seconds = 60\nkeep_on = true"):
    global LOGS, CFG
    d = os.path.join(W, name); shutil.rmtree(d, ignore_errors=True); os.makedirs(d); LOGS = os.path.join(d, "logs"); os.makedirs(LOGS)
    CFG = os.path.join(d, "config.ini"); open(CFG, "w").write(cfg_text(LOGS, p2extra))
    for st in (ST1, ST2):
        for f in (st, st + ".log"):
            if os.path.exists(f): os.remove(f)
        json.dump({"relay": True, "mode": "normal", "delay": 0, "metered": True, "wrapper": False}, open(st, "w"))
    setbatt(50)
def daemon(**env):
    p = subprocess.Popen([EXE, "run", "--config", CFG], env=dict(os.environ, BT_MOCK_BATTERY=BATT, **env), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); procs.append(p); return p
def stop(p):
    open(os.path.join(LOGS, "STOP"), "w").close()
    try: p.wait(15); return True
    except subprocess.TimeoutExpired: p.kill(); return False
def dlog():
    try: return open(os.path.join(LOGS, "daemon.log"), errors="replace").read()
    except FileNotFoundError: return ""
def cli(*a): return subprocess.run([EXE, *a, "--config", CFG], capture_output=True, text=True, timeout=30)

try:
    mock(P1, ST1); mock(P2, ST2); time.sleep(1.5)

    print("== A1 no keep_on line -> plug 2 is the Always-On Socket by default")
    fresh("a1", p2extra="poll_seconds = 60")
    r = cli("check-config"); check("config accepted", r.returncode == 0, r.stderr)
    d = daemon(); time.sleep(4)
    check("banner shows KEEP-ON for plug 2 only", "KEEP-ON" in dlog() and dlog().count("KEEP-ON") == 1, dlog()[-400:])
    mset(ST2, relay=False)
    # plug 2 is polled every 60 s: force the next poll via the dashboard's poll-now request (as a user would)
    open(os.path.join(LOGS, "control", "poll_now.req"), "w").close() if os.path.isdir(os.path.join(LOGS, "control")) else None
    check("restored by default enforcement", wait(lambda: relay(ST2) is True, 70), str(ctl(ST2)))
    check("charger plug 1 untouched", not ctl(ST1))
    st = json.load(open(os.path.join(LOGS, "status.json")))
    check("status.json reports always_on state for plug 2", any(p.get("index") == 2 and p.get("always_on") in ("on", "restoring") for p in st["plugs"]), str(st["plugs"]))
    stop(d)

    print("== A2 power cut: unreachable 20 s, comes back OFF -> restored within one backoff step, no storm")
    fresh("a2"); d = daemon(); time.sleep(4)
    mset(ST2, mode="drop", relay=False); t_down = time.time()
    open(os.path.join(LOGS, "control", "poll_now.req"), "w").close()   # the outage is noticed at once (interval is 60 s)
    n0 = len(mlog(ST2)); time.sleep(20)
    attempts = len(mlog(ST2)) - n0
    check("reconnect attempts while down are bounded (≤ 4 in 20 s)", attempts <= 4, str(attempts))
    mset(ST2, mode="normal"); t_up = time.time()
    check("restored ON after it came back", wait(lambda: relay(ST2) is True, 60), str(ctl(ST2)))
    dt = time.time() - t_up
    check(f"restored within 35 s of coming back (old: up to 60 s) — took {dt:.0f} s", dt <= 35)
    check("BT-C213 back-online logged", "[BT-C213]" in dlog(), dlog()[-600:])
    check("exactly one control command for the restore", len(ctl(ST2)) == 1, str(len(ctl(ST2))))
    stop(d)

    print("== A3 a restore is verified by a fast re-poll")
    fresh("a3"); d = daemon(); time.sleep(4)
    mset(ST2, relay=False)
    open(os.path.join(LOGS, "control", "poll_now.req"), "w").close()
    check("restored", wait(lambda: relay(ST2) is True, 15))
    t_r = time.time(); q0 = len([e for e in mlog(ST2) if e["ev"] == "query"])
    check("verify poll within 15 s (interval is 60 s)", wait(lambda: len([e for e in mlog(ST2) if e["ev"] == "query"]) > q0, 15))
    # the verify poll catches a plug switched straight back off
    mset(ST2, relay=False)
    open(os.path.join(LOGS, "control", "poll_now.req"), "w").close()
    check("second restore", wait(lambda: relay(ST2) is True and len(ctl(ST2)) >= 2, 20), str(len(ctl(ST2))))
    stop(d)

    print("== A4 plug acks but never switches -> backoff, alert once")
    fresh("a4", p2extra="poll_seconds = 5\nkeep_on = true"); d = daemon(); time.sleep(3)
    mset(ST2, relay=False, mode="ignore")
    time.sleep(90)
    n = len(ctl(ST2))
    # old behaviour: a switch (2 tries) at every 5 s poll = ~30+ commands in 90 s; now first 3 at polls, then 15/30/60 s
    check(f"switch attempts are bounded by the backoff ({n} control commands in 90 s)", 3 <= n <= 16, str(n))
    al = open(os.path.join(LOGS, "alerts.jsonl")).read() if os.path.exists(os.path.join(LOGS, "alerts.jsonl")) else ""
    check("BT-C205 alert raised exactly once", al.count("BT-C205") == 1, al[-500:])
    check("charger plug 1 untouched", not ctl(ST1))
    stop(d)

    print("== A5 manual hold OFF respected; automatic restores at once")
    fresh("a5", p2extra="poll_seconds = 5\nkeep_on = true"); d = daemon(); time.sleep(3)
    r = cli("plug-hold", "2", "off"); check("hold OFF accepted", r.returncode == 0, r.stdout + r.stderr)
    check("held OFF switched off", wait(lambda: relay(ST2) is False, 10))
    time.sleep(15)
    check("stays OFF for the whole hold (no keep-on fight)", relay(ST2) is False and len(ctl(ST2)) == 1, str(len(ctl(ST2))))
    t0 = time.time(); r = cli("plug-hold", "2", "auto")
    check("back to automatic -> restored within 8 s", wait(lambda: relay(ST2) is True, 8), f"{time.time()-t0:.1f}s")
    stop(d)

    print("== A6 log drive hangs: Always-On and smart charging keep working")
    fresh("a6", p2extra="poll_seconds = 5\nkeep_on = true")
    d = daemon(BT_TEST_DISK_STALL="6:25", BT_TEST_DISK_STUCK_SECS="8"); time.sleep(9)  # disk thread hangs from ~6 s to ~31 s
    sz = os.path.getsize(os.path.join(LOGS, "status.json")) if os.path.exists(os.path.join(LOGS, "status.json")) else 0
    mset(ST2, relay=False)
    check("Always-On restored while the disk is hung", wait(lambda: relay(ST2) is True, 12), str(ctl(ST2)))
    mset(ST1, relay=False); setbatt(10, ac=False, ch=False)
    check("charger switched ON while the disk is hung", wait(lambda: relay(ST1) is True, 15), str(ctl(ST1)))
    t_status = os.path.getmtime(os.path.join(LOGS, "status.json"))
    check("status.json was indeed not being written (disk really stalled)", time.time() - t_status >= 5, f"{time.time()-t_status:.0f}s")
    check("BT-S406 logged once the stall passed the limit", wait(lambda: "[BT-S406]" in dlog(), 30), dlog()[-500:])
    check("disk recovers and BT-S406 recovery logged", wait(lambda: dlog().count("[BT-S406]") >= 2, 40), dlog()[-500:])
    check("daemon still alive", d.poll() is None)
    check("clean stop", stop(d))
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
    print(f"\n{ok} passed, {bad} failed")
    shutil.rmtree(W, ignore_errors=True)
    sys.exit(1 if bad else 0)
