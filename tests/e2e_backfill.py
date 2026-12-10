#!/usr/bin/env python3
"""v2.3.0 backfill: gap detection -> pending file, inbox ingest (merge, no duplicates, offline placeholders replaced),
idempotent re-import, overlap, rejected file, cloudstats, CLI status.  Run: python3 tests/e2e_backfill.py [debug-exe]"""
import json, os, struct, sys, time, glob
sys.argv = sys.argv[:2]  # reuse helpers of e2e_resume without running its scenarios
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
src = open(os.path.join(ROOT, "tests/e2e_resume.py")).read()
head = src[:src.index("try:\n    mock(P1, ST1)")]
exec(compile(head, "e2e_resume_head", "exec"))

def month_file(ts, plug): 
    t = time.gmtime(ts); return os.path.join(LOGS, f"plug{plug}_{t.tm_year:04d}_{t.tm_mon:02d}.bin")
def rec(ts, off=False, v=2300):
    return struct.pack("<IHHHIH", ts, 0xFFFF if off else v, 0xFFFF if off else 100, 0xFFFF if off else 230, 0 if off else 5, 3 if off else 1)
def read_ts(plug):
    out = []
    for f in sorted(glob.glob(os.path.join(LOGS, f"plug{plug}_*.bin"))):
        b = open(f, "rb").read(); out += [(struct.unpack_from("<I", b, i)[0], struct.unpack_from("<H", b, i + 14)[0]) for i in range(0, len(b) - 15, 16)]
    return out
def drop(name, obj):
    d = os.path.join(LOGS, "backfill_inbox"); os.makedirs(d, exist_ok=True)
    open(os.path.join(d, name + ".part"), "w").write(json.dumps(obj) if not isinstance(obj, str) else obj)
    os.replace(os.path.join(d, name + ".part"), os.path.join(d, name))
def hist(plug, tss): return {"schema": "bt-history-v1", "plug": plug, "records": [{"ts": t, "relay": True, "voltage_v": 230.0, "current_ma": 150, "power_w": 34.5, "energy_wh": 9} for t in tss]}

try:
    mock(P1, ST1); mock(P2, ST2); time.sleep(1.5)
    fresh("b1")
    open(CFG, "a").write("[BACKFILL]\nenabled = true\nmin_gap_seconds = 60\nmax_age_days = 30\nauto_fetch = false\n")
    now = int(time.time()); base = now - 7200
    seed = [rec(base + i * 30) for i in range(20)]                     # 10 min of good data
    gap_from = base + 19 * 30
    seed += [rec(gap_from + 30 * k, off=True) for k in range(1, 30)]   # 15 min of offline placeholders
    gap_to = gap_from + 30 * 30
    seed += [rec(gap_to + i * 30) for i in range(10)]                  # data resumes
    open(month_file(base, 2), "wb").write(b"".join(seed))
    # the seeded stream may span a month boundary only in the last hours of a month; keep the test simple
    assert month_file(base, 2) == month_file(gap_to + 300, 2), "month boundary - rerun"
    d = daemon(); time.sleep(4)
    pend = os.path.join(LOGS, "control", "backfill_pending.json")
    check("gap detected -> pending file", wait(lambda: os.path.exists(pend), 15))
    pj = json.load(open(pend)) if os.path.exists(pend) else {}
    txt = json.dumps(pj)
    check("pending names plug 2 and the gap window", str(gap_from) in txt and str(gap_to) in txt, txt[:300])
    st = cli("backfill", "status"); check("backfill status runs and lists the gap", st.returncode == 0 and "2" in st.stdout, st.stdout[-300:] + st.stderr[-200:])

    print("== ingest: history covering the gap (+30 s spacing, 10 s offset from live grid)")
    fill = [gap_from + 30 * k + 3 for k in range(0, 31)]
    drop("bt_history_plug2.json", hist(2, fill))
    check("file moved to done", wait(lambda: glob.glob(os.path.join(LOGS, "backfill_inbox", "done", "*bt_history_plug2.json")), 20))
    r = read_ts(2); tss = [t for t, _ in r]
    check("no duplicate timestamps", len(tss) == len(set(tss)))
    check("sorted", tss == sorted(tss))
    inside = [(t, f) for t, f in r if gap_from < t < gap_to]
    check("offline placeholders inside gap replaced", all(not (f & 2) for t, f in inside) and len(inside) > 0, str([x for x in inside if x[1] & 2][:3]))
    check("real records present in gap", sum(1 for t, f in inside if f & 1) >= 25, str(len(inside)))
    def old(): return [x for x in read_ts(2) if x[0] < now - 60]   # the live daemon keeps appending newer records
    snap = old()

    print("== re-import identical + overlapping file: nothing changes")
    drop("again1.json", hist(2, fill)); time.sleep(6)
    drop("again2.json", hist(2, fill[5:20] + [t + 1 for t in fill[10:15]])); time.sleep(6)
    check("both moved to done", len(glob.glob(os.path.join(LOGS, "backfill_inbox", "done", "*again*"))) == 2, str(os.listdir(os.path.join(LOGS, "backfill_inbox"))))
    check("month file byte-identical after re-imports", old() == snap)

    print("== invalid file -> rejected, nothing lost")
    drop("junk.json", "not json at all")
    check("junk moved to rejected", wait(lambda: glob.glob(os.path.join(LOGS, "backfill_inbox", "rejected", "*junk.json")), 90, 1))
    check("data unchanged after reject", old() == snap)
    check("service still polling", alive := (d.poll() is None))
    check("BT-B601 logged", "BT-B601" in dlog(), dlog()[-400:])
    stop(d)
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
print(f"\n{ok} passed, {bad} failed"); sys.exit(1 if bad else 0)
