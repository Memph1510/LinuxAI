"""Boot test (run as the human): a video keeps its transcript inside, its tracks are edited directly, labels stay on
the file, and the looker that understands new photos and videos is running."""

import os
import pwd
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, "/opt/linuxai/lib")
from linuxai import files, media

d = Path(tempfile.mkdtemp(dir=pwd.getpwuid(os.getuid()).pw_dir))  # a real disk, which keeps labels
v = d / "boot.mp4"
subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "sine=d=3", "-f", "lavfi", "-i",
                "testsrc=d=3:s=160x120", "-shortest", "-pix_fmt", "yuv420p", str(v)], check=True)
files.label(v, source="boot test")
cues = [{"start": 0.0, "end": 1.5, "text": "first line"}, {"start": 1.5, "end": 3.0, "text": "second line"}]
how = media.keep_inside(v, cues, "a boot test clip")
read = [c["text"] for c in media.read_transcript(v)]
cut = media.edit(v, "trim", media.edited_name(v, "trimmed"), start="1")
trimmed = cut.exists() and media.probe(cut)["duration"] < 2.9
kept = files.labels(v).get("source") == "boot test"
uid = os.getuid()
env = {**os.environ, "XDG_RUNTIME_DIR": f"/run/user/{uid}"}
looker = subprocess.run(["systemctl", "--user", "is-active", "linuxai-looker"], capture_output=True, text=True,
                        env=env, check=False).stdout.strip()
shutil.rmtree(d)
print(f"kept {how} read {len(read)} trimmed {trimmed} labels {kept} exiftool {bool(shutil.which('exiftool'))} "
      f"looker {looker}")
