#!/usr/bin/env python3
"""v2.5 battery health, end to end against the REAL daemon (no plugs; mock battery + mock driver detail).
Run: python3 tests/e2e_health.py [debug-exe]

H1 start: a driver snapshot is stored, health.js is published, derived health = full / design
H2 live_now.js carries health.v; a pre-existing corrupt line is tolerated and counted
H3 'snapshot' test -> result recorded, health.v increases
H4 'import' (Windows battery report, from BT_TEST_BATTERY_REPORT) -> history entries + result; duplicates not re-added
H5 'capacity' -> a real discharge with energy counting -> estimate consistent with the integrated energy
H6 'resistance' -> load steps with a known 150 mOhm pack -> estimate within 25 %
H7 unknown request ignored and logged (BT-W720); 'cancel' stops an armed capacity check
H8 CLI: health report / json / import <file> / test <name>
"""
import json, os, re, shutil, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_health_")
LOGS = os.path.join(W, "logs"); os.makedirs(os.path.join(LOGS, "control"))
BATT, DET, CFG, REP = (os.path.join(W, n) for n in ("batt.txt", "detail.txt", "config.ini", "report.xml"))
ok = bad = 0

def check(n, c, extra=""):
    global ok, bad
    print(("  PASS " if c else "  FAIL ") + n + ("" if c or not extra else f"   [{extra}]"), flush=True); ok += bool(c); bad += (not c)
def wr(p, t): open(p + ".t", "w").write(t); os.replace(p + ".t", p)
def batt(pct, ac): wr(BATT, f"{pct} {int(ac)} {int(ac and pct < 100)} 0")
def det(rate, mv, cap, full=41870, design=47310): wr(DET, f"{rate} {mv} {cap} {full} {design} 0")
def wait(c, t=20, s=0.2):
    end = time.time() + t
    while time.time() < end:
        try:
            if c(): return True
        except Exception: pass
        time.sleep(s)
    return c()
def recs():
    out = []
    for l in open(os.path.join(LOGS, "battery_health.jsonl")):
        try: out.append(json.loads(l))
        except ValueError: pass
    return out
def tests(name): return [r for r in recs() if r["t"] == "test" and r["name"] == name]
def hjs():
    t = open(os.path.join(LOGS, "health.js")).read()
    assert t.startswith("window.BT_HEALTH=")
    return json.loads(t[len("window.BT_HEALTH="):].rstrip().rstrip(";"))
def now_js():
    t = open(os.path.join(LOGS, "live_now.js")).read()
    return json.loads(t[len("window.BT_NOW="):].rstrip().rstrip(";"))
def hv(): return now_js()["health"]["v"]
def ask(name): wr(os.path.join(LOGS, "control", "health_test.req"), name)
def daemonlog(): return open(os.path.join(LOGS, "daemon.log"), errors="replace").read()

open(CFG, "w").write(f"""[DAEMON]
polling_interval_seconds = 1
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
""")
open(REP, "w").write("""<?xml version="1.0"?><BatteryReport xmlns="http://schemas.microsoft.com/battery/2012"><Batteries><Battery><Id>X</Id><Manufacturer>SMP</Manufacturer>
<DesignCapacity>47310</DesignCapacity><FullChargeCapacity>41870</FullChargeCapacity><CycleCount>0</CycleCount></Battery></Batteries><History>""" +
    "".join(f'<HistoryEntry StartDate="2026-{m:02d}-01T00:00:00" EndDate="2026-{m:02d}-08T00:00:00" FullChargeCapacity="{46500 - m*400}" DesignCapacity="47310" CycleCount="0" BatteryChanged="0"/>' for m in range(1, 12)) +
    "</History></BatteryReport>")
