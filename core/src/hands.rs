//! The AI's hands: a virtual mouse and keyboard on the human's screen, and the human's ways to take them back.
//!
//! The compositor organ moves the pointer with Hyprland's own `hl.dsp.cursor.move`; buttons, the wheel and keys go
//! through Wayland's virtual pointer (`zwlr_virtual_pointer_v1`) and virtual keyboard (`zwp_virtual_keyboard_v1`)
//! protocols, which Hyprland implements. No portal, no root, no uinput: the organ already runs in the session.
//!
//! The human stays in charge (the rules here are pure, so they're tested on any machine):
//!   - Esc twice within a second stops the AI's hands until the human resumes them ([`Guard::human`]);
//!   - any touch of the mouse or keyboard while the AI drives holds it back until the human has been still for a
//!     moment ([`HOLD_SECS`]), and aborts what it was doing.
//!
//! Key names, the Esc-twice switch and the takeover rule are adapted from FreeFall's Linux client
//! (https://github.com/walidboulanouar/freefall, MIT License, Copyright (c) 2026 Freefall contributors):
//! `clients/linux/src/keysyms.rs` and `clients/core/src/safety.rs`. Its license is in LICENSES/FreeFall-MIT.txt.

use std::time::Duration;

/// How long the AI's hands wait after the human last touched the mouse or keyboard.
pub const HOLD_SECS: f64 = 3.0;
/// Our own Esc or click comes back as an event from Hyprland's bind; events this soon after one are ours.
const ECHO_SECS: f64 = 0.35;
/// How far the pointer may be from where the AI left it before it counts as the human moving it (pixels).
pub const MOVED_PX: f64 = 3.0;

// ---- key names (from FreeFall's keysyms.rs) ---------------------------------------------------------------------

const NAMED: &[(&str, u32)] = &[
    ("backspace", 0xff08),
    ("tab", 0xff09),
    ("return", 0xff0d),
    ("enter", 0xff0d),
    ("escape", 0xff1b),
    ("esc", 0xff1b),
    ("delete", 0xffff),
    ("home", 0xff50),
    ("left", 0xff51),
    ("up", 0xff52),
    ("right", 0xff53),
    ("down", 0xff54),
    ("pageup", 0xff55),
    ("pagedown", 0xff56),
    ("end", 0xff57),
    ("insert", 0xff63),
    ("menu", 0xff67),
    ("space", 0x0020),
    ("mute", 0x1008ff12),
    ("volumedown", 0x1008ff11),
    ("volumeup", 0x1008ff13),
    ("playpause", 0x1008ff14),
];

pub const ESCAPE: u32 = 0xff1b;

/// Modifier masks as the core X modifiers (what `zwp_virtual_keyboard_v1.modifiers` takes with an xkb keymap).
pub const SHIFT: u32 = 1;
pub const CTRL: u32 = 4;
pub const ALT: u32 = 8;

/// A keysym for one character: Latin-1 maps to itself, the rest of Unicode to 0x0100_0000 + code point (the X
/// convention). Newline and tab are their keys; other control characters have none.
pub fn char_keysym(c: char) -> Option<u32> {
    let cp = c as u32;
    match c {
        '\n' => Some(0xff0d),
        '\t' => Some(0xff09),
        _ if c.is_control() => None,
        _ if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) => Some(cp),
        _ => Some(0x0100_0000 + cp),
    }
}

/// One key name: a named key, F1-F24, or a single character.
pub fn keysym(key: &str) -> Result<u32, String> {
    let k = key.trim().to_ascii_lowercase();
    if let Some((_, sym)) = NAMED.iter().find(|(n, _)| *n == k) {
        return Ok(*sym);
    }
    if let Some(n) = k.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Ok(0xffbe + n - 1);
        }
    }
    let mut chars = key.trim().chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => char_keysym(c).ok_or(format!("no key for {key:?}")),
        _ => Err(format!("no key named {key:?} (names: {}, F1-F24, or one character)",
                         NAMED.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", "))),
    }
}

/// One key press: a keysym and the modifiers held for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stroke {
    pub sym: u32,
    pub mods: u32,
}

