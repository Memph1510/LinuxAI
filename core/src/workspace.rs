//! The Workspace bridge: the main screen is a page in the shared browser, with a private channel to the OS.
//!
//! The browser organ opens the Workspace page in its own window and gives that one page a binding,
//! `window.linuxai(json)`. Nothing else gets it: there is no network server, and a call is honored only while the
//! tab is still showing the Workspace page itself, and only from the page's own top-level script. A frame inside it
//! (an artifact the AI made, shown in its locked box) gets the binding from Chromium too, but its calls are dropped.
//! Through it the page:
//!   - asks the core for what to show (tasks, a task's steps, waiting questions, recent events) and answers
//!     questions as the human (it is the human's screen);
//!   - shows a web page inside a task: the organ streams a live picture of that tab (Chromium's screencast) into
//!     the Workspace, and passes the human's clicks, scrolling and typing back to the real tab. The page lives in
//!     the book, not in a separate browser;
//!   - gets the core's events as they happen.
//!
//! The Workspace never goes on the network (it's the OS's own screen: offline, system fonts). So nothing in its tab
//! may: every request from the page or a frame inside it to anything but a local file or inline data is refused.
//! That's what keeps an artifact's page (shown in a frame) from sending what's in it anywhere, even by navigating
//! its own frame to a web address, which a frame's sandbox alone doesn't stop.
//!
//! Page → organ: `linuxai(JSON.stringify({id, op, ...}))`. Organ → page: `linuxaiReply(id, result)`,
//! `linuxaiEvent(event)`, `linuxaiFrame(tab, jpegBase64, {width, height, scroll})`.

use crate::browser::{press, Cdp, Organ};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use crate::crash::Locked;

/// What the Workspace page may ask the core: reading what to show, and answering as the human.
const CORE_OPS: [&str; 9] = ["tasks", "task", "waiting", "answer", "events", "state", "models", "models_set", "safety_notes"];

/// What the Workspace page may ask the conversation service (`cortex converse`, running as the human): the
/// conversation itself, the human's decisions in it, and the human's files as data.
const TALK_OPS: [&str; 7] = ["say", "history", "decide", "stop", "files", "open", "artifact"];

/// The conversation service's socket: the human's own (in their runtime folder), never the AI account's.
pub fn talk_socket() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("LINUXAI_TALK_SOCKET") {
        return p.into();
    }
    let run = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc::getuid() }));
    std::path::Path::new(&run).join("linuxai-talk.sock")
}

pub fn default_path() -> String {
    std::env::var("LINUXAI_WORKSPACE").unwrap_or_else(|_| "/usr/share/linuxai/workspace/index.html".into())
}

pub fn default_url() -> String {
    format!("file://{}", default_path())
}

pub struct Workspace {
    cdp: Arc<Cdp>,
    core: Option<crate::client::Client>,
    pub tab: String,
    session: String,
    url: String,
    /// The tab being shown inside the Workspace, and its screencast session.
    watched: Mutex<Option<(String, String)>>,
    /// Frames and workers inside the Workspace that Chromium runs on their own (an artifact's frame can be one):
    /// their sessions, kept off the network like the page.
    inner: Mutex<HashSet<String>>,
}

/// Whether the Workspace's tab may load this address: local files and inline data only, never the network.
fn local_only(url: &str) -> bool {
    ["file:", "data:", "blob:", "about:"].iter().any(|s| url.starts_with(s))
}

/// Asked in the context a call came from: is it the page's own top level? `window` and `top` can't be redefined by
/// a page, so a frame inside (an artifact in its box) can't answer yes.
const TOP_CHECK: &str = "window === top";

/// Whether Chromium's answer to TOP_CHECK says yes (and nothing went wrong).
fn says_top(reply: &Value) -> bool {
    reply.get("exceptionDetails").is_none() && reply["result"]["value"] == json!(true)
}

