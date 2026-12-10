#!/usr/bin/env python3
"""End-to-end test of tools/tuya_smartlife_exporter.py against the local mock cloud (no real network)."""
import json, os, subprocess, sys, tempfile, pathlib, csv
sys.path.insert(0, os.path.dirname(__file__))
import mock_tuya_cloud as m
ROOT = pathlib.Path(__file__).resolve().parent.parent
ok = fail = 0
def check(c, msg):
    global ok, fail
    if c: ok += 1
    else: fail += 1; print("FAIL:", msg)
srv = m.serve(); port = srv.server_address[1]
work = pathlib.Path(tempfile.mkdtemp(prefix="bt_exp_"))
env = dict(os.environ, TUYA_ACCESS_ID=m.CID, TUYA_ACCESS_SECRET=m.SECRET, TUYA_REGION="in", PYTHONDONTWRITEBYTECODE="1")
cmd = [sys.executable, "-I", str(ROOT / "tools" / "tuya_smartlife_exporter.py"), "--base-url", f"http://127.0.0.1:{port}", "--output-dir", "exports",
       "--plug1-id", m.P1, "--plug2-id", m.P2, "--rate-limit-ms", "0", "--earliest-year", "2026", "--hourly-days", "2"]
r = subprocess.run(cmd, cwd=work, env=env, capture_output=True, text=True, timeout=300)
check(r.returncode == 0, "exporter exit code %s\n%s\n%s" % (r.returncode, r.stdout[-1500:], r.stderr[-800:]))
check(m.STATE["bad_sig"] == 0, "signature rejected %d times" % m.STATE["bad_sig"])
check(m.STATE["wide_rejected"] > 0, "wide log window should be tried first and rejected (retention), then fall back")
exp = sorted((work / "exports").glob("export_*"))
check(len(exp) == 1, "one export dir"); d = exp[0]
names = {p.name for p in d.iterdir()}
for need in ("ALL_DEVICES_inventory.csv", "ALL_DEVICES_daily_statistics.csv", "ALL_DEVICES_monthly_statistics.csv", "ALL_DEVICES_hourly_statistics.csv",
             "ALL_DEVICES_event_logs.csv", "ALL_DEVICES_cumulative_totals.csv", "ALL_DEVICES_raw_snapshot.json", "bt_cloudstats.json", "bt_history_plug1.json", "bt_history_plug2.json"):
    check(need in names, "missing " + need)
check(not (work / "tuya_config.json").exists(), "credentials must NOT be saved by default")
raw = (d / "ALL_DEVICES_raw_snapshot.json").read_text()
check("SUPERSECRETKEY" not in raw, "raw snapshot leaks a local key")
cs = json.loads((d / "bt_cloudstats.json").read_text())
check(cs["schema"] == "bt-cloudstats-v1" and len(cs["devices"]) == 3, "3 devices in cloudstats")
blob = json.dumps(cs)
check("SUPERSECRETKEY" not in blob and m.P1 not in blob and "49.1.1.1" not in blob and "2c:b4:71" not in blob, "cloudstats must contain no key/id/ip/mac")
p1 = [x for x in cs["devices"] if x["name"] == "Laptop Charger"][0]
check(p1["oldest"] <= "2026-09-28" and len(p1["daily"]["add_ele"]) > 20 and "2026-09" in "".join(p1["monthly"]["add_ele"]), "plug1 daily/monthly present")
check(p1["totals"].get("add_ele") == 12.345, "lifetime total")
check(len(p1["hourly"]["add_ele"]) >= 24, "hourly present")
check(len(p1["events"]) > 100, "events present")
h1 = json.loads((d / "bt_history_plug1.json").read_text())
check(h1["schema"] == "bt-history-v1" and h1["plug"] == 1 and len(h1["records"]) > 100, "plug1 history records")
check(all("ts" in x for x in h1["records"]) and any("energy_wh" in x and "power_w" in x for x in h1["records"]), "records carry measurements")
check(json.dumps(h1).find(m.P1) < 0, "history file has no device id")
with open(d / "ALL_DEVICES_inventory.csv", encoding="utf-8-sig") as f:
    rows = list(csv.DictReader(f))
check(len(rows) == 3 and {x["device_name"] for x in rows} == {"Laptop Charger", "Always-On Socket", "Desk Bulb"}, "inventory rows")
# cleanup refuses inside a program folder
prog = work / "prog"; (prog / "logs").mkdir(parents=True); (prog / "config.ini").write_text("[X]\n"); (prog / "logs" / "a.tmp").write_text("x")
r2 = subprocess.run([sys.executable, "-I", str(ROOT / "tools" / "tuya_smartlife_exporter.py"), "--cleanup", "--yes", "--output-dir", "exports"], cwd=prog, env=env, capture_output=True, text=True)
check((prog / "logs" / "a.tmp").exists(), "cleanup must not delete inside program folder: " + r2.stdout)
# cleanup in an export folder keeps the exports
(work / "tuya_config.json").write_text("{}"); (d / ".x.tmp").write_text("x")
r3 = subprocess.run([sys.executable, "-I", str(ROOT / "tools" / "tuya_smartlife_exporter.py"), "--cleanup", "--yes", "--output-dir", "exports"], cwd=work, env=env, capture_output=True, text=True)
check(not (work / "tuya_config.json").exists() and not (d / ".x.tmp").exists() and (d / "bt_cloudstats.json").exists(), "cleanup removes creds/tmp, keeps exports: " + r3.stdout)
# --print-key: only the key on stdout, nothing else; unknown device -> failure and empty stdout; BT_EXPORT_DIR default
rk = subprocess.run([sys.executable, "-I", str(ROOT / "tools" / "tuya_smartlife_exporter.py"), "--base-url", f"http://127.0.0.1:{port}", "--print-key", m.P2, "--rate-limit-ms", "0"], cwd=work, env=env, capture_output=True, text=True, timeout=120)
check(rk.returncode == 0 and rk.stdout.strip() == "SUPERSECRETKEY2", "print-key stdout must be exactly the key: %r / %r" % (rk.stdout, rk.stderr[-200:]))
rk2 = subprocess.run([sys.executable, "-I", str(ROOT / "tools" / "tuya_smartlife_exporter.py"), "--base-url", f"http://127.0.0.1:{port}", "--print-key", "nosuchdevice", "--rate-limit-ms", "0"], cwd=work, env=env, capture_output=True, text=True, timeout=120)
check(rk2.returncode != 0 and rk2.stdout.strip() == "", "unknown device: no stdout, non-zero exit")
check(not (work / "tuya_config.json").exists(), "print-key must not save credentials")
envx = dict(env, BT_EXPORT_DIR=str(work / "viaenv"))
rx = subprocess.run([sys.executable, "-I", str(ROOT / "tools" / "tuya_smartlife_exporter.py"), "--base-url", f"http://127.0.0.1:{port}", "--rate-limit-ms", "0", "--earliest-year", "2026", "--hourly-days", "0", "--plug1-id", m.P1], cwd=work, env=envx, capture_output=True, text=True, timeout=300)
check(rx.returncode == 0 and list((work / "viaenv").glob("export_*")), "BT_EXPORT_DIR is the default output folder: " + rx.stdout[-300:])
print(f"RESULT: {ok} passed, {fail} failed   (workdir {work})")
print("EXPORT_DIR=" + str(d))
sys.exit(1 if fail else 0)
