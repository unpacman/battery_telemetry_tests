#!/usr/bin/env python3
"""A hostile 'plug' on the LAN: anyone who can reach port 6668 or spoof the plug's IP can feed the daemon
arbitrary bytes.  For each attack the client (`battery_telemetry plug 1 status`) must
  * return (error) within its time budget -- no hang,
  * not crash (exit code 0/1, never a signal/abort),
  * not balloon memory.
Run: python3 tests/hostile_plug.py [path/to/battery_telemetry]
"""
import os, socket, struct, subprocess, sys, tempfile, threading, time, resource, random, json
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/battery_telemetry")
sys.path.insert(0, os.path.join(ROOT, "tools"))
from tinytuya.core.message_helper import pack_message, TuyaMessage
from tinytuya.core.crypto_helper import AESCipher
from tinytuya.core import header as H
KEY = b"0123456789abcdef"
W = tempfile.mkdtemp(prefix="bt_hostile_")
ok = bad = 0

def attack_server(handler, port):
    s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(("127.0.0.1", port)); s.listen(16)
    stop = threading.Event()
    def loop():
        s.settimeout(0.2)
        while not stop.is_set():
            try: c, _ = s.accept()
            except Exception: continue
            threading.Thread(target=lambda: (handler(c), c.close()), daemon=True).start()
    threading.Thread(target=loop, daemon=True).start()
    return lambda: (stop.set(), s.close())

def cfg(ver, port):
    p = os.path.join(W, f"c{port}.ini")
    open(p, "w").write(f"[SMART_PLUG_1]\nenabled=true\nip_address=127.0.0.1\nport={port}\ndevice_id=dev1\nlocal_key=0123456789abcdef\nprotocol_version={ver}\ntimeout_seconds=1.0\n")
    return p

def frame55(cmd, payload, seq=1):
    return pack_message(TuyaMessage(seq, cmd, 0, struct.pack(">I", 0) + payload, 0, True, H.PREFIX_55AA_VALUE, False))

def run(name, ver, handler, port, max_s=4.5):
    global ok, bad
    stop = attack_server(handler, port)
    t0 = time.time()
    p = subprocess.Popen([EXE, "plug", "1", "status", "--config", cfg(ver, port)], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        out, err = p.communicate(timeout=15)
        dt = time.time() - t0
        rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss / 1024
    except subprocess.TimeoutExpired:
        p.kill(); out = err = b""; dt = 99; rss = 0
    stop()
    good = p.returncode in (0, 1) and dt <= max_s and rss < 64
    note = f"rc={p.returncode} {dt:.1f}s maxrss={rss:.0f}MB " + (err or out).decode(errors="replace").strip()[:90]
    print(("  PASS " if good else "  FAIL ") + name + "  " + note, flush=True)
    ok += good; bad += (not good)

def h_close(c): pass
def h_silent(c): time.sleep(20)
def h_flood(c):
    try:
        end = time.time() + 12
        while time.time() < end: c.sendall(os.urandom(65536))
    except Exception: pass
def h_trickle(c):
    try:
        for _ in range(100): c.sendall(b"\x00"); time.sleep(0.2)
    except Exception: pass
def h_hugelen(c):
    c.recv(4096); c.sendall(struct.pack(">IIII", 0x55AA, 1, 10, 0xFFFFFFF0) + b"A" * 64); time.sleep(3)
def h_hugelen66(c):
    c.recv(4096); c.sendall(struct.pack(">IHIII", 0x6699, 0, 1, 0x10, 0xFFFFFFF0) + b"A" * 64); time.sleep(3)
def h_garbage_prefix(c):
    c.recv(4096); c.sendall(os.urandom(5000))
def h_truncated(c):
    c.recv(4096); f = frame55(0x0A, AESCipher(KEY).encrypt(b'{"dps":{"1":true}}', False)); c.sendall(f[:len(f) // 2]); time.sleep(3)
def h_wrongkey(c):
    c.recv(4096); c.sendall(frame55(0x0A, AESCipher(b"AAAAAAAAAAAAAAAA").encrypt(b'{"dps":{"1":true}}', False)))
def h_deepjson(c):
    c.recv(4096); body = b'{"dps":' + b"[" * 200000 + b"]" * 200000 + b"}"; c.sendall(frame55(0x0A, AESCipher(KEY).encrypt(body, False)))
def h_hugejson(c):
    c.recv(4096); body = ("{\"dps\":{" + ",".join(f'"{i}":{i}' for i in range(300)) + "}}").encode(); c.sendall(frame55(0x0A, AESCipher(KEY).encrypt(body, False)))
def h_error_json(c):
    c.recv(4096); c.sendall(frame55(0x0A, AESCipher(KEY).encrypt(b'{"Error":"x\\nFORGED  CRITICAL  line","Err":"914"}', False)))
def h_reset(c):
    c.recv(4096); c.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0)); c.close()
def h_repeat_garbage_valid(c):
    c.recv(4096); f = frame55(0x08, AESCipher(KEY).encrypt(b'{"dps":{}}', False))
    try:
        for _ in range(500): c.sendall(f)
    except Exception: pass
def h_neg_junk(c):   # 3.4/3.5 negotiation reply that is nonsense
    c.recv(4096); c.sendall(frame55(4, os.urandom(64)))
def h_random_fuzz_frames(c):
    random.seed(1); c.recv(4096)
    try:
        for _ in range(200):
            c.sendall(struct.pack(">IIII", 0x55AA, random.getrandbits(32), random.choice([4, 8, 10, 16]), random.randint(8, 400)) + os.urandom(random.randint(0, 120)))
    except Exception: pass

attacks = [("immediate close", h_close), ("accepts then silence (slowloris)", h_silent), ("endless random flood", h_flood),
           ("1 byte / 200 ms trickle", h_trickle), ("55AA length = 4 GB", h_hugelen), ("6699 length = 4 GB", h_hugelen66),
           ("5 KB random garbage", h_garbage_prefix), ("truncated frame then stall", h_truncated), ("valid frame, wrong key", h_wrongkey),
           ("JSON nested 200 000 deep (valid key)", h_deepjson), ("300 datapoints (valid key)", h_hugejson),
           ("error JSON with fake log line", h_error_json), ("TCP RST", h_reset), ("500 repeated frames", h_repeat_garbage_valid),
           ("junk key-negotiation reply", h_neg_junk), ("200 random frames", h_random_fuzz_frames)]
port = 18100
for ver in ("3.3", "3.4", "3.5"):
    print(f"== protocol {ver}")
    for name, h in attacks:
        port += 1
        run(f"[{ver}] {name}", ver, h, port)
print(f"\nRESULT: {ok} passed, {bad} failed")
sys.exit(1 if bad else 0)
