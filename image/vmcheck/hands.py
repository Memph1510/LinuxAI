"""Boot-test check: the AI's hands on the real screen (compositor organ, real Hyprland).

Run as root: `python3 /tmp/hands.py`. It opens a terminal window as the human, has the organ click into it and type a
line through the virtual keyboard, then checks the double-Esc-style stop (the `stop` op), that only the human can turn
the hands back on, and that the AI's own account needs an OK first. Prints one line the boot test matches.
"""
import glob
import json
import os
import socket
import subprocess
import sys
import time
from pathlib import Path

SOCK = "/run/linuxai-organs/linuxai-compositor.sock"


def ask(req):
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(60)
    s.connect(SOCK)
    s.sendall((json.dumps(req) + "\n").encode())
    return json.loads(s.makefile().readline())


def ask_as(user, req):
    """The same request from another account (the human's, or the AI's)."""
    code = f"import sys;sys.path.insert(0,'/tmp');import hands,json;print(json.dumps(hands.ask({req!r})))"
    out = subprocess.run(["runuser", "-u", user, "--", "python3", "-c", code], capture_output=True, text=True, timeout=90, check=False)
    try:
        return json.loads(out.stdout.strip().splitlines()[-1])
    except (IndexError, ValueError):
        return {"ok": False, "error": (out.stderr or out.stdout)[-200:]}


def main():
    if not any(p.startswith("Hyprland") for p in subprocess.run(["ps", "-eo", "comm"], capture_output=True, text=True, check=False).stdout.split()):
        print("no-hyprland")
        return
    uid = int(subprocess.run(["id", "-u", "linuxai"], capture_output=True, text=True, check=False).stdout)
    run = f"/run/user/{uid}"
    display = next((os.path.basename(p) for p in sorted(glob.glob(f"{run}/wayland-*")) if not p.endswith(".lock")), "wayland-1")
    out = "/tmp/hands-typed"
    if os.path.exists(out):
        os.remove(out)
    env = dict(os.environ, XDG_RUNTIME_DIR=run, WAYLAND_DISPLAY=display)
    # The terminal runs as the human: it starts in the human's home with a plain PATH (root's folder is closed to it,
    # and there its shell couldn't start).
    env.update(HOME="/home/linuxai", PATH="/usr/local/bin:/usr/bin:/bin")
    log = open("/tmp/hands-foot.log", "w")  # noqa: SIM115 (kept open for the terminal's lifetime)
    term = subprocess.Popen(["runuser", "-u", "linuxai", "--", "foot", "--title", "handtest", "/bin/sh", "-c", f"cat > {out}"],
                            env=env, cwd="/home/linuxai", stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    win, seen = None, []
    for _ in range(60):
        seen = ask({"op": "windows"}).get("windows", [])
        win = next((w for w in seen if w.get("title") == "handtest"), None)
        if win:
            break
        time.sleep(2)
    if not win:
        # Say why, so a failed run can be read from the boot log.
        print("no test window", "display", display, "terminal", "running" if term.poll() is None else f"exited {term.returncode}",
              "windows", [(w.get("app"), w.get("title")) for w in seen], "log", Path("/tmp/hands-foot.log").read_text()[-300:])
        return
    x = win["at"][0] + win["size"][0] // 2
    y = win["at"][1] + win["size"][1] // 2
    moved = ask({"op": "move", "x": x, "y": y})
    clicked = ask({"op": "click", "x": x, "y": y})
    time.sleep(1)
    typed = ask({"op": "type", "text": "hands ok"})
    entered = ask({"op": "key", "key": "return"})
    got = ""
    for _ in range(20):
        time.sleep(1)
        got = Path(out).read_text() if os.path.exists(out) else ""
        if "hands ok" in got:
            break
    ask({"op": "stop"})
    refused = ask({"op": "move", "x": x, "y": y})
    by_ai = ask_as("linuxai-ai", {"op": "resume"})
    by_human = ask_as("linuxai", {"op": "resume"})
    after = ask({"op": "move", "x": x + 5, "y": y + 5})
    ai_click = ask_as("linuxai-ai", {"op": "click", "x": x, "y": y})
    subprocess.run(["pkill", "-f", f"cat > {out}"], capture_output=True, check=False)
    print("moved", moved.get("ok"), "clicked", clicked.get("ok"), "typed", typed.get("ok") and entered.get("ok"),
          "line arrived", "hands ok" in got, "stopped", "stopped" in str(refused.get("error", "")),
          "AI can't resume", not by_ai.get("ok"), "human resumes", bool(by_human.get("ok")), "works again", after.get("ok"),
          "AI needs an OK", "OK" in str(ai_click.get("error", "")),
          *(f"[{k}: {v.get('error')}]" for k, v in {"move": moved, "click": clicked, "type": typed, "key": entered,
                                                   "resume": by_human, "after": after}.items() if not v.get("ok")))


if __name__ == "__main__":
    sys.exit(main())
