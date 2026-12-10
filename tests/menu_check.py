#!/usr/bin/env python3
"""Static checks of BatteryTelemetry_Menu.bat and the docs that describe it."""
import re, sys, os
root = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
bat = open(os.path.join(root, "scripts", "BatteryTelemetry_Menu.bat"), "rb").read()
ok = True
def check(n, c, x=""):
    global ok; ok &= bool(c); print(("  PASS " if c else "  FAIL ") + n + (" " + str(x) if (x and not c) else ""))
txt = bat.decode("ascii", "strict") if all(b < 128 for b in bat) else None
check("menu script is pure ASCII", txt is not None)
txt = txt or ""
labels = re.findall(r"(?m)^:([A-Za-z0-9_]+)\s*$", txt)
check("labels are unique", len(labels) == len(set(l.lower() for l in labels)), [l for l in labels if labels.count(l) > 1])
gotos = set(m.lower() for m in re.findall(r"(?i)goto\s+:?([A-Za-z0-9_]+)", txt)) - {"eof"}
missing = sorted(g for g in gotos if g not in set(l.lower() for l in labels))
check("every goto has a label", not missing, missing)
unused = sorted(l for l in labels if l.lower() not in gotos | set(m.lower() for m in re.findall(r"(?i)call\s+:([A-Za-z0-9_]+)", txt)) and l not in ("NEEDADMIN", "GETPATH", "GETCFG", "FINDPY", "WAITSTOP1"))
check("no unreachable sub-routines (labels never jumped/called)", not unused, unused)
calls = set(m.lower() for m in re.findall(r"(?i)call\s+:([A-Za-z0-9_]+)", txt))
check("every call has a label", calls <= set(l.lower() for l in labels), calls - set(l.lower() for l in labels))
# top-level menu: entries 1..10 and 0, each dispatched
top = txt[txt.index(":MENU"):txt.index(":M_SETUP")]
disp = re.findall(r'if "%C%"=="(\d+)"', top)
check("top-level dispatches 0-10", sorted(map(int, disp)) == list(range(0, 11)), disp)
for sub, n in [("M_SETUP", 3), ("M_MANUAL", 2), ("M_CONFIG", 2), ("M_SERVICE", 5), ("M_UPDATE", 2), ("M_DATA", 4), ("M_CLOUD", 2), ("M_ADV", 2)]:
    i = txt.index(":" + sub + "\n") if (":" + sub + "\n") in txt else txt.index(":" + sub + "\r")
    blk = txt[i:i + 2500].split("\n\n")[0] if False else txt[i:txt.index("goto " + sub, i)]
    nums = re.findall(r'if "%C%"=="(\d+)"', blk)
    check(f"{sub}: options 1..{n} and 0 (back)", sorted(map(int, nums)) == list(range(0, n + 1)), nums)
check("sub-menus return through :BACK / RET", "set \"RET=M_DATA\"" in txt and ":BACK" in txt)
check("direct sub-commands kept (reset/getkey/cloud/dashboard)", all(f'"%~1"=="{c}"' in txt for c in ("reset", "getkey", "cloud", "dashboard")))
check("exe commands used by the menu exist in main.rs", all(c in open(os.path.join(root, "src", "main.rs")).read() for c in ('"verify"', '"merge-logs"', '"plug-hold"', '"keepon"', '"maintenance"', '"paths"', '"report"', '"archive"')))
readme = open(os.path.join(root, "README.md")).read()
mm = readme[readme.index("**Menu map**"):].split("\n")[0]
for k in ("Set up", "Dashboard", "Status", "Manual control", "Configuration", "Service", "Update", "Data", "Cloud tools", "Advanced"):
    check(f"README menu map mentions '{k}'", k in mm and k in txt)
for f in ("README.md", "GEMINI_PROMPT.md", "config.ini", "tools/tuya_smartlife_exporter.py", "src/main.rs", "src/ops.rs", "assets/dashboard.html"):
    t = open(os.path.join(root, f), encoding="utf-8").read()
    bad = re.findall(r"(?i)(?:menu(?: option)?|option)\s+\**(1[1-9]|[2-3]\d)\**\b", t)
    check(f"{f}: no old two-digit menu numbers", not bad, bad)
print("RESULT:", "ALL PASS" if ok else "FAILED"); sys.exit(0 if ok else 1)
