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
import threading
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


def clear_point(win, run):
    """A point inside the test window that isn't under the question cards (an earlier check leaves one up)."""
    cards = []
    for sig in glob.glob(f"{run}/hypr/*/.socket.sock") or glob.glob("/tmp/hypr/*/.socket.sock"):
        try:
            s = socket.socket(socket.AF_UNIX)
            s.settimeout(5)
            s.connect(sig)
            s.sendall(b"j/layers")
            data = b""
            while chunk := s.recv(65536):
                data += chunk
            for mon in json.loads(data).values():
                for level in mon.get("levels", {}).values():
                    cards += [(l["x"], l["y"], l["w"], l["h"]) for l in level if l.get("namespace") == "linuxai-questions"]
        except (OSError, ValueError, KeyError):
            continue
    (wx, wy), (ww, wh) = win["at"], win["size"]
    # The cards sit at the top right, so try the window's lower left first (a grid, bottom row first), even if the
    # layer list came back empty. The card layer can cover most of a narrow window on the right.
    for fy, fx in ((fy / 20, fx / 10) for fy in range(19, 0, -1) for fx in range(1, 10)):
        x, y = wx + int(ww * fx), wy + int(wh * fy)
        if not any(cx <= x < cx + cw and cy <= y < cy + ch for cx, cy, cw, ch in cards):
            return (x, y), cards
    return (wx + ww // 5, wy + wh * 4 // 5), cards


def listen_binds(run):
    """Hyprland's events for the human's keys and clicks (Esc, a click, Super+Esc), with when they came."""
    heard = []

    def follow(path):
        try:
            s = socket.socket(socket.AF_UNIX)
            s.connect(path)
            for line in s.makefile(errors="replace"):
                if line.startswith("custom>>linuxai-"):
                    heard.append((time.time(), line.strip()[len("custom>>linuxai-"):]))
        except OSError:
            return

    for path in glob.glob(f"{run}/hypr/*/.socket2.sock") or glob.glob("/tmp/hypr/*/.socket2.sock"):
        threading.Thread(target=follow, args=(path,), daemon=True).start()
    time.sleep(0.5)
    return heard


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
    (x, y), cards = clear_point(win, run)
    heard = listen_binds(run)
    t0 = time.time()
    states = {"before": ask({"op": "input"}).get("input")}
    moved = ask({"op": "move", "x": x, "y": y})
    states["moved"] = ask({"op": "input"}).get("input")
    clicked = ask({"op": "click", "x": x, "y": y})
    states["clicked"] = ask({"op": "input"}).get("input")
    time.sleep(3.5)  # past any hold from the click's own echo
    typed = ask({"op": "type", "text": "hands ok"})
    # The AI's own Esc, twice: the app gets it, but Hyprland's stop key mustn't hear it (it sits on a key nothing
    # binds), so the hands keep working and nothing is held or stopped.
    esc1 = ask({"op": "key", "key": "esc"})
    esc2 = ask({"op": "key", "key": "esc"})
    after_esc = ask({"op": "type", "text": " esc ok"})
    entered = ask({"op": "key", "key": "return"})
    got = ""
    for _ in range(20):
        time.sleep(1)
        got = Path(out).read_text() if os.path.exists(out) else ""
        if "esc ok" in got:
            break
    ask({"op": "stop"})
    refused = ask({"op": "move", "x": x, "y": y})
    by_ai = ask_as("linuxai-ai", {"op": "resume"})
    by_human = ask_as("linuxai", {"op": "resume"})
    after = ask({"op": "move", "x": x + 5, "y": y + 5})
    ai_click = ask_as("linuxai-ai", {"op": "click", "x": x, "y": y})
    subprocess.run(["pkill", "-f", f"cat > {out}"], capture_output=True, check=False)
    # Details first (what Hyprland reported and when, the hands' state at each step, any refusals, short), then the
    # line the boot test matches, so a failure's tail shows both.
    short = {k: str(v.get("error"))[:60] for k, v in {"move": moved, "click": clicked, "type": typed, "key": entered,
                                                       "esc": esc1, "esc again": esc2, "after esc": after_esc,
                                                       "resume": by_human, "after": after,
                                                       "ai click": ai_click}.items() if not v.get("ok")}
    print("window", win.get("at"), win.get("size"), "cards", cards, "at", (x, y), "heard", [(round(t - t0, 2), w) for t, w in heard], "states", states, "refused", short)
    print("moved", moved.get("ok"), "clicked", clicked.get("ok"), "typed", typed.get("ok") and entered.get("ok"),
          "line arrived", "hands ok" in got,
          "own Esc unheard", bool(esc1.get("ok") and esc2.get("ok") and after_esc.get("ok")) and "\x1b\x1b esc ok" in got
          and not any(w == "esc" for _, w in heard), "stopped", "stopped" in str(refused.get("error", "")),
          "AI can't resume", not by_ai.get("ok"), "human resumes", bool(by_human.get("ok")), "works again", after.get("ok"),
          "AI needs an OK", "OK" in str(ai_click.get("error", "")))


if __name__ == "__main__":
    sys.exit(main())