# a corrupt line left by an earlier crash must not break anything
open(os.path.join(LOGS, "battery_health.jsonl"), "w").write('{"t":"snap","ts":1700000000,"full":41000,"design":47310}\n{"t":"sn')   # torn: no trailing newline
batt(80, False); det(-9000, 11800, 33500)
env = dict(os.environ, BT_MOCK_BATTERY=BATT, BT_MOCK_BATT_DETAIL=DET, BT_TEST_BATTERY_REPORT=REP, BT_TEST_HEALTH_MIN_SESSION="5", BT_TEST_IR_SECS="24", BT_NO_DIALOGS="1")
d = subprocess.Popen([EXE, "run", "--console", "--config", CFG], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
try:
    print("H1 start")
    check("snapshot stored", wait(lambda: any(r["t"] == "snap" and r["full"] == 41870 for r in recs())))
    check("health.js published", wait(lambda: hjs()["derived"]["health_pct"] is not None))
    h = hjs()
    check("derived health = full/design", abs(h["derived"]["health_pct"] - 88.5) < 0.06, h["derived"])
    check("labels: reported / derived / predicted", h["reported"]["full_mwh"] == 41870 and "kind" in h["projection"] and h["projection"]["kind"] == "predicted")
    check("cycle count marked unavailable", any("cycle count" in n for n in h["quality"]["notes"]))
    print("H2 live + corruption")
    check("live_now.js carries health.v", wait(lambda: hv() >= 1), now_js().get("health"))
    check("corrupt stored line counted, not fatal", h["quality"]["bad_lines"] == 1, h["quality"]["bad_lines"])
    print("H3 snapshot test")
    v0 = hv(); ask("snapshot")
    check("snapshot result recorded", wait(lambda: len(tests("snapshot")) == 1))
    check("health.v increased", wait(lambda: hv() > v0))
    check("result says 'Reported now'", "Reported now" in tests("snapshot")[0]["sum"])
    print("H4 import Windows report")
    ask("import")
    check("import result ok", wait(lambda: any(t["ok"] for t in tests("import"))), tests("import"))
    check("11 history entries stored", len([r for r in recs() if r["t"] == "win"]) == 11)
    check("series includes the imported history", wait(lambda: len(hjs()["series"]) >= 11))
    ask("import"); wait(lambda: len(tests("import")) == 2)
    check("re-import adds no duplicates", len([r for r in recs() if r["t"] == "win"]) == 11)
    check("re-import says nothing new", "nothing new" in tests("import")[-1]["sum"], tests("import")[-1]["sum"])
    print("H5 capacity check")
    ask("capacity")
    check("live state shows the armed check", wait(lambda: now_js()["health"]["capacity"] is not None))
    batt(90, True); det(30000, 12500, 37700); time.sleep(3)
    pct = 90
    batt(pct, False); det(-10000, 11600, 37700)
    t0 = time.time()
    while pct > 70:
        time.sleep(1.0); pct -= 1; batt(pct, False); det(-10000, 11600, int(pct * 418.7))
    time.sleep(1.5); batt(70, True); det(25000, 12400, 29300)
    check("capacity result", wait(lambda: any(t["ok"] and t["data"] and "cap_mwh" in t["data"] for t in tests("capacity")), 15), tests("capacity"))
    s = [r for r in recs() if r["t"] == "sess" and r["dis"]]
    check("discharge session stored", len(s) >= 1, s)
    if s:
        s = s[-1]
        exp = 10000 * (s["te"] - s["ts"]) / 3600
        check("energy = power x time (±20 %)", abs(s["e"] - exp) / exp < 0.2, f'{s["e"]} vs {exp:.1}')
        res = [t for t in tests("capacity") if t["data"] and "cap_mwh" in t["data"]][-1]["data"]
        check("estimate = energy x 100 / drop", abs(res["cap_mwh"] - s["e"] * 100 / (s["p0"] - s["p1"])) < 2, res)
        check("estimate labelled 'estimated'", res["kind"] == "estimated")
    check("check disarmed", wait(lambda: now_js()["health"]["capacity"] is None))
    print("H6 resistance check")
    batt(65, False)
    ask("resistance")
    check("live state shows the running check", wait(lambda: now_js()["health"]["resistance"] is not None))
    end = time.time() + 40; k = 0
    while time.time() < end and not tests("resistance"):
        i = -800 if (k // 2) % 2 == 0 else -2400            # mA (step every 2 s)
        mv = int(11800 + 0.15 * i)
        det(int(i * mv / 1000), mv, 27000); k += 1; time.sleep(1.0)
    r = tests("resistance")
    check("resistance result", bool(r) and r[-1]["ok"], r)
    if r and r[-1]["ok"]: check("≈150 mΩ (±25 %)", abs(r[-1]["data"]["mohm"] - 150) < 37.5, r[-1]["data"])
    check("ir record (active) stored", any(x["t"] == "ir" and x["act"] for x in recs()))
    print("H7 unknown + cancel")
    ask("rm -rf"); check("unknown request logged BT-W720", wait(lambda: "BT-W720" in daemonlog()))
    ask("capacity"); wait(lambda: now_js()["health"]["capacity"] is not None)
    ask("cancel")
    check("cancel disarms", wait(lambda: now_js()["health"]["capacity"] is None))
    check("cancel recorded", wait(lambda: any("capacity" in t["sum"] for t in tests("cancel"))))
    print("H8 CLI")
    out = subprocess.run([EXE, "health", "--config", CFG], env=env, capture_output=True, text=True, timeout=30)
    check("health report text", out.returncode == 0 and "BATTERY HEALTH" in out.stdout and "[derived]" in out.stdout, out.stderr[-300:])
    out = subprocess.run([EXE, "health", "json", "--config", CFG], env=env, capture_output=True, text=True, timeout=30)
    try: j = json.loads(out.stdout); check("health json", j["schema"] == 1)
    except Exception as e: check("health json", False, str(e))
    rep2 = os.path.join(W, "r2.xml"); open(rep2, "w").write(open(REP).read().replace("2026-", "2025-"))
    out = subprocess.run([EXE, "health", "import", rep2, "--config", CFG], env=env, capture_output=True, text=True, timeout=30)
    check("health import <file>", out.returncode == 0 and "Imported 11" in out.stdout, out.stdout + out.stderr)
    out = subprocess.run([EXE, "health", "test", "bogus", "--config", CFG], env=env, capture_output=True, text=True, timeout=30)
    check("health test <bogus> refused", out.returncode == 2)
    sz = os.path.getsize(os.path.join(LOGS, "battery_health.jsonl"))
    check(f"store stays small ({sz} bytes)", sz < 20000)
finally:
    d.terminate()
    try: d.wait(10)
    except Exception: d.kill()
print(f"\n{ok} passed, {bad} failed")
shutil.rmtree(W, ignore_errors=True)
sys.exit(1 if bad else 0)