impl Workspace {
    /// Open the Workspace (or bring it back if it's already open).
    pub fn open(organ: &Organ, b: &Arc<Cdp>, url: &str) -> std::io::Result<String> {
        if let Some(w) = organ.workspace.lk().as_ref().filter(|w| b.owner(&w.tab).is_some() && Arc::ptr_eq(&w.cdp, b)) {
            let _ = b.call("Target.activateTarget", json!({"targetId": w.tab}), None);
            return Ok(w.tab.clone());
        }
        // On screen, Chromium started with the Workspace as its app window: take that one over. Otherwise open it in
        // its own window. Either way the channel goes in before the page (re)loads, so it has it from the start.
        let existing = b.tabs().into_iter().find(|t| t["url"] == url).and_then(|t| t["tab"].as_str().map(String::from));
        let tab = match existing {
            Some(t) => t,
            None => {
                let t = b.call("Target.createTarget", json!({"url": "about:blank", "newWindow": true}), None)?["targetId"]
                    .as_str().unwrap_or("").to_string();
                let start = Instant::now();
                while b.owner(&t).is_none() && start.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                t
            }
        };
        b.set_owner(&tab, "workspace");
        let session = b.session(&tab)?;
        let rx = b.listen();
        b.call("Runtime.enable", json!({}), Some(&session))?;
        b.call("Runtime.addBinding", json!({"name": "linuxai"}), Some(&session))?;
        b.call("Page.enable", json!({}), Some(&session))?;
        b.call("Page.navigate", json!({"url": url}), Some(&session))?;
        b.settle(&tab);
        let w = Arc::new(Workspace { cdp: b.clone(), core: organ.core.as_ref().map(|c| crate::client::Client::new(c.path.clone())),
                                     tab: tab.clone(), session, url: url.to_string(), watched: Mutex::new(None),
                                     inner: Mutex::new(HashSet::new()) });
        w.clone().listen(rx);
        // The network guard gets its own listener: the main one can wait on the page (showing a frame of a watched
        // tab), and a paused request must never wait behind that, or the page's own navigation would hang.
        w.clone().guard(b.listen());
        // Off the network, the page and anything inside it (after the page itself has loaded, with the listener
        // running to let local loads through).
        b.call("Fetch.enable", json!({"patterns": [{"urlPattern": "*"}]}), Some(&w.session))?;
        b.call("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}),
               Some(&w.session))?;
        w.clone().forward_core_events();
        *organ.workspace.lk() = Some(w);
        Ok(tab)
    }

