#!/usr/bin/env python3
"""Failure-injection / race / isolation tests against the REAL daemon binary (debug build: it contains
test-only panic hooks).  Every scenario asserts two things: the injected failure is handled and
reported (with an error code), AND everything else keeps working.
Run: python3 tests/e2e_failsafe.py [path/to/debug/battery_telemetry]
"""
import json, os, re, resource, shutil, signal, struct, subprocess, sys, tempfile, threading, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_fs_")
BATT = os.path.join(W, "batt.txt"); ST1, ST2 = os.path.join(W, "p1.json"), os.path.join(W, "p2.json")
P1, P2 = 17201, 17202
KEY = "0123456789abcdef"
ok = bad = 0; procs = []; LOGS = None; CFG = None

def check(name, cond, extra=""):
    global ok, bad
    print(("  PASS " if cond else "  FAIL ") + name + ("" if cond or not extra else f"   [{extra}]"), flush=True)
    ok += bool(cond); bad += (not cond)

def setbatt(pct, ac=True, ch=True): open(BATT, "w").write(f"{pct} {int(ac)} {int(ch)} 0")
def mock(ver, port, st, *extra):
    p = subprocess.Popen([sys.executable, os.path.join(ROOT, "tests/tuya_mock.py"), "--version", ver, "--port", str(port), "--state", st, *extra], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); procs.append(p)
def mstate(st): return json.load(open(st))
def mset(st, **kw):
    d = mstate(st); d.update(kw); json.dump(d, open(st + ".t", "w")); os.replace(st + ".t", st)
def mlog(st): return [json.loads(l) for l in open(st + ".log")] if os.path.exists(st + ".log") else []
def controls(st): return [e for e in mlog(st) if e["ev"] == "control"]
def wait(cond, t=15, step=0.2):
    end = time.time() + t
    while time.time() < end:
        if cond(): return True
        time.sleep(step)
    return cond()

def cfg_text(logs, interval=1, budget=3000, extra_charge="", off=75):
    return f"""[DAEMON]
polling_interval_seconds = {interval}
flush_interval_minutes = 0
log_directory = {logs}
status_log_interval_minutes = 0
plug_poll_budget_ms = {budget}
[TRAY_ICON]
enabled = false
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
name = Peripheral
ip_address = 127.0.0.1
port = {P2}
device_id = mockdevice0002
local_key = {KEY}
protocol_version = 3.3
timeout_seconds = 1.0
[SMART_CHARGING_AUTOMATION]
enabled = true
target_plug = 1
turn_on_below = 15
turn_off_above = {off}
emergency_on_below = 5
min_switch_interval_seconds = 4
command_timeout_seconds = 2
retry_attempts = 2
retry_delay_seconds = 1
verify_delay_seconds = 0
notify_on_failure = false
{extra_charge}
[ARCHIVAL]
auto_archive = false
"""

def fresh(name, **kw):
    global LOGS, CFG
    d = os.path.join(W, name); shutil.rmtree(d, ignore_errors=True); os.makedirs(d)
    LOGS = os.path.join(d, "logs"); os.makedirs(LOGS)
    CFG = os.path.join(d, "config.ini"); open(CFG, "w").write(cfg_text(LOGS, **kw))
    for st in (ST1, ST2):
        for f in (st, st + ".log"):
            if os.path.exists(f): os.remove(f)
    json.dump({"relay": True, "mode": "normal", "delay": 0, "metered": True, "wrapper": False}, open(ST1, "w"))
    json.dump({"relay": True, "mode": "normal", "delay": 0, "metered": True, "wrapper": False}, open(ST2, "w"))
    setbatt(50)

def daemon(env=None, pre=None):
    e = dict(os.environ, BT_MOCK_BATTERY=BATT, **(env or {}))
    p = subprocess.Popen([EXE, "run", "--config", CFG], env=e, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, preexec_fn=pre); procs.append(p); return p
def stop(p):
    open(os.path.join(LOGS, "STOP"), "w").close()
    try: p.wait(12); return True
    except subprocess.TimeoutExpired: p.kill(); return False
