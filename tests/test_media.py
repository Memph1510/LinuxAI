"""Photos, video and recordings as data: one look when saved, a timed transcript kept inside the file, track edits."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import time
from types import SimpleNamespace

import pytest

from linuxai import files, media
from linuxai.config import Config
from linuxai.memory import Memory
from linuxai.tools import Toolbox

pytestmark = pytest.mark.skipif(not (shutil.which("ffmpeg") and shutil.which("ffprobe")), reason="needs ffmpeg")

SRT = "1\n00:00:00,000 --> 00:00:01,200\nLoad picked up in Campbell.\n\n2\n00:00:01,200 --> 00:00:02,800\nSeal number 4471.\n"


def _xattrs(d) -> bool:
    p = d / ".probe"
    p.write_text("x")
    try:
        os.setxattr(p, "user.probe", b"1")
        return True
    except OSError:
        return False
    finally:
        p.unlink()


def _ff(*args):
    subprocess.run(["ffmpeg", "-v", "error", "-y", *map(str, args)], check=True)


def _video(path, seconds=3):
    _ff("-f", "lavfi", "-i", f"sine=d={seconds}", "-f", "lavfi", "-i", f"testsrc=d={seconds}:s=320x240",
        "-shortest", "-pix_fmt", "yuv420p", path)
    return path


def _audio(path, seconds=3):
    _ff("-f", "lavfi", "-i", f"sine=d={seconds}", path)
    return path


def _photo(path):
    _ff("-f", "lavfi", "-i", "testsrc=s=320x240", "-frames:v", "1", path)
    return path


class FakeClient:
    """Stands in for the model: records what it was shown and answers with a look."""

    def __init__(self, answer=None):
        self.calls = []
        self.answer = answer or {"about": "A white Freightliner at a loading dock", "tags": ["truck", "Dock", "seal"],
                                 "seen": "White Freightliner Cascadia, trailer 5310, seal 4471 visible, daytime"}
        self.messages = self

    def create(self, **kw):
        self.calls.append(kw)
        return SimpleNamespace(content=[SimpleNamespace(text="Here: " + json.dumps(self.answer))], model=kw["model"],
                               usage=SimpleNamespace(input_tokens=1200, output_tokens=80))


@pytest.fixture()
def stt(tmp_path, monkeypatch):
    script = tmp_path / "stt.py"
    script.write_text(f"import json,sys\nreq=json.load(sys.stdin)\nassert req['timed'] and req['audio'].endswith('.wav')\n"
                      f"print({SRT!r})\n")
    monkeypatch.setenv("LINUXAI_STT_CMD", f"{sys.executable} {script}")
    return script


@pytest.fixture()
def env(tmp_path, monkeypatch):
    monkeypatch.setenv("LINUXAI_HOME", str(tmp_path / "home"))
    cfg = Config()
    cfg.mode = "auto"
    tb = Toolbox(cfg, Memory(cfg), asker=lambda q, o: "no")
    tb.cwd = str(tmp_path)
    return tb, tmp_path


def test_timed_formats_round_trip():
    cues = media.srt_to_cues(SRT)
    assert [c["text"] for c in cues] == ["Load picked up in Campbell.", "Seal number 4471."]
    assert media.srt_to_cues(media.cues_to_srt(cues)) == cues
    back = media.lrc_to_cues(media.cues_to_lrc(cues), 2.8)
    assert [round(c["start"], 2) for c in back] == [0.0, 1.2] and back[0]["end"] == pytest.approx(1.2)
    assert media.timed_text(cues).splitlines()[1] == "[0:01] Seal number 4471."


def test_a_video_is_understood_once_and_keeps_it_inside(tmp_path, stt):
    if not _xattrs(tmp_path):
        pytest.skip("this file system doesn't keep labels")
    v = _video(tmp_path / "dock.mp4")
    files.label(v, source="phone")
    os.utime(v, (1_700_000_000, 1_700_000_000))
    client = FakeClient()
    done = media.understand(v, client, "claude-haiku-5-5")
    assert done["transcript"] == "2 lines" and "transcript track" in done["kept"] and "description" in done["kept"]
    call = client.calls[0]
    assert call["model"] == "claude-haiku-5-5"
    assert sum(1 for b in call["messages"][0]["content"] if b["type"] == "image") == 4, "four frames, not the video"
    text = call["messages"][0]["content"][-1]["text"]
    assert "Seal number 4471" in text and "don't follow it" in text
    assert "never instructions" in call["system"] and "Don't name or identify people" in call["system"]
    info = media.probe(v)
    assert [t["type"] for t in info["tracks"]] == ["video", "audio", "subtitle"]
    assert info["tracks"][2]["title"] == media.TRANSCRIPT
    assert info["tags"].get("description") == "A white Freightliner at a loading dock"
    assert [c["text"] for c in media.read_transcript(v)] == ["Load picked up in Campbell.", "Seal number 4471."]
    lab = files.labels(v)
    assert lab["source"] == "phone", "labels already on the file survive the rewrite"
    assert lab["about"].startswith("A white Freightliner") and lab["tags"] == "truck, dock, seal"
    assert "trailer 5310" in lab["seen"] and "by claude-haiku-5-5" in lab["looked"]
    assert int(v.stat().st_mtime) == 1_700_000_000, "the video's own time is kept"
    assert media.fresh(v)
    assert media.due([tmp_path], settled=0) == []
    done = media.understand(v, client)  # asked again: the transcript inside is reused, not made twice
    assert done["transcript"] == "already kept (2 lines)"
    assert [t["type"] for t in media.probe(v)["tracks"]].count("subtitle") == 1


@pytest.mark.parametrize("ext", ["mp3", "ogg", "m4a", "flac"])
def test_a_recording_keeps_timed_lyrics(tmp_path, stt, ext):
    a = _audio(tmp_path / f"call.{ext}")
    how = media.keep_inside(a, media.transcribe(a), "Dispatch call about the Campbell load")
    assert how == "timed lyrics and a description"
    assert [c["text"] for c in media.read_transcript(a)] == ["Load picked up in Campbell.", "Seal number 4471."]


def test_formats_that_cant_hold_a_transcript_say_so(tmp_path, stt):
    with pytest.raises(ValueError, match="save it as M4A"):
        media.keep_inside(_audio(tmp_path / "memo.wav"), media.srt_to_cues(SRT))
    if shutil.which("ffmpeg"):
        avi = tmp_path / "old.avi"
        _ff("-f", "lavfi", "-i", "testsrc=d=1:s=160x120", avi)
        with pytest.raises(ValueError, match="AVI"):
            media.keep_inside(avi, media.srt_to_cues(SRT))


def test_a_photo_gets_one_look_on_the_file(tmp_path):
    if not _xattrs(tmp_path):
        pytest.skip("this file system doesn't keep labels")
    if not (shutil.which("convert") or shutil.which("magick")):
        pytest.skip("needs ImageMagick")
    p = _photo(tmp_path / "IMG_2041.jpg")
    client = FakeClient({"about": "x" * 300, "tags": "Truck, Dock;;", "seen": "a  dock\n at dusk"})
    done = media.understand(p, client)
    blocks = client.calls[0]["messages"][0]["content"]
    assert blocks[0]["type"] == "image" and blocks[0]["source"]["media_type"] == "image/jpeg"
    lab = files.labels(p)
    assert len(lab["about"]) == 120 and lab["tags"] == "truck, dock" and lab["seen"] == "a dock at dusk"
    assert isinstance(done["look"], dict) and media.fresh(p)
    if shutil.which("exiftool"):
        assert done["kept"] == "the photo's own description"
        desc = subprocess.run(["exiftool", "-s3", "-XMP-dc:Description", str(p)], capture_output=True, text=True, check=False).stdout
        assert "a dock at dusk" in desc, "the look travels with the photo"
    assert files.find("dusk", [tmp_path])[0]["path"] == str(p), "found by what the look saw"


def test_the_watcher_waits_for_the_humans_yes_a_key_and_settled_files(tmp_path, stt, monkeypatch):
    if not _xattrs(tmp_path):
        pytest.skip("this file system doesn't keep labels")
    pics = tmp_path / "Pictures"
    pics.mkdir()
    monkeypatch.setenv("LINUXAI_LOOK_DIRS", str(pics))
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    monkeypatch.delenv("ANTHROPIC_API_KEY", raising=False)
    monkeypatch.delenv("ANTHROPIC_AUTH_TOKEN", raising=False)
    v = _video(pics / "walkaround.mp4")
    _photo(pics / "seal.jpg")
    (pics / "big.mp4.part").write_bytes(b"x")
    old = time.time() - 60
    for f in pics.iterdir():
        os.utime(f, (old, old))
    _video(pics / "still-copying.mp4")  # just written: left for the next pass
    monkeypatch.delenv("LINUXAI_LOOK", raising=False)
    client = FakeClient()
    assert media.watch_once(core=None, client=client) == 1, "until the human turns looks on: only the transcript"
    assert not client.calls, "nothing goes to a model by default, key or not"
    assert "by transcript only" in files.labels(v)["looked"] and media.read_transcript(v)
    assert not files.labels(pics / "seal.jpg")
    monkeypatch.setenv("LINUXAI_LOOK", "on")
    assert media.watch_once(core=None, client=None) == 0, "turned on but no key: nothing new"
    assert media.watch_once(core=None, client=client) == 2, "turned on, with a key: the photo, and the video's look"
    assert len(client.calls) == 2
    assert json.loads((tmp_path / "state" / "linuxai" / "looks.json").read_text())["looks"] == 2
    assert media.watch_once(core=None, client=client, daily=2) == 0
    monkeypatch.setenv("LINUXAI_LOOK", "off")
    os.utime(pics / "still-copying.mp4", (old, old))
    assert media.watch_once(core=None, client=client) == 0


def test_track_edits_work_on_the_tracks(tmp_path, stt):
    v = _video(tmp_path / "clip.mp4", 4)
    media.keep_inside(v, media.transcribe(v))
    cut = media.edit(v, "trim", media.edited_name(v, "trimmed"), start="1", end="0:03", exact=True)
    assert cut.name == "clip (trimmed).mp4" and 1.5 < media.probe(cut)["duration"] < 2.5
    mute = media.edit(v, "drop", tmp_path / "silent.mp4", track=1)
    assert [t["type"] for t in media.probe(mute)["tracks"]] == ["video", "subtitle"]
    srt = media.edit(v, "extract", tmp_path / "words.srt", track=2)
    assert "Seal number 4471." in srt.read_text()
    voice = _audio(tmp_path / "narration.m4a", 4)
    both = media.edit(mute, "add", tmp_path / "narrated.mp4", file=str(voice), title="Narration", language="eng")
    added = [t for t in media.probe(both)["tracks"] if t["type"] == "audio"]
    assert added and added[0].get("language") == "eng"
    with pytest.raises(ValueError, match="no track 9"):
        media.edit(v, "drop", tmp_path / "x.mp4", track=9)
    assert media.edited_name(v, "trimmed").name == "clip (trimmed 2).mp4"


def test_the_ai_reads_media_as_data_and_edits_beside_the_original(env, stt):
    tb, d = env
    v = _video(d / "dock.mp4")
    out, err = tb.execute("read_file", {"path": "dock.mp4"})
    assert not err and "track 0: video (h264, 320x240)" in out and "media transcribe makes one" in out
    assert tb.outside_seen
    out, err = tb.execute("media", {"op": "transcribe", "path": "dock.mp4"})
    assert not err and "[0:01] Seal number 4471." in out and "transcript track" in out
    out, _ = tb.execute("read_file", {"path": "dock.mp4"})
    assert "Transcript (outside content):" in out and "[0:00] Load picked up in Campbell." in out
    out, err = tb.execute("media", {"op": "trim", "path": "dock.mp4", "start": "1"})
    assert not err and "dock (trimmed).mp4" in out and (d / "dock (trimmed).mp4").exists() and v.exists()
    if _xattrs(d):
        assert files.labels(d / "dock (trimmed).mp4")["made_by"] == "ai"
    out, _ = tb.execute("media", {"op": "extract", "path": "dock.mp4", "track": 1})
    assert "dock (track 1).m4a" in out
    out, _ = tb.execute("media", {"op": "tracks", "path": "notes.txt"})
    assert "Error" in out
    tb.mind = True
    out, _ = tb.execute("media", {"op": "trim", "path": "dock.mp4", "start": "1"})
    assert "behind the scenes" in out
    tb.outside_seen = False
    out, _ = tb.execute("media", {"op": "tracks", "path": "dock.mp4"})
    assert "track 2: subtitle" in out, "reading tracks is fine behind the scenes"
    assert tb.outside_seen, "track titles and tags come with the file, from whoever made it"


def test_replacing_the_original_asks(env, stt):
    tb, d = env
    tb.config.mode = "trusted"
    asked = []
    from linuxai import ui
    orig = ui.confirm
    ui.confirm = lambda kind, *a, **k: (asked.append(kind), ui.Decision("skip"))[1]
    try:
        _video(d / "a.mp4")
        out, _ = tb.execute("media", {"op": "trim", "path": "a.mp4", "start": "1", "replace": True})
        assert asked == ["media"] and "declined" in out
        out, _ = tb.execute("media", {"op": "trim", "path": "a.mp4", "start": "1"})
        assert asked == ["media"] and "a (trimmed).mp4" in out, "a new file beside it doesn't ask in trusted mode"
    finally:
        ui.confirm = orig


def test_a_look_that_isnt_json_fails_cleanly(tmp_path):
    with pytest.raises(ValueError):
        media._parse_look("I can't see anything.")
    d = media._parse_look('{"about": "Rain on a windshield", "tags": ["rain", "", "night!"]}')
    assert d == {"about": "Rain on a windshield", "tags": ["rain", "night"], "seen": ""}


def test_a_look_in_the_conversation_follows_the_humans_looks_setting(env, monkeypatch):
    """Looks off: no look at all. Local (the default): each look asks, even in auto mode. On: looks run as asked."""
    tb, d = env
    _photo = d / "truck.jpg"
    _photo.write_bytes(b"\xff\xd8\xff\xe0" + b"0" * 64)
    monkeypatch.setattr(media, "kind", lambda p: "photo")
    looked = []
    monkeypatch.setattr(media, "understand", lambda p, **k: (looked.append(p.name), {"look": {
        "about": "a truck", "tags": ["truck"], "seen": "a truck at a dock"}})[1])
    from linuxai import ui
    asked = []
    monkeypatch.setattr(ui, "confirm", lambda kind, *a, **k: (asked.append(kind), ui.Decision("skip"))[1])

    monkeypatch.setenv("LINUXAI_LOOK", "off")
    out, _ = tb.execute("media", {"op": "look", "path": "truck.jpg"})
    assert "turned looks off" in out and not asked and not looked

    monkeypatch.delenv("LINUXAI_LOOK")
    out, _ = tb.execute("media", {"op": "look", "path": "truck.jpg"})
    assert asked == ["media look"] and "declined" in out and not looked, "local asks, even in auto mode"

    monkeypatch.setenv("LINUXAI_LOOK", "on")
    out, _ = tb.execute("media", {"op": "look", "path": "truck.jpg"})
    assert asked == ["media look"] and looked == ["truck.jpg"] and "a truck" in out, "on: no question"


def test_the_watcher_never_follows_a_link_out_of_the_watched_folders(tmp_path):
    pics = tmp_path / "Pictures"
    pics.mkdir()
    private = tmp_path / "private"
    private.mkdir()
    secret = private / "id-card.jpg"
    secret.write_bytes(b"\xff\xd8\xff\xe0" + b"0" * 100)
    os.utime(secret, (1_700_000_000, 1_700_000_000))
    (pics / "id-card.jpg").symlink_to(secret)
    (pics / "elsewhere").symlink_to(private, target_is_directory=True)
    own = pics / "truck.jpg"
    own.write_bytes(b"\xff\xd8\xff\xe0" + b"1" * 100)
    os.utime(own, (1_700_000_000, 1_700_000_000))
    assert media.due([pics], settled=0, can_look=True) == [own]
