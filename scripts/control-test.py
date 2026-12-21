"""ParsRust remote-control test: connects as a client to a real host,
checks the video stream arrives (UDP) and that Input events move the
host cursor (enigo/SendInput) to the expected positions."""
import ctypes
import json
import socket
import threading
import time

ctypes.windll.user32.SetProcessDPIAware()


def cursor_pos():
    class POINT(ctypes.Structure):
        _fields_ = [("x", ctypes.c_long), ("y", ctypes.c_long)]
    p = POINT()
    ctypes.windll.user32.GetCursorPos(ctypes.byref(p))
    return p.x, p.y


udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
udp.bind(("127.0.0.1", 0))
udp_port = udp.getsockname()[1]
udp.settimeout(0.3)

tcp = socket.create_connection(("127.0.0.1", 47993), timeout=5)
f = tcp.makefile("r", encoding="utf-8", newline="\n")

def send(obj):
    tcp.sendall((json.dumps(obj) + "\n").encode())

send({"type": "hello", "pin": "999999", "udp_port": udp_port, "fps": 15, "bitrate_mbps": 5, "audio": True})
welcome = json.loads(f.readline())
print("WELCOME:", welcome)
assert welcome.get("type") == "welcome", welcome

# Cursor-sync reader (Issue #9): collect host Cursor updates on the same TCP.
cursor_msgs = []


def _cursor_reader():
    for line in f:
        line = line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except Exception:
            continue
        if obj.get("type") == "cursor":
            cursor_msgs.append(obj)


threading.Thread(target=_cursor_reader, daemon=True).start()

before = cursor_pos()
print("CURSOR_BEFORE:", before)

# Count video packets for ~1s while connected.
packets = 0
t_end = time.time() + 1.0
while time.time() < t_end:
    try:
        udp.recvfrom(2048)
        packets += 1
    except socket.timeout:
        pass
print("UDP_VIDEO_PACKETS_IN_1S:", packets)

send({"type": "input", "event": {"kind": "mouse_move", "x": 0.05, "y": 0.05}})
time.sleep(0.8)
after1 = cursor_pos()
print("CURSOR_AFTER_MOVE_5PCT:", after1)

send({"type": "input", "event": {"kind": "mouse_move", "x": 0.5, "y": 0.5}})
time.sleep(0.8)
after2 = cursor_pos()
print("CURSOR_AFTER_MOVE_CENTER:", after2)

# Relative mode (Issue #7): raw pixel deltas, no absolute warp.
send({"type": "input", "event": {"kind": "mouse_relative", "dx": 150, "dy": 80}})
time.sleep(0.8)
after_rel = cursor_pos()
print("CURSOR_AFTER_RELATIVE_150_80:", after_rel)
send({"type": "input", "event": {"kind": "mouse_button_rel", "button": "left", "pressed": True}})
time.sleep(0.15)
send({"type": "input", "event": {"kind": "mouse_button_rel", "button": "left", "pressed": False}})

send({"type": "input", "event": {"kind": "key", "key": "w", "pressed": True}})
time.sleep(0.15)
send({"type": "input", "event": {"kind": "key", "key": "w", "pressed": False}})
send({"type": "input", "event": {"kind": "release_all"}})
time.sleep(0.3)

# Cursor sync: initial state arrives automatically; switching the Windows
# system cursor to IDC_HAND must produce a changed update from the host.
t0 = time.time()
while time.time() - t0 < 3 and not cursor_msgs:
    time.sleep(0.05)
initial_cursor = cursor_msgs[-1] if cursor_msgs else None


def cursor_colors(msg):
    import base64 as _b64

    shape = (msg or {}).get("shape", {})
    if shape.get("kind") != "custom":
        return set()
    raw = _b64.b64decode(shape["rgba_b64"])
    return {raw[i : i + 4] for i in range(0, len(raw) - 3, 4)}


initial_colors = cursor_colors(initial_cursor)
print(
    "CURSOR_INITIAL:",
    {
        "visible": (initial_cursor or {}).get("visible"),
        "shape_kind": (initial_cursor or {}).get("shape", {}).get("kind"),
        "distinct_rgba": len(initial_colors),
    },
)
ctypes.windll.user32.LoadCursorW.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
ctypes.windll.user32.LoadCursorW.restype = ctypes.c_void_p
ctypes.windll.user32.SetSystemCursor.argtypes = [ctypes.c_void_p, ctypes.c_int]
h_hand = ctypes.windll.user32.LoadCursorW(None, ctypes.c_void_p(32649))  # IDC_HAND
ctypes.windll.user32.SetSystemCursor(h_hand, 32512)  # OCR_NORMAL (arrow role)
cursor_changed = False
t0 = time.time()
while time.time() - t0 < 3:
    if len(cursor_msgs) >= 2 and cursor_msgs[-1] != initial_cursor:
        cursor_changed = True
        break
    time.sleep(0.05)
print("CURSOR_AFTER_HAND:", cursor_msgs[-1] if cursor_msgs else None)
ctypes.windll.user32.SystemParametersInfoW(0x0057, 0, None, 0)  # SPI_SETCURSORS restore
cursor_ok = (
    initial_cursor is not None and cursor_changed and len(initial_colors) > 2
)
print("CURSOR_SYNC:", "OK" if cursor_ok else "FAILED")

moved1 = abs(after1[0] - before[0]) > 50 or abs(after1[1] - before[1]) > 50
moved2 = abs(after2[0] - after1[0]) > 100 or abs(after2[1] - after1[1]) > 50
rel_dx = after_rel[0] - after2[0]
rel_dy = after_rel[1] - after2[1]
# Tolerance for the user moving the mouse on the same PC during the test.
rel_ok = 80 <= rel_dx <= 240 and 20 <= rel_dy <= 160
print("RELATIVE_DELTA:", (rel_dx, rel_dy), "OK" if rel_ok else "FAILED")
print("INPUT_CONTROL:", "OK" if (moved1 and moved2) else "FAILED")
print("KEY_W_SEND: OK (no crash)")
raise SystemExit(0 if (moved1 and moved2 and rel_ok and cursor_ok and packets > 0) else 1)
