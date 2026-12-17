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

use crate::client::Client;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use crate::crash::Locked;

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
}

fn err(e: impl std::fmt::Display) -> Value {
    json!({"ok": false, "error": e.to_string()})
}

impl Organ {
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
                let to = req["to"].as_i64().filter(|n| (1..=99).contains(n)).ok_or("to: a workspace number 1-99")?;
                self.hypr.dispatch(&format!("hl.dsp.window.move({{ window = \"address:{a}\", workspace = \"{to}\", follow = false }})"))?;
                Ok(json!({"ok": true, "window": a, "workspace": to}))
            }
            "fullscreen" | "float" | "close" => {
                let a = self.target(req)?;
                let d = match req["op"].as_str().unwrap_or("") {
                    "fullscreen" => format!("hl.dsp.window.fullscreen({{ window = \"address:{a}\", action = \"toggle\" }})"),
                    "float" => format!("hl.dsp.window.float({{ window = \"address:{a}\", action = \"toggle\" }})"),
                    _ => format!("hl.dsp.window.close({{ window = \"address:{a}\" }})"),
                };
                self.hypr.dispatch(&d)?;
                Ok(json!({"ok": true, "window": a}))
            }
            "shot" => {
                // A picture of the screen, of one window, or of an area of either, for the AI to look at (grim).
                let geom = match addr(&req["window"]).or_else(|| (req["window"].is_null() && (req["app"].is_string() || req["class"].is_string())).then(|| self.target(req).ok()).flatten()) {
                    Some(a) => {
                        let list = self.hypr.json("clients").map_err(|e| e.to_string())?;
                        let c = list.as_array().and_then(|l| l.iter().find(|c| c["address"] == a.as_str()).cloned()).ok_or("no such window")?;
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
                Ok(json!({"ok": true, "media_type": "image/jpeg", "data": b64(&o.stdout), "origin": [ox, oy], "scale": scale,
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
            other => Err(format!("unknown compositor op {other:?}")),
        })();
        r.unwrap_or_else(err)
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
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        let resp = serde_json::from_str::<Value>(&line)
            .map(|mut r| {
                if from_ai {
                    crate::peer::as_ai(&mut r);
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
    let organ = Arc::new(Organ { hypr, core, promoted: Default::default() });
    organ.watch_events();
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
        let o = Organ { hypr: Hypr { dir: dir.clone() }, core: None, promoted: Default::default() };

        let w = o.handle(&json!({"op": "windows"}));
        assert_eq!(w["windows"][0]["app"], "foot", "most recently used first: {w}");
        let a = o.handle(&json!({"op": "active"}));
        assert_eq!(a["window"]["app"], "chromium");
        assert_eq!(a["pointer_in_window"], json!({"x": 300.0, "y": 200.0}), "pointer relative to the window: {a}");

        assert_eq!(o.handle(&json!({"op": "focus", "app": "Chromium"}))["window"], "0x5a1");
        assert_eq!(o.handle(&json!({"op": "workspace", "window": "0x5b2", "to": 3}))["ok"], true);
        assert_eq!(o.handle(&json!({"op": "effects", "on": false}))["ok"], true);
        let got = asked.lk().clone();
        assert!(got.contains(&r#"dispatch hl.dsp.focus({ window = "address:0x5a1" })"#.to_string()), "{got:?}");
        assert!(got.contains(&r#"dispatch hl.dsp.window.move({ window = "address:0x5b2", workspace = "3", follow = false })"#.to_string()));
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
        let o = Organ { hypr: Hypr { dir: dir.clone() }, core: None, promoted: std::sync::Mutex::new(Some("0xc3".into())) };
        o.tidy();
        let got = asked.lk().clone();
        let page_moved = got.iter().position(|g| g.contains("0xa1") && g.contains("special:pages")).expect("page moved away");
        let swap = got.iter().position(|g| g.contains("swapwithmaster")).unwrap_or_else(|| panic!("Workspace not put back: {got:?}"));
        assert!(swap > page_moved);
        assert!(got.iter().any(|g| g == r#"dispatch hl.dsp.focus({ window = "address:0xc3" })"#));
        let _ = std::fs::remove_dir_all(&dir);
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
