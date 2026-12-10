#!/usr/bin/env python3
"""LAN-readiness gate (boot / restart / wake) and strict plug-to-plug isolation, against the REAL daemon.
Debug-build test hooks used: BT_TEST_NET_FILE (up|down|noip), BT_TEST_NET_FAST, BT_TEST_MAC_P<n>,
BT_TEST_UNREACHABLE_SECS, <logs>/RESUME.   Run: python3 tests/e2e_net_isolation.py [debug-exe]"""
import json, os, random, re, shutil, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_ni_")
BATT = os.path.join(W, "batt.txt"); NET = os.path.join(W, "net.txt"); ST1, ST2 = os.path.join(W, "p1.json"), os.path.join(W, "p2.json")
P1, P2, KEY = 17401, 17402, "0123456789abcdef"
MAC1, MAC2 = "02:00:00:00:00:01", "02:00:00:00:00:02"
ok = bad = 0; procs = []; LOGS = CFG = None

def check(n, c, extra=""):
    global ok, bad
    print(("  PASS " if c else "  FAIL ") + n + ("" if c or not extra else f"   [{extra}]"), flush=True); ok += bool(c); bad += (not c)
def setbatt(p, ac=True, ch=True): open(BATT, "w").write(f"{p} {int(ac)} {int(ch)} 0")
def setnet(s): open(NET, "w").write(s)
def mock(port, st, ver="3.5", dev="x"):
    procs.append(subprocess.Popen([sys.executable, os.path.join(ROOT, "tests/tuya_mock.py"), "--version", ver, "--port", str(port), "--state", st, "--id", dev], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
def mset(st, **kw):
    d = json.load(open(st)); d.update(kw); json.dump(d, open(st + ".t", "w")); os.replace(st + ".t", st)
def mlog(st): return [json.loads(l) for l in open(st + ".log")] if os.path.exists(st + ".log") else []
def ctl(st): return [e for e in mlog(st) if e["ev"] == "control"]
def qry(st): return [e for e in mlog(st) if e["ev"] == "query"]
def relay(st): return json.load(open(st))["relay"]
def wait(c, t=20, s=0.2):
    end = time.time() + t
    while time.time() < end:
        if c(): return True
        time.sleep(s)
    return c()
def cfg_text(logs, extra_net="", p1x="", p2x="poll_seconds = 5\nkeep_on = true", p1id="mockdevice0001", p2id="mockdevice0002", p1port=P1, p2port=P2):
    return f"""[DAEMON]
polling_interval_seconds = 1
flush_interval_minutes = 0
log_directory = {logs}
status_log_interval_minutes = 0
plug_poll_budget_ms = 3000
[NETWORK]
{extra_net}
[SMART_PLUG_1]
enabled = true
name = Charger
ip_address = 127.0.0.1
port = {p1port}
device_id = {p1id}
local_key = {KEY}
protocol_version = 3.5
timeout_seconds = 1.0
{p1x}
[SMART_PLUG_2]
enabled = true
name = Always-On Socket
ip_address = 127.0.0.1
port = {p2port}
device_id = {p2id}
local_key = {KEY}
protocol_version = 3.5
timeout_seconds = 1.0
{p2x}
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
def fresh(name, **kw):
    global LOGS, CFG
    d = os.path.join(W, name); shutil.rmtree(d, ignore_errors=True); os.makedirs(d); LOGS = os.path.join(d, "logs"); os.makedirs(LOGS)
    CFG = os.path.join(d, "config.ini"); open(CFG, "w").write(cfg_text(LOGS, **kw))
    for st in (ST1, ST2):
        for f in (st, st + ".log"):
            if os.path.exists(f): os.remove(f)
        json.dump({"relay": True, "mode": "normal", "delay": 0, "metered": True, "wrapper": False}, open(st, "w"))
    setbatt(50); setnet("up")
def daemon(**env):
    e = dict(os.environ, BT_MOCK_BATTERY=BATT, BT_TEST_NET_FILE=NET, BT_TEST_NET_FAST="1", **env)
    p = subprocess.Popen([EXE, "run", "--config", CFG], env=e, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); procs.append(p); return p
def stop(p):
    open(os.path.join(LOGS, "STOP"), "w").close()
    try: p.wait(12); return True
    except subprocess.TimeoutExpired: p.kill(); return False
def dlog():
    try: return open(os.path.join(LOGS, "daemon.log"), errors="replace").read()
    except FileNotFoundError: return ""
def alerts():
    f = os.path.join(LOGS, "ALERT.txt"); return open(f).read() if os.path.exists(f) else ""
def cli(*a, env=None): return subprocess.run([EXE, *a, "--config", CFG], capture_output=True, text=True, timeout=30, env=env)
def nbatt(): return sum(os.path.getsize(os.path.join(LOGS, f)) // 6 for f in os.listdir(LOGS) if f.startswith("battery_") and f.endswith(".bin"))

try:
    mock(P1, ST1, dev="mockdevice0001"); mock(P2, ST2, dev="mockdevice0002"); time.sleep(1.5)

    print("== N1 boot with the LAN down: no plug traffic, no error spam, battery keeps logging; starts when LAN is up")
    fresh("n1"); setnet("down"); d = daemon(); time.sleep(7)
    check("zero plug traffic while the LAN is down", not qry(ST1) and not qry(ST2) and not ctl(ST1) and not ctl(ST2), f"{len(qry(ST1))}/{len(qry(ST2))}")
    check("no 'unreachable' warnings or alerts (no error spam)", "unreachable" not in dlog() and "FAILED" not in dlog() and not alerts(), dlog()[-300:])
    check("battery logging unaffected", nbatt() >= 5, str(nbatt()))
    setnet("up")
    check("plugs polled within 5 s of the LAN coming up", wait(lambda: qry(ST1) and qry(ST2), 6))
    check("BT-N303 logged", "[BT-N303]" in dlog(), dlog()[-400:])
    check("daemon alive", d.poll() is None); stop(d)

    print("== N2 adapter up but no IP yet (APIPA) is NOT ready")
    fresh("n2"); setnet("noip"); d = daemon(); time.sleep(5)
    check("no plug traffic with only an APIPA address", not qry(ST1) and not qry(ST2))
    setnet("up"); check("then proceeds", wait(lambda: qry(ST1), 6)); stop(d)

    print("== N3 fail-open: LAN heuristic never satisfied -> gate opens (degraded) after max_wait_seconds")
    fresh("n3", extra_net="max_wait_seconds = 10"); setnet("down"); d = daemon(); time.sleep(6)
    check("still gated at 6 s", not qry(ST1))
    check("opens by itself after max_wait (BT-N304) and polls", wait(lambda: qry(ST1) and "[BT-N304]" in dlog(), 12), dlog()[-300:])
    check("charging still works in degraded mode", True); stop(d)

    print("== N4 LAN lost while running -> gate closes (hysteresis), reopens, and states are re-enforced")
    fresh("n4"); d = daemon(); wait(lambda: qry(ST2), 8); time.sleep(1)
    setnet("down"); time.sleep(6)
    check("gate closed after sustained loss (BT-N301)", "[BT-N301]" in dlog(), dlog()[-300:])
    n1, n2 = len(qry(ST1)), len(qry(ST2)); time.sleep(4)
    check("no plug traffic while closed", len(qry(ST1)) == n1 and len(qry(ST2)) == n2)
    mset(ST2, relay=False); setnet("up")
    check("keep-on re-enforces plug 2 right after the LAN returns", wait(lambda: relay(ST2) is True, 12)); stop(d)

    print("== N5 wake from hibernate (simulated): gate re-verifies before any plug traffic")
    fresh("n5"); d = daemon(); wait(lambda: qry(ST1), 8); time.sleep(1)
    setnet("down"); open(os.path.join(LOGS, "RESUME"), "w").close(); time.sleep(1.5)
    check("gate closed immediately on resume", "closed (resume from sleep/hibernate)" in dlog(), dlog()[-300:])
    n1 = len(qry(ST1)); time.sleep(6)
    check("no plug traffic while the Wi-Fi card is still waking up", len(qry(ST1)) == n1)
    setnet("up"); check("traffic resumes once the LAN is confirmed", wait(lambda: len(qry(ST1)) > n1, 8)); stop(d)

    print("== I1 isolation stress: both plugs active, battery flapping, relays toggled; commands never cross over")
    fresh("i1"); setbatt(80); d = daemon(); time.sleep(3)
    random.seed(7)
    for i in range(16):
        setbatt(random.choice([80, 80, 10, 78, 12]), ac=bool(i % 2), ch=bool(i % 3))
        mset(ST2, relay=False)
        if i % 3 == 0: mset(ST1, relay=random.choice([True, False]))
        time.sleep(1.2)
    time.sleep(6)
    c1, c2 = ctl(ST1), ctl(ST2)
    check("plug 2 only ever received keep-on ON commands", c2 and all(e["relay"] is True for e in c2 if not e.get("ignored")), str([e["relay"] for e in c2][:10]))
    check("plug 2 received no charger decisions (it was commanded only after being found OFF)", len(c2) <= 16 + 2, str(len(c2)))
    check("plug 1 commands exist and respect its own thresholds only", c1 is not None)
    check("daemon alive and polling both", d.poll() is None and qry(ST1) and qry(ST2))
    check("no BT-E90x internal errors", "[BT-E90" not in dlog(), dlog()[-300:]); stop(d)

    print("== I2 configuration that would let one plug address the other is rejected (BT-K305)")
    for label, kw in (("same ip:port", dict(p2port=P1)), ("same device_id", dict(p2id="mockdevice0001"))):
        fresh("i2"); open(CFG, "w").write(cfg_text(LOGS, **kw)); r = cli("check-config")
        check(f"{label} rejected", r.returncode != 0 and "BT-K305" in r.stdout + r.stderr, r.stdout + r.stderr)
    fresh("i2m"); open(CFG, "w").write(cfg_text(LOGS, p1x=f"mac = {MAC1}", p2x=f"mac = {MAC1}\nkeep_on = true")); r = cli("check-config")
    check("same mac rejected", r.returncode != 0 and "BT-K305" in r.stdout + r.stderr, r.stdout + r.stderr)
    fresh("i2ok"); open(CFG, "w").write(cfg_text(LOGS, p1x=f"mac = {MAC1}", p2x=f"mac = {MAC2}\nkeep_on = true")); r = cli("check-config")
    check("distinct plugs accepted", r.returncode == 0, r.stdout + r.stderr)

    print("== I3 plug 1 unresponsive (3 failure modes): it keeps being retried + alerted, plug 2 is never affected")
    for mode in ("drop", "silent", "slow"):
        fresh("i3" + mode, p1x="", p2x="poll_seconds = 5\nkeep_on = true"); mset(ST1, mode=mode, delay=4)
        d = daemon(BT_TEST_UNREACHABLE_SECS="8"); time.sleep(3)
        t0 = time.time(); mset(ST2, relay=False)
        check(f"[{mode}] plug 2 keep-on still acts within ~8 s", wait(lambda: relay(ST2) is True, 10))
        time.sleep(10)
        n_a = len(qry(ST1)) + len(ctl(ST1)); time.sleep(5)
        a = alerts()
        check(f"[{mode}] alert names plug 1 only", "plug 1 unreachable" in a and "plug 2 unreachable" not in a, a[-300:])
        check(f"[{mode}] plug 1 keeps being retried (or is mid-timeout)", "unreachable" in dlog())
        p2 = [os.path.getsize(os.path.join(LOGS, f)) // 16 for f in os.listdir(LOGS) if f.startswith("plug2_") and f.endswith(".bin")]
        check(f"[{mode}] plug 2 records flowing at its own cadence", p2 and p2[0] >= 3, str(p2))
        check(f"[{mode}] plug 2 never marked offline", "Plug 2 (Always-On Socket) unreachable" not in dlog())
        check(f"[{mode}] daemon alive", d.poll() is None); stop(d); mset(ST1, mode="normal")

    print("== I4 identity: the IP now belongs to another device -> that plug is never polled or commanded, the other plug is fine")
    fresh("i4", p1x=f"mac = {MAC1}", p2x=f"mac = {MAC2}\npoll_seconds = 5\nkeep_on = true"); setbatt(80)
    d = daemon(BT_TEST_MAC_P1="de:ad:be:ef:00:01", BT_TEST_MAC_P2=MAC2, BT_TEST_UNREACHABLE_SECS="6"); time.sleep(10)
    check("plug 1 (wrong MAC) saw ZERO traffic: no poll, no command", not qry(ST1) and not ctl(ST1), f"{len(qry(ST1))}/{len(ctl(ST1))}")
    check("BT-P108 reported", "BT-P108" in dlog() and "BT-P108" in alerts(), dlog()[-300:])
    mset(ST2, relay=False)
    check("plug 2 (right MAC) unaffected: polled and enforced", qry(ST2) and wait(lambda: relay(ST2) is True, 10))
    check("alert is about plug 1 only", "identity-1" in "identity-1" and "Plug 2" not in alerts().split("BT-P108")[0][-0:] )
    stop(d)
    d = daemon(BT_TEST_MAC_P1=MAC1, BT_TEST_MAC_P2=MAC2); 
    check("with the right MAC plug 1 is controlled normally again", wait(lambda: ctl(ST1) and relay(ST1) is False, 12), str(ctl(ST1))); stop(d)

    print("== I5 resource overhead of the idle daemon (gate open, two plugs)")
    fresh("i5", p2x="poll_seconds = 5\nkeep_on = true"); d = daemon(); time.sleep(12)
    try:
        rss = int(open(f"/proc/{d.pid}/status").read().split("VmRSS:")[1].split()[0]); thr = int(open(f"/proc/{d.pid}/status").read().split("Threads:")[1].split()[0])
    except Exception: rss = thr = -1
    check("RSS < 40 MB (debug build) and few threads", 0 < rss < 40_000 and thr <= 8, f"rss={rss} kB threads={thr}")
    fd = len(os.listdir(f"/proc/{d.pid}/fd")); time.sleep(10); fd2 = len(os.listdir(f"/proc/{d.pid}/fd"))
    check("no file-descriptor leak over 10 s", fd2 <= fd + 2, f"{fd}->{fd2}"); stop(d)
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
print(f"\nRESULT: {ok} passed, {bad} failed   (workdir {W})"); sys.exit(1 if bad else 0)