/// A shortcut as people write it: "ctrl+shift+t", "alt+f4", "enter". The Super (logo) key is the human's: it holds
/// the screen's own shortcuts (and the one that resumes the AI's hands), so the AI's keyboard never presses it.
pub fn combo(text: &str) -> Result<Stroke, String> {
    let parts: Vec<&str> = text.split('+').map(str::trim).collect();
    // "ctrl++" is ctrl and the plus key.
    let (mods_part, key) = match parts.as_slice() {
        [rest @ .., "", ""] => (rest, "+"),
        [rest @ .., last] => (rest, *last),
        [] => return Err("say which key".into()),
    };
    if key.is_empty() {
        return Err(format!("no key in {text:?}"));
    }
    let mut mods = 0;
    for m in mods_part {
        mods |= match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => CTRL,
            "shift" => SHIFT,
            "alt" | "option" => ALT,
            "super" | "win" | "cmd" | "logo" | "meta" | "mod4" | "hyper" =>
                return Err("the Super key is the human's (the screen's own shortcuts): use the screen tool's ops for windows instead".into()),
            other => return Err(format!("no modifier {other:?} (ctrl, shift, alt)")),
        };
    }
    if matches!(key.to_ascii_lowercase().as_str(), "super" | "win" | "cmd" | "logo" | "meta" | "hyper") {
        return Err("the Super key is the human's (the screen's own shortcuts)".into());
    }
    let sym = keysym(key)?;
    if sym == ESCAPE && mods != 0 {
        return Err("Esc only on its own".into());
    }
    Ok(Stroke { sym, mods })
}

/// Text as key presses, one per character.
pub fn text_strokes(text: &str) -> Result<Vec<Stroke>, String> {
    text.chars()
        .map(|c| char_keysym(c).map(|sym| Stroke { sym, mods: 0 }).ok_or(format!("can't type the control character {:?}", c)))
        .collect()
}

/// An xkb keymap where key i (evdev code i + 1) types `syms[i]`, the way wtype does it: whatever the human's own
/// layout, the AI's keyboard types exactly these characters. Keysyms are written as numbers, so no name table.
pub fn keymap(syms: &[u32]) -> String {
    let mut k = String::from("xkb_keymap {\nxkb_keycodes \"linuxai\" {\nminimum = 8;\n");
    k.push_str(&format!("maximum = {};\n", syms.len() + 9));
    for i in 0..syms.len() {
        k.push_str(&format!("<K{i}> = {};\n", i + 9));
    }
    k.push_str("};\nxkb_types \"linuxai\" { include \"complete\" };\nxkb_compatibility \"linuxai\" { include \"complete\" };\nxkb_symbols \"linuxai\" {\n");
    for (i, s) in syms.iter().enumerate() {
        k.push_str(&format!("key <K{i}> {{[ 0x{s:x} ]}};\n"));
    }
    k.push_str("};\n};\n");
    k
}

/// The distinct keysyms these strokes need, in first-use order, and each stroke's key index.
pub fn layout(strokes: &[Stroke]) -> (Vec<u32>, Vec<usize>) {
    let mut syms: Vec<u32> = Vec::new();
    let idx = strokes.iter().map(|s| {
        syms.iter().position(|x| *x == s.sym).unwrap_or_else(|| {
            syms.push(s.sym);
            syms.len() - 1
        })
    }).collect();
    (syms, idx)
}

/// Mouse buttons as evdev codes (linux/input-event-codes.h).
pub fn button(name: &str) -> Result<u32, String> {
    match name.to_ascii_lowercase().as_str() {
        "" | "left" => Ok(0x110),
        "right" => Ok(0x111),
        "middle" => Ok(0x112),
        "back" => Ok(0x116),
        "forward" => Ok(0x115),
        other => Err(format!("no mouse button {other:?} (left, right, middle, back, forward)")),
    }
}

// ---- the human's ways to take the hands back (from FreeFall's safety.rs) ---------------------------------------

/// Esc twice within a second.
#[derive(Debug, Clone, Default)]
pub struct KillSwitch {
    last_escape: Option<f64>,
}

impl KillSwitch {
    /// True when this Esc is the second within the window.
    pub fn on_escape(&mut self, t: f64) -> bool {
        if let Some(last) = self.last_escape {
            if (0.0..=1.0).contains(&(t - last)) {
                self.last_escape = None;
                return true;
            }
        }
        self.last_escape = Some(t);
        false
    }
}

