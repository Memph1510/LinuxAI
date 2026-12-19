"""Boot check, run as the human: the AI can read the words in an app's window on this machine (Tesseract), with
their places on screen, and a shot can be cut to an area of a window."""

import base64
import json
import shutil
import socket
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, "/opt/linuxai/lib")
from linuxai import eyes

pic = Path(tempfile.mkdtemp()) / "words.jpg"
subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "color=white:s=640x160", "-vf",
                "drawtext=text='Load 4471 delivered':fontcolor=black:fontsize=40:x=30:y=60", "-frames:v", "1", str(pic)],
               check=True)
words = " ".join(ln["text"] for ln in eyes.read_picture(pic.read_bytes()))
print(f"reader {shutil.which('tesseract') is not None} read {words!r}")


def q(req):
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(30)
        s.connect("/run/linuxai-organs/linuxai-compositor.sock")
        s.sendall((json.dumps(req) + "\n").encode())
        return json.loads(s.makefile().readline())


if not shutil.which("Hyprland") or subprocess.run(["pgrep", "-x", "Hyprland"], capture_output=True, check=False).returncode:
    print("no-hyprland")
    sys.exit(0)
ws = [w for w in q({"op": "windows"}).get("windows", []) if w["title"] == "LinuxAI Workspace"]
if not ws:
    print("no workspace window")
    sys.exit(0)
r = q({"op": "shot", "window": ws[0]["window"], "x": 0, "y": 0, "w": 500, "h": 120})
if not r.get("ok"):
    print("shot failed", r.get("error"))
    sys.exit(0)
jpeg = base64.b64decode(r["data"])
lines = eyes.on_screen(eyes.read_picture(jpeg), tuple(r["origin"]), r.get("scale") or 1)
seen = " ".join(ln["text"] for ln in lines)
print(f"area shot origin {r['origin']} ok; words in the Workspace corner: {seen[:120]!r}")
