# The screen: Hyprland and Quickshell

LinuxAI is built on **Arch Linux** (rolling release; kernel 7.3 in the current image). Linux is only the
hardware layer; everything you see is LinuxAI's.

## Layers

| Layer | What | Why |
|---|---|---|
| Window layer | **Hyprland** (Wayland compositor) | The AI can drive it completely through its control socket: open, focus, arrange, fullscreen, close; it reports focus changes and windows opening and closing; and it knows which window you're in and where your pointer is |
| Always-on layer | **Quickshell** (QML) | Native, light, reloads instantly. Above every app: the status line, the AI's questions as cards you tap to answer, the voice indicator, and the AI's pointer (an outline and a note) over whatever it's talking about. Driven by the core's event stream (`linuxai-core follow`); never blocks your clicks |
| The Workspace (the book) | **Chromium** (the shared browser), its first window, as an app window | The main screen: what needs you, the work, the selected task's steps, what's happening, and the page being worked on, live inside it |

Used as they come (pinned versions, our own configuration and our own Quickshell code), not forked. A fork only
if we need something their plugins and control socket can't do.

## The compositor organ (`linuxai-core compositor`)

Started by the Hyprland session. Talks to Hyprland's control and event sockets.

- `windows`, `active` (the window you're in and your pointer, also relative to that window), `monitors`
- `focus`, `workspace` (move a window to workspace N), `fullscreen`, `float`, `close`; only real window
  addresses reach Hyprland
- `effects {on}`: animations, blur and shadows; turned off automatically on battery and back on when plugged in
- `shot {window? | app?}`: a screenshot for the AI to look at (grim), with its origin on screen
- `point {x, y, w, h, note?, window? | app?}`: outline an area for you, over any app (screen coordinates, or inside
  a window); the always-on layer draws it
- The AI's hands (below): `move`, `click`, `drag`, `scroll`, `key`, `type`, and `input`, `stop`, `resume`
- Events to the core: `screen.focus`, `screen.window.opened`, `screen.window.closed`, `screen.input.stopped`,
  `screen.input.resumed`

## The AI's hands: your mouse and keyboard, shared

For apps that have no better way in (the browser has its own, files and commands have theirs), the AI can use the
mouse and keyboard like you would (`core/src/hands.rs`):

- `move {x, y}`, `click {x, y, button?, count?}`, `drag {x, y, to_x, to_y}`, `scroll {x, y, dy?, dx?}`: screen
  coordinates, or inside the window given. The pointer is moved by Hyprland itself (`hl.dsp.cursor.move`); buttons
  and the wheel go through Wayland's virtual pointer (`zwlr_virtual_pointer_v1`).
- `key {key}` ("ctrl+s", "enter", "alt+f4") and `type {text}` go to the focused window, through Wayland's virtual
  keyboard (`zwp_virtual_keyboard_v1`) with a keymap made for exactly the keys needed, so any character types
  whatever your own layout. Each key sits where a US keyboard has that key (Enter on Enter, e on e), and other
  characters sit on plain character keys, never on Escape or a modifier: Hyprland reads its key bindings by
  position, so the AI's typing can't set off your Esc stop or a shortcut. The AI's own Escape sits on a key no
  keyboard here has and nothing binds (F24's place): the app still gets Escape, but your stop key never hears it.
  Focus is checked before every key; if it moved, typing stops there.
- No portal, no root, no uinput: the compositor organ already runs in your session.

**Your OK, per app.** Using an app this way acts as you would there (in a terminal it runs commands as you), so the
first time per app the AI asks: a plan with the `drive` verb (`app`: the window's app, or `screen` where there's
none). Say always and it uses that app directly after. As with the browser, trust given while it works on your own
things doesn't cover acting on what strangers sent, and the other way round. The app is the window under the
pointer (floating windows first), or the focused window for keys. Moving the pointer alone needs no OK. Before each
press (every click of a double click too) the organ looks again: the same window must still be under the pointer,
the stop must not have come, and nothing of yours may be there. A drag is checked along its whole path.

**Never, whoever asks** (even an approved plan, even with "always" for everything): the Workspace, the LinuxAI
session window (where you answer), and the question cards (the Quickshell layer `linuxai-questions`, while a
question waits; if the core can't say, they count as waiting). It can't move the pointer onto them, close, move,
float or fullscreen those windows either. The AI's keyboard never presses Super, which holds the screen's own
shortcuts, and never sends Esc with a modifier.

**You stay in charge.** You share one mouse and keyboard with it:

| You | What happens |
|---|---|
| Move the mouse, click, or press Esc | Its hands wait until you've been still for 3 seconds; what it was doing ends there and anything it held is let go |
| Esc twice within a second | Its hands stop until you turn them back on (`screen.input.stopped`); approved plans are refused too |
| Super+Esc | Turns them back on (`screen.input.resumed`). The AI can't do this itself; your own account can (`resume` on the organ's socket) |

Hyprland tells the organ about your Esc and clicks through non-consuming binds (`hyprland.lua`: they still reach
your app) and the organ watches the pointer while the AI drives. The AI's own Esc never comes back (see above), so
every Esc heard is yours. Its own left, right and middle clicks do come back: each takes back exactly one event heard
within a third of a second. Back and forward buttons aren't bound, so they take back nothing. The timing runs on a clock that only goes forward, so changing the system
clock doesn't shorten or stretch a hold or the Esc-twice window.

A stop is written down in your own runtime folder (`$XDG_RUNTIME_DIR/linuxai-hands-stopped`), so it outlasts a
restart of the organ or the core; it goes when you turn the hands back on, or when you log out. It's written whole
and renamed into place; if it's there but can't be read, the hands start stopped. A stop that comes while an action
waits its turn still holds: the organ checks again once the hands are its.

Not covered yet: typing on your keyboard (other than Esc) while it drives isn't noticed, a click with a modifier
held isn't either, a stop doesn't outlast logging out or restarting the machine, and a Workspace button to turn
the hands back on is still to come. Checked with unit tests, a stand-in Hyprland, and the boot test on a real
Hyprland screen in a VM; not yet on a laptop.

## Starting the screen

`linuxai-screen` (run at login on the main console) starts Hyprland with `/etc/linuxai/hypr/hyprland.lua` (Hyprland 0.55+ is configured in Lua).
If the machine can't draw it (a VM without graphics acceleration, typically), it falls back to the text
session and writes why to `~/.local/state/linuxai/screen.log`. `LINUXAI_SCREEN=text` always uses the text
session.

Keys for now: Super+Enter a LinuxAI session, Super+Q close, Super+F fullscreen, Super+arrows move focus; Esc twice
stops the AI's mouse and keyboard, Super+Esc turns them back on.

## The AI's `screen` tool

Inside the graphical session the AI has a `screen` tool: the windows that are open, the window you're in and
where your pointer is (what "this" means outside the browser), screenshots to look at, pointing at things in any
app while it talks, arranging windows, and using the mouse and keyboard in an app you've said it may (above).
Screenshots count as outside information, like web pages and email.

### Eyes for apps it can't read as data (Dec 2026)

Most of what the AI works on is data: files, pages, mail. For a desktop app, a game's menu or a remote screen it
has three ways to see, cheapest first, and none needs a graphics card:

| op | What happens | Cost |
|---|---|---|
| `read {window \| app, x?, y?, w?, h?}` | The words in that window or area, read on this machine (Tesseract), each with its box on screen. The AI points at or clicks the middle of a box | Nothing leaves the machine; a few hundred tokens of text |
| `look {window \| app, area?, question}` | Just that area goes to the small looking model (`looking_at_screen` in the Models panel, Haiku by default), which answers the question in words | One small picture to a small model |
| `shot {window? \| app?, area?, scale?}` | The picture itself, for the main model, cut to the area (never past the window's edge) and scaled down if asked | A picture to the main model |

With looks turned off (`LINUXAI_LOOK=off`, as for photos in docs/MEDIA.md) `look` is refused and `read` still
works. Until you turn looks on (`LINUXAI_LOOK=on`), each `look` asks you first, and working behind the scenes it's
refused. `shot` isn't covered by that setting: it is how the AI sees the screen at all, and it goes to the same main
model the conversation already uses.

The compositor organ's `shot` takes the area and scale; `read` and `look` are built on it (`linuxai/eyes.py`).
What's on screen is outside information either way. The words are read with page mode 11 (sparse text), which
suits menus, buttons and table cells better than prose mode. `LINUXAI_OCR_LANG` picks other languages if their
Tesseract data is installed.

## Events the always-on layer shows

| Event | Shown as |
|---|---|
| `plan.waiting` (a question for you) | A card at the top right with the question, why the AI is unsure, what it would pick, and the answers to tap (or, for a question with no ready answers, where to answer it) |
| `voice.listening`, `voice.heard`, `voice.speaking`, `voice.done` | The voice indicator at the bottom |
| `screen.point` | An amber outline and a note over the area, for a few seconds; with `magnify`, also a lens beside it showing the area twice as large (a still capture of the screen) |

## The Workspace

The main screen is a page (`/usr/share/linuxai/workspace/index.html`) in the shared browser's first window, an app
window with no tabs or address bar. The browser organ gives that one page a private channel to the OS
(`core/src/workspace.rs`): no network server, and a call is honored only while the tab still shows the Workspace
page itself. Through it the Workspace:

- shows what needs you (questions with answer buttons, or a box to type an answer), the work (tasks), the
  selected task's steps (yours marked), and what's happening (events as they come);
- answers questions as you (it's your screen);
- shows **a web page inside the book**: a live picture of the page (Chromium's screencast), where your clicks,
  scrolling and typing go to the real page. When the AI shows you something (`browser show`), it opens there.

It can ask the core only for `tasks`, `task`, `waiting`, `answer`, `events` and `state`.
Opened on its own (without the OS) it shows example data.

## Layout

Hyprland's master layout: the Workspace is the main window (70% of the screen), the LinuxAI session beside it.
The compositor organ keeps it that way: the Workspace is never floating, it's moved into the main spot once when
it opens, and the AI's page windows go to a hidden workspace (`special:pages`), because their pages show inside the
Workspace. Hidden windows keep drawing, so the live picture keeps coming (checked in a VM).
