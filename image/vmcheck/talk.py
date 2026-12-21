"""Boot check, run as the human: the conversation service is running as them, answers only them, and shows a turn
(with no API key in the VM the turn ends saying so) and their files as data."""

import json
import os
import pwd
import socket
import subprocess
import sys
import time

if sys.argv[1:] == ["ai"]:
    # Run as the AI account: the human's conversation must not answer it.
    human = pwd.getpwnam("linuxai").pw_uid
    try:
        with socket.socket(socket.AF_UNIX) as s:
            s.connect(f"/run/user/{human}/linuxai-talk.sock")
        print("ai-account connected")
    except OSError as e:
        print(f"ai-account refused ({e.strerror})")
    sys.exit(0)

me = pwd.getpwuid(os.getuid())
home = me.pw_dir
path = f"/run/user/{os.getuid()}/linuxai-talk.sock"


def ask(op, **fields):
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(30)
        s.connect(path)
        s.sendall((json.dumps({"op": op, **fields}) + "\n").encode())
        buf = b""
        while not buf.endswith(b"\n"):
            chunk = s.recv(65536)
            if not chunk:
                break
            buf += chunk
    return json.loads(buf)


for _ in range(60):
    if os.path.exists(path):
        break
    time.sleep(1)
mode = oct(os.stat(path).st_mode & 0o777)
os.makedirs(f"{home}/Documents", exist_ok=True)
with open(f"{home}/Documents/boot-check notes.txt", "w") as f:
    f.write("Load picked up in Campbell.\n")
said = ask("say", text="hello")["ok"]
turn, rev, seen = "no", 0, {}
for _ in range(60):  # long-polls, like the Workspace page: about two minutes at most
    h = ask("history", since=rev, wait=2)
    rev = h["rev"]
    seen.update({e["id"]: e for e in h["entries"]})
    if any(e["role"] in ("work", "ai") for e in seen.values()) and not h["busy"]:
        turn = "yes"
        break
listed = any(f["path"].endswith("boot-check notes.txt") for f in ask("files")["files"])
opened = ask("open", path=f"{home}/Documents/boot-check notes.txt").get("text", "").strip()
outside = ask("open", path="/etc/shadow")["ok"]
env = {**os.environ, "XDG_RUNTIME_DIR": f"/run/user/{os.getuid()}"}
active = subprocess.run(["systemctl", "--user", "is-active", "linuxai-conversation"], capture_output=True, text=True,
                        env=env, check=False).stdout.strip()
print(f"conversation {active} socket {mode} said {said} turn ended {turn} listed {listed} opened {opened!r} "
      f"outside {outside}")
sys.exit(0)