/// Who has the screen right now.
#[derive(Debug, Default)]
pub struct Guard {
    /// Stopped by the human (when, why): nothing moves until the human resumes.
    pub stopped: Option<(f64, String)>,
    held_until: f64,
    why_held: String,
    esc_echo_until: f64,
    click_echo_until: f64,
    kill: KillSwitch,
    /// Where the AI left the pointer, while it drives (to notice the human moving it).
    pub expected: Option<(f64, f64)>,
    /// When the AI last moved the pointer itself (Hyprland may not have drawn it there yet).
    pub moved_at: f64,
    /// When the AI last used its hands.
    pub last_input: f64,
}

/// What the human did, as the organ hears it.
#[derive(Debug, PartialEq, Eq)]
pub enum Heard {
    Nothing,
    Held,
    Stopped,
    Resumed,
}

impl Guard {
    /// The human pressed Esc, clicked, or asked to resume (Hyprland binds: "esc", "touch", "resume").
    pub fn human(&mut self, what: &str, t: f64) -> Heard {
        match what {
            "esc" if t < self.esc_echo_until => Heard::Nothing,
            "touch" if t < self.click_echo_until => Heard::Nothing,
            "esc" => {
                if self.kill.on_escape(t) {
                    self.stop("you pressed Esc twice", t);
                    Heard::Stopped
                } else {
                    self.hold("you pressed Esc", t);
                    Heard::Held
                }
            }
            "touch" => {
                self.hold("you're using the mouse", t);
                Heard::Held
            }
            "resume" => {
                let was = self.stopped.is_some();
                self.resume();
                if was { Heard::Resumed } else { Heard::Nothing }
            }
            _ => Heard::Nothing,
        }
    }

    pub fn hold(&mut self, why: &str, t: f64) {
        self.held_until = t + HOLD_SECS;
        self.why_held = why.to_string();
        self.expected = None;
    }

    /// True when this stops the hands (they weren't already stopped).
    pub fn stop(&mut self, why: &str, t: f64) -> bool {
        self.expected = None;
        if self.stopped.is_some() {
            return false;
        }
        self.stopped = Some((t, why.to_string()));
        true
    }

    pub fn resume(&mut self) {
        self.stopped = None;
        self.held_until = 0.0;
        self.kill = KillSwitch::default();
    }

    /// May the AI's hands act now? If not, why (said to the AI).
    pub fn may_act(&self, t: f64) -> Result<(), String> {
        if let Some((_, why)) = &self.stopped {
            return Err(format!("the human stopped your mouse and keyboard ({why}). Only they can turn them back on \
                                (Super+Esc, or saying so on their side); ask them in words if you need them"));
        }
        if t < self.held_until {
            return Err(format!("the human has the screen ({}): wait a few seconds after they stop, then look again", self.why_held));
        }
        Ok(())
    }

    /// We're about to press Esc, or a mouse button: Hyprland's bind will echo it back.
    pub fn ours(&mut self, esc: bool, click: bool, t: f64) {
        if esc {
            self.esc_echo_until = t + ECHO_SECS;
        }
        if click {
            self.click_echo_until = t + ECHO_SECS;
        }
        self.last_input = t;
    }

    /// The pointer is at (x, y): is that the human moving it? (Only while the AI drives, and not right after it
    /// moved the pointer itself.)
    pub fn pointer_seen(&mut self, x: f64, y: f64, t: f64) -> bool {
        let Some((ex, ey)) = self.expected else { return false };
        if t - self.last_input > 20.0 {
            self.expected = None;
            return false;
        }
        if t - self.moved_at < 0.25 {
            return false;
        }
        if (x - ex).abs() > MOVED_PX || (y - ey).abs() > MOVED_PX {
            self.hold("you moved the mouse", t);
            return true;
        }
        false
    }

    pub fn state(&self, t: f64) -> serde_json::Value {
        serde_json::json!({
            "stopped": self.stopped.is_some(),
            "why": self.stopped.as_ref().map(|s| s.1.clone()).or_else(|| (t < self.held_until).then(|| self.why_held.clone())),
            "held": self.stopped.is_none() && t < self.held_until,
        })
    }
}

pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

// ---- the devices ------------------------------------------------------------------------------------------------

