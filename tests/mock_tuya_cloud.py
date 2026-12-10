#!/usr/bin/env python3
"""Local mock of the Tuya OpenAPI (just enough for tools/tuya_smartlife_exporter.py).  Test-only.
Verifies the HMAC-SHA256 signature exactly like Tuya does, enforces a 7-day log retention (wide log
queries are rejected like the real cloud does), paginates logs, and serves 3 devices:
plug 1, plug 2 (metered plugs, cz) and a bulb (dj, no statistics)."""
import hashlib, hmac, json, sys, threading, time, datetime as dt
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import urlsplit, parse_qsl

CID, SECRET = "mockclientid", "mocksecret0123456789"
UID = "az1700000000000000000"
NOW = int(time.time())
TOKEN = "tok_" + hashlib.md5(str(NOW).encode()).hexdigest()
P1, P2, BULB = "d79815642f701afdb1omje", "d7e15b2addd518dec8rl31", "bulbbulbbulbbulb0001"
DEVICES = {
    P1: {"id": P1, "name": "Laptop Charger", "category": "cz", "product_name": "Wipro DSP1100", "online": True, "uid": UID, "local_key": "SUPERSECRETKEY1", "ip": "49.1.1.1", "mac": "2c:b4:71:aa:83:f9", "create_time": int(dt.datetime(2026, 9, 28).timestamp()), "time_zone": "+05:30"},
    P2: {"id": P2, "name": "Always-On Socket", "category": "cz", "product_name": "Helea 10A", "online": True, "uid": UID, "local_key": "SUPERSECRETKEY2", "create_time": int(dt.datetime(2026, 10, 5).timestamp())},
    BULB: {"id": BULB, "name": "Desk Bulb", "category": "dj", "product_name": "Bulb", "online": False, "uid": UID, "local_key": "SUPERSECRETKEY3", "create_time": int(dt.datetime(2026, 8, 1).timestamp())},
}
FIRST_DAY = {P1: dt.date(2026, 9, 28), P2: dt.date(2026, 10, 5)}
SPEC = {"status": [
    {"code": "switch_1", "type": "Boolean", "values": "{}"},
    {"code": "add_ele", "type": "Integer", "values": json.dumps({"unit": "kWh", "scale": 3})},
    {"code": "cur_current", "type": "Integer", "values": json.dumps({"unit": "mA", "scale": 0})},
    {"code": "cur_power", "type": "Integer", "values": json.dumps({"unit": "W", "scale": 1})},
    {"code": "cur_voltage", "type": "Integer", "values": json.dumps({"unit": "V", "scale": 1})}]}
STATE = {"calls": 0, "bad_sig": 0, "wide_rejected": 0, "log_calls": 0}

def day_val(dev, d):  # deterministic daily kWh
    return round(0.5 + ((d.toordinal() * (3 if dev == P1 else 5)) % 17) / 10, 3)

def logs_for(dev, start_ms, end_ms):
    out = []
    t = max(start_ms, (NOW - 6 * 86400) * 1000)
    while t < min(end_ms, NOW * 1000):
        n = t // 60000
        out += [{"code": "cur_voltage", "value": 2300 + n % 7, "event_time": t},
                {"code": "cur_power", "value": 600 + n % 50, "event_time": t},
                {"code": "cur_current", "value": 280 + n % 9, "event_time": t},
                {"code": "switch_1", "value": (n % 5) != 0, "event_time": t + 1000},
                {"code": "add_ele", "value": 1 + n % 3, "event_time": t + 2000}]
        t += 30 * 60 * 1000
    return sorted(out, key=lambda e: -e["event_time"])

