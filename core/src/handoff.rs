//! A clean handoff when the human stops the AI (adapted from ACC's handoff on stop): what was in flight is written
//! down at the moment of the stop, so "carry on" can pick it up later. Nothing resumes on its own; the stopped work
//! is shown to the next conversation once, and only the human's word starts it again.
//!
//! Two kinds of stop leave a note: Esc twice on the screen (the hands organ tells the core) and Ctrl-C or the stop
//! button in a conversation (the session tells the core what the turn was doing). Each keeps only its latest note.

use crate::core::Core;
use crate::memory::now;
use serde_json::{json, Value};

const SCREEN: &str = "obj:handoff/screen";
const SESSION: &str = "obj:handoff/session";
const MAX_DONE: usize = 12;

impl Core {
    pub fn handoff_op(&self, op: &str, req: &Value) -> Value {
        match op {
            // The session's own note: what the human asked and what the turn had done when they stopped it.
            "handoff" => {
                let short = |v: &Value| v.as_str().map(|s| s.chars().take(300).collect::<String>()).unwrap_or_default();
                let done: Vec<Value> = req["done"].as_array().into_iter().flatten().take(MAX_DONE).map(|d| json!(short(d))).collect();
                self.note_stop("you stopped the conversation", Some(json!({
                    "request": short(&req["request"]), "done": done,
                    "outside": req["outside"] == true})));
                json!({"ok": true})
            }
            // What was stopped and not yet shown: shown once, then it's history.
            "handoff_take" => {
                let mut notes = vec![];
                for id in [SCREEN, SESSION] {
                    if let Some(o) = self.mem.object(id).filter(|o| o["seen"] == false) {
                        self.mem.patch_object(id, &json!({"seen": true}));
                        notes.push(o);
                    }
                }
                json!({"ok": true, "stopped": notes})
            }
            _ => json!({"ok": false, "error": format!("unknown op '{op}'")}),
        }
    }

    /// Write down what was in flight when the human stopped things: the tasks under way and the plans running or
    /// waiting, as the core has them (and, from a conversation, what that turn was doing).
    pub fn note_stop(&self, why: &str, session: Option<Value>) {
        let tasks: Vec<Value> = ["running", "needs_plan", "waiting"].iter()
            .flat_map(|s| self.mem.tasks_with_status(s))
            .take(10)
            .map(|t| json!({"task": t["id"], "title": t["title"], "status": t["status"]}))
            .collect();
        let plans: Vec<Value> = ["running", "waiting:", "needs_thought"].iter()
            .flat_map(|s| self.mem.plans_with_status(s))
            .take(10)
            .map(|p| json!({"plan_id": p["id"], "plan": p["name"], "status": p["status"]}))
            .collect();
        let mut note = json!({"at": now(), "why": why, "tasks": tasks, "plans": plans, "seen": false, "source": "core"});
        let id = if let Some(s) = session {
            note["session"] = s;
            SESSION
        } else {
            SCREEN
        };
        self.mem.put_object_with_id(id, "handoff", &note);
    }
}
