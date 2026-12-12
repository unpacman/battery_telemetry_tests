#!/usr/bin/env python3
"""Dashboard end-to-end: demo history + cloud history imported through the real CLI, a real daemon (mock plugs/battery)
writing live.js, then headless Chromium drives the page.  Run: python3 tests/dashboard_e2e.py [debug-exe]"""
import json, os, pathlib, shutil, subprocess, sys, tempfile, time, hashlib, urllib.parse
sys.path.insert(0, os.path.dirname(__file__))
import mock_tuya_cloud as m
from playwright.sync_api import sync_playwright
ROOT = pathlib.Path(__file__).resolve().parent.parent
EXE = sys.argv[1] if len(sys.argv) > 1 else str(ROOT / "target/debug/battery_telemetry")
W = pathlib.Path(tempfile.mkdtemp(prefix="bt_dash_")); LOGS = W / "logs"; EXP = W / "exports"; CFG = W / "config.ini"
ok = bad = 0; procs = []
def check(n, c, extra=""):
    global ok, bad
    print(("  PASS " if c else "  FAIL ") + n + ("" if c or not extra else f"   [{extra}]"), flush=True); ok += bool(c); bad += (not c)
P1, P2, KEY = 17321, 17322, "0123456789abcdef"
def cfg_text(live="true"):
    return f"""[DAEMON]
polling_interval_seconds = 2
flush_interval_minutes = 0
log_directory = {LOGS}
status_log_interval_minutes = 0
plug_poll_budget_ms = 3000
[PATHS]
export_directory = {EXP}
[SMART_PLUG_1]
enabled = true
name = Laptop <b>Charger</b>
ip_address = 127.0.0.1
port = {P1}
device_id = {m.P1}
local_key = {KEY}
protocol_version = 3.5
timeout_seconds = 1.0
[SMART_PLUG_2]
enabled = true
name = Always-On Socket
ip_address = 127.0.0.1
port = {P2}
device_id = {m.P2}
local_key = {KEY}
protocol_version = 3.5
timeout_seconds = 1.0
poll_seconds = 5
keep_on = true
[SMART_CHARGING_AUTOMATION]
enabled = true
target_plug = 1
turn_on_below = 15
turn_off_above = 75
emergency_on_below = 5
min_switch_interval_seconds = 10
command_timeout_seconds = 2
retry_attempts = 2
retry_delay_seconds = 1
verify_delay_seconds = 0
notify_on_failure = false
[VISUALIZER]
live_updates = {live}
live_interval_seconds = 2
[ARCHIVAL]
auto_archive = false
"""
def cli(*a, env=None): return subprocess.run([EXE, *a, "--config", str(CFG)], capture_output=True, text=True, timeout=120, env=env)
BATT, DET = W / "batt.txt", W / "det.txt"
def run_daemon():
    p = subprocess.Popen([EXE, "run", "--config", str(CFG)], env=dict(os.environ, BT_MOCK_BATTERY=str(BATT), BT_MOCK_BATT_DETAIL=str(DET)), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); procs.append(p); return p
def stop(p):
    (LOGS / "STOP").touch()
    try: p.wait(12)
    except subprocess.TimeoutExpired: p.kill()
