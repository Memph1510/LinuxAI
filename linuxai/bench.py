"""The AI's own workbench: a private place to build and try things before the human sees any of it.

A Claude Code session works in its own copy of a project, runs the tests, fixes what fails, and only then shows the
change. LinuxAI works the same way here. Each bench is a folder of the AI's own (under ~/.local/share/linuxai/bench),
and the AI's commands for it run in the same sandbox as its other unasked commands (bubblewrap: the system read-only,
LinuxAI's sockets and secrets hidden, no way to gain privileges), with one difference: the bench folder itself is
writable. So it can write code, install a project's own dependencies into the bench, build, run the tests and try
again, without asking, because nothing it does there can touch the human's files, the system or the network.

What leaves the bench goes through the toolbox (tools.py): the network, which the human turns on per bench (and a
bench with the network sees none of the human's files: their home is empty there), and delivering a finished
result into the human's own folders, which the human approves like any other write.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import time
from pathlib import Path
from typing import Any

MAX_BYTES = 4 * 1024**3        # a whole bench
MAX_FILE = 10 * 1024**2        # one file written through the tool
_ID = re.compile(r"^[a-z0-9][a-z0-9-]{0,63}$")
META = "bench.json"


class BenchError(ValueError):
    """Something the AI asked for that a bench can't do; the message says what to send instead."""


def root() -> Path:
    if os.environ.get("LINUXAI_BENCH_DIR"):
        return Path(os.environ["LINUXAI_BENCH_DIR"])
    data = os.environ.get("XDG_DATA_HOME") or str(Path.home() / ".local" / "share")
    return Path(data) / "linuxai" / "bench"


def _slug(name: str) -> str:
    s = re.sub(r"[^a-z0-9]+", "-", name.lower()).strip("-")[:48].strip("-")
    return s or "bench"


def path(bid: str) -> Path:
    if not isinstance(bid, str) or not _ID.match(bid):
        raise BenchError("id must be a bench id from new or list (lowercase letters, digits and dashes)")
    p = root() / bid
    if not (p / META).is_file():
        raise BenchError(f"there's no bench {bid!r}; see list, or make one with new")
    return p


def meta(bid: str) -> dict[str, Any]:
    return json.loads((path(bid) / META).read_text())


def _save(bid: str, m: dict[str, Any]) -> None:
    p = path(bid) / META
    tmp = p.with_suffix(".tmp")
    tmp.write_text(json.dumps(m, indent=1))
    os.replace(tmp, p)


def update(bid: str, **fields: Any) -> dict[str, Any]:
    m = meta(bid)
    m.update(fields)
    _save(bid, m)
    return m


def new(name: str, why: str = "") -> dict[str, Any]:
    if not isinstance(name, str) or not name.strip():
        raise BenchError("new needs a name: a few words on what you're building")
    r = root()
    r.mkdir(parents=True, exist_ok=True)
    os.chmod(r, 0o700)
    base, n = _slug(name), 1
    bid = base
    while True:
        try:
            (r / bid).mkdir(mode=0o700)
            break
        except FileExistsError:
            n += 1
            bid = f"{base}-{n}"
    m = {"id": bid, "name": name.strip()[:120], "why": (why or "")[:500], "made": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
         "network": False, "outside": False}
    (r / bid / META).write_text(json.dumps(m, indent=1))
    return {**m, "path": str(r / bid)}


def inside(bid: str, rel: Any) -> Path:
    """A path in the bench, refused if it (or a link on the way) points anywhere else."""
    if not isinstance(rel, str) or not rel.strip():
        raise BenchError("path must be a file in the bench, like src/main.py")
    base = path(bid).resolve()
    p = Path(rel)
    p = p if p.is_absolute() else base / p
    try:
        real = p.resolve()
    except (OSError, RuntimeError) as e:
        raise BenchError(f"can't follow {rel}: {e}") from e
    if real == base or not real.is_relative_to(base):
        raise BenchError(f"{rel} isn't inside bench {bid}; benches only hold their own files")
    if real == base / META:
        raise BenchError(f"{META} is the bench's own record")
    return real


def size(bid: str) -> int:
    total = 0
    for dirpath, _dirs, names in os.walk(path(bid)):
        for n in names:
            try:
                total += os.lstat(os.path.join(dirpath, n)).st_size
            except OSError:
                pass
    return total


def write(bid: str, rel: str, content: Any) -> Path:
    if not isinstance(content, str):
        raise BenchError("content must be the file's whole text")
    data = content.encode()
    if len(data) > MAX_FILE:
        raise BenchError(f"that's over {MAX_FILE // 1024**2} MB; write it from a command in the bench instead")
    if size(bid) + len(data) > MAX_BYTES:
        raise BenchError("the bench is full (4 GB); drop files or the bench")
    p = inside(bid, rel)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_bytes(data)
    return p


def read(bid: str, rel: str, limit: int = 200_000) -> str:
    p = inside(bid, rel)
    if not p.is_file():
        raise BenchError(f"no file {rel} in bench {bid}")
    with open(p, "rb") as f:
        raw = f.read(limit + 1)
    text = raw[:limit].decode(errors="replace")
    return text + ("\n[cut: the file goes on]" if len(raw) > limit else "")


def tree(bid: str, limit: int = 300) -> list[tuple[str, int]]:
    base = path(bid)
    out: list[tuple[str, int]] = []
    for dirpath, dirs, names in os.walk(base):
        dirs[:] = sorted(d for d in dirs if d not in (".git", "node_modules", "__pycache__", ".venv", "target"))
        for n in sorted(names):
            full = Path(dirpath) / n
            if full == base / META:
                continue
            try:
                out.append((str(full.relative_to(base)), full.lstat().st_size))
            except OSError:
                continue
            if len(out) >= limit:
                return out
    return out


def listing() -> list[dict[str, Any]]:
    r = root()
    if not r.is_dir():
        return []
    found = []
    for d in r.iterdir():
        try:
            found.append({**json.loads((d / META).read_text()), "path": str(d)})
        except (OSError, ValueError):
            continue
    return sorted(found, key=lambda m: m.get("made", ""), reverse=True)


def drop(bid: str) -> None:
    shutil.rmtree(path(bid))