/// A virtual mouse (buttons and wheel; Hyprland places the pointer) and keyboard.
pub trait Device: Send {
    fn button(&mut self, code: u32, down: bool) -> Result<(), String>;
    /// Wheel notches: positive is down or right.
    fn scroll(&mut self, down: i32, right: i32) -> Result<(), String>;
    /// Make key i type `syms[i]` from now on.
    fn load_keys(&mut self, syms: &[u32]) -> Result<(), String>;
    fn key(&mut self, index: usize, mods: u32, down: bool) -> Result<(), String>;
    /// Let go of everything held (after a stop or an error).
    fn release_all(&mut self);
}

/// Records what the AI's hands did (tests).
#[cfg(test)]
#[derive(Default)]
pub struct Recorder {
    pub log: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    syms: Vec<u32>,
}

#[cfg(test)]
impl Recorder {
    pub fn new(log: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> Recorder {
        Recorder { log, syms: Vec::new() }
    }
    fn note(&self, s: String) {
        if let Ok(mut l) = self.log.lock() {
            l.push(s);
        }
    }
}

#[cfg(test)]
impl Device for Recorder {
    fn button(&mut self, code: u32, down: bool) -> Result<(), String> {
        self.note(format!("button {code:#x} {}", if down { "down" } else { "up" }));
        Ok(())
    }
    fn scroll(&mut self, down: i32, right: i32) -> Result<(), String> {
        self.note(format!("scroll {down} {right}"));
        Ok(())
    }
    fn load_keys(&mut self, syms: &[u32]) -> Result<(), String> {
        self.syms = syms.to_vec();
        Ok(())
    }
    fn key(&mut self, index: usize, mods: u32, down: bool) -> Result<(), String> {
        let sym = self.syms.get(index).copied().ok_or("no such key")?;
        if down {
            let c = if sym >= 0x0100_0000 { char::from_u32(sym - 0x0100_0000) } else if sym < 0x100 { char::from_u32(sym) } else { None };
            self.note(match c {
                Some(c) if mods == 0 => format!("key {c}"),
                Some(c) => format!("key {mods}+{c}"),
                None => format!("key {mods}+{sym:#x}"),
            });
        }
        Ok(())
    }
    fn release_all(&mut self) {
        self.note("release all".into());
    }
}

mod wl {
    use super::Device;
    use std::os::fd::{AsFd, FromRawFd};
    use wayland_client::globals::{registry_queue_init, GlobalListContents};
    use wayland_client::protocol::wl_pointer::{Axis, AxisSource, ButtonState};
    use wayland_client::protocol::{wl_registry::WlRegistry, wl_seat::WlSeat};
    use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle};
    use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
    use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
    use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
    use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

    pub struct State;
    impl Dispatch<WlRegistry, GlobalListContents> for State {
        fn event(_: &mut Self, _: &WlRegistry, _: wayland_client::protocol::wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    delegate_noop!(State: ignore WlSeat);
    delegate_noop!(State: ZwlrVirtualPointerManagerV1);
    delegate_noop!(State: ZwlrVirtualPointerV1);
    delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
    delegate_noop!(State: ZwpVirtualKeyboardV1);

    /// The virtual mouse and keyboard, on the session's Wayland display.
    pub struct Wayland {
        queue: EventQueue<State>,
        pointer: ZwlrVirtualPointerV1,
        keyboard: ZwpVirtualKeyboardV1,
        keys: usize,
        held_buttons: Vec<u32>,
        held_keys: Vec<usize>,
        start: std::time::Instant,
    }

    impl Wayland {
        pub fn connect() -> Result<Wayland, String> {
            let conn = Connection::connect_to_env().map_err(|e| format!("can't reach the screen (Wayland): {e}"))?;
            let (globals, queue) = registry_queue_init::<State>(&conn).map_err(|e| format!("Wayland: {e}"))?;
            let qh = queue.handle();
            let seat: WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|e| format!("Wayland has no seat: {e}"))?;
            let pm: ZwlrVirtualPointerManagerV1 = globals.bind(&qh, 1..=2, ())
                .map_err(|e| format!("the screen offers no virtual mouse (zwlr_virtual_pointer_manager_v1): {e}"))?;
            let km: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ())
                .map_err(|e| format!("the screen offers no virtual keyboard (zwp_virtual_keyboard_manager_v1): {e}"))?;
            let pointer = pm.create_virtual_pointer(Some(&seat), &qh, ());
            let keyboard = km.create_virtual_keyboard(&seat, &qh, ());
            let mut w = Wayland { queue, pointer, keyboard, keys: 0, held_buttons: Vec::new(), held_keys: Vec::new(), start: std::time::Instant::now() };
            w.load_keys(&[0x20])?; // a keyboard needs a keymap before anything else
            Ok(w)
        }