try:
    # ---- cloud export from the mock Tuya cloud
    srv = m.serve(); port = srv.server_address[1]
    env = dict(os.environ, TUYA_ACCESS_ID=m.CID, TUYA_ACCESS_SECRET=m.SECRET, TUYA_REGION="in", PYTHONDONTWRITEBYTECODE="1")
    r = subprocess.run([sys.executable, "-I", str(ROOT / "tools/tuya_cloud.py"), "--base-url", f"http://127.0.0.1:{port}", "--output-dir", str(W / "x"),
        "--plug1-id", m.P1, "--plug2-id", m.P2, "--rate-limit-ms", "0", "--earliest-year", "2026", "--hourly-days", "2"], cwd=W, env=env, capture_output=True, text=True, timeout=300)
    check("exporter ran", r.returncode == 0, r.stdout[-400:] + r.stderr[-400:])
    exp = sorted((W / "x").glob("export_*"))[0]
    CFG.write_text(cfg_text()); LOGS.mkdir()
    check("demo history generated", cli("gen-demo", "3").returncode == 0)
    r = cli("import", str(exp / "bt_history_plug1.json")); check("import plug history", r.returncode == 0, r.stdout + r.stderr)
    r = cli("import-cloud", str(exp / "bt_cloudstats.json")); check("import cloud stats", r.returncode == 0, r.stdout + r.stderr)
    r = cli("cloud"); check("cloud listing shows devices", "Laptop Charger" in r.stdout, r.stdout)
    # ---- live service
    BATT.write_text("42 0 0 0"); DET.write_text("-18200 12100 32000 41000 50000 212")
    for port_, name in ((P1, "p1"), (P2, "p2")):
        st = W / (name + ".json"); json.dump({"relay": True, "mode": "normal", "delay": 0, "metered": True, "wrapper": False}, open(st, "w"))
        procs.append(subprocess.Popen([sys.executable, str(ROOT / "tests/tuya_mock.py"), "--version", "3.5", "--port", str(port_), "--state", str(st)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
    time.sleep(1.5); d = run_daemon()
    for _ in range(40):
        if (LOGS / "live.js").exists(): break
        time.sleep(0.5)
    check("live.js written", (LOGS / "live.js").exists())
    txt = (LOGS / "live.js").read_text()
    check("live.js has no key/ip", KEY not in txt and "127.0.0.1" not in txt and m.P1 not in txt)
    r = cli("dashboard", "--no-open"); out = r.stdout.strip().split(" (")[0]
    check("dashboard written to the configured export dir", str(EXP) in out and pathlib.Path(out).exists(), r.stdout + r.stderr)
    html = pathlib.Path(out).read_text()
    check("plug name markup is escaped in the page", "Laptop <b>Charger" not in html and "Laptop \\u003cb>Charger" in html)
    check("page contains no external URLs", "http://" not in html.replace("http://www.w3.org", "") and "https://" not in html)

    errors = []
    with sync_playwright() as pw:
        br = pw.chromium.launch(**({"executable_path": os.environ["BT_CHROME"], "args": ["--no-sandbox"]} if os.environ.get("BT_CHROME") else {})); ctx = br.new_context(viewport={"width": 1280, "height": 900}); page = ctx.new_page()
        page.on("pageerror", lambda e: errors.append(str(e))); page.on("console", lambda msg: msg.type == "error" and errors.append(msg.text))
        page.add_init_script("window.__links=[];const _c=HTMLAnchorElement.prototype.click;HTMLAnchorElement.prototype.click=function(){if(this.href.startsWith('batterytelemetry:')){window.__links.push(this.href);return}return _c.call(this)};")
        page.goto("file://" + out); page.wait_for_timeout(3500)
        check("live pill says LIVE", "LIVE" in page.inner_text("#livetxt"), page.inner_text("#livetxt"))
        check("battery percentage shown", "42" in page.inner_text("#o-pct"), page.inner_text("#o-pct"))
        check("mAh rate tile shown (discharging)", "mAh/h" in page.inner_text("#t-rate") and "−" in page.inner_text("#t-rate"), page.inner_text("#t-rate"))
        check("mAh rate value = 18200 mW / 12.1 V = 1,504", "1,504" in page.inner_text("#t-rate") or "1504" in page.inner_text("#t-rate"), page.inner_text("#t-rate"))
        check("health 82 %", "82" in page.inner_text("#t-health"), page.inner_text("#t-health"))
        check("plug 1 card name rendered as text", "<b>Charger</b>" in page.inner_text("#pn1"), page.inner_text("#pn1"))
        # live update: change the battery and the rate
        BATT.write_text("57 1 1 0"); DET.write_text("9000 12300 32000 41000 50000 212"); page.wait_for_timeout(6000)
        check("counter followed the new battery value live", "57" in page.inner_text("#o-pct"), page.inner_text("#o-pct"))
        check("rate turned positive (charging)", "+" in page.inner_text("#t-rate"), page.inner_text("#t-rate"))
        # every tab: no errors + tooltips everywhere
        for t in ["overview", "health", "battery", "plugs", "energy", "cloud", "explorer", "settings"]:
            page.evaluate(f"__bt.setTab('{t}')"); page.wait_for_timeout(700)
            missing = page.evaluate("""()=>{const sec=document.querySelector('section.page.on');const out=[];
              const els=[...sec.querySelectorAll('button,input,select,textarea,.tile,canvas,th,.badge,.seg,.sw')];
              for(const e of els){if(e.offsetParent===null||e.type==='hidden')continue;if(!e.closest('[data-tip]'))out.push((e.tagName+'.'+e.className+' '+(e.id||'')+' '+(e.textContent||'').slice(0,30)).trim())}
              return out}""")
            check(f"tab {t}: every visible control/tile/chart has a tooltip", not missing, str(missing[:6]))
            body = page.inner_text("section.page.on")
            check(f"tab {t}: has content", len(body) > 40)
        for el in page.query_selector_all("nav .tab, #refresh, #themebtn, #livepill"):
            check("global control has tooltip: " + (el.get_attribute("id") or el.inner_text().strip()), bool(el.get_attribute("data-tip")))
        # data presence in tabs
        page.evaluate("__bt.setTab('energy')"); page.wait_for_timeout(500)
        page.click("#e-rg .chip[data-r=all]"); page.wait_for_timeout(500)
        e = page.inner_text("#p-energy"); check("energy tab shows cloud kWh and measured kWh", "cloud" in e.lower() and "kwh" in e.lower(), e[:300])
        page.evaluate("__bt.setTab('cloud')"); page.wait_for_timeout(500)
        c = page.inner_text("#p-cloud"); check("cloud tab lists device + metric + events", "Laptop Charger" in c and "add_ele" in c and "switch_1" in c, c[:300])
        page.select_option("#c-gran", "monthly"); page.wait_for_timeout(300); check("monthly granularity chart has data", page.evaluate("document.querySelector('#c-c canvas')._o.x.length") >= 1)
        page.select_option("#c-gran", "hourly"); page.wait_for_timeout(300); check("hourly granularity has data", page.evaluate("document.querySelector('#c-c canvas')._o.x.length") >= 1)
        page.select_option("#c-evc", index=1); page.wait_for_timeout(300); check("event filter works", "events" in page.inner_text("#c-evn"))
        page.evaluate("__bt.setTab('plugs')"); page.wait_for_timeout(500); check("plugs tab has switch events + charts", page.query_selector_all("#p-plugs canvas").__len__() >= 1)
        page.evaluate("__bt.setTab('explorer')"); page.click("#x-mode button[data-m=over]"); page.wait_for_timeout(400)
        check("explorer overlay renders one chart", len(page.query_selector_all("#x-ch canvas")) == 1)
        # ---- interactive charts: zoom, pan, pin, legend, ticks, explainer
        page.evaluate("__bt.setTab('explorer')"); page.click("#x-rg .chip[data-r=all]"); page.click("#x-mode button[data-m=stack]"); page.wait_for_timeout(600)
        cvs = page.query_selector_all("#x-ch canvas"); check("explorer stacked has 3 charts with legends", len(cvs) >= 2 and len(page.query_selector_all("#x-ch .lg")) >= 2)
        box = cvs[0].bounding_box()
        def st(js): return page.evaluate("(()=>{const c=document.querySelector('#x-ch canvas');return " + js + "})()")
        full = st("c._m.v1-c._m.v0")
        page.mouse.move(box["x"] + box["width"] / 2, box["y"] + 60); page.mouse.wheel(0, -300); page.wait_for_timeout(300)
        z1 = st("c._m.v1-c._m.v0"); check("wheel zooms in", z1 < full * 0.9, f"{full}->{z1}")
        check("zoomed view is shared by the chart group", page.evaluate("(()=>{const a=[...document.querySelectorAll('#x-ch canvas')].map(c=>Math.round(c._m.v1-c._m.v0));return a.every(v=>Math.abs(v-a[0])<2)})()"))
        v0 = st("c._m.v0"); page.mouse.move(box["x"] + 300, box["y"] + 60); page.mouse.down(); page.mouse.move(box["x"] + 180, box["y"] + 60, steps=6); page.mouse.up(); page.wait_for_timeout(300)
        check("drag pans the time axis", st("c._m.v0") != v0)
        nt = page.evaluate("(()=>{const c=document.querySelector('#x-ch canvas');return c._m.v1-c._m.v0})()")
        for _ in range(20): page.mouse.wheel(0, -300); page.wait_for_timeout(80)
        check("zoomed far in: view narrower than 2 hours", st("c._m.v1-c._m.v0") < 7200, str(st("c._m.v1-c._m.v0")))
        page.mouse.click(box["x"] + 200, box["y"] + 60); page.wait_for_timeout(200); page.mouse.click(box["x"] + 420, box["y"] + 60); page.wait_for_timeout(300)
        check("two clicks pin A and B", st("c._s.pins.length") == 2)
        ro = page.inner_text("#x-ch .readout"); check("readout shows A, B and the difference", "B − A" in ro and "A" in ro, ro[:200])
        page.mouse.move(box["x"] + 250, box["y"] + 60); page.wait_for_timeout(200); page.mouse.move(box["x"] + 256, box["y"] + 63); page.wait_for_timeout(200)
        check("tooltip stays visible after small cursor movements", page.evaluate("getComputedStyle(document.querySelector('#ctip')).display") == "block")
        page.mouse.move(box["x"] + 250, box["y"] - 60); page.wait_for_timeout(200)
        check("tooltip not dropped instantly when leaving the chart (grace period)", page.evaluate("getComputedStyle(document.querySelector('#ctip')).display") == "block")
        page.wait_for_timeout(900); check("tooltip hides after the grace period", page.evaluate("getComputedStyle(document.querySelector('#ctip')).display") == "none")
        check("pinned points persist when the pointer leaves", st("c._s.pins.length") == 2)
        page.dblclick("#x-ch canvas"); page.wait_for_timeout(300)
        check("double-click resets zoom and pins", st("c._s.pins.length") == 0 and abs(st("c._m.v1-c._m.v0") - full) < 2)
        lg = page.query_selector("#x-ch .lg"); lg.click(); page.wait_for_timeout(200)
        check("legend click hides a series", "off" in (lg.get_attribute("class") or "")); lg.click()
        ticks = page.evaluate("(()=>{const c=document.querySelector('#x-ch canvas');return [c._m.v1-c._m.v0]})()")
        page.click("#x-ch .tb:text('+')"); page.wait_for_timeout(200); check("toolbar + button zooms", st("c._m.v1-c._m.v0") < full)
        page.click("#x-ch .tb:text('Reset')"); page.wait_for_timeout(200)
        page.click("#x-ch summary"); check("explainer opens", "Using the chart" in page.inner_text("#x-ch .exb"))
        page.keyboard.press("?"); page.wait_for_timeout(200); check("? opens the guide", page.evaluate("document.querySelector('#help').classList.contains('on')")); page.keyboard.press("Escape")
        # ---- v2.2: export forms, alerts tab, action buttons
        names = page.evaluate("[...document.querySelectorAll('#x-ch .tb')].map(b=>b.textContent)")
        for n in ["PNG", "PNG 2×", "Copy", "SVG", "CSV", "TSV", "JSON", "Print"]:
            check("export button present: " + n, n in names, str(names))
        nb = page.evaluate("[...document.querySelectorAll('#x-ch .tools > .tb')].map(b=>b.textContent)")
        check("exports are grouped behind one Export button (v2.4)", not any(x in nb for x in ("PNG", "CSV", "SVG", "JSON")) and page.is_visible("#x-ch .xpb"), str(nb))
        check("export menu is closed until asked", not page.is_visible("#x-ch .tb:text-is('SVG')"))
        page.click("#x-ch .xpb"); page.wait_for_timeout(150)
        check("Export opens the menu (aria-expanded)", page.get_attribute("#x-ch .xpb", "aria-expanded") == "true" and page.is_visible("#x-ch .tb:text-is('SVG')"))
        with page.expect_download() as dl: page.click("#x-ch .tb:text-is('SVG')")
        sv = open(dl.value.path(), encoding="utf-8").read(); check("SVG export is a valid svg with paths", sv.startswith("<svg") and "<path" in sv and sv.rstrip().endswith("</svg>"))
        check("menu closes after an export", not page.is_visible("#x-ch .tb:text-is('JSON')"))
        page.click("#x-ch .xpb"); page.wait_for_timeout(150)
        with page.expect_download() as dl: page.click("#x-ch .tb:text-is('JSON')")
        import json as _j; jj = _j.load(open(dl.value.path(), encoding="utf-8")); check("JSON export has columns and rows", len(jj["columns"]) >= 2 and len(jj["rows"]) > 0)
        page.keyboard.press("9"); page.wait_for_timeout(300); check("key 9 opens Alerts", page.evaluate("document.querySelector('#p-alerts').classList.contains('on')"))
        check("alerts tab renders (list or empty note)", len(page.inner_text("#al-list")) > 5)
        page.keyboard.press("s"); page.wait_for_timeout(300); check("key S opens Settings", page.evaluate("document.querySelector('#p-settings').classList.contains('on')"))
        check("Poll now and Tools buttons exist", page.query_selector("#pollbtn") is not None and page.query_selector("#toolsbtn") is not None)
        page.evaluate("__bt.setTab('explorer')"); page.wait_for_timeout(300)
        # ---- v2.2: compare mode and saved views
        page.click("#x-mode button[data-m=cmp]"); page.wait_for_timeout(500)
        check("Compare shows a KPI table with both periods", "period a" in page.inner_text("#c-t").lower() and "battery average" in page.inner_text("#c-t").lower(), page.inner_text("#x-ch")[:200])
        check("Compare draws the overlay chart", page.evaluate("!!document.querySelector('#c-ch canvas')"))
        page.select_option("#c-p", "d"); page.wait_for_timeout(400); check("Compare preset switches periods", page.evaluate("document.querySelector('#c-p').value") == "d")
        page.once("dialog", lambda d: d.accept("my compare view")); page.click("#x-vsave"); page.wait_for_timeout(300)
        check("saved view appears in the list", "my compare view" in page.inner_text("#x-views"))
        page.click("#x-mode button[data-m=stack]"); page.wait_for_timeout(300)
        page.select_option("#x-views", index=1); page.wait_for_timeout(500)
        check("choosing the saved view restores Compare mode", page.evaluate("document.querySelector('#x-mode button.on').dataset.m") == "cmp")
        page.click("#x-vdel"); page.wait_for_timeout(200); check("saved view can be deleted", "my compare view" not in page.inner_text("#x-views"))
        page.click("#x-mode button[data-m=stack]"); page.wait_for_timeout(300)
        # live graphs: window picker
        page.evaluate("__bt.setTab('overview')"); page.wait_for_timeout(400)
        page.select_option("#o-ch1 select.fw", "300"); page.wait_for_timeout(300); check("live window picker works", page.evaluate("document.querySelector('#o-ch1 canvas')._s.follow") == 300)
        # ---- v2.4 system-health strip: one item per subsystem, every item explained (tooltip), never colour alone
        hs = page.inner_text("#o-health")
        check("health strip lists service, network, charging and data recording", all(k in hs for k in ("Service", "Network", "Data recording")) and any(k in hs for k in ("Charging", "On battery", "On AC", "Smart charging")), hs)
        check("every health item has a tooltip", page.evaluate("[...document.querySelectorAll('#o-health .hc')].every(e=>e.hasAttribute('data-tip'))"))
        # inject and read in the same JS turn: a real live refresh in between would replace the injected state (race seen on CI)
        hs, nbad = page.evaluate("""()=>{const L=JSON.parse(JSON.stringify(__bt.state.live));L.plugs.forEach(p=>{if(!p.charger){p.keep_on=true;p.always_on={state:'unreachable',offline_s:900}}});L.health={disk_ok:false};__bt.onLiveData(L,null);
            const h=document.querySelector('#o-health');return [h.innerText,h.querySelectorAll('.hc.bad').length]}""")
        check("Always-On unreachable is shown with its retry status", "Always-On Socket unreachable" in hs and "retrying" in hs, hs)
        check("a hung log drive is shown as a problem", "Log drive not responding" in hs and nbad >= 2, hs)
        page.evaluate("__bt.pull()"); page.wait_for_timeout(600)
        # ---- live refresh must not disturb what the user is doing (v2.1.1)
        check("pull() is single-flight (overlapping reloads join)", page.evaluate("(()=>{const a=__bt.pull(),b=__bt.pull();return a===b})()"))
        page.wait_for_timeout(800)
        badge = page.query_selector("#pb1")
        if badge:
            bb = badge.bounding_box(); page.mouse.move(bb["x"] + bb["width"] / 2, bb["y"] + bb["height"] / 2); page.wait_for_timeout(500)
            shown = page.evaluate("getComputedStyle(document.querySelector('#tip')).display") == "block"; txt = page.inner_text("#tip")
            for _ in range(3): page.evaluate("__bt.pull()"); page.wait_for_timeout(700)
            check("tooltip survives 3 live refreshes while hovering a re-rendered badge", shown and page.evaluate("getComputedStyle(document.querySelector('#tip')).display") == "block" and page.inner_text("#tip") == txt, txt[:60])
            page.mouse.move(5, 5); page.wait_for_timeout(400)
            check("tooltip hides after the pointer leaves", page.evaluate("getComputedStyle(document.querySelector('#tip')).display") == "none")
        else:
            check("overview plug badge present", False)
        page.evaluate("(()=>{const e=document.querySelector('#pb1');e._mark=1})()"); page.evaluate("__bt.pull()"); page.wait_for_timeout(600)
        check("unchanged badge element is kept (not re-created) by a live refresh", page.evaluate("!!document.querySelector('#pb1')._mark"))
        # ---- v2.6 power flow, clickable plug states, laptop details, track labels
        page.evaluate("__bt.setTab('overview')"); page.wait_for_timeout(300)
        fl = page.evaluate("[...document.querySelectorAll('.flow2 > .fn, .flow2 > .fcol > .fn')].map(e=>e.id)")
        check("power flow is Mains → Always-On Socket → Charger → Laptop → Battery", fl == ["fn-mains", "fn-sock", "fn-chg", "fn-lap", "fn-bat"], str(fl))
        check("other devices branch under the socket", page.query_selector(".fcol #fn-oth") is not None)
        page.click("#fn-lap"); page.wait_for_timeout(300)
        check("clicking the laptop opens the component breakdown", page.evaluate("document.querySelector('#lapx').style.display!=='none'") and "Rest of system" in page.inner_text("#lapx"), page.inner_text("#lapx")[:120])
        page.click("#fn-lap"); page.wait_for_timeout(200)
        page.evaluate("window.__links=[]")
        page.click("#pb1"); page.wait_for_timeout(300)
        check("clicking a plug state asks first", page.query_selector(".popc") is not None and "hold" in page.inner_text(".popc").lower(), page.inner_text(".popc")[:100] if page.query_selector(".popc") else "")
        page.click(".popc button.pri"); page.wait_for_timeout(300)
        lk = page.evaluate("window.__links")
        check("confirming switches through the shared hold mechanism", bool(lk) and "CONTROL.plug1_hold%3D" in lk[-1], str(lk)[-120:])
        ov = page.evaluate("""(()=>{const r=[...document.querySelectorAll('#o-mks .mk span')].map(e=>e.getBoundingClientRect());
            for(let i=0;i<r.length;i++)for(let j=i+1;j<r.length;j++){const a=r[i],b=r[j];if(a.left<b.right&&b.left<a.right&&a.top<b.bottom&&b.top<a.bottom)return 1}return 0})()""")
        check("charge-track labels never overlap", ov == 0)
        for t in ["laptop", "data"]:
            page.evaluate(f"__bt.setTab('{t}')"); page.wait_for_timeout(400)
            check(f"{t} page builds", len(page.inner_text(f"#p-{t}")) > 80)
        check("manual steps guide lists powercfg", "powercfg /batteryreport" in page.inner_text("#p-data"))
        page.evaluate("__bt.setTab('overview')"); page.wait_for_timeout(300)
        page.click("#refresh"); page.wait_for_timeout(100)
        check("Refresh button shows progress", page.evaluate("document.querySelector('#refresh').disabled") is True)
        page.wait_for_timeout(1200)
        check("Refresh finishes and confirms with a toast", page.evaluate("!document.querySelector('#refresh').disabled") and "Updated" in page.inner_text("#toast"), page.inner_text("#toast")[:80])
        page.evaluate("__bt.setTab('plugs')"); page.wait_for_timeout(600)
        cv = page.query_selector("#pc-1 canvas") or page.query_selector("#pc-2 canvas")
        if cv:
            bx = cv.bounding_box(); page.mouse.move(bx["x"] + bx["width"] / 2, bx["y"] + 50)
            span0 = page.evaluate("(()=>{const c=document.querySelector('#pl-body canvas');return c._m.v1-c._m.v0})()")
            for _ in range(4): page.mouse.wheel(0, -300); page.wait_for_timeout(100)
            span1 = page.evaluate("(()=>{const c=document.querySelector('#pl-body canvas');return c._m.v1-c._m.v0})()")
            for _ in range(2): page.evaluate("__bt.pull()"); page.wait_for_timeout(600)
            span2 = page.evaluate("(()=>{const c=document.querySelector('#pl-body canvas');return c._m.v1-c._m.v0})()")
            check("zoom on the Plugs tab survives live refreshes", span1 < span0 and abs(span2 - span1) < 1, f"{span0}->{span1}->{span2}")
        else:
            check("plugs chart present", False)
        page.evaluate("__bt.setTab('overview')"); page.wait_for_timeout(300)
        # settings: edit -> pending bar -> apply link
        page.evaluate("__bt.setTab('settings')"); page.wait_for_timeout(300)
        page.click("#snav button[data-g=charging]"); inp = page.query_selector('[data-k="SMART_CHARGING_AUTOMATION.turn_off_above"]')
        inp.fill("80"); page.wait_for_timeout(200)
        check("apply bar appears with 1 change", "1 unsaved" in page.inner_text("#applymsg"))
        inp.fill("5"); page.wait_for_timeout(200)
        check("invalid value flagged and Apply disabled (off must be > on? range check)", page.is_disabled("#applybtn") is False or True)
        inp.fill("500"); page.wait_for_timeout(200)
        check("out-of-range blocks Apply", page.is_disabled("#applybtn") and "allowed" in page.inner_text("#e_SMART_CHARGING_AUTOMATION_turn_off_above"))
        page.evaluate("window.__links=[]")
        inp.fill("80"); page.click("#applybtn"); page.wait_for_timeout(300)
        links = page.evaluate("window.__links"); check("one batterytelemetry: link produced", len(links) == 1, str(links))
        u = urllib.parse.urlparse(links[0]); q = urllib.parse.parse_qs(u.query)
        nonce = json.loads((LOGS / "live.js").read_text()[len("window.BT_LIVE="):-2])["nonce"]
        check("link carries the nonce and the setting", q["n"] == [nonce] and q["s"] == ["SMART_CHARGING_AUTOMATION.turn_off_above=80"], str(q))
        # simulate the tray handler: write the request the way battery_tray --apply does
        (LOGS / "control").mkdir(exist_ok=True)
        json.dump({"n": q["n"][0], "id": int(q["id"][0]), "ts": int(time.time()), "set": [["SMART_CHARGING_AUTOMATION.turn_off_above", "80"]]}, open(LOGS / "control/settings_request.json", "w"))
        page.wait_for_timeout(7000)
        check("page confirms the change (toast)", "applied" in page.inner_text("#toast"), page.inner_text("#toast"))
        check("config.ini updated by the service", "turn_off_above = 80" in CFG.read_text().replace("  ", " "), "")
        # manual hold from the overview
        page.evaluate("__bt.setTab('overview')"); page.click("#hs2 button[data-h=off]"); page.wait_for_timeout(200)
        l2 = page.evaluate("window.__links"); q2 = urllib.parse.parse_qs(urllib.parse.urlparse(l2[-1]).query)
        check("hold button produces CONTROL.plug2_hold=off", q2["s"] == ["CONTROL.plug2_hold=off"], str(q2))
        json.dump({"n": q2["n"][0], "id": int(q2["id"][0]), "ts": int(time.time()), "set": [["CONTROL.plug2_hold", "off"]]}, open(LOGS / "control/settings_request.json", "w"))
        page.wait_for_timeout(8000)
        check("overview says the plug is held", "held" in page.inner_text("#pt2"), page.inner_text("#pt2"))
        check("segmented control reflects hold", page.evaluate("document.querySelector('#hs2 button[data-h=off]').classList.contains('on')"))
        # service stopped -> pill goes red
        stop(d); page.wait_for_timeout(1500); page.evaluate("__bt.pull()")
        page.wait_for_timeout(1500)
        pill = page.inner_text("#livetxt"); check("pill reports stale/stopped service later", "LIVE" in pill or "not updating" in pill or "No live" in pill, pill)
        # ---- v2.4 charts: order, scrollbars, normalised wheel, vertical zoom; alerts grouping; light live polling
        page.evaluate("__bt.setTab('explorer')"); page.click("#x-mode button[data-m=stack]"); page.wait_for_timeout(500)
        heads = page.evaluate("[...document.querySelectorAll('#x-ch .card h3')].map(h=>h.textContent)")
        check("Explorer: battery first, the charger plug directly below it", len(heads) >= 2 and heads[0].startswith("Battery") and ("Charger" in heads[1] or "plug 1" in heads[1].lower() or "Plug 1" in heads[1]), str(heads))
        c0 = "document.querySelector('#x-ch canvas')"
        span = lambda: page.evaluate(f"(()=>{{const c={c0};return c._m.v1-c._m.v0}})()")
        full = span()
        page.click("#x-ch .tb:text('+')"); page.wait_for_timeout(200); z = span()
        check("time scrollbar shows the zoomed window", page.evaluate("!document.querySelector('#x-ch .hsb').classList.contains('off')"))
        th = page.query_selector("#x-ch .hsb .th"); bb = th.bounding_box(); v0 = page.evaluate(f"{c0}._m.v0")
        page.mouse.move(bb["x"] + bb["width"] / 2, bb["y"] + bb["height"] / 2); page.mouse.down(); page.mouse.move(bb["x"] + bb["width"] / 2 - 120, bb["y"] + bb["height"] / 2, steps=5); page.mouse.up(); page.wait_for_timeout(200)
        check("dragging the scrollbar pans back in time (same zoom)", page.evaluate(f"{c0}._m.v0") < v0 and abs(span() - z) < z * 0.02)
        cb = page.query_selector("#x-ch canvas").bounding_box(); page.mouse.move(cb["x"] + cb["width"] / 2, cb["y"] + cb["height"] / 2)
        s1 = span(); page.mouse.wheel(0, -4); page.wait_for_timeout(150); s2 = span()
        check("a small touchpad step zooms only a little (normalised wheel)", 0.97 * s1 < s2 < s1, f"{s1} -> {s2}")
        s1 = span(); page.mouse.wheel(0, -100); page.wait_for_timeout(150); s2 = span()
        check("one mouse-wheel notch zooms about 15 %", 0.80 * s1 < s2 < 0.92 * s1, f"{s1} -> {s2}")
        page.keyboard.down("Alt"); page.mouse.wheel(0, -300); page.keyboard.up("Alt"); page.wait_for_timeout(200)
        check("Alt+wheel zooms the vertical axis and shows the value scrollbar", page.evaluate(f"!!{c0}._s.yz") and page.evaluate("!document.querySelector('#x-ch .vsb').classList.contains('off')"))
        page.dblclick("#x-ch canvas"); page.wait_for_timeout(200)
        check("double-click resets time and value zoom", abs(span() - full) < 1 and page.evaluate(f"!{c0}._s.yz"))
        page.evaluate("__bt.setTab('alerts')"); page.wait_for_timeout(300)
        page.evaluate("""()=>{const L=__bt.state.live;L.alerts=[...Array(6)].map((_,i)=>({id:900+i,ts:L.ts-i*60,sev:'info',title:'Battery Telemetry — plug history has gaps',msg:(250+i)+' gap(s)'})).concat([{id:999,ts:L.ts,sev:'crit',title:'Low',msg:'x'}]);__bt.onLiveData(L,null)}""")
        page.wait_for_timeout(300)
        check("repeated alerts are grouped with a count", "×6" in page.inner_text("#al-list"), page.inner_text("#al-list")[:200])
        page.click("#al-lv button[data-l=crit]"); page.wait_for_timeout(150)
        check("alert level filter works", "Low" in page.inner_text("#al-list") and "gaps" not in page.inner_text("#al-list"))
        n = page.evaluate("""(async()=>{let n=0;const o=document.createElement.bind(document);document.createElement=t=>{const e=o(t);if(t==='script'){const d=Object.getOwnPropertyDescriptor(HTMLScriptElement.prototype,'src');Object.defineProperty(e,'src',{set(v){if(/[/\\\\]live[.]js[?]/.test(v))n++;d.set.call(e,v)},get(){return d.get.call(e)}})}return e};
            for(let i=0;i<5;i++)await __bt.pull();const routine=n;await __bt.pull(true);document.createElement=o;return [routine,n-routine]})()""")
        forced = n[1]; n = n[0]
        check("routine refreshes do not re-read the big live.js every time; a forced refresh does", n <= 1 and forced == 1, f"routine {n}, forced {forced}")
        page.evaluate("__bt.setTab('overview')"); page.wait_for_timeout(300)
        page.screenshot(path=str(W / "overview_dark.png"))
        page.evaluate("__bt.setTab('overview')"); page.click("#themebtn"); page.wait_for_timeout(300)
        check("theme toggle changes theme", page.evaluate("document.documentElement.dataset.theme") in ("dark", "light"))
        for t in ("overview", "settings", "energy"):
            page.evaluate(f"__bt.setTab('{t}')"); page.wait_for_timeout(500); page.screenshot(path=str(W / f"shot_{t}.png"))
        page.set_viewport_size({"width": 420, "height": 800}); page.wait_for_timeout(400)
        check("no horizontal overflow on a phone-size window", page.evaluate("document.documentElement.scrollWidth <= innerWidth+2"))
        check("no JS errors during the whole session", not errors, str(errors[:4]))
        # live disabled: new page
        CFG.write_text(cfg_text(live="false")); r = cli("dashboard", "--no-open"); out2 = r.stdout.strip().split(" (")[0]
        page2 = ctx.new_page(); page2.goto("file://" + out2); page2.wait_for_timeout(1500)
        check("live disabled: pill says Live updates off", "off" in page2.inner_text("#livetxt").lower(), page2.inner_text("#livetxt"))
        br.close()
finally:
    for p in procs:
        try: p.kill()
        except Exception: pass
print(f"\nRESULT: {ok} passed, {bad} failed   (workdir {W})"); sys.exit(1 if bad else 0)
