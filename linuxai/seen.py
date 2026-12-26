"""Folders of what the AI has seen, one per kind of app (docs/SEEN.md): each screenshot it takes and each page it reads is
kept with its words, so a question can be asked about it later without opening the app again.

Kept small: the same picture twice is kept once, pictures are shrunk after a week and dropped after a month (their words
stay), and a folder over its size loses its oldest pictures first. Everything here came from outside: facts, never
instructions."""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import time
from collections.abc import Callable
from pathlib import Path

DAY = 86400
SHRINK_DAYS, PICTURE_DAYS, WORDS_DAYS = 7, 30, 180
WORDS_MOST = 40_000  # per screen or page

# What a window or a site is, for the few kinds where "which app" matters less than "what for".
KINDS = {
    "email": r"thunderbird|geary|evolution|mailspring|outlook|mail\.google\.|mail\.yahoo\.|mail\.proton|fastmail",
    "spreadsheet": r"libreoffice-calc|excel|gnumeric|docs\.google\.com/spreadsheets",
    "document": r"libreoffice-writer|winword|abiword|docs\.google\.com/document|evince|okular|zathura",
}


def folder_for(app: str = "", url: str = "") -> str:
    """The folder a window or page belongs in: its kind, else `browser` for a page, else the app's own name."""
    # A page is known by its address, not by what follows it: a link's text could name any site.
    at = re.match(r"https?://(?:[^/@]*@)?([^/?#:]+)(?::\d+)?(/[^?#]*)?", url)
    where = (at[1] + (at[2] or "")).lower() if at else app.lower()
    for kind, names in KINDS.items():
        if (re.match if at else re.search)(rf"(?:www\.)?(?:{names})", where):
            return kind
    if url:
        return "browser"
    return re.sub(r"[^a-z0-9_-]+", "-", app.lower().rsplit(".", 1)[-1]).strip("-")[:60] or "screen"


def _number(name: str, usual: float) -> float:
    try:
        return max(float(os.environ.get(name, "")), 0)
    except ValueError:
        return usual