        fn time(&self) -> u32 {
            self.start.elapsed().as_millis() as u32
        }

        fn sync(&mut self) -> Result<(), String> {
            self.queue.roundtrip(&mut State).map(|_| ()).map_err(|e| format!("the screen dropped the AI's mouse and keyboard: {e}"))
        }
    }

    impl Device for Wayland {
        fn button(&mut self, code: u32, down: bool) -> Result<(), String> {
            let t = self.time();
            self.pointer.button(t, code, if down { ButtonState::Pressed } else { ButtonState::Released });
            self.pointer.frame();
            if down {
                self.held_buttons.push(code);
            } else {
                self.held_buttons.retain(|b| *b != code);
            }
            self.sync()
        }

        fn scroll(&mut self, down: i32, right: i32) -> Result<(), String> {
            let t = self.time();
            self.pointer.axis_source(AxisSource::Wheel);
            if down != 0 {
                self.pointer.axis_discrete(t, Axis::VerticalScroll, 15.0 * down as f64, down);
            }
            if right != 0 {
                self.pointer.axis_discrete(t, Axis::HorizontalScroll, 15.0 * right as f64, right);
            }
            self.pointer.frame();
            self.sync()
        }

        fn load_keys(&mut self, syms: &[u32]) -> Result<(), String> {
            let map = super::keymap(syms);
            // SAFETY: memfd_create takes a NUL-terminated name and flags; the result is checked before use.
            let fd = unsafe { libc::memfd_create(c"linuxai-keymap".as_ptr(), libc::MFD_CLOEXEC) };
            if fd < 0 {
                return Err(format!("keymap: {}", std::io::Error::last_os_error()));
            }
            // SAFETY: fd is a new descriptor owned by nothing else.
            let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
            let mut bytes = map.into_bytes();
            bytes.push(0);
            std::io::Write::write_all(&mut f, &bytes).map_err(|e| format!("keymap: {e}"))?;
            self.keyboard.keymap(1, f.as_fd(), bytes.len() as u32); // 1: XKB_V1
            self.keys = syms.len();
            self.sync()
        }

        fn key(&mut self, index: usize, mods: u32, down: bool) -> Result<(), String> {
            if index >= self.keys {
                return Err("no such key".into());
            }
            let t = self.time();
            if down {
                self.keyboard.modifiers(mods, 0, 0, 0);
            }
            self.keyboard.key(t, index as u32 + 1, if down { 1 } else { 0 });
            if !down {
                self.keyboard.modifiers(0, 0, 0, 0);
            }
            if down {
                self.held_keys.push(index);
            } else {
                self.held_keys.retain(|k| *k != index);
            }
            self.sync()
        }

        fn release_all(&mut self) {
            let t = self.time();
            for b in std::mem::take(&mut self.held_buttons) {
                self.pointer.button(t, b, ButtonState::Released);
                self.pointer.frame();
            }
            for k in std::mem::take(&mut self.held_keys) {
                self.keyboard.key(t, k as u32 + 1, 0);
            }
            self.keyboard.modifiers(0, 0, 0, 0);
            let _ = self.sync();
        }
    }
}

pub use wl::Wayland;