def dlog():
    try: return open(os.path.join(LOGS, "daemon.log"), errors="replace").read()
    except FileNotFoundError: return ""
def recs(prefix, n):
    out = []
    for f in sorted(os.listdir(LOGS)):
        if f.startswith(prefix + "_") and f.endswith(".bin") and os.path.isfile(os.path.join(LOGS, f)):
            b = open(os.path.join(LOGS, f), "rb").read()
            out += [b[i:i + n] for i in range(0, len(b) - n + 1, n)]
    return out
def batt(): return [struct.unpack("<IBB", r) for r in recs("battery", 6)]
def plug(n): return [struct.unpack("<IHHHIH", r) for r in recs(f"plug{n}", 16)]
def maxgap(ts): return max((b - a for a, b in zip(ts, ts[1:])), default=0)

try:
    mock("3.5", P1, ST1); mock("3.3", P2, ST2); time.sleep(4)

    print("== S1  one plug hangs, everything else must keep its schedule")
    fresh("s1", interval=2, budget=1500); mset(ST1, mode="silent"); d = daemon(); time.sleep(14)
    b, p2, p1 = batt(), plug(2), plug(1)
    check("battery logging unaffected (gap <= interval+budget+1s)", len(b) >= 5 and maxgap([r[0] for r in b]) <= 5, f"n={len(b)} gap={maxgap([r[0] for r in b])}")
    check("plug 2 keeps reporting ONLINE while plug 1 hangs", len(p2) >= 5 and all(not (r[5] & 2) for r in p2), f"n={len(p2)} last={p2[-2:]}")
    check("plug 1 recorded as OFFLINE (flag 2)", p1 and all(r[5] & 2 for r in p1[-3:]))
    check("failure reported once with an error code", len(re.findall(r"BT-P10\d", dlog())) >= 1 and dlog().count("unreachable") <= 2, dlog()[-300:])
    check("graceful stop still works", stop(d))

    print("== S2  one data stream cannot be written (plug2 file is a directory)")
    fresh("s2"); ym = time.strftime("%Y_%m"); os.makedirs(os.path.join(LOGS, f"plug2_{ym}.bin")); setbatt(80); d = daemon(); time.sleep(10)
    check("plug 2 write failure reported with code BT-S401", "BT-S401" in dlog(), dlog()[-300:])
    check("...rate-limited (not one line per cycle)", dlog().count("BT-S401") <= 2, str(dlog().count("BT-S401")))
    check("battery + plug 1 streams still growing", len(batt()) >= 6 and len(plug(1)) >= 6)
    check("smart charging still worked (relay OFF at 80%)", not mstate(ST1)["relay"])
    check("graceful stop", stop(d))

    print("== S3  disk full / quota mid-write (RLIMIT_FSIZE) -> torn record, no misalignment, no crash")
    fresh("s3"); ym = time.strftime("%Y_%m"); f = os.path.join(LOGS, f"plug1_{ym}.bin")
    open(f, "wb").write(b"\x00" * (16 * 1249))            # 19 984 bytes, aligned
    def limit(): signal.signal(signal.SIGXFSZ, signal.SIG_IGN); resource.setrlimit(resource.RLIMIT_FSIZE, (19_990, 19_990))
    d = daemon(pre=limit); time.sleep(12)
    check("daemon survived the full-disk condition", d.poll() is None)
    check("plug1 file stays record-aligned after short writes", os.path.getsize(f) % 16 == 0, str(os.path.getsize(f)))
    check("error reported (BT-S401), rate-limited", 1 <= dlog().count("BT-S401") <= 3, str(dlog().count("BT-S401")))
    check("other streams unaffected", len(batt()) >= 8)
    check("graceful stop", stop(d))

    print("== S4  internal bug (injected panic) in the cycle -> contained")
    fresh("s4"); d = daemon(env={"BT_TEST_PANIC_CYCLE_EVERY": "3"}); time.sleep(12)
    check("panics caught + coded BT-E901", dlog().count("BT-E901") >= 2, dlog()[-200:])
    check("daemon still polling after panics", d.poll() is None and len(batt()) >= 5)
    check("graceful stop", stop(d))
    fresh("s4b"); d = daemon(env={"BT_TEST_PANIC_CYCLE_EVERY": "1"}); time.sleep(9)
    check("5 consecutive panics -> BT-E902 + alert file, still alive", "BT-E902" in dlog() and d.poll() is None and os.path.exists(os.path.join(LOGS, "ALERT.txt")), dlog()[-300:])
    check("graceful stop even while every cycle panics", stop(d))

    print("== S5  switch thread panics -> 'switching' flag must not stick")
    fresh("s5"); setbatt(80); mset(ST1, relay=True); d = daemon(env={"BT_TEST_PANIC_SWITCH": "1"}); time.sleep(3)
    check("BT-E903 reported", wait(lambda: "BT-E903" in dlog(), 8), dlog()[-300:])
    check("a later attempt succeeds (relay OFF) -> not stuck", wait(lambda: not mstate(ST1)["relay"], 15), dlog()[-400:])
    n = len(plug(1)); time.sleep(4)
    check("plug 1 polling continues afterwards", len(plug(1)) >= n + 3)
    check("graceful stop", stop(d))

    print("== S6  relay ignores commands -> bounded retries, alert, then self-recovery")
    fresh("s6", extra_charge="notify_on_failure = true"); mset(ST1, mode="ignore", relay=True); setbatt(80); d = daemon(); time.sleep(20)
    c = len(controls(ST1))
    check("command storm bounded by retries+debounce (<=14 in 20 s)", 2 <= c <= 14, str(c))
    check("failure reported BT-C201 / BT-C202", "BT-C201" in dlog() or "BT-C202" in dlog(), dlog()[-300:])
    check("telemetry kept flowing", len(batt()) >= 15 and len(plug(1)) >= 15)
    mset(ST1, mode="normal")
    check("recovers by itself once the plug obeys again (backoff <= 16 s at this setting)", wait(lambda: not mstate(ST1)["relay"], 30))
    check("graceful stop", stop(d))

    print("== S7  battery value flaps around the threshold -> debounce limits switching")
    fresh("s7"); mset(ST1, relay=True); d = daemon(); t0 = time.time(); i = 0
    while time.time() - t0 < 22:
        setbatt(76 if i % 2 == 0 else 74); i += 1; time.sleep(1)
    n = len(controls(ST1))
    check(f"relay commands <= 6 in 22 s with 1 s flapping (got {n})", n <= 6)
    check("graceful stop", stop(d))

    print("== S8  battery status unavailable -> no blind switching, plugs still logged")
    fresh("s8"); os.remove(BATT); mset(ST1, relay=False); d = daemon(); time.sleep(9)
    check("BT-W702 reported", "BT-W702" in dlog(), dlog()[-300:])
    check("battery records flagged UNKNOWN (pct 255)", batt() and all(r[1] == 255 for r in batt()))
    check("charger NOT switched without battery info", len(controls(ST1)) == 0)
    check("plugs still logged", len(plug(1)) >= 5 and len(plug(2)) >= 5)
    check("graceful stop", stop(d)); setbatt(50)

    print("== S9  config.ini rewritten NON-atomically (torn writes) while running")
    fresh("s9"); good = {70: cfg_text(LOGS, off=70), 80: cfg_text(LOGS, off=80)}
    d = daemon(); time.sleep(3); stopw = threading.Event()
    def writer():
        i = 0
        while not stopw.is_set():
            t = good[70 if i % 2 == 0 else 80]; i += 1
            with open(CFG, "w") as f:           # truncate+partial write, pause, finish (what a crashing editor does)
                f.write(t[: len(t) // 3]); f.flush(); time.sleep(0.12); f.write(t[len(t) // 3:]); f.flush()
            time.sleep(0.7)
    th = threading.Thread(target=writer); th.start(); time.sleep(20); stopw.set(); th.join()
    log = dlog()
    vals = {int(x) for x in re.findall(r"OFF ≥\d+%→≥(\d+)%", log)}
    check("only complete configs were ever applied (OFF threshold in {70,75,80})", vals <= {70, 75, 80}, str(vals))
    check("plug 1 was never dropped from the config (no gap in its records)", maxgap([r[0] for r in plug(1)]) <= 3, str(maxgap([r[0] for r in plug(1)])))
    check("daemon alive", d.poll() is None)
    check("graceful stop", stop(d))

    print("== S10 slow plug does not block shutdown")
    fresh("s10"); mset(ST1, mode="slow", delay=3); setbatt(80); d = daemon(); time.sleep(3); t0 = time.time(); okstop = stop(d)
    check("exits within 10 s although a command is in flight", okstop and time.time() - t0 < 10, f"{time.time()-t0:.1f}s")
    mset(ST1, mode="normal")

    print("== S11 network egress + listening ports (strace)")
    fresh("s11"); setbatt(80); sf = os.path.join(W, "strace.txt")
    sp = subprocess.Popen(["strace", "-f", "-e", "trace=network", "-o", sf, EXE, "run", "--config", CFG], env=dict(os.environ, BT_MOCK_BATTERY=BATT), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); procs.append(sp)
    time.sleep(12); open(os.path.join(LOGS, "STOP"), "w").close(); sp.wait(15)
    tr = open(sf).read()
    conns = re.findall(r'connect\(\d+, \{sa_family=AF_(\w+), (?:sin_port=htons\((\d+)\), sin_addr=inet_addr\("([\d.]+)"\)|[^}]*)\}', tr)
    targets = {(a, p, ip) for a, p, ip in conns}
    check("only outbound connect() calls, all to 127.0.0.1 (the mock plugs)", targets and all(a == "INET" and ip == "127.0.0.1" and p in (str(P1), str(P2)) for a, p, ip in targets), str(targets))
    dgram = [l for l in tr.splitlines() if re.search(r"\b(sendto|recvfrom|sendmsg|recvmsg)\(.*\{sa_family=", l)]
    non_stream = [l for l in tr.splitlines() if "socket(" in l and "SOCK_STREAM" not in l and "resumed" not in l]
    check("no bind/listen/accept, no UDP/datagram addressing, only SOCK_STREAM sockets (no server, no DNS)",
          not re.search(r"\b(bind|listen|accept4?)\(", tr) and not dgram and not non_stream, str((dgram + non_stream)[:2]))
    check("no AF_INET6 / AF_UNIX / AF_NETLINK sockets opened", not re.search(r"socket\(AF_(INET6|UNIX|NETLINK)", tr))

    print("== S12 secrets never written to disk by the daemon")
    leaks = []
    for root, _, files in os.walk(W):
        for fn in files:
            p = os.path.join(root, fn)
            if fn.endswith("config.ini") or fn == "config.lastgood.ini" or fn.startswith("p1.json") or fn.startswith("p2.json") or fn.endswith(("strace.txt",)) : continue
            try:
                if KEY.encode() in open(p, "rb").read(): leaks.append(os.path.relpath(p, W))
            except Exception: pass
    check("local_key absent from every log/data/alert/dashboard file produced", not leaks, str(leaks[:5]))
    EXPD = os.path.join(os.path.dirname(LOGS), "exp_fs")
    r = subprocess.run([EXE, "dashboard", "--no-open", "--config", CFG, "--export-dir", EXPD], capture_output=True, text=True)
    html = open(os.path.join(EXPD, "dashboard.html"), errors="replace").read()
    check("dashboard.html contains no key / device id / IP", KEY not in html and "mockdevice" not in html and "127.0.0.1" not in html)
    for args in (["config", "list"], ["status"], ["doctor"], ["plug", "1", "status"], ["check-config"]):
        o = subprocess.run([EXE, *args, "--config", CFG], capture_output=True, text=True); 
        if KEY in o.stdout + o.stderr: leaks.append("cli:" + " ".join(args))
    check("no CLI output prints the key", not any(l.startswith("cli:") for l in leaks), str(leaks))
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
print(f"\nRESULT: {ok} passed, {bad} failed   (workdir {W})")
sys.exit(1 if bad else 0)
