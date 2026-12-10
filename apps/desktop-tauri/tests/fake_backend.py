"""Offline JSON Lines fixture; no devices, models or external services."""

import argparse
import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("--root", type=Path, required=True)
args = parser.parse_args()
lock = threading.Lock()
hang = False


def send(value):
    data = (json.dumps(value, ensure_ascii=False) + "\n").encode("utf-8")
    with lock:
        # Deliberately split Chinese multibyte code points across pipe writes.
        for byte in data:
            os.write(sys.stdout.fileno(), bytes([byte]))


def respond(request):
    if request["method"] == "delayed":
        time.sleep(0.12)
    if request["method"] == "fail":
        send({"type": "response", "id": request["id"], "error": {"message": "测试请求失败"}})
        return
    result = (
        {"protocol": 1, "configuration": {"close_to_tray": False}}
        if request["method"] == "hello"
        else request["params"]
    )
    send({"type": "response", "id": request["id"], "result": result})


print("fixture started", file=sys.stderr, flush=True)
send(
    {
        "type": "event",
        "seq": 1,
        "session_id": "fixture",
        "name": "early",
        "payload": {"text": "订阅前\n第二行"},
    }
)
for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    if method == "die":
        break
    if method == "hang_on_shutdown":
        hang = True
        descendant = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(15)"])
        request["params"]["child_pid"] = descendant.pid
    if method == "emit":
        for index in range(request["params"]["count"]):
            send(
                {
                    "type": "event",
                    "seq": index + 2,
                    "session_id": "fixture",
                    "name": "tick",
                    "payload": {"index": index},
                }
            )
    if method == "shutdown":
        if not hang:
            (args.root / "graceful.txt").write_text("closed", encoding="utf-8")
            respond(request)
            break
        # No response: exercise both the shutdown request timeout and exit grace.
        time.sleep(15)
    threading.Thread(target=respond, args=(request,), daemon=True).start()