/// A short pause between the steps of one action, so apps see a click as a click.
pub fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_by_name_and_character() {
        assert_eq!(keysym("Enter").unwrap(), 0xff0d);
        assert_eq!(keysym("f5").unwrap(), 0xffc2);
        assert_eq!(keysym("a").unwrap(), 0x61);
        assert_eq!(keysym("é").unwrap(), 0xe9);
        assert_eq!(keysym("€").unwrap(), 0x0100_20ac);
        assert!(keysym("hyperdrive").is_err());
        assert_eq!(char_keysym('\n'), Some(0xff0d));
        assert_eq!(char_keysym('\u{7}'), None);
    }

    #[test]
    fn shortcuts_but_never_the_super_key() {
        assert_eq!(combo("ctrl+shift+t").unwrap(), Stroke { sym: 0x74, mods: CTRL | SHIFT });
        assert_eq!(combo("Alt+F4").unwrap(), Stroke { sym: 0xffc1, mods: ALT });
        assert_eq!(combo("ctrl++").unwrap(), Stroke { sym: 0x2b, mods: CTRL });
        assert_eq!(combo("+").unwrap(), Stroke { sym: 0x2b, mods: 0 });
        assert_eq!(combo("esc").unwrap(), Stroke { sym: ESCAPE, mods: 0 });
        for bad in ["super+escape", "SUPER+q", "win+r", "super", "ctrl+cmd+t", "shift+esc", "fn+f1", "ctrl+"] {
            assert!(combo(bad).is_err(), "{bad} should be refused");
        }
        assert!(text_strokes("hi\tthere\n").is_ok());
        assert!(text_strokes("a\u{1b}[31m").is_err(), "no escape sequences typed");
    }

    #[test]
    fn a_keymap_holds_exactly_the_keys_needed() {
        let s = text_strokes("abca€").unwrap();
        let (syms, idx) = layout(&s);
        assert_eq!(syms, vec![0x61, 0x62, 0x63, 0x0100_20ac]);
        assert_eq!(idx, vec![0, 1, 2, 0, 3]);
        let k = keymap(&syms);
        assert!(k.contains("maximum = 13;"), "{k}");
        assert!(k.contains("<K3> = 12;"));
        assert!(k.contains("key <K3> {[ 0x10020ac ]};"));
    }

    #[test]
    fn esc_twice_stops_until_the_human_resumes() {
        let mut g = Guard::default();
        assert!(g.may_act(100.0).is_ok());
        assert_eq!(g.human("esc", 100.0), Heard::Held);
        assert!(g.may_act(100.5).is_err(), "one Esc holds the hands back");
        assert!(g.may_act(100.0 + HOLD_SECS + 0.1).is_ok(), "... for a moment");
        assert_eq!(g.human("esc", 110.0), Heard::Held);
        assert_eq!(g.human("esc", 110.6), Heard::Stopped, "twice within a second stops");
        assert!(g.may_act(200.0).unwrap_err().contains("stopped"), "stopped stays stopped");
        assert!(!g.stop("again", 201.0), "already stopped");
        assert_eq!(g.human("resume", 300.0), Heard::Resumed);
        assert!(g.may_act(300.0).is_ok());
        // Two Escs further apart don't stop anything.
        let mut g = Guard::default();
        g.human("esc", 10.0);
        assert_eq!(g.human("esc", 11.5), Heard::Held);
        assert!(g.stopped.is_none());
    }

    #[test]
    fn the_ais_own_esc_and_clicks_are_not_the_humans() {
        let mut g = Guard::default();
        g.ours(true, false, 50.0);
        assert_eq!(g.human("esc", 50.1), Heard::Nothing);
        assert_eq!(g.human("esc", 50.2), Heard::Nothing, "its own Esc twice doesn't stop it either");
        assert_eq!(g.human("touch", 50.2), Heard::Held, "a click right then is the human's (the AI pressed no button)");
        g.ours(false, true, 60.0);
        assert_eq!(g.human("touch", 60.1), Heard::Nothing);
        assert_eq!(g.human("esc", 60.1), Heard::Held, "the human's Esc while the AI clicks counts");
    }

    #[test]
    fn moving_the_mouse_takes_it_back() {
        let mut g = Guard::default();
        g.ours(false, false, 10.0);
        g.expected = Some((100.0, 100.0));
        g.moved_at = 10.0;
        assert!(!g.pointer_seen(400.0, 400.0, 10.1), "right after the AI moved it, Hyprland may not have caught up");
        assert!(!g.pointer_seen(101.0, 99.0, 11.0), "a pixel or two is nothing");
        assert!(g.pointer_seen(140.0, 100.0, 11.0));
        assert!(g.may_act(11.5).unwrap_err().contains("moved the mouse"));
        assert!(g.expected.is_none());
        // Long after the AI last acted, the pointer is the human's anyway.
        g.expected = Some((0.0, 0.0));
        assert!(!g.pointer_seen(500.0, 500.0, 60.0));
        assert!(g.expected.is_none());
    }
}
