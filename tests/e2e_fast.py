#!/usr/bin/env python3
"""RESPONSE TIME of dashboard/tray commands with REALISTIC (slow) poll intervals: 30 s battery, 60 s keep-on plug.
Before v2.1.1 a hold or Apply waited for the next cycle (up to 60 s); the fast lane must act in a few seconds.
Run: python3 tests/e2e_fast.py [debug-exe]"""
import json, os, re, shutil, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_fast_")
BATT = os.path.join(W, "batt.txt"); ST1, ST2 = os.path.join(W, "p1.json"), os.path.join(W, "p2.json")
P1, P2, KEY = 17411, 17412, "0123456789abcdef"
ok = bad = 0; procs = []; LOGS = CFG = None

def check(n, c, extra=""):
    global ok, bad
    print(("  PASS " if c else "  FAIL ") + n + ("" if c or not extra else f"   [{extra}]"), flush=True); ok += bool(c); bad += (not c)
def setbatt(p, ac=True, ch=True): open(BATT, "w").write(f"{p} {int(ac)} {int(ch)} 0")
def mock(port, st, ver="3.5"):
    procs.append(subprocess.Popen([sys.executable, os.path.join(ROOT, "tools/tuya_mock.py"), "--version", ver, "--port", str(port), "--state", st], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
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
def cfg_text(logs, p2extra="poll_seconds = 60\nkeep_on = true", target=1):
    return f"""[DAEMON]
polling_interval_seconds = 30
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


def now_js():
    t = open(os.path.join(LOGS, "live_now.js"), errors="replace").read(); return json.loads(t[t.index("{"):t.rindex("}") + 1])
def req(i, sets, nonce=None):
    n = nonce or live()["nonce"]
    json.dump({"n": n, "id": i, "ts": int(time.time()), "set": sets}, open(os.path.join(LOGS, "control", "settings_request.json.t"), "w"))
    os.replace(os.path.join(LOGS, "control", "settings_request.json.t"), os.path.join(LOGS, "control", "settings_request.json"))

try:
    mock(P1, ST1); mock(P2, ST2); time.sleep(1.5)
    fresh("f1"); setbatt(50); d = daemon()
    check("first cycle published live.js", wait(lambda: os.path.exists(os.path.join(LOGS, "live.js")), 15))
    time.sleep(2)

    print("== F1 hold plug 2 OFF while its normal poll interval is 60 s: must switch within ~4 s")
    os.makedirs(os.path.join(LOGS, "control"), exist_ok=True)
    t0 = time.time(); cli("plug-hold", "2", "off")
    check("relay OFF quickly", wait(lambda: relay(ST2) is False, 8, 0.1), f"{time.time()-t0:.1f}s")
    dt = time.time() - t0; check("... in under 5 s (was up to 60 s)", dt < 5, f"{dt:.1f}s")
    check("status.json (tray) shows hold=off within 5 s", wait(lambda: any(p["hold"] == "off" for p in status()["plugs"] if p["index"] == 2), 5, 0.1))
    check("live_now.js shows hold=off within 6 s", wait(lambda: any(p["hold"] == "off" for p in now_js()["plugs"] if p["index"] == 2), 6, 0.1))

    print("== F2 back to automatic: keep-on re-enables within ~4 s")
    t0 = time.time(); cli("plug-hold", "2", "auto")
    check("relay ON again quickly", wait(lambda: relay(ST2) is True, 8, 0.1), f"{time.time()-t0:.1f}s")
    check("... in under 6 s", time.time() - t0 < 6, f"{time.time()-t0:.1f}s")

    print("== F3 settings request (what battery_tray --apply writes): applied and confirmed within a few seconds")
    t0 = time.time(); req(11, [["SMART_CHARGING_AUTOMATION.turn_off_above", "80"]])
    check("config.ini changed in <4 s", wait(lambda: "turn_off_above = 80" in open(CFG).read(), 6, 0.1), f"{time.time()-t0:.1f}s")
    check("live_now.js reports apply ok for id 11 in <6 s", wait(lambda: (now_js().get("apply") or {}).get("id") == 11 and now_js()["apply"].get("ok") is True, 6, 0.1), str(now_js().get("apply")))
    check("live.js also reports it", wait(lambda: (live().get("apply") or {}).get("id") == 11, 6, 0.1))
    req(12, [["SMART_CHARGING_AUTOMATION.turn_off_above", "81"]], nonce="0" * 32)
    check("wrong nonce still refused (fast lane did not weaken security)", wait(lambda: (now_js().get("apply") or {}).get("ok") is False, 6, 0.1) and "turn_off_above = 81" not in open(CFG).read())

    print("== F4 pulse file")
    a = now_js(); time.sleep(6.5); b = now_js()
    check("live_now.js refreshes about every 5 s", b["ts"] > a["ts"], f"{a['ts']}->{b['ts']}")
    check("same nonce as live.js", b["nonce"] == live()["nonce"])
    check("pulse tracks battery %", (setbatt(33), wait(lambda: now_js()["battery"]["pct"] == 33, 8, 0.2))[1])
    check("no keys/ids in live_now.js", "local_key" not in open(os.path.join(LOGS, "live_now.js")).read() and KEY not in open(os.path.join(LOGS, "live_now.js")).read())

    print("== F5 idle behaviour: no cycle storm")
    n0 = dlog().count("Config reloaded"); time.sleep(6)
    check("quiet when nothing changes", dlog().count("Config reloaded") == n0)
    check("no panics", "[BT-E901]" not in dlog())

    print("== F8 settings parity: hand edit of config.ini and CLI `config set` both apply within ~2-3 s")
    def cfgv(): return live()["settings"] if "settings" in live() else {}
    n0 = dlog().count("Config updated") + dlog().count("Config reloaded")
    txt = open(CFG).read()
    import re as _re
    new = _re.sub(r"(?m)^(turn_on_below\s*=\s*)\d+", lambda m: m.group(1) + "17", txt, count=1)
    t0 = time.time(); open(CFG, "w").write(new)
    check("hand edit noticed within 4 s", wait(lambda: dlog().count("Config updated") + dlog().count("Config reloaded") > n0, 4, 0.2), f"{time.time()-t0:.1f}s")
    n1 = dlog().count("Config updated") + dlog().count("Config reloaded")
    r = cli("config", "set", "CHARGE.turn_on_below", "16")
    t0 = time.time()
    check("CLI config set accepted", r.returncode == 0, r.stdout + r.stderr)
    check("CLI edit noticed within 4 s", wait(lambda: dlog().count("Config updated") + dlog().count("Config reloaded") > n1, 4, 0.2), f"{time.time()-t0:.1f}s")
    check("still no panics", "[BT-E901]" not in dlog())

    print("== F9 a BROKEN config.ini edit is rejected, reported to the dashboard (config_error), and cleared once fixed")
    good = open(CFG).read()
    open(CFG, "w").write(good.replace("turn_on_below = 16", "turn_on_below = 99").replace("turn_on_below = 17", "turn_on_below = 99"))
    check("config_error published in live_now.js within 6 s", wait(lambda: bool(now_js().get("config_error")), 6, 0.3), now_js().get("config_error"))
    check("daemon keeps running with the previous settings (BT-K301 logged)", "[BT-K301]" in dlog())
    open(CFG, "w").write(good)
    check("config_error cleared after the file is fixed", wait(lambda: not now_js().get("config_error"), 6, 0.3))

    print("== F6 hold -> automatic with a WEDGED smart-charging state machine (debug hook): the watchdog must still charge")
    stop(d)
    fresh("f6"); setbatt(50)
    d = subprocess.Popen([EXE, "run", "--config", CFG], env=dict(os.environ, BT_MOCK_BATTERY=BATT, BT_TEST_WEDGE_CHARGER="1"), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); procs.append(d)
    wait(lambda: os.path.exists(os.path.join(LOGS, "live.js")), 15); time.sleep(2)
    cli("plug-hold", "1", "off"); check("held OFF", wait(lambda: relay(ST1) is False, 8, 0.1))
    setbatt(12, ac=False, ch=False); cli("plug-hold", "1", "auto")
    t0 = time.time(); check("12 % on battery: charger switched ON by the watchdog although the state machine is wedged", wait(lambda: relay(ST1) is True, 40, 0.2), f"{time.time()-t0:.1f}s")
    check("with the state machine wedged it was the watchdog (BT-C209) that did it", "[BT-C209]" in dlog(), dlog()[-300:])
    mset(ST1, relay=False); setbatt(4, ac=False, ch=False)
    t0 = time.time(); check("4 % (emergency): ON again within 40 s even though debounce/backoff would block", wait(lambda: relay(ST1) is True, 40, 0.2), f"{time.time()-t0:.1f}s")
    check("BT-C209 watchdog logged for the wedged emergency case", "[BT-C209]" in dlog(), dlog()[-400:])
    n = dlog().count("[BT-C209]"); setbatt(12, ac=True, ch=True); mset(ST1, relay=False); time.sleep(8)
    check("on AC power the watchdog stays quiet", dlog().count("[BT-C209]") == n)
    stop(d)

    print("== F7 a switch thread that hangs is forgotten (BT-E905) and the plug works again")
    fresh("f7"); setbatt(50)
    d = subprocess.Popen([EXE, "run", "--config", CFG], env=dict(os.environ, BT_MOCK_BATTERY=BATT, BT_TEST_HANG_SWITCH_SECS="120", BT_TEST_SWITCH_WEDGE_SECS="6"), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); procs.append(d)
    wait(lambda: os.path.exists(os.path.join(LOGS, "live.js")), 15); time.sleep(2)
    cli("plug-hold", "1", "off")
    check("wedged switch detected and forgotten", wait(lambda: "[BT-E905]" in dlog(), 40, 0.5), dlog()[-300:])
    cli("plug-hold", "1", "auto"); setbatt(10, ac=False, ch=False)
    check("charger plug can be switched again after the wedge (ON at 10 %)", wait(lambda: relay(ST1) is True, 40, 0.5), dlog()[-300:])
    stop(d)
    stop(d)
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
print(f"\nRESULT: {ok} passed, {bad} failed   (workdir {W})"); sys.exit(1 if bad else 0)
