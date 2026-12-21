#!/usr/bin/env python3
"""Drive the Linux build of VectorCraft through its own control server and write one PNG per state.

Usage: linux-capture.py <out-dir> [port]

The app must already be running with --control <port> under Xvfb at 1080x2400. Every capture is
`ui.screenshot` with no path: the app writes a path through its host, which the automation roots can
refuse, while a call without a path returns the PNG in the reply (control.rs, the ui.screenshot
line). The reply's PNG is written here, where nothing confines it.

Exits non-zero when a state produced no PNG, so a capture that writes nothing fails the job.
"""
import base64
import json
import os
import socket
import sys

out = sys.argv[1]
port = int(sys.argv[2]) if len(sys.argv) > 2 else 7788
os.makedirs(out, exist_ok=True)
missing = []


def call(method, params=None, timeout=240):
    s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    f = s.makefile("rwb")
    f.write((json.dumps({"id": 1, "method": method, "params": params or {}}) + "\n").encode())
    f.flush()
    line = f.readline().decode()
    s.close()
    return json.loads(line)


def find_png(reply):
    """The base64 PNG, wherever the reply carries it."""
    stack = [reply]
    while stack:
        node = stack.pop()
        if isinstance(node, dict):
            for key, value in node.items():
                if isinstance(value, str) and len(value) > 1000 and ("png" in key.lower() or "base64" in key.lower()):
                    return value
                if isinstance(value, (dict, list)):
                    stack.append(value)
        elif isinstance(node, list):
            stack.extend(node)
    return None


def shot(name):
    path = os.path.join(out, name)
    reply = call("ui.screenshot", {})
    b64 = find_png(reply)
    if not b64:
        print(f"{name}: NO PNG in the reply: {json.dumps(reply)[:400]}")
        missing.append(name)
        return False
    if "," in b64[:64]:
        b64 = b64.split(",", 1)[1]
    data = base64.b64decode(b64)
    with open(path, "wb") as fh:
        fh.write(data)
    print(f"{name}: wrote {len(data)} bytes")
    return True


print("inspect:", json.dumps(call("ui.inspect"))[:300])
shot("1-start.png")
print("menus:", json.dumps(call("ui.menu.list"))[:400])
shot("2-menus.png")

if missing:
    print("MISSING:", ", ".join(missing))
    sys.exit(1)
print("capture complete")
