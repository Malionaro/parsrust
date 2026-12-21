"""ParsRust frame-pipe E2E: host (test pattern) -> Rust client
(--frame-pipe + --input-stdin) -> this script acts as an external UI:
reads decoded RGBA frames from the named pipe and sends InputEvent
JSON lines back on the client's stdin. Verifies the exact IPC contract
the C# front-end uses. Exit 0 = OK.
"""
import json
import struct
import subprocess
import sys
import time

EXE = r"E:\VS\Parsrust\ParsRust.exe"
PIPE = r"\\.\pipe\parsrust-testpipe"

host = subprocess.Popen(
    [EXE, "host", "--listen", "127.0.0.1:47990", "--pin", "123456",
     "--auto-accept", "--test-pattern", "--fps", "30", "--no-audio"],
    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
)
time.sleep(2)
client = subprocess.Popen(
    [EXE, "client", "--host", "127.0.0.1:47990", "--pin", "123456",
     "--fps", "30", "--no-audio", "--accept-host-key",
     "--frame-pipe", "parsrust-testpipe", "--input-stdin"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    text=True,
)
try:
    pipe = None
    deadline = time.time() + 20
    while pipe is None and time.time() < deadline:
        if client.poll() is not None:
            out, _ = client.communicate()
            raise RuntimeError(f"client exited early rc={client.returncode}:\n{out}")
        try:
            pipe = open(PIPE, "rb", buffering=0)
        except FileNotFoundError:
            time.sleep(0.3)
    assert pipe is not None, "pipe never appeared"

    def read_exact(n):
        buf = b""
        while len(buf) < n:
            chunk = pipe.read(n - len(buf))
            if not chunk:
                raise EOFError("pipe closed")
            buf += chunk
        return buf

    frames = 0
    last_seq = 0
    t0 = time.time()
    while frames < 5 and time.time() - t0 < 20:
        header = read_exact(12)
        seq, w, h, length = struct.unpack("<IHHI", header)
        data = read_exact(length)
        assert length == w * h * 4, (w, h, length)
        assert seq > last_seq, (seq, last_seq)
        last_seq = seq
        frames += 1
        print(f"frame seq={seq} {w}x{h} bytes={length}")
    assert frames >= 5, f"only {frames} frames"

    # Drive input back into the backend (must not disturb the stream).
    client.stdin.write(json.dumps({"kind": "mouse_move", "x": 0.5, "y": 0.25}) + "\n")
    client.stdin.write(json.dumps({"kind": "mouse_button", "button": "left", "pressed": True, "x": 0.5, "y": 0.25}) + "\n")
    client.stdin.write(json.dumps({"kind": "mouse_button", "button": "left", "pressed": False, "x": 0.5, "y": 0.25}) + "\n")
    client.stdin.write(json.dumps({"kind": "key", "key": "a", "pressed": True}) + "\n")
    client.stdin.write(json.dumps({"kind": "key", "key": "a", "pressed": False}) + "\n")
    client.stdin.flush()
    time.sleep(0.5)
    header = read_exact(12)
    seq, w, h, length = struct.unpack("<IHHI", header)
    read_exact(length)
    print(f"frame after input seq={seq} {w}x{h}")
    assert seq > last_seq

    pipe.close()
    client.stdin.close()  # stdin EOF ends the session cleanly
    out, _ = client.communicate(timeout=15)
    print(out.strip().splitlines()[-2] if out.strip() else "(no client output)")
    assert client.returncode == 0, client.returncode
    assert "CLIENT_OK" in out
    print("FRAMEPIPE OK")
finally:
    for p in (client, host):
        try:
            p.kill()
        except Exception:
            pass