    fn listen(self: Arc<Self>, rx: mpsc::Receiver<Value>) {
        std::thread::spawn(move || {
            for ev in rx {
                let sid = ev["sessionId"].as_str().unwrap_or("");
                match ev["method"].as_str().unwrap_or("") {
                    "Runtime.bindingCalled" if sid == self.session && ev["params"]["name"] == "linuxai" => {
                        // Only the Workspace page itself: if the tab ever showed anything else, it gets nothing.
                        if self.cdp.url_of(&self.tab).as_deref() != Some(self.url.as_str()) {
                            continue;
                        }
                        let from = ev["params"]["executionContextId"].as_i64();
                        let me = self.clone();
                        let payload = ev["params"]["payload"].as_str().unwrap_or("").to_string();
                        std::thread::spawn(move || {
                            // And only its own top-level script: an artifact's frame inside it can't speak for the human.
                            let Some(ctx) = from else { return };
                            let asked = me.cdp.call("Runtime.evaluate", json!({"expression": TOP_CHECK, "contextId": ctx,
                                                                                "returnByValue": true}), Some(&me.session));
                            if !asked.is_ok_and(|r| says_top(&r)) {
                                return;
                            }
                            let req: Value = serde_json::from_str(&payload).unwrap_or(json!({}));
                            let out = me.handle(&req);
                            me.call_page("linuxaiReply", &[req["id"].clone(), out]);
                        });
                    }
                    "Page.screencastFrame" => {
                        let watched = self.watched.lk().clone();
                        if let Some((tab, s)) = watched.filter(|(_, s)| s == sid) {
                            let p = &ev["params"];
                            let _ = self.cdp.call("Page.screencastFrameAck", json!({"sessionId": p["sessionId"]}), Some(&s));
                            let m = &p["metadata"];
                            self.call_page("linuxaiFrame", &[json!(tab), p["data"].clone(),
                                json!({"width": m["deviceWidth"], "height": m["deviceHeight"], "scroll": [m["scrollOffsetX"], m["scrollOffsetY"]]})]);
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    /// Keep the Workspace's tab, and any frame or worker inside it that runs on its own, off the network. Never
    /// waits on the browser itself (each answer goes from its own thread).
    fn guard(self: Arc<Self>, rx: mpsc::Receiver<Value>) {
        std::thread::spawn(move || {
            for ev in rx {
                let sid = ev["sessionId"].as_str().unwrap_or("");
                match ev["method"].as_str().unwrap_or("") {
                    "Target.attachedToTarget" if sid == self.session || self.inner.lk().contains(sid) => {
                        // A frame (or worker) inside the Workspace that runs on its own: off the network too, before
                        // it runs anything.
                        let child = ev["params"]["sessionId"].as_str().unwrap_or("").to_string();
                        if child.is_empty() {
                            continue;
                        }
                        self.inner.lk().insert(child.clone());
                        let cdp = self.cdp.clone();
                        std::thread::spawn(move || {
                            if let Err(e) = keep_child_offline(|m, p| cdp.call(m, p, Some(&child))) {
                                eprintln!("linuxai workspace: a frame inside the Workspace stays paused: {e}");
                            }
                        });
                    }
                    "Target.detachedFromTarget" if sid == self.session || self.inner.lk().contains(sid) => {
                        if let Some(child) = ev["params"]["sessionId"].as_str() {
                            self.inner.lk().remove(child);
                        }
                    }
                    "Fetch.requestPaused" if sid == self.session || self.inner.lk().contains(sid) => {
                        let p = &ev["params"];
                        let id = p["requestId"].clone();
                        let ok = local_only(p["request"]["url"].as_str().unwrap_or(""));
                        let (cdp, s) = (self.cdp.clone(), sid.to_string());
                        std::thread::spawn(move || {
                            let _ = if ok {
                                cdp.call("Fetch.continueRequest", json!({"requestId": id}), Some(&s))
                            } else {
                                cdp.call("Fetch.failRequest", json!({"requestId": id, "errorReason": "BlockedByClient"}), Some(&s))
                            };
                        });
                    }
                    _ => {}
                }
            }
        });
    }

    /// The core's events, into the Workspace as they happen.
    fn forward_core_events(self: Arc<Self>) {
        let Some(core) = self.core.as_ref().map(|c| crate::client::Client::new(c.path.clone())) else { return };
        std::thread::spawn(move || loop {
            if let Ok(events) = core.follow(None) {
                for ev in events {
                    if !self.cdp.alive() || self.cdp.owner(&self.tab).is_none() {
                        return;
                    }
                    self.call_page("linuxaiEvent", &[ev]);
                }
            }
            if !self.cdp.alive() {
                return;
            }
            std::thread::sleep(Duration::from_secs(3));
        });
    }

    fn call_page(&self, f: &str, args: &[Value]) {
        let a: Vec<String> = args.iter().map(|v| v.to_string()).collect();
        let expr = format!("window.{f} && window.{f}({})", a.join(","));
        let _ = self.cdp.call("Runtime.evaluate", json!({"expression": expr}), Some(&self.session));
    }

    fn handle(&self, req: &Value) -> Value {
        let r: Result<Value, String> = (|| match req["op"].as_str().unwrap_or("") {
            "core" => {
                let op = req["request"]["op"].as_str().unwrap_or("");
                if !CORE_OPS.contains(&op) {
                    return Err(format!("the Workspace can't ask the core for {op:?}"));
                }
                let core = self.core.as_ref().ok_or("the core isn't connected")?;
                let mut fields = req["request"].clone();
                if let Value::Object(m) = &mut fields {
                    m.remove("op");
                    // The Workspace is the human's own surface (only this page has the bridge): a change to the
                    // model table made here, or an answer given here, is theirs.
                    if op == "models_set" || op == "answer" {
                        m.insert("source".into(), json!("human"));
                    }
                }
                core.request(op, fields).map_err(|e| e.to_string())
            }
            "talk" => {
                // The conversation, beside the files: forwarded to the human's own conversation service.
                let op = req["request"]["op"].as_str().unwrap_or("");
                if !TALK_OPS.contains(&op) {
                    return Err(format!("the Workspace can't ask the conversation for {op:?}"));
                }
                let mut fields = req["request"].clone();
                if let Value::Object(m) = &mut fields {
                    m.remove("op");
                }
                crate::client::Client::new(talk_socket()).request(op, fields)
                    .map_err(|e| format!("the conversation isn't running ({e})"))
            }
            "pages" => {
                let tabs: Vec<Value> = self.cdp.tabs().into_iter().filter(|t| t["tab"] != self.tab.as_str()).collect();
                Ok(json!({"ok": true, "pages": tabs}))
            }
            "open" => {
                // The human opens a page from the Workspace: theirs, shown inside the Workspace.
                let url = req["url"].as_str().filter(|u| u.starts_with("http://") || u.starts_with("https://")).ok_or("an http(s) address")?;
                let tab = self.cdp.call("Target.createTarget", json!({"url": url, "newWindow": true, "background": true}), None)
                    .map_err(|e| e.to_string())?["targetId"].as_str().unwrap_or("").to_string();
                Ok(json!({"ok": true, "tab": tab}))
            }
            "watch" => {
                let tab = req["tab"].as_str().ok_or("tab")?.to_string();
                if tab == self.tab || self.cdp.owner(&tab).is_none() {
                    return Err("no such page".into());
                }
                self.unwatch();
                let s = self.cdp.session(&tab).map_err(|e| e.to_string())?;
                let w = req["width"].as_u64().unwrap_or(1280).clamp(320, 2560);
                let h = req["height"].as_u64().unwrap_or(800).clamp(240, 1600);
                *self.watched.lk() = Some((tab.clone(), s.clone()));
                self.cdp.call("Page.startScreencast", json!({"format": "jpeg", "quality": 70, "maxWidth": w, "maxHeight": h}), Some(&s))
                    .map_err(|e| e.to_string())?;
                Ok(json!({"ok": true, "tab": tab}))
            }
            "unwatch" => {
                self.unwatch();
                Ok(json!({"ok": true}))
            }
            "input" => {
                // The human, acting on the page shown in the Workspace (any page: it's their screen).
                let (tab, s) = self.watched.lk().clone().ok_or("no page is shown")?;
                let x = req["x"].as_f64().unwrap_or(0.0);
                let y = req["y"].as_f64().unwrap_or(0.0);
                let call = |m: &str, p: Value| self.cdp.call(m, p, Some(&s)).map(|_| ()).map_err(|e| e.to_string());
                match req["kind"].as_str().unwrap_or("") {
                    "click" => {
                        call("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x, "y": y}))?;
                        for t in ["mousePressed", "mouseReleased"] {
                            call("Input.dispatchMouseEvent", json!({"type": t, "x": x, "y": y, "button": "left", "clickCount": 1}))?;
                        }
                    }
                    "move" => call("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x, "y": y}))?,
                    "scroll" => call("Input.dispatchMouseEvent", json!({"type": "mouseWheel", "x": x, "y": y,
                        "deltaX": req["dx"].as_f64().unwrap_or(0.0), "deltaY": req["dy"].as_f64().unwrap_or(0.0)}))?,
                    "text" => call("Input.insertText", json!({"text": req["text"].as_str().unwrap_or("")}))?,
                    "key" => press(&self.cdp, &s, req["key"].as_str().unwrap_or("Enter")).map_err(|e| e.to_string())?,
                    other => return Err(format!("unknown input {other:?}")),
                }
                Ok(json!({"ok": true, "tab": tab}))
            }
            other => Err(format!("unknown Workspace request {other:?}")),
        })();
        r.unwrap_or_else(|e| json!({"ok": false, "error": e}))
    }

    fn unwatch(&self) {
        if let Some((_, s)) = self.watched.lk().take() {
            let _ = self.cdp.call("Page.stopScreencast", json!({}), Some(&s));
        }
    }
}

/// A frame or worker inside the Workspace waits for the debugger before it runs anything: it's let run only once its
/// requests go through the guard and its own children wait the same way. If either step fails it stays paused, so
/// nothing in it can reach the network (outside review, Dec 19: the results were dropped and it ran anyway).
fn keep_child_offline(call: impl Fn(&str, Value) -> std::io::Result<Value>) -> Result<(), String> {
    call("Fetch.enable", json!({"patterns": [{"urlPattern": "*"}]})).map_err(|e| e.to_string())?;
    call("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}))
        .map_err(|e| e.to_string())?;
    call("Runtime.runIfWaitingForDebugger", json!({})).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::find_browser;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    // The Workspace page's own policy (image/airootfs/usr/share/linuxai/workspace/index.html), so this stand-in is
    // kept off the network the same two ways.
    const WS: &str = r#"<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; frame-src data: blob:; connect-src 'none'; form-action 'none'; base-uri 'none'"><title>Workspace</title><script>
      window.__r = {}; window.__frames = 0; window.__events = [];
      window.linuxaiReply = (id, r) => { window.__r[id] = r; };
      window.linuxaiFrame = (tab, data, meta) => { window.__frames++; window.__meta = meta; };
      window.linuxaiEvent = (e) => { window.__events.push(e.kind); };
    </script>"#;
    const PAGE: &str = r#"<!doctype html><title>Form</title><body style="margin:0">
      <button style="position:absolute;left:10px;top:10px;width:200px;height:60px" onclick="document.title='clicked'">Go</button>
      <input id=i style="position:absolute;left:10px;top:100px" onfocus="">"#;

    /// A stand-in core: answers each request with what it was asked.
    fn fake_core(path: &std::path::Path) {
        let l = UnixListener::bind(path).unwrap();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                let _ = r.read_line(&mut line);
                let req: Value = serde_json::from_str(&line).unwrap_or(json!({}));
                let mut w = s;
                let _ = writeln!(w, "{}", json!({"ok": true, "asked": req}));
            }
        });
    }

    fn wait_for(b: &Cdp, tab: &str, expr: &str) -> Value {
        let start = Instant::now();
        loop {
            let v = b.eval(tab, expr).unwrap_or(Value::Null);
            if !v.is_null() && v != json!(false) && v != json!(0) {
                return v;
            }
            if start.elapsed() > Duration::from_secs(10) {
                return v;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn a_frame_whose_guard_fails_never_runs() {
        for fails in ["Fetch.enable", "Target.setAutoAttach"] {
            let asked = std::cell::RefCell::new(Vec::new());
            let r = keep_child_offline(|m, _| {
                asked.borrow_mut().push(m.to_string());
                if m == fails { Err(std::io::Error::other("gone")) } else { Ok(json!({})) }
            });
            assert!(r.is_err());
            assert!(!asked.borrow().iter().any(|m| m == "Runtime.runIfWaitingForDebugger"), "{fails}: {:?}", asked.borrow());
        }
        let asked = std::cell::RefCell::new(Vec::new());
        assert!(keep_child_offline(|m, _| { asked.borrow_mut().push(m.to_string()); Ok(json!({})) }).is_ok());
        assert_eq!(asked.borrow().last().unwrap(), "Runtime.runIfWaitingForDebugger");
    }

    #[test]
    fn only_the_pages_own_script_is_the_workspace() {
        assert!(says_top(&json!({"result": {"type": "boolean", "value": true}})));
        assert!(!says_top(&json!({"result": {"type": "boolean", "value": false}})), "a frame inside");
        assert!(!says_top(&json!({"result": {"type": "string", "value": "true"}})));
        assert!(!says_top(&json!({"result": {"value": true}, "exceptionDetails": {"text": "x"}})));
        assert!(!says_top(&json!({})));
    }

    #[test]
    fn the_workspace_stays_off_the_network() {
        // The page itself says so (and the stand-in in the Chromium test says the same).
        let page = include_str!("../../image/airootfs/usr/share/linuxai/workspace/index.html");
        let policy = WS.split("<title>").next().unwrap();
        assert!(page.contains(policy.trim_start_matches("<!doctype html>")), "the stand-in has the page's own policy");
        assert!(policy.contains("connect-src 'none'") && policy.contains("frame-src data: blob:"), "{policy}");
        for ok in ["file:///usr/share/linuxai/workspace/index.html", "data:image/png;base64,AA", "blob:null/1", "about:srcdoc"] {
            assert!(local_only(ok), "{ok}");
        }
        for no in ["https://example.com/", "http://127.0.0.1:8080/x", "ws://example.com", "ftp://x", "chrome://settings", ""] {
            assert!(!local_only(no), "{no}");
        }
    }

    #[test]
    fn the_workspace_talks_to_the_os_and_shows_pages_inside_it() {
        let Some(bin) = find_browser().or_else(|| {
            let p = "/opt/pw-browsers/chromium-1243/chrome-linux64/chrome";
            std::path::Path::new(p).exists().then(|| p.to_string())
        }) else { return };
        let dir = std::env::temp_dir().join(format!("lx-ws-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ws.html"), WS).unwrap();
        std::fs::write(dir.join("page.html"), PAGE).unwrap();
        fake_core(&dir.join("core.sock"));
        fake_core(&dir.join("talk.sock"));
        std::env::set_var("LINUXAI_TALK_SOCKET", dir.join("talk.sock"));
        let mut organ = Organ::new(bin, dir.join("profile"), true, Some(crate::client::Client::new(dir.join("core.sock"))));
        let ws_url = format!("file://{}", dir.join("ws.html").display());
        organ.workspace_url = ws_url.clone();
        // Naming another page doesn't make it the Workspace.
        let r = organ.handle(&json!({"op": "workspace", "url": format!("file://{}", dir.join("page.html").display())}));
        let ws = r["tab"].as_str().expect("workspace opened").to_string();
        let b = organ.browser().unwrap();
        assert!(organ.handle(&json!({"op": "tabs"}))["tabs"].as_array().unwrap().iter().all(|t| t["tab"] != ws.as_str()), "the Workspace isn't one of the pages");
        assert_eq!(organ.handle(&json!({"op": "go", "tab": ws, "url": "about:blank"}))["ok"], false, "the AI can't drive the Workspace");

        // The page asks the core (allowed ops only) through its private channel.
        assert_eq!(b.eval(&ws, "typeof linuxai").unwrap(), "function", "the channel is in the page");
        b.eval(&ws, r#"linuxai(JSON.stringify({id: 1, op: "core", request: {op: "waiting"}}))"#).unwrap();
        let got = wait_for(&b, &ws, "window.__r[1]");
        assert_eq!(got["asked"]["op"], "waiting", "{got}");
        b.eval(&ws, r#"linuxai(JSON.stringify({id: 2, op: "core", request: {op: "submit", plan: {}}}))"#).unwrap();
        assert_eq!(wait_for(&b, &ws, "window.__r[2]")["ok"], false, "the Workspace can't submit plans");

        // A frame inside the Workspace (an artifact in its locked box) gets nothing, even with the binding in reach.
        b.eval(&ws, r#"(() => { const f = document.createElement("iframe"); f.sandbox = "allow-scripts";
            f.srcdoc = '<script>try { linuxai(JSON.stringify({id: 20, op: "pages"})) } catch (e) {} ' +
                       'try { parent.linuxai(JSON.stringify({id: 21, op: "pages"})) } catch (e) {}<\/script>';
            document.body.appendChild(f); return true; })()"#).unwrap();
        b.eval(&ws, r#"linuxai(JSON.stringify({id: 22, op: "pages"}))"#).unwrap();
        assert_eq!(wait_for(&b, &ws, "window.__r[22]")["ok"], true, "the page itself still can");
        std::thread::sleep(Duration::from_millis(500));
        assert!(b.eval(&ws, "window.__r[20] || window.__r[21] || null").unwrap().is_null(), "a frame inside can't use the channel");

        // Nothing in the Workspace's tab reaches the network: not a request, a picture, or a frame sending itself
        // to a web address (which a frame's sandbox doesn't stop on its own).
        // One listener for each way out, so a failure says which one got through.
        let ways = ["page", "picture", "frame", "away"];
        let nets: Vec<_> = ways.iter().map(|_| {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.set_nonblocking(true).unwrap();
            l
        }).collect();
        let port = |i: usize| nets[i].local_addr().unwrap().port();
        b.eval(&ws, &format!(r#"(() => {{ const u = p => "http://127.0.0.1:" + p;
            fetch(u({}) + "/page").catch(() => {{}}); new Image().src = u({}) + "/picture.png";
            const f = document.createElement("iframe"); f.sandbox = "allow-scripts";
            f.srcdoc = '<script>fetch("' + u({}) + '/frame").catch(() => {{}}); setTimeout(() => {{ location.href = "' + u({}) + '/away?secret=1" }}, 100)<\/script>';
            document.body.appendChild(f); return true; }})()"#, port(0), port(1), port(2), port(3))).unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        let mut reached = Vec::new();
        for (way, net) in ways.iter().zip(&nets) {
            while let Ok((mut c, _)) = net.accept() {
                use std::io::Read;
                let _ = c.set_nonblocking(false);
                let _ = c.set_read_timeout(Some(Duration::from_millis(500)));
                let mut buf = [0u8; 200];
                let n = c.read(&mut buf).unwrap_or(0);
                reached.push(format!("{way}: {}", String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or("(connected, sent nothing)")));
            }
        }
        // Nothing is sent: no request, no address, no data. Chromium may still open an empty connection to where a
        // frame tried to go, though the move itself is blocked (seen in CI's Chromium; docs/ARTIFACTS.md, not done yet).
        let inner = organ.workspace.lk().as_ref().map(|w| w.inner.lk().len());
        let sent: Vec<_> = reached.iter().filter(|r| !r.ends_with("(connected, sent nothing)")).collect();
        assert!(sent.is_empty(), "nothing in the Workspace reached the network: {reached:?} (frames on their own: {inner:?})");
        assert!(reached.iter().all(|r| r.starts_with("away:")), "only the blocked move, if anything: {reached:?}");
        b.eval(&ws, r#"linuxai(JSON.stringify({id: 23, op: "pages"}))"#).unwrap();
        assert_eq!(wait_for(&b, &ws, "window.__r[23]")["ok"], true, "the Workspace still works");

        // The conversation, through the same channel: forwarded to the human's conversation service (allowed ops only).
        b.eval(&ws, r#"linuxai(JSON.stringify({id: 10, op: "talk", request: {op: "say", text: "find my truck photos"}}))"#).unwrap();
        let got = wait_for(&b, &ws, "window.__r[10]");
        assert_eq!(got["asked"]["op"], "say", "{got}");
        assert_eq!(got["asked"]["text"], "find my truck photos", "{got}");
        b.eval(&ws, r#"linuxai(JSON.stringify({id: 11, op: "talk", request: {op: "shell", cmd: "true"}}))"#).unwrap();
        assert_eq!(wait_for(&b, &ws, "window.__r[11]")["ok"], false, "only the conversation's own requests");

        // A page shown inside the Workspace: live frames, and the human's clicks and typing reach the real page.
        let page = organ.handle(&json!({"op": "open", "url": format!("file://{}", dir.join("page.html").display())}));
        let tab = page["tab"].as_str().unwrap().to_string();
        b.eval(&ws, &format!(r#"linuxai(JSON.stringify({{id: 3, op: "watch", tab: {}, width: 800, height: 600}}))"#, json!(tab))).unwrap();
        assert_eq!(wait_for(&b, &ws, "window.__r[3]")["ok"], true);
        assert!(wait_for(&b, &ws, "window.__frames").as_u64().unwrap_or(0) > 0, "frames arrive");
        b.eval(&ws, r#"linuxai(JSON.stringify({id: 4, op: "input", kind: "click", x: 100, y: 40}))"#).unwrap();
        wait_for(&b, &ws, "window.__r[4]");
        assert_eq!(wait_for(&b, &tab, "document.title === 'clicked' && document.title"), "clicked", "the click reached the page");
        b.eval(&tab, "document.getElementById('i').focus()").unwrap();
        b.eval(&ws, r#"linuxai(JSON.stringify({id: 5, op: "input", kind: "text", text: "Dallas"}))"#).unwrap();
        wait_for(&b, &ws, "window.__r[5]");
        assert_eq!(wait_for(&b, &tab, "document.getElementById('i').value"), "Dallas");

        // If the Workspace tab ever shows something else, that page gets nothing.
        let s = b.session(&ws).unwrap();
        b.call("Page.navigate", json!({"url": format!("file://{}", dir.join("page.html").display())}), Some(&s)).unwrap();
        b.settle(&ws);
        b.eval(&ws, r#"window.__r = {}; window.linuxaiReply = (id, r) => { window.__r[id] = r; }; linuxai(JSON.stringify({id: 6, op: "pages"}))"#).unwrap();
        std::thread::sleep(Duration::from_millis(800));
        assert!(b.eval(&ws, "window.__r[6]").unwrap().is_null(), "an outside page can't use the channel");
        organ.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
