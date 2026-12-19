# Artifacts: what the AI makes for you, in the conversation (Dec 2026, draft)

Like the Claude app: when the AI builds something for you to look at or use (a page or small app, a chart, a
drawing, a write-up), it shows up in the conversation as a card and opens beside it. There's no separate app to go
to. Each change is a new version; the old ones stay, and you can flip back to them.

## What the AI has

The `artifact` tool, in the conversation only (not behind the scenes, where nobody is there to see it):

| op | what it does |
|---|---|
| `make {title, kind, content, note?}` | a new artifact, version 1. `kind` is `html` (a whole page, styles and scripts inline), `svg` (a drawing or chart) or `markdown` (a write-up) |
| `update {id, content, note?, title?}` | the next version (the whole new content); earlier versions stay |
| `read {id, version?}` | one version, newest by default |
| `list` | your artifacts, most recently changed first |

It doesn't ask first: an artifact only ever adds new files in one folder of yours, never over another file.

## Where they're kept

Ordinary files in your home folder, so they're in Your files, searchable, and yours to keep or delete:

```
~/Artifacts/<name>/v1.html, v2.html, …   the versions (.html, .svg or .md)
~/Artifacts/<name>/artifact.json         title, kind, and the note on each version
```

Each version is labelled as made by the AI, with the note as its reason (docs/FILES.md). Opening one from Your files
opens it as an artifact.

## How the Workspace shows one

- **In the conversation:** a card with the title, what it is (page, drawing, write-up), the version and its note,
  and Open. A new artifact, or a new version, opens beside the conversation by itself, under **Made for you**; one
  made before you opened the Workspace just has its card.
- **Beside it:** the artifact itself, with a version picker and Close. A write-up is shown as text. A page or a
  drawing runs, live: you can click and type in it.

## The locked box

A page the AI wrote could have been steered by something it read (a web page, an email). So it runs where it can't
do anything but show itself:

- **No line to the OS.** It runs in a sandboxed frame (scripts only: no same origin, no pop-ups, no forms, no
  leaving the frame for the Workspace). Chromium still puts the Workspace's channel (`window.linuxai`) into frames,
  so the browser organ asks each call where it came from (`window === top`, which a page can't redefine) and
  honors only the Workspace page's own top-level script.
- **No network.** The Workspace never goes on the network (it's offline, system fonts only). Its own page carries a
  content policy that every frame inside it inherits: no connections, no outside pictures or fonts, and frames may
  only hold inline content, so a frame can't send itself to a web address either. The artifact's frame gets the
  same policy again. The browser organ also refuses every request from the Workspace's tab that isn't a local file
  or inline data, as a second layer.
- **No reach into your files.** It's shown from the text the conversation service hands the Workspace, never opened
  as a file, so it can't read the files beside it.

Tests: `tests/test_artifacts.py` (versions, labels, the tool, the conversation, refusals) and, in
`core/src/workspace.rs`, the real-Chromium test checks that a sandboxed frame inside the Workspace can't use the
channel and that nothing in the Workspace's tab (a fetch, a picture, a frame's fetch, a frame navigating away) sends
anything to a local listener, each on its own port.

## Not yet

- Chromium can still open an empty connection to the address a frame tries to go to, though the move itself is
  blocked and nothing is sent (CI's Chromium does). For a named address it would also look the name up, and a name
  lookup can carry a little data. Closing that fully means showing the Workspace in its own browser profile whose
  only route out goes nowhere (a dead proxy), so no lookup or connection ever leaves.
- No test yet shows the organ's request guard catching a frame that Chromium runs in its own process (the guard
  listens for those frames, but CI hasn't produced one), so the page's content policy is what's known to hold there.

- An artifact that asks the AI something or keeps its own data between visits (the Claude app's "AI in the
  artifact"). It would need a narrow, separate channel just for that.
- Sharing one, or opening it full screen as its own window.
