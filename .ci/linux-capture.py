#!/usr/bin/env python3
"""Drive the Linux build of VectorCraft through its own control server and write one PNG per state.

Usage: linux-capture.py <out-dir> [port]

The app must already be running with --control <port> under Xvfb at 1080x2400. Every state is a
control call, and every capture is ui.screenshot with a path named for the state.
"""
import json
import os
import socket
import sys
import time

out = sys.argv[1]
port = int(sys.argv[2]) if len(sys.argv) > 2 else 7788
os.makedirs(out, exist_ok=True)


def call(method, params=None, timeout=180):
    s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    f = s.makefile("rwb")
    f.write((json.dumps({"id": 1, "method": method, "params": params or {}}) + "\n").encode())
    f.flush()
    line = f.readline().decode()
    s.close()
    return json.loads(line)


def shot(name):
    path = os.path.join(out, name)
    r = call("ui.screenshot", {"path": path})
    ok = bool(r.get("ok"))
    print(f"{name}: ok={ok} exists={os.path.exists(path)} bytes={os.path.getsize(path) if os.path.exists(path) else 0}")
    return ok


print("inspect:", json.dumps(call("ui.inspect"))[:400])
shot("1-start.png")

# The More sheet, then the menu tree, each its own capture.
print("menus:", json.dumps(call("ui.menu.list"))[:600])
shot("2-menus.png")
