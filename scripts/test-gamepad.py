import json
import socket
import time

udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
udp.bind(("127.0.0.1", 0))
tcp = socket.create_connection(("127.0.0.1", 47997), timeout=5)
hello = {
    "type": "hello",
    "pin": "123456",
    "udp_port": udp.getsockname()[1],
    "fps": 15,
    "bitrate_mbps": 5,
    "audio": False,
    "version": 1,
}
tcp.sendall((json.dumps(hello) + "\n").encode())
print("welcome:", tcp.recv(4096)[:60])

def send_gamepad(buttons, lt, rt, lx, ly, rx, ry):
    ev = {
        "type": "input",
        "event": {
            "kind": "gamepad",
            "buttons": buttons,
            "left_trigger": lt,
            "right_trigger": rt,
            "thumb_lx": lx,
            "thumb_ly": ly,
            "thumb_rx": rx,
            "thumb_ry": ry,
        },
    }
    tcp.sendall((json.dumps(ev) + "\n").encode())

send_gamepad(0x1000, 0, 0, 0, 0, 0, 0)          # A
time.sleep(0.3)
send_gamepad(0x1000, 128, 255, 16384, -8192, 0, 32767)  # A + Trigger + Achsen
time.sleep(0.3)
send_gamepad(0, 0, 0, 0, 0, 0, 0)               # neutral
time.sleep(0.5)
print("GAMEPAD_EVENTS_SENT: 3")
