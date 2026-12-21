#!/usr/bin/env python3
"""Take the phone shell's picture from the X display itself.

Usage: linux-capture.py <out-dir> [display]

The app draws on Xvfb :99, so the frame is in that server's framebuffer whether or not the app's
own screenshot answers. This grabs the root window with ImageMagick's `import` (falling back to
`xwd` + `convert`, then to ffmpeg's x11grab), measures what it got, and exits non-zero when the
frame is missing or is a single flat colour, which is what a window that never mapped looks like.
"""
import json
import os
import subprocess
import sys
import time

out = sys.argv[1]
display = sys.argv[2] if len(sys.argv) > 2 else ":99"
os.makedirs(out, exist_ok=True)
path = os.path.join(out, "1-start.png")


def run(cmd):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, timeout=120)
    except Exception as error:  # noqa: BLE001 - report, never raise
        return type("R", (), {"returncode": -1, "stdout": "", "stderr": str(error)})()


def measure(png):
    """(width, height, distinct colours sampled) from the PNG itself."""
    import struct
    import zlib

    data = open(png, "rb").read()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        return None
    width, height = struct.unpack(">II", data[16:24])
    depth, ctype = data[24], data[25]
    pos, idat = 8, b""
    while pos < len(data):
        length = struct.unpack(">I", data[pos:pos + 4])[0]
        kind = data[pos + 4:pos + 8]
        if kind == b"IDAT":
            idat += data[pos + 8:pos + 8 + length]
        if kind == b"IEND":
            break
        pos += 12 + length
    try:
        raw = zlib.decompress(idat)
    except Exception:  # noqa: BLE001
        return (width, height, -1)
    channels = {0: 1, 2: 3, 4: 2, 6: 4}.get(ctype, 4) * max(1, depth // 8)
    stride = width * channels
    colours = set()
    row = 0
    for y in range(0, height, max(1, height // 60)):
        while row < y:
            offset = row * (stride + 1) + 1
            line = raw[offset:offset + stride]
            for x in range(0, len(line), max(1, channels * 24)):
                colours.add(bytes(line[x:x + 3]))
            row += 1
    return (width, height, len(colours))


def control(method, params=None):
    """One control-server call, ignored if the app is not listening."""
    import socket

    try:
        sock = socket.create_connection(("127.0.0.1", 7788), timeout=30)
        fh = sock.makefile("rwb")
        fh.write((json.dumps({"id": 1, "method": method, "params": params or {}}) + "\n").encode())
        fh.flush()
        line = fh.readline().decode()
        sock.close()
        print(f"control {method}: {line.strip()[:200]}")
        return json.loads(line)
    except Exception as error:  # noqa: BLE001
        print(f"control {method} failed: {error}")
        return {}


# The window is created at the app's default size and the screen clamps it, so ask the app for the
# phone's own size in points (491 x 1091 at density 2.2 = 1080 x 2400 pixels) before grabbing, and
# dismiss the update notice so it does not sit over the canvas in the picture.
control("ui.resize", {"width": 491, "height": 1091})
# The app's own resize path is ignored or refused, so ask X for the size as well: there is no window
# manager under Xvfb, so a plain windowsize takes. Twice, with a beat, because the first one can land
# before the window is mapped.
for _ in range(2):
    for cmd in (
        ["xdotool", "search", "--name", "VectorCraft", "windowsize", "1080", "2400"],
        ["wmctrl", "-r", "VectorCraft", "-e", "0,0,0,1080,2400"],
    ):
        result = run(cmd)
        print(f"size {cmd[0]}: exit {result.returncode} {result.stderr.strip()[:200]}")
    time.sleep(1.5)
print(run(["xwininfo", "-root", "-tree", "-display", display]).stdout[:1500])
# The update notice is a floating window, not a dialog the control server can cancel: close it at its
# own X, and press Escape as a second route.
control("ui.click", {"x": 407, "y": 418})
control("ui.key", {"key": "escape"})
time.sleep(1)

attempts = [
    ["import", "-display", display, "-window", "root", path],
    ["sh", "-c", f"xwd -display {display} -root -silent -out /tmp/frame.xwd && convert /tmp/frame.xwd {path}"],
    ["ffmpeg", "-loglevel", "error", "-y", "-f", "x11grab", "-video_size", "1080x2400", "-i", display, "-frames:v", "1", path],
]
for cmd in attempts:
    result = run(cmd)
    print(f"grab {cmd[0]}: exit {result.returncode} {result.stderr.strip()[:300]}")
    if os.path.exists(path) and os.path.getsize(path) > 1000:
        break

if not os.path.exists(path):
    print("NO FRAME: nothing was written by import, xwd+convert or ffmpeg")
    sys.exit(1)

size = os.path.getsize(path)
info = measure(path)
print(f"frame: {path} bytes={size} measured={info}")
if not info:
    print("NO FRAME: the file is not a PNG")
    sys.exit(1)
width, height, colours = info
if (width, height) != (1080, 2400):
    print(f"WRONG SIZE: {width}x{height}, expected 1080x2400")
    sys.exit(1)
if colours <= 1:
    print(f"FLAT FRAME: {colours} distinct colour(s) - the window never mapped")
    sys.exit(1)
print(f"OK: 1080x2400, {colours} distinct colours sampled")
