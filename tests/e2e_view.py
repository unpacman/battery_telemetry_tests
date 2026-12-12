#!/usr/bin/env python3
"""v2.6 per-run view data: the page embeds an overview, full-resolution months are written only for the open dashboard
run and only on request; nothing accumulates.  Run: python3 tests/e2e_view.py [debug-exe]

V1 dashboard: overview embedded (much smaller than the data), newest month pre-written, session id recorded
V2 view command: writes a requested month for the current session; refuses a stale session, bad kinds, bad months
V3 page: a 7-day period loads the full-resolution month (exact energy = the per-day table); 'All' uses the overview
V4 a new dashboard run removes every view file of the previous run (no storage build-up); foreign files stay
"""
import json, os, re, shutil, struct, subprocess, sys, tempfile, time
from playwright.sync_api import sync_playwright

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_view_")
LOGS, EXP, CFG = os.path.join(W, "logs"), os.path.join(W, "exports"), os.path.join(W, "config.ini")
os.makedirs(LOGS); os.makedirs(EXP)
ok = bad = 0
def check(n, c, extra=""):
    global ok, bad
    print(("  PASS " if c else "  FAIL ") + n + ("" if c or not extra else f"   [{extra}]"), flush=True); ok += bool(c); bad += (not c)

open(CFG, "w").write(f"""[DAEMON]
polling_interval_seconds = 30
log_directory = {LOGS}
[PATHS]
export_directory = {EXP}
[SMART_PLUG_1]
enabled = false
name = Laptop Charger
[SMART_PLUG_2]
enabled = false
name = Always-On Socket
[VISUALIZER]
auto_launch_browser = false
""")
env = dict(os.environ, BT_TZ_OFFSET_SECS="0", BT_NO_DIALOGS="1")

# three months of 30-second readings: battery + plug 1 at a constant 60.0 W (exact energy is easy to check)
now = int(time.time()) // 30 * 30
start = now - 75 * 86400
files = {}
def ym(t): g = time.gmtime(t); return f"{g.tm_year:04d}_{g.tm_mon:02d}"
for t in range(start, now, 30):
    m = ym(t)
    b = files.setdefault(("battery", m), bytearray()); b += struct.pack("<IBB", t, 50 + (t // 3600) % 40, 1 | 2)
    p = files.setdefault(("plug1", m), bytearray()); p += struct.pack("<IHHHIBB", t, 2300, 270, 600, 0, 1, 0)
for (s, m), data in files.items(): open(os.path.join(LOGS, f"{s}_{m}.bin"), "wb").write(data)
months = sorted({m for (_, m) in files})
total = (now - start) // 30

def run(*a):
    return subprocess.run([EXE, *a, "--config", CFG], env=env, capture_output=True, text=True, timeout=120)

print("V1 dashboard")
r = run("dashboard", "--no-open")
check("dashboard ran", r.returncode == 0, r.stderr)
html = open(os.path.join(EXP, "dashboard.html"), encoding="utf-8").read()
VD = os.path.join(EXP, "view")
sid = open(os.path.join(VD, "session.txt")).read().strip()
check("session id recorded", re.fullmatch(r"[0-9a-f]{16}", sid) is not None, sid)
emb = len(re.search(r'"history":\{.*?"cols":\{"ts":\[([^\]]*)\]', html, re.S).group(1).split(","))
check("overview embedded is far smaller than the data", emb < total / 4, f"{emb} of {total}")
pre = sorted(os.listdir(VD))
check("only the newest month is pre-written", pre == sorted(["session.txt", f"{sid}_hist_{months[-1]}.js"]), str(pre))
check("page knows every month", all(f'"{m.replace("_", "-")}"' in html for m in months), str(months))

print("V2 view command")
r = run("view", "--sid", sid, "--kind", "hist", "--months", months[-2].replace("_", "-"))
check("writes a requested month", r.returncode == 0 and os.path.exists(os.path.join(VD, f"{sid}_hist_{months[-2]}.js")), r.stdout + r.stderr)
r = run("view", "--sid", "0" * 16, "--kind", "hist", "--months", months[-2])
check("refuses a stale session", r.returncode == 2 and "out of date" in r.stderr)
r = run("view", "--sid", sid, "--kind", "config", "--months", months[-2])
check("refuses an unknown kind", r.returncode == 2)
r = run("view", "--sid", sid, "--kind", "hist", "--months", "..\\..\\x,2026-13")
check("ignores malformed months", r.returncode == 0 and len(os.listdir(VD)) == 3, str(os.listdir(VD)))

print("V3 page")
with sync_playwright() as p:
    b = p.chromium.launch(); pg = b.new_page(viewport={"width": 1500, "height": 1000}); errs = []
    pg.on("pageerror", lambda e: errs.append(str(e)))
    pg.add_init_script("window.__links=[];const _c=HTMLAnchorElement.prototype.click;HTMLAnchorElement.prototype.click=function(){if(this.href.startsWith('batterytelemetry:')){window.__links.push(this.href);return}return _c.call(this)};")
    pg.goto("file://" + os.path.join(EXP, "dashboard.html") + "#plugs"); pg.wait_for_timeout(1500)
    pg.locator("#p-plugs .chip", has_text="7d").first.click(); pg.wait_for_timeout(2500)
    e7 = pg.locator("#p-plugs .tile b").all_inner_texts()
    want7 = 60.0 * 7 * 24 / 1000
    got = float(e7[2].split()[0]) if len(e7) > 2 else -1
    check("7 days: energy exact from full-resolution data", abs(got - want7) < 0.15, f"{e7} want {want7:.3f}")
    pg.locator("#p-plugs .chip", has_text="All").first.click(); pg.wait_for_timeout(1500)
    ea = pg.locator("#p-plugs .tile b").all_inner_texts()
    wantA = 60.0 * (now - start) / 3600 / 1000
    gotA = float(ea[2].split()[0]) if len(ea) > 2 else -1
    check("All: energy from the exact per-day table (overview drawing)", abs(gotA - wantA) / wantA < 0.02, f"{ea} want {wantA:.3f}")
    pg.locator("#p-plugs .chip", has_text="30d").first.click(); pg.wait_for_timeout(2500)
    links = pg.evaluate("window.__links")
    check("an older month is requested through one view link", any(l.startswith("batterytelemetry://view?s=" + sid + "&k=hist&m=") for l in links), str(links))
    check("no JS errors", not errs, str(errs))
    b.close()

print("V4 next run")
open(os.path.join(VD, "notes_by_user.txt"), "w").write("mine")
r = run("dashboard", "--no-open")
sid2 = open(os.path.join(VD, "session.txt")).read().strip()
left = sorted(os.listdir(VD))
check("new session id", sid2 != sid)
check("previous run's view files removed", not any(n.startswith(sid) for n in left), str(left))
check("files that are not view files stay", "notes_by_user.txt" in left)

print(f"\n{ok} passed, {bad} failed")
shutil.rmtree(W, ignore_errors=True)
sys.exit(1 if bad else 0)
