#!/usr/bin/env python3
"""plug-enable: must PROVE the key against the plug before enabling; wrong key / wrong length change nothing."""
import os, re, subprocess, sys, tempfile, time
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
W = tempfile.mkdtemp(prefix="bt_pe_"); PORT = 16671; KEY = "AbCdEf0123456789"; fails = 0
def check(n, c, d=""):
    global fails; fails += (not c); print(("PASS " if c else "FAIL ") + n + ("" if c else f"  [{d}]"))
cfgp = os.path.join(W, "config.ini")
txt = open(os.path.join(ROOT, "config.ini")).read()
txt = re.sub(r"(\[SMART_PLUG_2\].*?)ip_address = [\d.]+", r"\g<1>ip_address = 127.0.0.1", txt, flags=re.S)
txt = re.sub(r"(\[SMART_PLUG_2\].*?)port = \d+", rf"\g<1>port = {PORT}", txt, flags=re.S)
txt = re.sub(r"(\[SMART_PLUG_2\].*?)local_key = [^\n]*", r"\g<1>local_key = <TUYA_LOCAL_KEY_PLUG2>", txt, flags=re.S)
txt = re.sub(r"(\[SMART_PLUG_2\].*?)mac = [^\n]*", r"\g<1>mac = 50:8a:06:98:25:17", txt, flags=re.S)
txt = re.sub(r"(\[SMART_PLUG_1\].*?)enabled = true", r"\g<1>enabled = false", txt, count=1, flags=re.S)
txt = re.sub(r"(?m)^log_directory.*", f"log_directory = {W}/logs", txt)
open(cfgp, "w").write(txt)
mock = subprocess.Popen([sys.executable, os.path.join(ROOT, "tools/tuya_mock.py"), "--version", "3.5", "--port", str(PORT), "--key", KEY, "--id", "d7e15b2addd518dec8rl31", "--state", os.path.join(W, "st.json")], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
time.sleep(1.5)
def run(*a, inp=""): return subprocess.run([EXE, *a, "--config", cfgp], input=inp, capture_output=True, text=True, timeout=60)
try:
    before = open(cfgp).read()
    r = run("plug-enable", "2", inp="short\n"); check("wrong-length key rejected, config untouched", r.returncode != 0 and open(cfgp).read() == before, r.stderr)
    r = run("plug-enable", "2", inp="0000000000000000\n"); check("wrong key (plug can't decrypt) rejected, config untouched", r.returncode != 0 and open(cfgp).read() == before, r.stdout + r.stderr)
    check("wrong key is not echoed in output", "0000000000000000" not in r.stdout + r.stderr)
    r = run("plug-enable", "2", inp=KEY + "\n")
    new = open(cfgp).read()
    check("correct key accepted", r.returncode == 0 and "OK — protocol 3.5" in r.stdout, r.stdout + r.stderr)
    check("reports energy meter", "metered=true" in r.stdout and "energy meter detected" in r.stdout, r.stdout)
    check("config now enabled + key + protocol pinned", re.search(r"\[SMART_PLUG_2\][^\[]*enabled = true", new) and KEY in new and re.search(r"\[SMART_PLUG_2\][^\[]*protocol_version = 3\.5", new))
    check("key never printed", KEY not in r.stdout + r.stderr)
    check("backup written", os.path.exists(cfgp.replace(".ini", ".ini.bak")))
    o = run("config", "list"); check("config list masks key", KEY not in o.stdout, o.stdout[-200:])
    r = run("plug-enable", "9"); check("bad plug number rejected", r.returncode != 0)
    r = run("check-config"); check("check-config OK afterwards", r.returncode == 0 and "plug 2: enabled=true configured=true" in r.stdout, r.stdout)
finally:
    mock.kill()
print(f"RESULT: {'ALL PASS' if not fails else str(fails)+' FAILED'}"); sys.exit(1 if fails else 0)
