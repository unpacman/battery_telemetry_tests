#!/usr/bin/env python3
"""Mock Tuya smart plug (protocol 3.3 / 3.4 / 3.5) for testing battery_telemetry.

Built on tinytuya's message/crypto primitives, i.e. INDEPENDENT of the Rust
implementation -- a passing run proves wire compatibility with tinytuya.

Control file (JSON, re-read on every request) lets a test change behaviour live:
  {"relay": true, "mode": "normal", "delay": 0, "metered": true, "wrapper": false}
modes: normal | ignore (acks control but never moves the relay) | drop (accept+close) | silent (accept, never reply) | slow (sleep `delay` s)
       | wrongkey (reply with garbage crypto) | push (stray STATUS frame first) | device22
Every command is appended to <state>.log as JSON lines.
"""
import argparse, hashlib, hmac, json, os, socket, struct, sys, threading, time
from tinytuya.core.message_helper import pack_message, unpack_message, parse_header, TuyaMessage
from tinytuya.core.crypto_helper import AESCipher
from tinytuya.core import header as H

DP_QUERY, CONTROL, STATUS, DP_QUERY_NEW, CONTROL_NEW = 0x0A, 0x07, 0x08, 0x10, 0x0D
NEG1, NEG2, NEG3 = 3, 4, 5


def raw_is_neg(raw):
    try:
        return parse_header(raw).cmd in (NEG1, NEG3)
    except Exception:
        return False


