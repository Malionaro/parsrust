"""Clipboard sync E2E: host (test pattern) -> Rust client
(--frame-pipe + --input-stdin). Direction 1: OS clipboard text set on
this machine is picked up by the host poll thread and forwarded to the
client as PARSRUST_CLIPBOARD line on stdout. Direction 2: a clipboard
JSON line written to the client's stdin lands in the OS clipboard
(set by the host from the protocol message). Exit 0 = OK.
"""
import json
import struct
import subprocess
import threading
import time

EXE = r"E:\DevCaches\cargo-target\release\parsrust.exe"
PIPE = r"\\.\pipe\parsrust-cliptest"
HOST_MARK = "HOSTTEXT-4815"
CLIENT_MARK = "CLIENTTEXT-4816"


def ps_clip_set(text):
    subprocess.run(
        ["powershell", "-NoProfile", "-Command", f"Set-Clipboard -Value '{text}'"],
        check=True,
    )


def ps_clip_get():
    out = subprocess.run(
        ["powershell", "-NoProfile", "-Command", "Get-Clipboard"],
        capture_output=True, text=True, check=True,
    )
    return out.stdout.strip()


host = subprocess.Popen(
    [EXE, "host", "--listen", "127.0.0.1:47990", "--pin", "123456",
     "--auto-accept", "--test-pattern", "--fps", "30", "--no-audio"],
    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
)
time.sleep(2)
client = subprocess.Popen(
    [EXE, "client", "--host", "127.0.0.1:47990", "--pin", "123456",
     "--fps", "30", "--no-audio", "--accept-host-key",
     "--frame-pipe", "parsrust-cliptest", "--input-stdin"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    text=True,
)
stdout_lines = []
lock = threading.Lock()


def drain_stdout():
    for line in client.stdout:
        with lock:
            stdout_lines.append(line.rstrip("\n"))


threading.Thread(target=drain_stdout, daemon=True).start()
try:
    pipe = None
    deadline = time.time() + 20
    while pipe is None and time.time() < deadline:
        if client.poll() is not None:
            raise RuntimeError(f"client exited early rc={client.returncode}")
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

    # Read a few frames so the session is flowing.
    for _ in range(5):
        seq, w, h, length = struct.unpack("<IHHI", read_exact(12))
        read_exact(length)
    print("frames flowing")

    # Direction 1: host clipboard -> client stdout line.
    ps_clip_set(HOST_MARK)
    got = None
    for _ in range(30):
        time.sleep(0.5)
        with lock:
            for line in stdout_lines:
                if line.startswith("PARSRUST_CLIPBOARD:"):
                    got = json.loads(line.split(":", 1)[1])
                    break
        if got:
            break
    assert got and got.get("text") == HOST_MARK, f"host->client clipboard missing: {got}"
    print(f"host->client OK: {got['text']}")

    # Direction 2: client stdin clipboard line -> host sets OS clipboard.
    client.stdin.write(json.dumps({"kind": "clipboard", "text": CLIENT_MARK}) + "\n")
    client.stdin.flush()
    got_clip = None
    for _ in range(10):
        time.sleep(0.5)
        got_clip = ps_clip_get()
        if got_clip == CLIENT_MARK:
            break
    assert got_clip == CLIENT_MARK, f"client->host clipboard missing: {got_clip!r}"
    print(f"client->host OK: {got_clip}")

    pipe.close()
    client.stdin.close()
    client.wait(timeout=15)
    assert client.returncode == 0, client.returncode
    print("CLIPBOARD OK")
finally:
    for p in (client, host):
        try:
            p.kill()
        except Exception:
            pass
