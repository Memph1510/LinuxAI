//! The compositor organ: the AI's hands and eyes on the screen, through Hyprland.
//!
//! `linuxai-core compositor` runs inside the Hyprland session. It talks to Hyprland's control socket (the same
//! one `hyprctl` uses) and listens to its event socket. It gives the AI:
//!   - what's on screen: windows, which one you're in, where your pointer is ("what you're looking at", for every
//!     app, not only the browser);
//!   - control: focus, move to a workspace, fullscreen, float, close a window;
//!   - power: turns animations and blur off on battery and back on when plugged in (it follows the core's events).
//! Hyprland 0.55+ takes Lua over its control socket (`dispatch hl.dsp…`, `eval …`); the info queries are JSON.
//! It reports focus changes and windows opening and closing to the core as events.
//!
//! Requests: one JSON object per line on `$XDG_RUNTIME_DIR/linuxai-compositor.sock`:
//!   {"op":"windows"}  {"op":"active"}  {"op":"monitors"}
//!   {"op":"focus","window":ADDR|"class":...}  {"op":"workspace","window":ADDR,"to":N}  {"op":"fullscreen","window":ADDR}
//!   {"op":"float","window":ADDR}  {"op":"close","window":ADDR}  {"op":"effects","on":bool}
//!   {"op":"shot","window"?:ADDR|"app"?:...,"x"?,"y"?,"w"?,"h"?,"scale"?}  → a screenshot to look at (grim), with
//!     its origin on screen: the screen, a window, or an area of either (inside the window, cut to it)
//!   {"op":"point","x","y","w","h","note"?,"magnify"?,"window"?|"app"?} → outline that area for the human, over any app
//!     (magnify: also show it enlarged in a lens, for small print)
//!
//! The AI's hands (see `hands.rs`): screen coordinates, or inside the window given (window|app):
//!   {"op":"move","x","y"}  {"op":"click","x","y","button"?:"left|right|middle","count"?:1-3}
//!   {"op":"drag","x","y","to_x","to_y"}  {"op":"scroll","x","y","dy"?:notches down,"dx"?:notches right}
//!   {"op":"key","key":"ctrl+s"}  {"op":"type","text":"..."}  → into the focused window
//!   {"op":"input"} → are the hands stopped or held?  {"op":"stop"}  {"op":"resume"} (the human only)
//! Using an app's controls acts as the human would there: from anyone but the core, it needs the human's standing OK
//! for that app (a `drive` mandate), otherwise a plan with the `drive` verb, which the core carries out naming the
//! app. Never, from anyone: the human's own controls (the Workspace, the LinuxAI session window, the question cards).
//! Esc twice stops the hands until the human resumes them (Super+Esc); touching the mouse or keyboard holds them.

use crate::client::Client;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use crate::crash::Locked;
use crate::hands::{self, Device, Heard};
use std::sync::Mutex;

/// Hyprland's sockets for the running instance.
pub struct Hypr {
    pub dir: PathBuf,
}

impl Hypr {
    pub fn from_env() -> Option<Hypr> {
        let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
        let run = std::env::var("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("/tmp"));
        let dir = run.join("hypr").join(&sig);
        let dir = if dir.exists() { dir } else { PathBuf::from("/tmp/hypr").join(sig) };
        Some(Hypr { dir })
    }

    /// One request to Hyprland's control socket; `j/` asks for JSON.
    pub fn ask(&self, req: &str) -> std::io::Result<String> {
        let mut s = UnixStream::connect(self.dir.join(".socket.sock"))?;
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        s.write_all(req.as_bytes())?;
        let mut out = String::new();
        s.read_to_string(&mut out)?;
        Ok(out)
    }

    pub fn json(&self, what: &str) -> std::io::Result<Value> {
        let raw = self.ask(&format!("j/{what}"))?;
        serde_json::from_str(&raw).map_err(|e| std::io::Error::other(format!("{what}: {e}")))
    }

    /// Hyprland 0.55+ takes Lua: `dispatch <hl.dsp…>` runs a dispatcher, `eval <lua>` anything else.
    fn lua(&self, verb: &str, code: &str) -> Result<(), String> {
        let r = self.ask(&format!("{verb} {code}")).map_err(|e| e.to_string())?;
        if r.trim() == "ok" { Ok(()) } else { Err(format!("Hyprland: {}", r.trim())) }
    }

    fn dispatch(&self, dsp: &str) -> Result<(), String> {
        self.lua("dispatch", dsp)
    }
}

/// A window as the AI needs it.
fn window(c: &Value) -> Value {
    json!({"window": c["address"], "app": c["class"], "title": c["title"], "workspace": c["workspace"]["id"],
           "at": c["at"], "size": c["size"], "floating": c["floating"], "fullscreen": c["fullscreen"], "pid": c["pid"],
           "focused_order": c["focusHistoryID"]})
}

/// Window addresses look like 0x55d1c3a0b2f0; nothing else goes into a dispatch.
fn addr(v: &Value) -> Option<String> {
    let a = v.as_str()?;
    (a.starts_with("0x") && a.len() <= 20 && a[2..].chars().all(|c| c.is_ascii_hexdigit())).then(|| a.to_string())
}

pub struct Organ {
    pub hypr: Hypr,
    pub core: Option<Client>,
    /// The Workspace window already moved into the main spot (moved once only).
    pub promoted: std::sync::Mutex<Option<String>>,
    /// The AI's virtual mouse and keyboard, made on first use (held for the length of one action).
    pub hands: Mutex<Option<Box<dyn Device>>>,
    /// Whether the human has stopped or is holding the AI's hands.
    pub guard: Mutex<hands::Guard>,
    /// Where a stop is written down, so it outlasts a restart of the organ (in the human's own runtime folder, which
    /// only they can write; it goes at logout).
    pub stop_file: Option<PathBuf>,
}

fn err(e: impl std::fmt::Display) -> Value {
    json!({"ok": false, "error": e.to_string()})
}

type Area = (f64, f64, f64, f64);

/// The ops that use the AI's hands.
pub const INPUT_OPS: &[&str] = &["move", "click", "drag", "scroll", "key", "type"];

/// The human's own controls: where they answer the AI. The AI's hands never touch them, whoever asks.
fn humans_own(c: &Value) -> Option<&'static str> {
    if c["title"] == "LinuxAI Workspace" {
        return Some("the Workspace");
    }
    let session = c["class"].as_str().map(|k| k.eq_ignore_ascii_case("foot")).unwrap_or(false) && c["title"] == "LinuxAI";
    let runs_session = c["pid"].as_i64().and_then(|p| std::fs::read(format!("/proc/{p}/cmdline")).ok())
        .map(|b| String::from_utf8_lossy(&b).contains("linuxai-session")).unwrap_or(false);
    (session || runs_session).then_some("the LinuxAI session window")
}

fn app_of(c: &Value) -> String {
    c["class"].as_str().unwrap_or("").to_lowercase()
}

impl Organ {
    pub fn new(hypr: Hypr, core: Option<Client>) -> Organ {
        Organ { hypr, core, promoted: Default::default(), hands: Mutex::new(None), guard: Mutex::new(hands::Guard::default()),
                stop_file: None }
    }

