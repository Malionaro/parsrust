"""ParsRust file-transfer E2E: host (test pattern, --auto-accept) <->
Rust client (--frame-pipe + --input-stdin), this script in the middle.

(a) host -> client: "send <path>" on the host's stdin; the client runs in
    external-UI mode, so the transfer arrives as PARSRUST_FILE:{json}
    stdout lines (begin/chunk/end) — reassemble and compare bytes.
(b) client -> host: file_begin/file_chunk/file_end JSON lines on the
    client's stdin; the host saves the file under
    %USERPROFILE%\\Downloads\\ParsRust — compare bytes.

Exit 0 = OK ("FILETRANSFER OK").
"""
import base64
import json
import os
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

EXE_CANDIDATES = [
    r"E:\DevCaches\cargo-target\release\parsrust.exe",
    r"E:\VS\Parsrust\ParsRust.exe",
]
EXE = next((p for p in EXE_CANDIDATES if os.path.exists(p)), EXE_CANDIDATES[0])
PIPE = r"\\.\pipe\parsrust-filetest"
CHUNK = 32 * 1024


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def deterministic(n, seed):
    block = bytes(((i * 31 + seed) % 256) for i in range(4096))
    reps = (n + len(block) - 1) // len(block)
    return (block * reps)[:n]


def main():
    port = free_port()
    addr = f"127.0.0.1:{port}"
    payload_a = deterministic(200_000, 7)      # host -> client (~200 KB)
    payload_b = deterministic(100_000, 101)    # client -> host (~100 KB)
    tmpdir = Path(tempfile.gettempdir())
    path_a = tmpdir / "parsrust_host_send.bin"
    path_a.write_bytes(payload_a)
    name_b = "parsrust_client_send.bin"
    received_b = Path.home() / "Downloads" / "ParsRust" / name_b
    received_b.unlink(missing_ok=True)

    host = subprocess.Popen(
        [EXE, "host", "--listen", addr, "--pin", "123456",
         "--auto-accept", "--test-pattern", "--fps", "15", "--no-audio",
         "--seconds", "120"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT, text=True, bufsize=1,
    )
    client = None
    stdout_lines = []
    collector = None
    try:
        time.sleep(1.5)
        if host.poll() is not None:
            raise RuntimeError(f"host exited early rc={host.returncode}")

        client = subprocess.Popen(
            [EXE, "client", "--host", addr, "--pin", "123456",
             "--fps", "15", "--no-audio", "--accept-host-key",
             "--frame-pipe", "parsrust-filetest", "--input-stdin"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True, bufsize=1,
        )

        def collect():
            for line in client.stdout:
                stdout_lines.append(line.rstrip("\n"))

        collector = threading.Thread(target=collect, daemon=True)
        collector.start()

        # Wait for the frame pipe and read a few frames (stream is alive).
        pipe = None
        deadline = time.time() + 25
        while pipe is None and time.time() < deadline:
            if client.poll() is not None:
                raise RuntimeError(
                    f"client exited early rc={client.returncode}:\n"
                    + "\n".join(stdout_lines[-15:]))
            try:
                pipe = open(PIPE, "rb", buffering=0)
            except FileNotFoundError:
                time.sleep(0.3)
        assert pipe is not None, "frame pipe never appeared"

        def read_exact(n):
            buf = b""
            while len(buf) < n:
                chunk = pipe.read(n - len(buf))
                if not chunk:
                    raise EOFError("pipe closed")
                buf += chunk
            return buf

        frames = 0
        t0 = time.time()
        while frames < 3 and time.time() - t0 < 20:
            seq, w, h, length = struct.unpack("<IHHI", read_exact(12))
            read_exact(length)
            frames += 1
            print(f"frame seq={seq} {w}x{h} bytes={length}")
        assert frames >= 3, f"only {frames} frames"
        pipe.close()

        def file_events():
            events = []
            for line in list(stdout_lines):
                if line.startswith("PARSRUST_FILE:"):
                    try:
                        events.append(json.loads(line[len("PARSRUST_FILE:"):]))
                    except json.JSONDecodeError:
                        pass
            return events

        # (a) host -> client via host stdin "send <path>".
        host.stdin.write(f"send {path_a}\n")
        host.stdin.flush()
        reassembled = None
        chunks_seen = 0
        deadline = time.time() + 30
        while time.time() < deadline:
            events = file_events()
            begins = [e for e in events if e.get("kind") == "begin"]
            ends = {e.get("id") for e in events if e.get("kind") == "end"}
            for begin in begins:
                if begin.get("id") in ends:
                    cid = begin["id"]
                    chunks = [e for e in events
                              if e.get("kind") == "chunk" and e.get("id") == cid]
                    chunks_seen = len(chunks)
                    reassembled = b"".join(
                        base64.b64decode(c["data_b64"]) for c in chunks)
                    assert begin.get("name") == path_a.name, begin
                    assert begin.get("size") == len(payload_a), begin
                    break
            if reassembled is not None:
                break
            if client.poll() is not None:
                raise RuntimeError(
                    f"client died during host->client transfer rc={client.returncode}:\n"
                    + "\n".join(stdout_lines[-15:]))
            time.sleep(0.2)
        assert reassembled is not None, (
            f"no complete PARSRUST_FILE transfer (lines={len(stdout_lines)}, "
            f"events={len(file_events())})")
        assert len(reassembled) == len(payload_a), (
            f"size mismatch: {len(reassembled)} != {len(payload_a)}")
        assert reassembled == payload_a, "host->client bytes differ"
        print(f"host->client OK chunks={chunks_seen} bytes={len(reassembled)}")

        # (b) client -> host via client stdin file_* JSON lines.
        cid = "testclient01"
        client.stdin.write(json.dumps({
            "kind": "file_begin", "id": cid,
            "name": name_b, "size": len(payload_b),
        }) + "\n")
        sent_chunks = 0
        for off in range(0, len(payload_b), CHUNK):
            chunk = payload_b[off:off + CHUNK]
            client.stdin.write(json.dumps({
                "kind": "file_chunk", "id": cid,
                "data_b64": base64.b64encode(chunk).decode("ascii"),
            }) + "\n")
            sent_chunks += 1
        client.stdin.write(json.dumps({"kind": "file_end", "id": cid}) + "\n")
        client.stdin.flush()
        print(f"client->host sent chunks={sent_chunks} bytes={len(payload_b)}")

        deadline = time.time() + 30
        got = None
        while time.time() < deadline:
            if received_b.exists() and received_b.stat().st_size == len(payload_b):
                got = received_b.read_bytes()
                break
            time.sleep(0.25)
        assert got is not None, (
            f"received file never completed at {received_b} "
            f"(exists={received_b.exists()}, "
            f"size={received_b.stat().st_size if received_b.exists() else None})")
        assert got == payload_b, "client->host bytes differ"
        print(f"client->host OK chunks={sent_chunks} bytes={len(got)} path={received_b}")

        # Clean shutdown: client stdin EOF ends the session.
        client.stdin.close()
        client.wait(timeout=15)
        assert client.returncode == 0, client.returncode
        print("FILETRANSFER OK")
    finally:
        for p in (client, host):
            if p is not None:
                try:
                    p.kill()
                except Exception:
                    pass
        try:
            path_a.unlink(missing_ok=True)
        except Exception:
            pass
        try:
            received_b.unlink(missing_ok=True)
        except Exception:
            pass


if __name__ == "__main__":
    main()