class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def _send(self, obj, code=200):
        b = json.dumps(obj).encode(); self.send_response(code); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
    def do_GET(self):
        STATE["calls"] += 1
        u = urlsplit(self.path); q = dict(parse_qsl(u.query)); path = u.path
        canon = path + ("?" + "&".join(f"{k}={v}" for k, v in sorted(q.items())) if q else "")
        h = self.headers; tok = h.get("access_token") or ""
        sts = f"GET\n{hashlib.sha256(b'').hexdigest()}\n\n{canon}"
        want = hmac.new(SECRET.encode(), (CID + tok + h.get("t", "") + sts).encode(), hashlib.sha256).hexdigest().upper()
        if h.get("client_id") != CID or h.get("sign") != want:
            STATE["bad_sig"] += 1; return self._send({"success": False, "code": 1004, "msg": "sign invalid", "t": int(time.time() * 1000)})
        if path != "/v1.0/token" and tok != TOKEN:
            return self._send({"success": False, "code": 1010, "msg": "token invalid", "t": int(time.time() * 1000)})
        ok = lambda r: self._send({"success": True, "result": r, "t": int(time.time() * 1000)})
        no = lambda c, m: self._send({"success": False, "code": c, "msg": m, "t": int(time.time() * 1000)})
        if path == "/v1.0/token": return ok({"access_token": TOKEN, "expire_time": 7200, "uid": UID})
        if path == f"/v1.0/users/{UID}/devices": return ok(list(DEVICES.values()))
        if path == "/v1.0/iot-01/associated-users/devices": return ok({"devices": list(DEVICES.values()), "has_more": False})
        parts = path.strip("/").split("/")  # v1.0 devices <id> <what...>
        if len(parts) >= 3 and parts[1] == "devices":
            dev = parts[2]; what = "/".join(parts[3:])
            if dev not in DEVICES: return no(1106, "device not found")
            if what == "": return ok(DEVICES[dev])
            if what == "specifications": return ok(SPEC if dev != BULB else {"status": []})
            if what == "status": return ok([{"code": "switch_1", "value": True}, {"code": "cur_voltage", "value": 2304}, {"code": "cur_power", "value": 655}] if dev != BULB else [])
            if what == "all-statistic-type": return ok([{"code": "add_ele", "stat_type": "sum"}] if dev != BULB else [])
            if what == "statistics/total": return ok({"total": "12.345"} if dev != BULB else None) if dev != BULB else no(2001, "no stat")
            if what == "statistics/months":
                s, e = q["start_month"], q["end_month"]
                if s[:4] != e[:4]: return no(2007, "months must be in the same year")
                res = {}
                for m in range(int(s[4:]), int(e[4:]) + 1):
                    ym = dt.date(int(s[:4]), m, 1)
                    if ym > dt.date.fromtimestamp(NOW): continue
                    first = FIRST_DAY[dev]
                    tot = sum(day_val(dev, ym.replace(day=d)) for d in range(1, 29) if ym.replace(day=d) >= first) if ym >= first.replace(day=1) else 0
                    res[f"{ym.year}{ym.month:02d}"] = f"{tot:.3f}"
                return ok({"months": res})
            if what == "statistics/days":
                s = dt.datetime.strptime(q["start_day"], "%Y%m%d").date(); e = dt.datetime.strptime(q["end_day"], "%Y%m%d").date()
                if (e - s).days > 30: return no(2007, "range > 31 days")
                res = {}; d = s
                while d <= e and d <= dt.date.fromtimestamp(NOW):
                    res[d.strftime("%Y%m%d")] = f"{day_val(dev, d) if d >= FIRST_DAY[dev] else 0:.3f}"; d += dt.timedelta(days=1)
                return ok({"days": res})
            if what == "statistics/hours":
                d = dt.datetime.strptime(q["date"], "%Y%m%d").date()
                return ok({"hours": {f"{q['date']}{h:02d}": f"{(day_val(dev, d) / 24 if d >= FIRST_DAY[dev] else 0):.3f}" for h in range(24)}})
            if what in ("report-logs", "logs"):
                STATE["log_calls"] += 1
                st, en = int(q["start_time"]), int(q["end_time"])
                if st < (NOW - 8 * 86400) * 1000:
                    STATE["wide_rejected"] += 1; return no(2008, "time range exceeds retention")
                allr = logs_for(dev, st, en) if what == "report-logs" else []
                size = int(q.get("size", 100)); off = int(q.get("last_row_key") or 0)
                page = allr[off:off + size]; more = off + size < len(allr)
                return ok({"logs": page, "has_more": more, "last_row_key": str(off + size) if more else ""})
        return no(404, "unknown path " + path)

def serve(port=0):
    srv = HTTPServer(("127.0.0.1", port), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv

if __name__ == "__main__":
    s = serve(int(sys.argv[1]) if len(sys.argv) > 1 else 0)
    print("listening on", s.server_address[1]); threading.Event().wait()