    /// Keep a stop in `file`, and start stopped if one is written there already (the organ was restarted while the
    /// hands were stopped: they stay stopped until the human turns them back on).
    pub fn keeping_stop_in(mut self, file: PathBuf) -> Organ {
        match std::fs::read_to_string(&file) {
            Ok(why) => {
                let why = why.trim();
                let why = if why.is_empty() { "stopped" } else { why };
                self.guard.lk().stop(&format!("{why}; kept from before a restart"), hands::now());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // There, but it can't be read: whether the human had stopped the hands isn't known, so they start stopped
            // (outside review, Dec 19: fail closed).
            Err(e) => {
                self.guard.lk().stop(&format!("a stop from before a restart couldn't be read ({e})"), hands::now());
            }
        }
        self.stop_file = Some(file);
        self
    }

    /// Keep the stop on disk (written whole, then renamed into place, so a crash never leaves half a file).
    fn write_stop(&self, why: &str) {
        if let Some(f) = &self.stop_file {
            let tmp = f.with_extension("tmp");
            let r = std::fs::write(&tmp, why).and_then(|_| std::fs::rename(&tmp, f));
            if let Err(e) = r {
                // The stop still holds now; only a restart could lose it. Say so where the human looks.
                eprintln!("linuxai compositor: couldn't keep the stop in {}: {e}", f.display());
                self.tell_core("screen.input.stop_not_kept", json!({"why": e.to_string()}));
            }
        }
    }

    /// The window the request names: by address, or the most recently used window of an app.
    fn target(&self, req: &Value) -> Result<String, String> {
        if let Some(a) = addr(&req["window"]) {
            return Ok(a);
        }
        if let Some(app) = req["class"].as_str().or(req["app"].as_str()) {
            let list = self.hypr.json("clients").map_err(|e| e.to_string())?;
            let mut matches: Vec<&Value> = list.as_array().map(|a| a.iter().filter(|c| c["class"].as_str().map(|k| k.eq_ignore_ascii_case(app)).unwrap_or(false)).collect()).unwrap_or_default();
            matches.sort_by_key(|c| c["focusHistoryID"].as_i64().unwrap_or(i64::MAX));
            return matches.first().and_then(|c| addr(&c["address"])).ok_or(format!("no {app} window open"));
        }
        Err("say which window (window address from windows, or app)".into())
    }

    pub fn handle(&self, req: &Value) -> Value {
        let r: Result<Value, String> = (|| match req["op"].as_str().unwrap_or("") {
            "ping" => Ok(json!({"ok": true})),
            "windows" => {
                let list = self.hypr.json("clients").map_err(|e| e.to_string())?;
                let mut w: Vec<Value> = list.as_array().map(|a| a.iter().map(window).collect()).unwrap_or_default();
                w.sort_by_key(|x| x["focused_order"].as_i64().unwrap_or(i64::MAX));
                Ok(json!({"ok": true, "windows": w}))
            }
            "active" => {
                // What the human is looking at, anywhere on screen: the window they're in and where the pointer is.
                let w = self.hypr.json("activewindow").map_err(|e| e.to_string())?;
                let p = self.hypr.json("cursorpos").unwrap_or(json!({}));
                let inside = match (p["x"].as_f64(), p["y"].as_f64(), w["at"][0].as_f64(), w["at"][1].as_f64()) {
                    (Some(x), Some(y), Some(ax), Some(ay)) => json!({"x": x - ax, "y": y - ay}),
                    _ => Value::Null,
                };
                Ok(json!({"ok": true, "window": if w.get("address").is_some() { window(&w) } else { Value::Null },
                          "pointer": {"x": p["x"], "y": p["y"]}, "pointer_in_window": inside}))
            }
            "monitors" => Ok(json!({"ok": true, "monitors": self.hypr.json("monitors").map_err(|e| e.to_string())?})),
            "focus" => {
                let a = self.target(req)?;
                self.hypr.dispatch(&format!("hl.dsp.focus({{ window = \"address:{a}\" }})"))?;
                Ok(json!({"ok": true, "window": a}))
            }
            "workspace" => {
                let a = self.target(req)?;
                self.not_the_humans(&a)?;
                let to = req["to"].as_i64().filter(|n| (1..=99).contains(n)).ok_or("to: a workspace number 1-99")?;
                self.hypr.dispatch(&format!("hl.dsp.window.move({{ window = \"address:{a}\", workspace = \"{to}\", follow = false }})"))?;
                Ok(json!({"ok": true, "window": a, "workspace": to}))
            }
            "fullscreen" | "float" | "close" => {
                let a = self.target(req)?;
                self.not_the_humans(&a)?;
                let d = match req["op"].as_str().unwrap_or("") {
                    "fullscreen" => format!("hl.dsp.window.fullscreen({{ window = \"address:{a}\", action = \"toggle\" }})"),
                    "float" => format!("hl.dsp.window.float({{ window = \"address:{a}\", action = \"toggle\" }})"),
                    _ => format!("hl.dsp.window.close({{ window = \"address:{a}\" }})"),
                };
                self.hypr.dispatch(&d)?;
                Ok(json!({"ok": true, "window": a}))
            }
            "shot" => {
                let mut of = (Value::Null, Value::Null); // the app and title of the window it's of, if it's of one
                // A picture of the screen, of one window, or of an area of either, for the AI to look at (grim).
                let geom = match addr(&req["window"]).or_else(|| (req["window"].is_null() && (req["app"].is_string() || req["class"].is_string())).then(|| self.target(req).ok()).flatten()) {
                    Some(a) => {
                        let list = self.hypr.json("clients").map_err(|e| e.to_string())?;
                        let c = list.as_array().and_then(|l| l.iter().find(|c| c["address"] == a.as_str()).cloned()).ok_or("no such window")?;
                        of = (c["class"].clone(), c["title"].clone());
                        Some((c["at"][0].as_i64().unwrap_or(0), c["at"][1].as_i64().unwrap_or(0), c["size"][0].as_i64().unwrap_or(0), c["size"][1].as_i64().unwrap_or(0)))
                    }
                    None => None,
                };
                let n = |k: &str| req[k].as_f64();
                let region = match (n("x"), n("y"), n("w"), n("h")) {
                    (Some(x), Some(y), Some(w), Some(h)) => Some((x, y, w, h)),
                    (None, None, None, None) => None,
                    _ => return Err("x, y, w, h: give all four for an area (screen pixels, or inside the window given), or none".into()),
                };
                let geom = shot_area(geom, region)?;
                let scale = n("scale").unwrap_or(1.0).clamp(0.25, 2.0);
                let mut cmd = std::process::Command::new("grim");
                cmd.args(["-t", "jpeg", "-q", "75"]);
                if (scale - 1.0).abs() > f64::EPSILON {
                    cmd.args(["-s", &format!("{scale}")]);
                }
                if let Some((x, y, w, h)) = geom {
                    cmd.args(["-g", &format!("{x},{y} {w}x{h}")]);
                }
                let o = cmd.arg("-").output().map_err(|e| format!("can't take a screenshot (grim): {e}"))?;
                if !o.status.success() {
                    return Err(format!("screenshot failed: {}", String::from_utf8_lossy(&o.stderr).trim()));
                }
                let (ox, oy) = geom.map(|g| (g.0, g.1)).unwrap_or((0, 0));
                Ok(json!({"ok": true, "media_type": "image/jpeg", "data": b64(&o.stdout), "origin": [ox, oy], "scale": scale, "app": of.0, "title": of.1,
                          "note": "positions in this picture, divided by scale, plus origin are screen positions, for point"}))
            }
            "point" => {
                // Show the human what the AI means, over any app: an outline and a note, drawn by the screen's
                // always-on layer (Quickshell), never blocking clicks. Screen coordinates, or relative to a window.
                let n = |k: &str| req[k].as_f64();
                let (Some(mut x), Some(mut y), Some(w), Some(h)) = (n("x"), n("y"), n("w"), n("h")) else {
                    return Err("x, y, w, h: the area to show (screen pixels, or inside the window given)".into());
                };
                if addr(&req["window"]).is_some() || req["app"].is_string() {
                    let a = self.target(req)?;
                    let list = self.hypr.json("clients").map_err(|e| e.to_string())?;
                    let c = list.as_array().and_then(|l| l.iter().find(|c| c["address"] == a.as_str()).cloned()).ok_or("no such window")?;
                    x += c["at"][0].as_f64().unwrap_or(0.0);
                    y += c["at"][1].as_f64().unwrap_or(0.0);
                }
                let mark = json!({"x": x, "y": y, "w": w, "h": h, "note": req["note"].as_str().unwrap_or(""),
                                  "magnify": req["magnify"].as_bool().unwrap_or(false),
                                  "seconds": n("seconds").unwrap_or(8.0).clamp(1.0, 60.0)});
                self.tell_core("screen.point", mark.clone());
                Ok(json!({"ok": true, "shown": mark}))
            }
            "effects" => {
                let on = req["on"].as_bool().ok_or("on: true or false")?;
                self.hypr.lua("eval", &format!("hl.config({{ animations = {{ enabled = {on} }}, decoration = {{ blur = {{ enabled = {on} }}, shadow = {{ enabled = {on} }} }} }})"))?;
                Ok(json!({"ok": true, "effects": on}))
            }
            op if INPUT_OPS.contains(&op) => self.input(op, req),
            "input" => Ok(json!({"ok": true, "input": self.guard.lk().state(hands::now())})),
            "stop" => {
                // Anyone may stop the hands (the AI too, if it sees it's going wrong).
                let why = req["why"].as_str().filter(|_| req["_human"] == true).unwrap_or("stopped on request").to_string();
                self.stop_hands(&why);
                Ok(json!({"ok": true, "input": self.guard.lk().state(hands::now())}))
            }
            "resume" => {
                // Only the human turns the hands back on: their own account, or their Super+Esc.
                if req["_human"] != true {
                    return Err("only the human can turn your mouse and keyboard back on (Super+Esc on their side)".into());
                }
                self.heard("resume");
                Ok(json!({"ok": true, "input": self.guard.lk().state(hands::now())}))
            }
            other => Err(format!("unknown compositor op {other:?}")),
        })();
        r.unwrap_or_else(err)
    }

    /// What the human did (from Hyprland's binds: "esc", "touch", "resume").
    pub fn heard(&self, what: &str) {
        let t = hands::now();
        let got = self.guard.lk().human(what, t);
        match got {
            Heard::Stopped => self.after_stop("you pressed Esc twice"),
            Heard::Resumed => {
                if let Some(f) = &self.stop_file {
                    if let Err(e) = std::fs::remove_file(f) {
                        if e.kind() != std::io::ErrorKind::NotFound {
                            // Left on disk, the stop comes back after a restart: the safe side, but say so.
                            eprintln!("linuxai compositor: couldn't clear the kept stop {}: {e}", f.display());
                        }
                    }
                }
                self.tell_core("screen.input.resumed", json!({"by": "human"}))
            }
            Heard::Held | Heard::Nothing => {}
        }
    }

    fn stop_hands(&self, why: &str) {
        if self.guard.lk().stop(why, hands::now()) {
            self.after_stop(why);
        }
    }

    fn after_stop(&self, why: &str) {
        self.write_stop(why);
        // Whatever is held goes. (An action under way sees the stop at its next step and ends; it holds `hands`.)
        if let Ok(mut h) = self.hands.try_lock() {
            if let Some(d) = h.as_mut() {
                d.release_all();
            }
        }
        self.tell_core("screen.input.stopped", json!({"why": why}));
    }

    /// The monitors' areas (x, y, w, h in screen coordinates), and the workspaces showing on them.
    fn screens(&self) -> Result<(Vec<Area>, Vec<i64>), String> {
        let mons = self.hypr.json("monitors").map_err(|e| e.to_string())?;
        let mut areas = Vec::new();
        let mut shown = Vec::new();
        for m in mons.as_array().into_iter().flatten() {
            let scale = m["scale"].as_f64().filter(|s| *s > 0.0).unwrap_or(1.0);
            let (w, h) = (m["width"].as_f64().unwrap_or(0.0), m["height"].as_f64().unwrap_or(0.0));
            let (w, h) = if m["transform"].as_i64().unwrap_or(0) % 2 == 1 { (h, w) } else { (w, h) };
            areas.push((m["x"].as_f64().unwrap_or(0.0), m["y"].as_f64().unwrap_or(0.0), w / scale, h / scale));
            shown.extend(m["activeWorkspace"]["id"].as_i64());
            shown.extend(m["specialWorkspace"]["id"].as_i64().filter(|id| *id != 0));
        }
        Ok((areas, shown))
    }

    /// The window under a point on screen (floating ones are on top), if any.
    fn window_at(&self, x: f64, y: f64) -> Result<Option<Value>, String> {
        let (_, shown) = self.screens()?;
        let list = self.hypr.json("clients").map_err(|e| e.to_string())?;
        let mut under: Vec<Value> = list.as_array().into_iter().flatten().filter(|c| {
            let ws = c["workspace"]["id"].as_i64().unwrap_or(i64::MIN);
            let (ax, ay) = (c["at"][0].as_f64().unwrap_or(0.0), c["at"][1].as_f64().unwrap_or(0.0));
            let (w, h) = (c["size"][0].as_f64().unwrap_or(0.0), c["size"][1].as_f64().unwrap_or(0.0));
            c["mapped"] != false && c["hidden"] != true && shown.contains(&ws) && x >= ax && y >= ay && x < ax + w && y < ay + h
        }).cloned().collect();
        under.sort_by_key(|c| (c["fullscreen"].as_i64().unwrap_or(0) == 0, c["floating"] != true, c["focusHistoryID"].as_i64().unwrap_or(i64::MAX)));
        Ok(under.into_iter().next())
    }

    /// The AI's questions to the human, drawn over every app (the Quickshell layer `linuxai-questions`): no clicks there
    /// while a question waits. If the core can't say, nothing there is clicked either.
    fn on_question_cards(&self, x: f64, y: f64) -> Result<bool, String> {
        let layers = self.hypr.json("layers").map_err(|e| e.to_string())?;
        let mut hit = false;
        for mon in layers.as_object().into_iter().flat_map(|m| m.values()) {
            for level in mon["levels"].as_object().into_iter().flat_map(|l| l.values()) {
                for l in level.as_array().into_iter().flatten() {
                    let n = |k: &str| l[k].as_f64().unwrap_or(0.0);
                    if l["namespace"] == "linuxai-questions" && x >= n("x") && y >= n("y") && x < n("x") + n("w") && y < n("y") + n("h") {
                        hit = true;
                    }
                }
            }
        }
        if !hit {
            return Ok(false);
        }
        let waiting = self.core.as_ref().and_then(|c| c.request("waiting", json!({})).ok());
        Ok(match waiting {
            Some(w) => w["plans"].as_array().map(|p| p.iter().any(|p| !p["wait"]["question"].is_null())).unwrap_or(true),
            None => true,
        })
    }

    /// Has the human given a standing OK for the AI's hands in this app?
    fn trusted(&self, app: &str, outside: bool) -> bool {
        let Some(c) = &self.core else { return false };
        let Ok(r) = c.request("mandates", json!({})) else { return false };
        crate::browser::covers(&r["mandates"], "drive", app, outside)
    }

    /// Refused at a point that's the human's: the question cards, the Workspace or the session window.
    fn untouchable_at(&self, x: f64, y: f64) -> Result<(), String> {
        if self.on_question_cards(x, y)? {
            return Err("that's where the human answers your questions: your hands never touch it".into());
        }
        if let Some(own) = self.window_at(x, y)?.as_ref().and_then(humans_own) {
            return Err(format!("that's {own}, where the human answers you: your hands never touch it"));
        }
        Ok(())
    }

    /// Moving, closing or resizing the human's own windows is theirs to do (outside review, Dec 19).
    fn not_the_humans(&self, a: &str) -> Result<(), String> {
        let list = self.hypr.json("clients").map_err(|e| e.to_string())?;
        if let Some(own) = list.as_array().and_then(|l| l.iter().find(|c| c["address"] == a)).and_then(humans_own) {
            return Err(format!("that's {own}, where the human answers you: only they move or close it"));
        }
        Ok(())
    }

    /// May the hands act in this window (or on no window: "screen")? The human's own controls never; otherwise the
    /// app the core says the human approved, or one the human trusts the AI with.
    fn may_use(&self, req: &Value, w: Option<&Value>, op: &str) -> Result<String, String> {
        if let Some(own) = w.and_then(humans_own) {
            return Err(format!("that's {own}, where the human answers you: your hands never touch it"));
        }
        let app = w.map(app_of).filter(|a| !a.is_empty()).unwrap_or_else(|| "screen".into());
        if let Some(ok) = req["approved_app"].as_str() {
            if !ok.eq_ignore_ascii_case(&app) {
                return Err(format!("approved for {ok}, but this is {app}"));
            }
        } else if req["_gate"] == true && !self.trusted(&app, req["taint"] == "outside") {
            return Err(format!("using the mouse and keyboard in {app} acts as the human would there: the first time it needs \
                                their OK. Submit a plan with the `drive` verb (app: \"{app}\", op: \"{op}\", and the same arguments); \
                                if they say always, you can act in {app} directly"));
        }
        Ok(app)
    }

    /// A point to act at: screen coordinates, or inside the window the request names. It must be on a screen.
    fn point_of(&self, req: &Value, kx: &str, ky: &str) -> Result<(f64, f64), String> {
        let (Some(mut x), Some(mut y)) = (req[kx].as_f64(), req[ky].as_f64()) else {
            return Err(format!("{kx}, {ky}: where (screen pixels, or inside the window given)"));
        };
        if addr(&req["window"]).is_some() || req["app"].is_string() {
            let a = self.target(req)?;
            let list = self.hypr.json("clients").map_err(|e| e.to_string())?;
            let c = list.as_array().and_then(|l| l.iter().find(|c| c["address"] == a.as_str()).cloned()).ok_or("no such window")?;
            x += c["at"][0].as_f64().unwrap_or(0.0);
            y += c["at"][1].as_f64().unwrap_or(0.0);
        }
        let (areas, _) = self.screens()?;
        if !areas.iter().any(|(ax, ay, w, h)| x >= *ax && y >= *ay && x < ax + w && y < ay + h) {
            return Err(format!("({x}, {y}) isn't on any screen"));
        }
        Ok((x.round(), y.round()))
    }

    fn may_act(&self) -> Result<(), String> {
        self.guard.lk().may_act(hands::now())
    }

    /// Move the pointer (Hyprland draws it there and tells the app under it).
    fn warp(&self, x: f64, y: f64) -> Result<(), String> {
        {
            let mut g = self.guard.lk();
            let t = hands::now();
            g.expected = Some((x, y));
            g.moved_at = t;
            g.last_input = t;
        }
        self.hypr.dispatch(&format!("hl.dsp.cursor.move({{ x = {x}, y = {y} }})"))
    }

    /// One action of the AI's hands. Checked once before it starts (stopped? whose window? trusted?), and between
    /// every step for the human taking over; whatever is held is let go when it ends early.
    fn input(&self, op: &str, req: &Value) -> Result<Value, String> {
        self.may_act()?;
        let mut slot = self.hands.lk();
        // Checked again now that the hands are ours: a stop that came while this waited its turn holds (outside
        // review, Dec 19).
        self.may_act()?;
        if slot.is_none() {
            *slot = Some(Box::new(hands::Wayland::connect()?));
        }
        let dev = slot.as_mut().expect("made above");
        let r = self.act(op, req, dev.as_mut());
        if r.is_err() {
            dev.release_all();
        }
        if matches!(&r, Err(e) if e.starts_with("the screen dropped")) {
            *slot = None; // made again next time
        }
        r
    }

    fn act(&self, op: &str, req: &Value, dev: &mut dyn Device) -> Result<Value, String> {
        let step = || self.may_act();
        match op {
            "move" => {
                let (x, y) = self.point_of(req, "x", "y")?;
                self.untouchable_at(x, y)?;
                self.warp(x, y)?;
                Ok(json!({"ok": true, "at": [x, y]}))
            }
            "click" | "scroll" => {
                let (x, y) = self.point_of(req, "x", "y")?;
                let w = self.window_at(x, y)?;
                if self.on_question_cards(x, y)? {
                    return Err("that's where the human answers your questions: your hands never touch it".into());
                }
                let app = self.may_use(req, w.as_ref(), op)?;
                let was = w.as_ref().map(|c| c["address"].clone()).unwrap_or(Value::Null);
                // Right before each press: still the same window there, still not the human's (a first click can
                // close a window and show another beneath it: outside review, Dec 19).
                let same_place = || -> Result<(), String> {
                    step()?;
                    self.untouchable_at(x, y)?;
                    let now = self.window_at(x, y)?.map(|c| c["address"].clone()).unwrap_or(Value::Null);
                    if now != was {
                        return Err("what's under that point changed: look again before acting".into());
                    }
                    Ok(())
                };
                self.warp(x, y)?;
                hands::pause(30);
                same_place()?;
                if op == "scroll" {
                    let down = req["dy"].as_i64().unwrap_or(0).clamp(-50, 50) as i32;
                    let right = req["dx"].as_i64().unwrap_or(0).clamp(-50, 50) as i32;
                    if down == 0 && right == 0 {
                        return Err("dy (notches down, negative up) or dx (notches right, negative left)".into());
                    }
                    dev.scroll(down, right)?;
                    return Ok(json!({"ok": true, "at": [x, y], "app": app}));
                }
                let b = hands::button(req["button"].as_str().unwrap_or("left"))?;
                let count = req["count"].as_u64().unwrap_or(1).clamp(1, 3);
                for i in 0..count {
                    if i > 0 {
                        hands::pause(60);
                        same_place()?;
                    }
                    self.guard.lk().ours_click(b, hands::now());
                    dev.button(b, true)?;
                    hands::pause(30);
                    dev.button(b, false)?;
                }
                Ok(json!({"ok": true, "at": [x, y], "app": app, "clicks": count}))
            }
            "drag" => {
                let (x, y) = self.point_of(req, "x", "y")?;
                let (tx, ty) = self.point_of(req, "to_x", "to_y")?;
                // The whole way, not just the ends: nothing held down passes over the human's own places.
                for i in 0..=12 {
                    let f = i as f64 / 12.0;
                    self.untouchable_at((x + (tx - x) * f).round(), (y + (ty - y) * f).round())?;
                }
                let from = self.window_at(x, y)?;
                let to = self.window_at(tx, ty)?;
                if let Some(own) = to.as_ref().and_then(humans_own) {
                    return Err(format!("that's {own}, where the human answers you: your hands never touch it"));
                }
                let app = self.may_use(req, from.as_ref(), op)?;
                let app_to = self.may_use(req, to.as_ref(), op)?;
                self.warp(x, y)?;
                hands::pause(30);
                step()?;
                self.untouchable_at(x, y)?;
                self.guard.lk().ours_click(0x110, hands::now());
                dev.button(0x110, true)?;
                for i in 1..=12 {
                    hands::pause(16);
                    step()?;
                    let f = i as f64 / 12.0;
                    self.warp((x + (tx - x) * f).round(), (y + (ty - y) * f).round())?;
                }
                hands::pause(30);
                // Hyprland's bind fires on the press only, so the release has no echo to wait for.
                self.guard.lk().touched(hands::now());
                dev.button(0x110, false)?;
                Ok(json!({"ok": true, "from": [x, y], "to": [tx, ty], "app": app, "to_app": app_to}))
            }
            "key" | "type" => {
                let strokes = if op == "key" {
                    vec![hands::combo(req["key"].as_str().ok_or("key: like \"ctrl+s\", \"enter\" or \"alt+f4\"")?)?]
                } else {
                    let text = req["text"].as_str().ok_or("text: what to type")?;
                    if text.chars().count() > 4000 {
                        return Err("at most 4000 characters at a time".into());
                    }
                    hands::text_strokes(text)?
                };
                // Keys go to the focused window: it's checked before every key, in case focus moves (the human clicks
                // elsewhere, a key opens another window, or the pointer passes over another window).
                let focused = || -> Result<Value, String> {
                    let w = self.hypr.json("activewindow").map_err(|e| e.to_string())?;
                    Ok(w)
                };
                let w0 = focused()?;
                let w0 = (w0.get("address").is_some()).then_some(w0);
                let app = self.may_use(req, w0.as_ref(), op)?;
                let at = w0.as_ref().map(|w| w["address"].clone()).unwrap_or(Value::Null);
                let mut keys = Vec::new();
                for (syms, idx) in hands::layout(&strokes) {
                    // Each run of keys loads its own keymap just before its first key.
                    keys.extend(idx.into_iter().enumerate().map(|(j, i)| ((j == 0).then(|| syms.clone()), i)));
                }
                for (n, (s, (load, i))) in strokes.iter().zip(keys).enumerate() {
                    step()?;
                    if let Some(syms) = load {
                        dev.load_keys(&syms)?;
                    }
                    // Before every key, not every few: one key (a newline, say) can move the focus, and the next would
                    // land in another window (outside review, Dec 19).
                    let now_at = focused()?.get("address").cloned().unwrap_or(Value::Null);
                    if now_at != at {
                        return Err(format!("the focus moved away from {app} after {n} keys: stopped there"));
                    }
                    self.guard.lk().touched(hands::now());
                    dev.key(i, s.mods, true)?;
                    hands::pause(4);
                    dev.key(i, s.mods, false)?;
                    hands::pause(4);
                }
                Ok(json!({"ok": true, "app": app, "keys": strokes.len()}))
            }
            other => Err(format!("unknown input op {other:?}")),
        }
    }

    fn tell_core(&self, kind: &str, data: Value) {
        if let Some(c) = &self.core {
            let _ = c.request("event", json!({"kind": kind, "data": data}));
        }
    }

    /// Hyprland's events, turned into the core's: focus changes and windows opening and closing.
    pub fn translate(line: &str) -> Option<(&'static str, Value)> {
        let (ev, data) = line.split_once(">>")?;
        let f: Vec<&str> = data.splitn(4, ',').collect();
        match ev {
            "activewindow" if f.len() >= 2 && !f[0].is_empty() => Some(("screen.focus", json!({"app": f[0], "title": data.split_once(',').map(|x| x.1).unwrap_or("")}))),
            "openwindow" if f.len() == 4 => Some(("screen.window.opened", json!({"window": format!("0x{}", f[0]), "workspace": f[1], "app": f[2], "title": f[3]}))),
            "closewindow" => Some(("screen.window.closed", json!({"window": format!("0x{data}")}))),
            _ => None,
        }
    }

    /// Keep the screen the way LinuxAI means it: the Workspace is the main window (in the layout, never floating
    /// over it, and in the main spot), and the AI's page windows stay out of sight, because their pages show inside
    /// the Workspace (they keep drawing on the hidden workspace, so the live picture keeps coming).
    pub fn tidy(&self) {
        let Ok(list) = self.hypr.json("clients") else { return };
        let mut list = list.as_array().cloned().unwrap_or_default();
        let mut moved = false;
        let is_ws = |c: &Value| c["title"] == "LinuxAI Workspace";
        let is_browser = |c: &Value| c["class"].as_str().map(|k| { let k = k.to_lowercase(); k.contains("chromium") || k.contains("chrome") }).unwrap_or(false);
        let hidden = |c: &Value| c["workspace"]["name"].as_str().map(|n| n.starts_with("special:")).unwrap_or(false);
        for c in &list {
            let Some(a) = addr(&c["address"]) else { continue };
            if is_ws(c) && c["floating"] == true {
                let _ = self.hypr.dispatch(&format!("hl.dsp.window.float({{ window = \"address:{a}\", action = \"toggle\" }})"));
            } else if !is_ws(c) && is_browser(c) && !hidden(c) {
                let _ = self.hypr.dispatch(&format!("hl.dsp.window.move({{ window = \"address:{a}\", workspace = \"special:pages\", follow = false }})"));
                moved = true;
            }
        }
        // Moving a page away can hand its main spot to another window: look again, and since that change was ours,
        // not the human's, the Workspace goes back in the main spot.
        if moved {
            if let Ok(again) = self.hypr.json("clients") {
                list = again.as_array().cloned().unwrap_or_default();
            }
            *self.promoted.lk() = None;
        }
        // The main spot (master layout: the leftmost tiled window). Swap the Workspace in once, so it never fights you.
        if let Some(w) = list.iter().find(|c| is_ws(c)) {
            let (Some(a), Some(x)) = (addr(&w["address"]), w["at"][0].as_i64()) else { return };
            let behind = list.iter().any(|c| !is_ws(c) && c["floating"] != true && !is_browser(c) && !hidden(c)
                && c["workspace"]["id"] == w["workspace"]["id"] && c["at"][0].as_i64().map(|cx| cx < x).unwrap_or(false));
            let mut done = self.promoted.lk();
            if behind && done.as_deref() != Some(a.as_str()) {
                let _ = self.hypr.dispatch(&format!("hl.dsp.focus({{ window = \"address:{a}\" }})"));
                let _ = self.hypr.dispatch("hl.dsp.layout(\"swapwithmaster\")");
                *done = Some(a);
            }
        }
    }

    pub fn watch_events(self: &Arc<Self>) {
        // The Workspace may open before or after this organ starts: check now and for the first minutes.
        let me = self.clone();
        std::thread::spawn(move || for _ in 0..60 {
            me.tidy();
            std::thread::sleep(Duration::from_secs(3));
        });
        let me = self.clone();
        std::thread::spawn(move || loop {
            if let Ok(s) = UnixStream::connect(me.hypr.dir.join(".socket2.sock")) {
                let mut last_focus = String::new();
                for line in BufReader::new(s).lines().map_while(Result::ok) {
                    // Hyprland's binds for the human's Esc, clicks and Super+Esc (hyprland.lua).
                    if let Some(what) = line.strip_prefix("custom>>linuxai-") {
                        me.heard(what.trim());
                        continue;
                    }
                    if line.starts_with("openwindow>>") || line.starts_with("windowtitle") || line.starts_with("closewindow>>") {
                        me.tidy();
                    }
                    if let Some((kind, data)) = Self::translate(&line) {
                        if kind == "screen.focus" {
                            let key = data.to_string();
                            if key == last_focus {
                                continue;
                            }
                            last_focus = key;
                        }
                        me.tell_core(kind, data);
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        });
    }

    /// While the AI drives, the human moving the mouse takes it back (they share one pointer).
    pub fn watch_pointer(self: &Arc<Self>) {
        let me = self.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(100));
            if me.guard.lk().expected.is_none() {
                continue;
            }
            let Ok(p) = me.hypr.json("cursorpos") else { continue };
            if let (Some(x), Some(y)) = (p["x"].as_f64(), p["y"].as_f64()) {
                me.guard.lk().pointer_seen(x, y, hands::now());
            }
        });
    }

    /// On battery, no animations or blur; plugged in, back on.
    pub fn follow_power(self: &Arc<Self>) {
        let Some(core) = &self.core else { return };
        let core = Client::new(core.path.clone());
        let me = self.clone();
        std::thread::spawn(move || loop {
            if let Ok(events) = core.follow(None) {
                for ev in events {
                    match ev["kind"].as_str() {
                        Some("power.unplugged") => { me.handle(&json!({"op": "effects", "on": false})); }
                        Some("power.plugged") => { me.handle(&json!({"op": "effects", "on": true})); }
                        _ => {}
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(5));
        });
    }
}

/// Standard base64 (for screenshots handed to the AI).
pub fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

pub fn default_socket() -> PathBuf {
    crate::peer::organ_socket("LINUXAI_COMPOSITOR_SOCKET", "linuxai-compositor.sock")
}

fn serve(organ: Arc<Organ>, stream: UnixStream) {
    let Ok(mut w) = stream.try_clone() else { return };
    let from_ai = crate::peer::is_ai(&stream); // the AI's account never acts as the human here either (review C1)
    let uid = crate::peer::peer_uid(&stream);
    // Only the core carries out what the human approved; everyone else's use of the hands is checked against their
    // trust. The human is the account this organ runs as (the session's), and never the AI's.
    let from_core = crate::peer::is_core(uid);
    // SAFETY: geteuid has no preconditions.
    let from_human = !from_ai && uid == Some(unsafe { libc::geteuid() });
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        let resp = serde_json::from_str::<Value>(&line)
            .map(|mut r| {
                if from_ai {
                    crate::peer::as_ai(&mut r);
                }
                if let Some(m) = r.as_object_mut() {
                    m.remove("_gate");
                    m.remove("_human");
                    if !from_core || from_ai {
                        m.remove("approved_app");
                        m.insert("_gate".into(), json!(true));
                    }
                    if from_human {
                        m.insert("_human".into(), json!(true));
                    }
                }
                organ.handle(&r)
            })
            .unwrap_or_else(|e| err(format!("bad json: {e}")));
        if writeln!(w, "{resp}").is_err() {
            return;
        }
    }
}

/// `linuxai-core compositor [--socket PATH] [--core SOCKET]`, started by the Hyprland session.
pub fn run(socket: PathBuf, core: Option<Client>) -> std::io::Result<()> {
    let hypr = Hypr::from_env().ok_or_else(|| std::io::Error::other("not inside a Hyprland session (HYPRLAND_INSTANCE_SIGNATURE unset)"))?;
    let run = std::env::var("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    let organ = Arc::new(Organ::new(hypr, core).keeping_stop_in(run.join("linuxai-hands-stopped")));
    organ.watch_events();
    organ.watch_pointer();
    organ.follow_power();
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    crate::peer::share(&socket);
    eprintln!("linuxai compositor: on {}", socket.display());
    for s in listener.incoming().flatten() {
        let o = organ.clone();
        std::thread::spawn(move || serve(o, s));
    }
    Ok(())
}

/// The area of the screen a shot covers: a window, an area inside it, an area of the screen, or (None) everything.
/// An area inside a window is cut to the window, so a shot of one app never shows its neighbours.
fn shot_area(win: Option<(i64, i64, i64, i64)>, region: Option<(f64, f64, f64, f64)>) -> Result<Option<(i64, i64, i64, i64)>, String> {
    let Some((rx, ry, rw, rh)) = region else { return Ok(win) };
    if !(rw >= 1.0 && rh >= 1.0) || !rx.is_finite() || !ry.is_finite() {
        return Err("the area needs a width and height of at least 1".into());
    }
    let (rx, ry, rw, rh) = (rx.round() as i64, ry.round() as i64, rw.round() as i64, rh.round() as i64);
    match win {
        None => Ok(Some((rx.max(0), ry.max(0), (rw - (0 - rx).max(0)).max(1), (rh - (0 - ry).max(0)).max(1)))),
        Some((wx, wy, ww, wh)) => {
            let (x0, y0) = (rx.clamp(0, ww), ry.clamp(0, wh));
            let (x1, y1) = ((rx + rw).clamp(0, ww), (ry + rh).clamp(0, wh));
            if x1 <= x0 || y1 <= y0 {
                return Err(format!("that area is outside the window ({ww}x{wh})"));
            }
            Ok(Some((wx + x0, wy + y0, x1 - x0, y1 - y0)))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn shot_areas() {
        use super::shot_area;
        assert_eq!(shot_area(None, None), Ok(None));
        assert_eq!(shot_area(Some((100, 50, 800, 600)), None), Ok(Some((100, 50, 800, 600))));
        // An area inside a window is moved onto the screen and cut to the window.
        assert_eq!(shot_area(Some((100, 50, 800, 600)), Some((10.0, 20.0, 300.0, 40.0))), Ok(Some((110, 70, 300, 40))));
        assert_eq!(shot_area(Some((100, 50, 800, 600)), Some((700.0, 580.0, 300.0, 100.0))), Ok(Some((800, 630, 100, 20))));
        assert!(shot_area(Some((100, 50, 800, 600)), Some((900.0, 0.0, 50.0, 50.0))).is_err());
        assert!(shot_area(None, Some((0.0, 0.0, 0.0, 10.0))).is_err());
        assert_eq!(shot_area(None, Some((-10.0, 5.0, 100.0, 50.0))), Ok(Some((0, 5, 90, 50))));
    }

    use super::*;
    use std::sync::Mutex;

    /// A stand-in Hyprland: answers the control socket like Hyprland does and records what it was asked.
    fn fake_hyprland(dir: &std::path::Path) -> Arc<Mutex<Vec<String>>> {
        std::fs::create_dir_all(dir).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let l = UnixListener::bind(dir.join(".socket.sock")).unwrap();
        let rec = asked.clone();
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                rec.lk().push(req.clone());
                let out = match req.as_str() {
                    "j/clients" => json!([
                        {"address": "0x5a1", "class": "chromium", "title": "Compare SUVs", "workspace": {"id": 1}, "at": [0, 0], "size": [1280, 900], "floating": false, "fullscreen": 0, "pid": 10, "focusHistoryID": 1},
                        {"address": "0x5b2", "class": "foot", "title": "LinuxAI", "workspace": {"id": 1}, "at": [1280, 0], "size": [640, 900], "floating": false, "fullscreen": 0, "pid": 11, "focusHistoryID": 0},
                        {"address": "0x5c3", "class": "Chromium", "title": "LinuxAI Workspace", "workspace": {"id": 1}, "at": [0, -100], "size": [1280, 900], "floating": true, "fullscreen": 0, "pid": 12, "focusHistoryID": 2}]).to_string(),
                    "j/activewindow" => json!({"address": "0x5a1", "class": "chromium", "title": "Compare SUVs", "workspace": {"id": 1}, "at": [0, 40], "size": [1280, 860]}).to_string(),
                    "j/cursorpos" => json!({"x": 300, "y": 240}).to_string(),
                    r if r.starts_with("dispatch hl.dsp.") || r.starts_with("eval hl.") => "ok".into(),
                    _ => "unknown request".into(),
                };
                let _ = s.write_all(out.as_bytes());
            }
        });
        asked
    }

    #[test]
    fn sees_and_steers_the_screen() {
        let dir = std::env::temp_dir().join(format!("lx-hypr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let asked = fake_hyprland(&dir);
        let o = Organ::new(Hypr { dir: dir.clone() }, None);

        let w = o.handle(&json!({"op": "windows"}));
        assert_eq!(w["windows"][0]["app"], "foot", "most recently used first: {w}");
        let a = o.handle(&json!({"op": "active"}));
        assert_eq!(a["window"]["app"], "chromium");
        assert_eq!(a["pointer_in_window"], json!({"x": 300.0, "y": 200.0}), "pointer relative to the window: {a}");

        assert_eq!(o.handle(&json!({"op": "focus", "app": "Chromium"}))["window"], "0x5a1");
        assert_eq!(o.handle(&json!({"op": "workspace", "window": "0x5a1", "to": 3}))["ok"], true);
        assert!(o.handle(&json!({"op": "workspace", "window": "0x5b2", "to": 3}))["error"].as_str().unwrap().contains("only they"),
                "the session window stays where the human put it");
        assert_eq!(o.handle(&json!({"op": "effects", "on": false}))["ok"], true);
        let got = asked.lk().clone();
        assert!(got.contains(&r#"dispatch hl.dsp.focus({ window = "address:0x5a1" })"#.to_string()), "{got:?}");
        assert!(got.contains(&r#"dispatch hl.dsp.window.move({ window = "address:0x5a1", workspace = "3", follow = false })"#.to_string()));
        assert!(got.iter().any(|g| g.starts_with("eval hl.config({ animations = { enabled = false }")), "{got:?}");

        // The Workspace never floats: tidy puts it back in the layout (the stand-in lists it as floating).
        o.tidy();
        assert!(asked.lk().iter().any(|g| g == r#"dispatch hl.dsp.window.float({ window = "address:0x5c3", action = "toggle" })"#));
        // ... and the AI's page windows (chromium) go out of sight; the session window stays.
        let got = asked.lk().clone();
        assert!(got.iter().any(|g| g == r#"dispatch hl.dsp.window.move({ window = "address:0x5a1", workspace = "special:pages", follow = false })"#), "{got:?}");
        assert!(!got.iter().any(|g| g.contains("0x5b2") && g.contains("special:pages")));
        // Nothing but a real window address reaches a dispatch.
        assert_eq!(o.handle(&json!({"op": "close", "window": "0x1; exec rm -rf ~"}))["ok"], false);
        assert_eq!(o.handle(&json!({"op": "workspace", "window": "0x5b2", "to": 500}))["ok"], false);
        assert_eq!(o.handle(&json!({"op": "focus", "app": "gimp"}))["error"], "no gimp window open");
        // Pointing inside a window becomes screen coordinates (the chromium window is at 0,0; foot at 1280,0).
        let p = o.handle(&json!({"op": "point", "app": "foot", "x": 10, "y": 20, "w": 100, "h": 30, "note": "this line", "magnify": true}));
        assert_eq!(p["shown"]["x"], 1290.0, "{p}");
        assert_eq!(p["shown"]["magnify"], true);
        assert_eq!(p["shown"]["note"], "this line");
        assert_eq!(o.handle(&json!({"op": "point", "x": 1}))["ok"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Moving the AI's page away can hand the main spot to the session window; the Workspace goes back there,
    /// even after it was promoted once (that change was the OS's, not the human's).
    #[test]
    fn the_workspace_keeps_the_main_spot_when_a_page_leaves_it() {
        let dir = std::env::temp_dir().join(format!("lx-hypr-tidy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let win = |a: &str, class: &str, title: &str, x: i64| json!({"address": a, "class": class, "title": title,
            "workspace": {"id": 1, "name": "1"}, "at": [x, 40], "size": [600, 700], "floating": false});
        // Before: the page is in the main spot; after it's moved away, Hyprland gives the spot to the session.
        let lists = vec![
            json!([win("0xa1", "chromium", "Hello", 0), win("0xb2", "foot", "LinuxAI", 640), win("0xc3", "Chromium", "LinuxAI Workspace", 900)]),
            json!([win("0xb2", "foot", "LinuxAI", 0), win("0xc3", "Chromium", "LinuxAI Workspace", 900)]),
        ];
        let asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let l = UnixListener::bind(dir.join(".socket.sock")).unwrap();
        let (rec, served) = (asked.clone(), Arc::new(Mutex::new(0usize)));
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                rec.lk().push(req.clone());
                let out = if req == "j/clients" {
                    let mut i = served.lk();
                    let moved = rec.lk().iter().any(|r| r.contains("special:pages"));
                    *i += 1;
                    lists[if moved { 1 } else { 0 }].to_string()
                } else { "ok".into() };
                let _ = s.write_all(out.as_bytes());
            }
        });
        let o = Organ::new(Hypr { dir: dir.clone() }, None);
        *o.promoted.lk() = Some("0xc3".into());
        o.tidy();
        let got = asked.lk().clone();
        let page_moved = got.iter().position(|g| g.contains("0xa1") && g.contains("special:pages")).expect("page moved away");
        let swap = got.iter().position(|g| g.contains("swapwithmaster")).unwrap_or_else(|| panic!("Workspace not put back: {got:?}"));
        assert!(swap > page_moved);
        assert!(got.iter().any(|g| g == r#"dispatch hl.dsp.focus({ window = "address:0xc3" })"#));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stand-in screen for the AI's hands: Hyprland's answers, and a core that knows the human's standing OKs,
    /// whether a question waits, and records the events it's told.
    struct Stage {
        dir: PathBuf,
        asked: Arc<Mutex<Vec<String>>>,
        hands: Arc<Mutex<Vec<String>>>,
        told: Arc<Mutex<Vec<Value>>>,
        focus: Arc<Mutex<String>>,
        cursor: Arc<Mutex<(f64, f64)>>,
        /// After this many more questions about the focused window, the focus moves to this one (a window popping up
        /// mid-typing).
        focus_moves: Arc<Mutex<Option<(usize, String)>>>,
    }

    fn stage(name: &str, mandates: Value, question_waiting: bool) -> (Organ, Stage) {
        let dir = std::env::temp_dir().join(format!("lx-hands-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = Stage { dir: dir.clone(), asked: Default::default(), hands: Default::default(), told: Default::default(),
                         focus: Arc::new(Mutex::new("0xa1".into())), cursor: Arc::new(Mutex::new((0.0, 0.0))),
                         focus_moves: Default::default() };
        let clients = json!([
            {"address": "0xa1", "class": "gimp", "title": "photo.png", "workspace": {"id": 1}, "at": [0, 0], "size": [1000, 1080], "floating": false, "fullscreen": 0, "pid": 1, "focusHistoryID": 0},
            {"address": "0xb2", "class": "foot", "title": "LinuxAI", "workspace": {"id": 1}, "at": [1000, 0], "size": [920, 540], "floating": false, "fullscreen": 0, "pid": 1, "focusHistoryID": 1},
            {"address": "0xc3", "class": "Chromium", "title": "LinuxAI Workspace", "workspace": {"id": 1}, "at": [1000, 540], "size": [920, 540], "floating": false, "fullscreen": 0, "pid": 1, "focusHistoryID": 2},
            {"address": "0xd4", "class": "chromium", "title": "A page", "workspace": {"id": -98, "name": "special:pages"}, "at": [0, 0], "size": [1920, 1080], "floating": false, "fullscreen": 0, "pid": 1, "focusHistoryID": 3}]);
        let l = UnixListener::bind(dir.join(".socket.sock")).unwrap();
        let (rec, focus, cursor, moves) = (st.asked.clone(), st.focus.clone(), st.cursor.clone(), st.focus_moves.clone());
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                rec.lk().push(req.clone());
                let out = match req.as_str() {
                    "j/clients" => clients.to_string(),
                    "j/monitors" => json!([{"x": 0, "y": 0, "width": 3840, "height": 2160, "scale": 2.0, "transform": 0,
                                            "activeWorkspace": {"id": 1}, "specialWorkspace": {"id": 0}}]).to_string(),
                    "j/layers" => json!({"eDP-1": {"levels": {"2": [{"namespace": "linuxai-questions", "x": 1528, "y": 38, "w": 380, "h": 640}],
                                                              "3": [{"namespace": "quickshell", "x": 0, "y": 0, "w": 1920, "h": 1080}]}}}).to_string(),
                    "j/activewindow" => {
                        let mut m = moves.lk();
                        match m.as_mut() {
                            Some((0, to)) => { *focus.lk() = to.clone(); *m = None; }
                            Some((n, _)) => *n -= 1,
                            None => {}
                        }
                        drop(m);
                        let f = focus.lk().clone();
                        clients.as_array().unwrap().iter().find(|c| c["address"] == f.as_str()).cloned().unwrap_or(json!({})).to_string()
                    }
                    "j/cursorpos" => { let (x, y) = *cursor.lk(); json!({"x": x, "y": y}).to_string() }
                    r if r.starts_with("dispatch hl.dsp.cursor.move") => {
                        let nums: Vec<f64> = r.split(|c: char| !(c.is_ascii_digit() || c == '.')).filter_map(|t| t.parse().ok()).collect();
                        *cursor.lk() = (nums[0], nums[1]);
                        "ok".into()
                    }
                    r if r.starts_with("dispatch hl.dsp.") => "ok".into(),
                    _ => "unknown request".into(),
                };
                let _ = s.write_all(out.as_bytes());
            }
        });
        // The core: the human's standing OKs, the questions waiting, and the events it's told.
        let core_sock = dir.join("core.sock");
        let cl = UnixListener::bind(&core_sock).unwrap();
        let told = st.told.clone();
        std::thread::spawn(move || {
            for s in cl.incoming().flatten() {
                let mut line = String::new();
                let mut r = BufReader::new(s.try_clone().unwrap());
                if r.read_line(&mut line).is_err() { continue }
                let req: Value = serde_json::from_str(&line).unwrap_or(json!({}));
                let out = match req["op"].as_str() {
                    Some("mandates") => json!({"ok": true, "mandates": mandates}),
                    Some("waiting") => json!({"ok": true, "plans": if question_waiting { json!([{"wait": {"question": "OK to pay $40?"}}]) } else { json!([]) }}),
                    Some("event") => { told.lk().push(req.clone()); json!({"ok": true}) }
                    _ => json!({"ok": false}),
                };
                let mut w = s;
                let _ = writeln!(w, "{out}");
            }
        });
        let o = Organ::new(Hypr { dir: dir.clone() }, Some(Client::new(core_sock)));
        *o.hands.lk() = Some(Box::new(hands::Recorder::new(st.hands.clone())));
        (o, st)
    }

    /// What the hands pressed (letting go of everything after a refusal is no press).
    fn pressed(st: &Stage) -> Vec<String> {
        st.hands.lk().iter().filter(|h| *h != "release all").cloned().collect()
    }

    /// What the AI's own account sends looks like this once `serve` has had it.
    fn from_ai(mut r: Value) -> Value {
        crate::peer::as_ai(&mut r);
        r["_gate"] = json!(true);
        r
    }

    #[test]
    fn the_ais_hands_need_the_humans_ok_per_app() {
        let (o, st) = stage("trust", json!([]), false);
        // Not trusted with gimp yet: says how to ask.
        let r = o.handle(&from_ai(json!({"op": "click", "x": 200, "y": 300})));
        assert!(r["error"].as_str().unwrap().contains("`drive` verb (app: \"gimp\""), "{r}");
        assert!(pressed(&st).is_empty(), "nothing pressed");
        // The core carries out what the human approved, for that app only.
        let r = o.handle(&json!({"op": "click", "x": 200, "y": 300, "approved_app": "gimp", "count": 2}));
        assert_eq!(r["app"], "gimp", "{r}");
        assert_eq!(pressed(&st), vec!["button 0x110 down", "button 0x110 up", "button 0x110 down", "button 0x110 up"]);
        assert!(st.asked.lk().iter().any(|a| a == "dispatch hl.dsp.cursor.move({ x = 200, y = 300 })"), "{:?}", st.asked.lk());
        let r = o.handle(&json!({"op": "click", "x": 200, "y": 300, "approved_app": "libreoffice"}));
        assert_eq!(r["error"], "approved for libreoffice, but this is gimp");
        // Inside a window: coordinates relative to it. Off every screen (1920x1080 at scale 2): refused.
        assert_eq!(o.handle(&json!({"op": "move", "app": "gimp", "x": 10, "y": 20}))["at"], json!([10.0, 20.0]));
        assert!(o.handle(&json!({"op": "move", "x": 1920, "y": 5}))["error"].as_str().unwrap().contains("isn't on any screen"));
        let _ = std::fs::remove_dir_all(&st.dir);
    }

    #[test]
    fn a_standing_ok_lets_it_type_and_use_shortcuts() {
        let (o, st) = stage("standing", json!([{"verb": "drive", "target": "gimp"}]), false);
        let r = o.handle(&from_ai(json!({"op": "type", "text": "Hi €"})));
        assert_eq!(r["keys"], 4, "{r}");
        assert_eq!(pressed(&st), vec!["key H", "key i", "key  ", "key €"]);
        st.hands.lk().clear();
        assert_eq!(o.handle(&from_ai(json!({"op": "key", "key": "ctrl+s"})))["ok"], true);
        assert_eq!(pressed(&st), vec!["key 4+s"]);
        assert!(o.handle(&from_ai(json!({"op": "key", "key": "super+q"})))["error"].as_str().unwrap().contains("Super"));
        assert_eq!(o.handle(&from_ai(json!({"op": "scroll", "x": 500, "y": 500, "dy": 3})))["ok"], true);
        assert_eq!(st.hands.lk().last().unwrap(), "scroll 3 0");
        // Trust given while working on the human's own things doesn't cover acting on what strangers sent.
        let r = o.handle(&from_ai(json!({"op": "type", "text": "x", "taint": "outside"})));
        assert!(r["error"].as_str().unwrap().contains("drive"), "{r}");
        let _ = std::fs::remove_dir_all(&st.dir);
    }

    #[test]
    fn the_humans_own_controls_are_never_touched() {
        let (o, st) = stage("own", json!([{"verb": "*", "target": "*"}]), true);
        // The session window (where they answer), the Workspace, and the question cards while a question waits: not
        // even with a standing OK for everything, nor from the core.
        for req in [json!({"op": "click", "x": 1200, "y": 100}), json!({"op": "click", "x": 1200, "y": 800}),
                    json!({"op": "click", "x": 1600, "y": 100}), json!({"op": "drag", "x": 100, "y": 100, "to_x": 1200, "to_y": 800})] {
            for r in [from_ai(req.clone()), { let mut c = req.clone(); c["approved_app"] = json!("chromium"); c }] {
                let e = o.handle(&r);
                assert!(e["error"].as_str().unwrap_or("").contains("never touch"), "{r} → {e}");
            }
        }
        *st.focus.lk() = "0xb2".into();
        assert!(o.handle(&from_ai(json!({"op": "type", "text": "always"})))["error"].as_str().unwrap().contains("session window"));
        *st.focus.lk() = "0xc3".into();
        assert!(o.handle(&from_ai(json!({"op": "key", "key": "enter"})))["error"].as_str().unwrap().contains("Workspace"));
        assert!(pressed(&st).is_empty(), "{:?}", st.hands.lk());
        // The hidden page windows aren't under the pointer; gimp is (and the full-screen, click-through layer isn't a card).
        *st.focus.lk() = "0xa1".into();
        assert_eq!(o.handle(&from_ai(json!({"op": "click", "x": 500, "y": 500})))["app"], "gimp");
        let _ = std::fs::remove_dir_all(&st.dir);
    }

    #[test]
    fn typing_stops_the_moment_the_focus_moves() {
        // A window takes the focus after the first key (a newline opened a dialog, say): the next key never lands
        // there (outside review, Dec 19: focus was checked only every 16 keys).
        let (o, st) = stage("focusmove", json!([{"verb": "drive", "target": "gimp"}]), false);
        *st.focus_moves.lk() = Some((2, "0xd4".into()));
        let r = o.handle(&from_ai(json!({"op": "type", "text": "abc"})));
        assert!(r["error"].as_str().unwrap_or("").contains("focus moved away from gimp after 1 keys"), "{r}");
        assert_eq!(pressed(&st), vec!["key a"], "only the key typed before the focus moved");
        let _ = std::fs::remove_dir_all(&st.dir);
    }

    #[test]
    fn the_humans_windows_are_theirs_to_move_and_close() {
        let (o, st) = stage("winops", json!([{"verb": "*", "target": "*"}]), true);
        for op in ["close", "fullscreen", "float"] {
            for app in ["foot", "Chromium"] {
                let e = o.handle(&from_ai(json!({"op": op, "app": app})));
                assert!(e["error"].as_str().unwrap_or("").contains("only they move or close it"), "{op} {app} → {e}");
            }
        }
        let e = o.handle(&from_ai(json!({"op": "workspace", "window": "0xb2", "to": 4})));
        assert!(e["error"].as_str().unwrap_or("").contains("only they"), "{e}");
        assert!(!st.asked.lk().iter().any(|a| a.contains("window.close") || a.contains("window.move")), "{:?}", st.asked.lk());
        assert_eq!(o.handle(&from_ai(json!({"op": "close", "app": "gimp"})))["ok"], true, "the AI's own apps it may");
        // Not even the pointer goes onto the question cards or the session window.
        for (x, y) in [(1600, 100), (1200, 100)] {
            let e = o.handle(&from_ai(json!({"op": "move", "x": x, "y": y})));
            assert!(e["error"].as_str().unwrap_or("").contains("never touch"), "{e}");
        }
        let _ = std::fs::remove_dir_all(&st.dir);
    }

    #[test]
    fn esc_twice_stops_the_hands_until_the_human_resumes() {
        let (o, st) = stage("stop", json!([{"verb": "drive", "target": "gimp"}]), false);
        o.heard("esc");
        assert!(o.handle(&from_ai(json!({"op": "type", "text": "a"})))["error"].as_str().unwrap().contains("the human has the screen"));
        o.heard("esc");
        let r = o.handle(&from_ai(json!({"op": "type", "text": "a"})));
        assert!(r["error"].as_str().unwrap().contains("stopped your mouse and keyboard"), "{r}");
        assert!(o.handle(&json!({"op": "click", "x": 5, "y": 5, "approved_app": "gimp"}))["error"].as_str().unwrap().contains("stopped"),
                "an approved plan is stopped too");
        assert!(st.told.lk().iter().any(|e| e["kind"] == "screen.input.stopped"), "{:?}", st.told.lk());
        // The AI can't turn its own hands back on; the human can (their account, or Super+Esc).
        assert!(o.handle(&from_ai(json!({"op": "resume"})))["error"].as_str().unwrap().contains("only the human"));
        assert!(o.handle(&json!({"op": "resume"}))["ok"] == false, "from the core either");
        assert_eq!(o.handle(&json!({"op": "resume", "_human": true}))["input"]["stopped"], false);
        assert!(st.told.lk().iter().any(|e| e["kind"] == "screen.input.resumed"));
        assert_eq!(o.handle(&from_ai(json!({"op": "type", "text": "a"})))["ok"], true);
        // Its own Esc never reaches the stop bind (keycode 202), so pressing it changes nothing.
        assert_eq!(o.handle(&from_ai(json!({"op": "key", "key": "esc"})))["ok"], true);
        assert_eq!(o.handle(&from_ai(json!({"op": "key", "key": "esc"})))["ok"], true);
        assert_eq!(o.handle(&from_ai(json!({"op": "input"})))["input"]["stopped"], false);
        // It may stop itself, though.
        assert_eq!(o.handle(&from_ai(json!({"op": "stop"})))["input"]["stopped"], true);
        let _ = std::fs::remove_dir_all(&st.dir);
    }

    #[test]
    fn a_stop_outlasts_a_restart_until_the_human_resumes() {
        let (o, st) = stage("keepstop", json!([{"verb": "drive", "target": "gimp"}]), false);
        let file = st.dir.join("hands-stopped");
        let o = o.keeping_stop_in(file.clone());
        o.heard("esc");
        o.heard("esc");
        assert!(file.exists(), "the stop is written down");
        // The organ restarts: the hands are still stopped, and the AI still can't turn them back on.
        let again = Organ::new(Hypr { dir: st.dir.clone() }, None).keeping_stop_in(file.clone());
        let r = again.handle(&from_ai(json!({"op": "type", "text": "a"})));
        assert!(r["error"].as_str().unwrap().contains("kept from before a restart"), "{r}");
        assert!(again.handle(&from_ai(json!({"op": "resume"})))["error"].as_str().unwrap().contains("only the human"));
        assert!(file.exists());
        assert_eq!(again.handle(&json!({"op": "resume", "_human": true}))["input"]["stopped"], false);
        assert!(!file.exists(), "resuming clears it");
        let fresh = Organ::new(Hypr { dir: st.dir.clone() }, None).keeping_stop_in(file.clone());
        assert_eq!(fresh.handle(&json!({"op": "input"}))["input"]["stopped"], false);
        // Written whole and renamed into place: nothing half-written left beside it.
        fresh.handle(&json!({"op": "stop", "_human": true}));
        assert!(file.exists() && !file.with_extension("tmp").exists());
        std::fs::remove_file(&file).unwrap();
        // A stop that's there but can't be read: the hands start stopped (outside review, Dec 19: fail closed).
        std::fs::create_dir(&file).unwrap();
        let unsure = Organ::new(Hypr { dir: st.dir.clone() }, None).keeping_stop_in(file.clone());
        let r = unsure.handle(&from_ai(json!({"op": "type", "text": "a"})));
        assert!(r["error"].as_str().unwrap_or("").contains("couldn't be read"), "{r}");
        let _ = std::fs::remove_dir_all(&st.dir);
    }

    #[test]
    fn the_human_moving_the_mouse_takes_it_back() {
        let (o, st) = stage("touch", json!([{"verb": "drive", "target": "gimp"}]), false);
        assert_eq!(o.handle(&from_ai(json!({"op": "move", "x": 100, "y": 100})))["ok"], true);
        std::thread::sleep(Duration::from_millis(300));
        *st.cursor.lk() = (400.0, 400.0); // the human's hand
        let p = o.hypr.json("cursorpos").unwrap();
        assert!(o.guard.lk().pointer_seen(p["x"].as_f64().unwrap(), p["y"].as_f64().unwrap(), hands::now()));
        assert!(o.handle(&from_ai(json!({"op": "click", "x": 100, "y": 100})))["error"].as_str().unwrap().contains("moved the mouse"));
        // A click of theirs (Hyprland's bind) holds it the same way.
        o.guard.lk().resume();
        o.heard("touch");
        assert!(o.handle(&from_ai(json!({"op": "scroll", "x": 100, "y": 100, "dy": 1})))["error"].as_str().unwrap().contains("using the mouse"));
        let _ = std::fs::remove_dir_all(&st.dir);
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
        assert_eq!(b64(&[0xff, 0xfe, 0x00]), "//4A");
    }

    #[test]
    fn hyprland_events_become_core_events() {
        assert_eq!(Organ::translate("activewindow>>chromium,Compare SUVs, 2027").unwrap(),
                   ("screen.focus", json!({"app": "chromium", "title": "Compare SUVs, 2027"})));
        assert_eq!(Organ::translate("openwindow>>5a1,1,foot,LinuxAI").unwrap().1["window"], "0x5a1");
        assert_eq!(Organ::translate("closewindow>>5a1").unwrap(), ("screen.window.closed", json!({"window": "0x5a1"})));
        assert!(Organ::translate("activewindow>>,").is_none());
        assert!(Organ::translate("workspace>>2").is_none());
    }
}