class Mock:
    def __init__(self, a):
        self.a = a
        self.key = a.key.encode()
        self.ver = float(a.version)
        self.state = a.state
        self.energy = 123
        if not os.path.exists(self.state):
            self.save({"relay": True, "mode": "normal", "delay": 0, "metered": not a.unmetered, "wrapper": False})

    def load(self):
        for _ in range(5):
            try:
                return json.load(open(self.state))
            except Exception:
                time.sleep(0.02)
        return {"relay": True, "mode": "normal", "delay": 0, "metered": True, "wrapper": False}

    def save(self, d):
        tmp = self.state + ".tmp"
        json.dump(d, open(tmp, "w")); os.replace(tmp, self.state)

    def log(self, **kw):
        kw["t"] = time.time()
        with open(self.state + ".log", "a") as f:
            f.write(json.dumps(kw) + "\n")

    def dps(self, st):
        d = {"1": bool(st["relay"])}
        if st.get("metered", True):
            on = st["relay"]
            d.update({"17": self.energy, "18": 283 if on else 0, "19": 652 if on else 0, "20": 2305})
        return d

    # ---- framing helpers
    def recv_frame(self, c, st):
        """Read exactly one frame; bytes of a following (coalesced) frame stay in st['buf']."""
        buf = st["buf"]
        while len(buf) < 16:
            ch = c.recv(4096)
            if not ch: return None
            buf += ch
        while True:
            hdr = parse_header(buf)
            if len(buf) >= hdr.total_length: break
            ch = c.recv(4096)
            if not ch: return None
            buf += ch
        st["buf"] = buf[hdr.total_length:]
        return buf[:hdr.total_length]

    def reply(self, c, seq, cmd, body, sess):
        """body: bytes of application payload (JSON/bytes) or b''. Wire format per version."""
        if self.ver >= 3.5:
            m = TuyaMessage(seq, cmd, 0 if cmd not in (NEG2,) else None, body, 0, True, H.PREFIX_6699_VALUE, True)
            c.sendall(pack_message(m, hmac_key=sess))
        elif self.ver >= 3.4:
            enc = AESCipher(sess).encrypt(body, False) if body or cmd == NEG2 else b""
            payload = struct.pack(">I", 0) + enc
            m = TuyaMessage(seq, cmd, 0, payload, 0, True, H.PREFIX_55AA_VALUE, False)
            c.sendall(pack_message(m, hmac_key=sess))
        else:
            enc = AESCipher(self.key).encrypt(body, False) if body else b""
            payload = struct.pack(">I", 0) + enc
            m = TuyaMessage(seq, cmd, 0, payload, 0, True, H.PREFIX_55AA_VALUE, False)
            c.sendall(pack_message(m))

    def serve(self, c):
        c.settimeout(8)
        sess = self.key
        pending = None
        conn = {"buf": b""}
        try:
            while True:
                raw = self.recv_frame(c, conn)
                if raw is None: return
                st = self.load()
                mode = st.get("mode", "normal")
                if mode == "drop": self.log(ev="drop"); return
                if mode == "silent": time.sleep(30); return
                if mode == "slow": time.sleep(float(st.get("delay", 3)))
                hk = None if self.ver < 3.4 else (self.key if sess is self.key or raw_is_neg(raw) else sess)
                try:
                    msg = unpack_message(raw, hmac_key=hk, no_retcode=True)
                except Exception as e:
                    self.log(ev="bad_frame", err=str(e)); return
                if not msg.crc_good:
                    self.log(ev="bad_crc", cmd=msg.cmd); return
                cmd, pl = msg.cmd, msg.payload
                if os.environ.get('MOCK_TRACE'): self.log(ev='rx', cmd=cmd, n=len(raw))
                # decrypt application payload
                if self.ver >= 3.5:
                    pass
                elif self.ver >= 3.4:
                    pl = AESCipher(sess).decrypt(pl, False, decode_text=False)
                else:
                    if pl[:3] == b"3.3": pl = pl[15:]
                    pl = AESCipher(self.key).decrypt(pl, False, decode_text=False) if pl else pl
                if self.ver >= 3.4 and pl[:3] in (b"3.4", b"3.5"): pl = pl[15:]
                if cmd == NEG1 and self.ver >= 3.4:
                    local = pl[:16]; remote = os.urandom(16)
                    body = remote + hmac.new(self.key, local, hashlib.sha256).digest()
                    if self.ver >= 3.5:
                        m = TuyaMessage(msg.seqno, NEG2, None, body, 0, True, H.PREFIX_6699_VALUE, True)
                        c.sendall(pack_message(m, hmac_key=self.key))
                    else:
                        enc = AESCipher(self.key).encrypt(body, False)
                        m = TuyaMessage(msg.seqno, NEG2, 0, struct.pack(">I", 0) + enc, 0, True, H.PREFIX_55AA_VALUE, False)
                        c.sendall(pack_message(m, hmac_key=self.key))
                    x = bytes(a ^ b for a, b in zip(local, remote))
                    ci = AESCipher(self.key)
                    pending = ci.encrypt(x, False, pad=False) if self.ver < 3.5 else ci.encrypt(x, use_base64=False, pad=False, iv=local[:12])[12:28]
                    continue
                if cmd == NEG3:
                    sess = pending
                    continue
                if mode == "wrongkey":
                    c.sendall(os.urandom(64)); return
                if mode == "push":
                    push = json.dumps({"dps": self.dps(st)}).encode()
                    self.reply(c, 0, STATUS, push, sess)
                if cmd in (DP_QUERY, DP_QUERY_NEW):
                    self.log(ev="query", relay=st["relay"])
                    if mode == "device22" and cmd == DP_QUERY:
                        self.reply(c, msg.seqno, cmd, b"json obj data unvalid", sess); continue
                    body = {"dps": self.dps(st)}
                    if st.get("wrapper"): body = {"data": {"dps": self.dps(st)}, "t": int(time.time())}
                    self.reply(c, msg.seqno, cmd, json.dumps(body).encode(), sess)
                elif cmd in (CONTROL, CONTROL_NEW):
                    j = json.loads(pl.decode() or "{}")
                    dps = j.get("dps") or j.get("data", {}).get("dps") or {}
                    if cmd == CONTROL_NEW and self.ver < 3.4 and mode == "device22" and dps.get("1", 0) is None:
                        self.reply(c, msg.seqno, cmd, json.dumps({"dps": self.dps(st)}).encode(), sess); continue
                    if "1" in dps and dps["1"] is not None:
                        if mode == "ignore":   # ack but never move the relay (stuck/ignoring device)
                            self.log(ev="control", relay=st["relay"], ignored=True, ver=self.ver)
                        else:
                            st = self.load(); st["relay"] = bool(dps["1"]); self.save(st)
                            self.log(ev="control", relay=st["relay"], ver=self.ver)
                    self.reply(c, msg.seqno, cmd, b"", sess)
                else:
                    self.log(ev="unknown_cmd", cmd=cmd)
        except Exception as e:
            self.log(ev="conn_error", err=repr(e))
        finally:
            try: c.close()
            except Exception: pass

    def run(self):
        s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind((self.a.host, self.a.port)); s.listen(8)
        print(f"mock tuya {self.ver} on {self.a.host}:{self.a.port} state={self.state}", flush=True)
        while True:
            c, _ = s.accept()
            threading.Thread(target=self.serve, args=(c,), daemon=True).start()


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--version", default="3.5"); p.add_argument("--port", type=int, default=6668)
    p.add_argument("--host", default="127.0.0.1"); p.add_argument("--key", default="0123456789abcdef")
    p.add_argument("--id", default="mockdevice0001"); p.add_argument("--state", default="mock_state.json")
    p.add_argument("--unmetered", action="store_true")
    Mock(p.parse_args()).run()