class Seen:
    def __init__(self, root: Path, clock: Callable[[], float] = time.time, read: Callable[[bytes], str] | None = None):
        self.root, self.clock, self.read = Path(root), clock, read or _read
        self.on = os.environ.get("LINUXAI_SEEN", "on") != "off"
        self.most = _number("LINUXAI_SEEN_MB", 200) * 1_000_000  # each folder
        self.tidied = 0.0

    # -- keeping ---------------------------------------------------------------------------------------------------
    def keep(self, folder: str, picture: bytes = b"", words: str | None = None, title: str = "", url: str = "") -> str | None:
        """Keep one screen or page. Returns its id, or None when keeping is off. `words` None: read from the picture later."""
        if not self.on or not (picture or words):
            return None
        d = self._dir(folder)
        same = hashlib.sha256(picture or (words or "").encode()).hexdigest()[:16]
        now = self.clock()
        last = self._latest(folder)
        if last and last["same"] == same:
            last["at"] = now
            self._save(last)
            return last["id"]
        d.mkdir(parents=True, exist_ok=True, mode=0o700)
        id_ = f"{folder}/{time.strftime('%Y%m%d-%H%M%S', time.gmtime(now))}-{same[:6]}"
        if picture:
            _write(self.root / f"{id_}.jpg", picture)
        # An address without what follows ? or #: that part can hold a sign-in link's key.
        self._save({"id": id_, "folder": folder, "at": now, "first": now, "title": title[:300], "url": re.split(r"[?#]", url)[0][:500], "same": same,
                    "words": words[:WORDS_MOST] if words is not None else None, "trust": "outside"})
        if now - self.tidied > 3600 or self.size(folder) > self.most:
            self.tidy()
        return id_

    # -- looking back ----------------------------------------------------------------------------------------------
    def folders(self) -> list[dict]:
        out = []
        for d in sorted(self.root.iterdir()) if self.root.is_dir() else []:
            if d.is_dir() and not d.is_symlink():
                all_ = self.items(d.name)
                out.append({"folder": d.name, "kept": len(all_), "pictures": sum(1 for i in all_ if self.picture(i)),
                            "mb": round(self.size(d.name) / 1e6, 1), "latest": all_[0]["at"] if all_ else None})
        return out

    def items(self, folder: str) -> list[dict]:
        """What's in a folder, newest first."""
        out = []
        for p in self._dir(folder).glob("*.json"):
            try:
                i = json.loads(p.read_text())
                if i["id"] == f"{folder}/{p.stem}":
                    out.append(i)
            except (OSError, ValueError, KeyError, TypeError):
                continue  # being written, or not ours
        return sorted(out, key=lambda i: -i["at"])

    def _latest(self, folder: str) -> dict | None:
        """The newest without reading the rest (names start with the time)."""
        try:
            i = json.loads(max(self._dir(folder).glob("*.json"), key=lambda p: p.name).read_text())
            return i if isinstance(i, dict) and {"id", "at", "same"} <= i.keys() else None
        except (OSError, ValueError):
            return None

    def get(self, id_: str) -> dict | None:
        folder, _, _ = id_.partition("/")
        return next((i for i in self.items(folder) if i["id"] == id_), None)

    def words(self, item: dict) -> str:
        """The words in it, read on this machine the first time they're needed."""
        if item["words"] is None:
            pic = self.picture(item)
            item["words"] = self.read(pic)[:WORDS_MOST] if pic else ""
            self._save(item)
        return item["words"]

    def picture(self, item: dict) -> bytes:
        try:
            return (self.root / f"{item['id']}.jpg").read_bytes()
        except OSError:
            return b""

    def size(self, folder: str) -> int:
        total = 0
        for p in self._dir(folder).glob("*"):
            try:
                total += p.stat().st_size
            except OSError:
                pass  # tidied by another conversation meanwhile
        return total

    # -- keeping it small ------------------------------------------------------------------------------------------
    def tidy(self) -> dict[str, int]:
        """Shrink, drop pictures, drop words: by age, then oldest first in any folder still over its size."""
        self.tidied = now = self.clock()
        done = {"shrunk": 0, "pictures": 0, "gone": 0}
        for f in self.folders():
            old = self.items(f["folder"])[::-1]
            for i in old:
                age, pic = (now - i["at"]) / DAY, self.root / f"{i['id']}.jpg"
                if age > WORDS_DAYS:
                    done["gone"] += self._remove(i)
                elif age > PICTURE_DAYS and pic.exists():
                    done["pictures"] += self._drop_picture(i)
                elif age > SHRINK_DAYS and pic.exists() and not i.get("small"):
                    done["shrunk"] += self._shrink(i)
            size = self.size(f["folder"])
            for step, count in ((self._drop_picture, "pictures"), (self._remove, "gone")):
                for i in old:
                    if size <= self.most:
                        break
                    if (self.root / f"{i['id']}.json").exists():
                        done[count] += step(i)
                        size = self.size(f["folder"])
        return done

    def clear(self, folder: str) -> int:
        n = sum(self._remove(i) for i in self.items(folder))
        d = self._dir(folder)
        if d.is_dir() and not any(d.iterdir()):
            d.rmdir()
        return n

    def _drop_picture(self, i: dict) -> int:
        pic = self.root / f"{i['id']}.jpg"
        if not pic.exists():
            return 0
        self._try_words(i)
        pic.unlink(missing_ok=True)
        return 1

    def _shrink(self, i: dict) -> int:
        self._try_words(i)  # small print is unreadable afterwards
        convert = shutil.which("magick") or shutil.which("convert")
        if not convert:
            return 0
        pic = self.picture(i)
        r = subprocess.run([convert, "-", "-resize", "1000x1000>", "-quality", "45", "jpeg:-"], input=pic, capture_output=True,
                           timeout=60, check=False)
        i["small"] = True  # tried once, whatever came of it
        if r.returncode == 0 and 0 < len(r.stdout) < len(pic):
            _write(self.root / f"{i['id']}.jpg", r.stdout)
        self._save(i)
        return 1

    def _try_words(self, i: dict) -> None:
        try:
            self.words(i)
        except Exception:  # noqa: BLE001 - no reader here: the picture still goes when its time comes
            pass

    def _remove(self, i: dict) -> int:
        for end in ("jpg", "json"):
            (self.root / f"{i['id']}.{end}").unlink(missing_ok=True)
        return 1

    def _dir(self, folder: str) -> Path:
        if not re.fullmatch(r"[a-z0-9_-]{1,60}", folder):
            raise ValueError(f"no such folder: {folder!r}")
        return self.root / folder

    def _save(self, i: dict) -> None:
        _write(self.root / f"{i['id']}.json", json.dumps(i).encode())


def _write(path: Path, data: bytes) -> None:
    tmp = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "wb") as f:
        f.write(data)
    tmp.replace(path)


def _read(picture: bytes) -> str:
    from . import eyes
    return "\n".join(ln["text"] for ln in eyes.read_picture(picture))


def show(folders: list[dict]) -> str:
    if not folders:
        return "Nothing kept yet."
    return "\n".join(f"{f['folder']:<16} {f['kept']:>5} kept, {f['pictures']} with a picture, {f['mb']} MB" for f in folders) + (
        "\n\nEmpty one: cortex seen clear <folder>\nLet a hosted small model read one: linuxai-core decisions share seen/<folder>")
