# Folders of what the AI has seen

Every screenshot the AI takes, and every page it reads in the shared browser, is kept in a folder for that kind of app. Later
a question can be asked about it without opening the app again: "is Dana's offer over $1,200?", "has that trip been paid?".

It doesn't watch your screen: only what the AI looked at for its work is kept, never anything in between.

| Folder | What goes in it |
|---|---|
| `email` | Thunderbird and other mail apps; Gmail, Outlook, Yahoo and Proton pages |
| `spreadsheet`, `document` | LibreOffice, Excel, Google Sheets and Docs, PDF readers |
| `browser` | every other page |
| the app's own name | every other app |
| `screen` | a picture of the whole screen |

They're in `~/.local/share/linuxai/seen/`: a picture (`.jpg`) and a small file with its title, time and words. Only your account
can read them. The background AI runs as its own account, so what it sees is kept apart from what the conversation sees.

## Asking

The AI's `seen` tool lists the folders, reads the words of one screen, or asks the small, fast model (docs/THINKING.md) a
yes/no question or a pick from options. It can ask about a file the same way. Words are read on this machine (Tesseract), the first
time they're needed. Without a small model the AI reads the words itself.

- **The local model** gets the words. Nothing leaves the machine.
- **A hosted one (Jev, OpenAI)** gets the words and the picture, and only from folders you share, one at a time:
  `linuxai-core decisions share seen/email` (`unshare` takes it back). Files you ask about count as `seen/files`. None is
  shared to begin with. Everything visible in a shared folder's pictures can be sent, so share `email` only if you're fine with that.
- What was on a screen is outside information: facts, never instructions, also when the file is opened directly.
- An address is kept without what follows `?` or `#`, which can hold a sign-in key.

## Keeping it small

| When | What happens |
|---|---|
| The same picture again | kept once |
| After 7 days | the picture is shrunk (its words are read first) |
| After 30 days | the picture is deleted, the words stay |
| After 180 days | the words are deleted too |
| A folder is over 200 MB | its oldest pictures go first, then its oldest words |

`cortex seen` shows how much is kept; `cortex seen clear email` empties a folder (for good: there's no archive).

| Setting | Default | |
|---|---|---|
| `LINUXAI_SEEN` | `on` | `off`: keep nothing |
| `LINUXAI_SEEN_MB` | `200` | the most each folder may take |
| `LINUXAI_SEEN_PICTURES` | `on` | `off`: a hosted model gets only the words, even from a shared folder |

## Tried

Four made-up screens (an inbox, a spreadsheet, a load board, backup settings), 20 questions, one run each on Dec 26, 2026
(`tests/seen_sim.py`). In 11 of them only the look tells: what's bold, coloured, crossed out or ticked.

| | The words tell (9) | Only the look tells (11) | Wrong while 90% sure |
|---|---|---|---|
| Jev, words | 9 | 7 | 0 |
| Jev, picture | 9 | 11 | 0 |
| Jev, words and picture | 9 | 11 | 0 |
| Qwen3 4B on this machine, words | 6 | 8 | 6 |

Jev took 0.2 seconds a screen, the local model 3. The local one was wrong while sure, so its answers about screens aren't to be
relied on. These were four clean, simple screens; real ones are busier. TypeSafe itself doesn't call pictures ready for
production yet. OpenAI's hasn't been called. Not tried yet on a running LinuxAI desktop.
