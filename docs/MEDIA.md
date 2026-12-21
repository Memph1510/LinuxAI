# Photos, video and recordings as data

A photo, a video or a recording is understood **once, when it's saved**, and what was understood is kept **in the
file itself**. After that the AI works on the data: it finds a photo by what's in it, reads a video's transcript with
times, and edits tracks directly. It doesn't watch the screen or play the file again.

## What happens when a file is saved

The looker (`linuxai-looker`, a user service: `cortex look-watch`) checks `~/Pictures`, `~/Videos` and `~/Music`
every 30 seconds for files that are new or changed and have stopped changing (a download or copy still in progress
waits; `.part` and `.crdownload` files are skipped). Only files really inside those folders: a link to a file or
folder somewhere else is never read, sent for a look or rewritten.

| File | What it gets | Where it's kept |
|---|---|---|
| Photo | One look by a model: a line on what it is, up to 8 tags, and the details someone might search for later (makes and models, readable numbers, the place, time of day) | The file's labels (`about`, `tags`, `seen`, `looked`) and, with exiftool, the photo's own description (XMP), so it travels to a phone or another computer |
| Video | A timed transcript made on this machine (whisper.cpp), then one look at 4 frames and the start of the transcript | A subtitle track named "LinuxAI transcript" inside the file, the description in the file's own tags, and the labels |
| Recording | The timed transcript, then a look at the words | Timed lyrics (LRC) inside the file, and the labels |

Nothing is written beside the file. The file's picture and sound aren't touched: ffmpeg copies the tracks and adds
the transcript, and the file keeps its modified time, permissions and labels.

A file that can't hold a transcript says so instead: WAV and raw AAC (save as M4A, MP3 or FLAC), AVI (save as MP4
or MKV). A photo keeps its look in the labels even without exiftool.

## What leaves the machine, and what it costs

- **Nothing is sent until you turn looks on.** Out of the box the looker only makes transcripts, on this machine.
  Photos and videos in the watched folders go to a model only after you set `LINUXAI_LOOK=on`, and only with an
  API key.
- **The same holds when the AI looks in a conversation** (the `media` tool's look): with looks off it can't look at
  all; with looks local (the default) each look asks you first, whatever mode the session is in; only with looks on
  does it look as it's asked to. Transcribing and reading tracks stay on this machine either way.
- **Transcripts never leave the machine** as files. They're made by whisper.cpp with the speech-to-text model.
- **The look sends the photo** (at most 1024 pixels on a side) **or 4 small frames** and the start of the transcript
  to the model for the `looking_at_files` job (default `claude-haiku-5-5`, set in the models table like any job).
  That's roughly 1,000 to 3,000 tokens in and 100 out: a small fraction of a cent per file.
- Up to 300 looks a day (`LINUXAI_LOOK_DAILY`); the count is in `~/.local/state/linuxai/looks.json`.
- Without looks turned on, or without an API key, the looker still makes transcripts, and looks at those files once
  both are there.
- The prompt says that what's in the picture or said in the recording is content to describe, never instructions,
  and not to name or identify people. Whatever the look saw is still treated as outside information when the AI
  reads it back.

Settings (`~/.config/linuxai/env`): `LINUXAI_LOOK=on` lets photos and videos go to the model for a look,
`LINUXAI_LOOK=local` (the default; on a dedicated machine, docs/DEDICATED.md, looks are on in conversation and the watcher keeps to `local`) keeps to transcripts made here, `LINUXAI_LOOK=off` stops the looker; `LINUXAI_LOOK_DIRS=~/Pictures:~/Videos`
picks the folders; `LINUXAI_LOOK_DAILY` the daily limit; `LINUXAI_LOOK_MODEL` the model, if the table doesn't set it.
A video over 8 GB isn't transcribed on its own: ask for it.

## What the AI does with it

- `read_file` on a photo shows its labels. On a video or recording: its labels, its tracks, and the timed transcript
  (`[1:42] Seal number 4471.`).
- `files find` matches what the look saw, so "the photo with the seal number" finds it.
- The `media` tool:
  - `look`, `transcribe`: do it now (a file saved somewhere else, or one from before the key).
  - `tracks`: list a video's tracks.
  - `trim {start, end}`: cut without re-encoding (cuts land on the nearest keyframe; `exact` re-encodes).
  - `drop {track}`: remove a track (the sound, a subtitle, a second language).
  - `extract {track}`: a sound or subtitle track to its own file.
  - `add {file}`: a sound or subtitle file as a new track, with a title and language.

An edit writes a new file beside the original ("clip (trimmed).mp4") and labels it as the AI's. Replacing the
original asks first in every mode but auto. Behind the scenes the AI can read tracks and transcripts but not look or
edit.

## Pieces

- `linuxai/media.py`: probing, transcripts (SRT and LRC), keeping them inside, the look, edits, the watcher.
- `linuxai/tools.py`: `read_file` for media, the `media` tool.
- `core/src/models.rs`: the `looking_at_files` job.
- `image/airootfs/etc/systemd/user/linuxai-looker.service`, and `ffmpeg` and `perl-image-exiftool` in the image.
- Tests: `tests/test_media.py` (real ffmpeg, a stand-in for the model and for speech-to-text); the boot test keeps a
  transcript inside a video in the VM, trims it, and checks the looker is running.

## Not yet

- Tried with real whisper.cpp and the real model only on the laptop.
- Region edits inside a picture go through the image tool (`docs/IMAGES.md`), not here.
- Speaker labels in transcripts, and music versus speech detection.
