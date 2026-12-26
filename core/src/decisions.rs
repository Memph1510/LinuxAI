//! The small model's recent guesses (quick decisions, docs/THINKING.md), kept so the human can see them and say which
//! were wrong. What he says is what the small model is taught from; the AI can neither answer for him nor grade them.

use crate::memory::Memory;
use serde_json::{json, Value};

const KEEP: i64 = 200;

fn id(n: i64) -> String {
    format!("obj:decision/{n}")
}

fn text(v: &Value, most: usize) -> String {
    v.as_str().unwrap_or("").chars().take(most).collect()
}

/// The answers a decision may have: its options, or yes and no.
fn answers(d: &Value) -> Vec<String> {
    let named: Vec<String> = d["options"].as_array().into_iter().flatten().filter_map(|o| o.as_str().map(String::from)).collect();
    if named.is_empty() { vec!["yes".into(), "no".into()] } else { named }
}

/// The folders (playbooks) a hosted service may be shown. Only `system`, the machine's own, until the human shares more.
fn shared(mem: &Memory) -> Vec<String> {
    match mem.object("obj:setting/shared_folders") {
        Some(o) => o["folders"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(String::from)).collect(),
        None => vec!["system".into()],
    }
}

/// `decision_note` and `decision_recheck` (the mind), `decisions` and `folders` (anyone), `decision_answer` and
/// `folder_share` (the human). Returns the reply, and the event to emit when the human answered.
pub fn op(mem: &Memory, op: &str, req: &Value) -> (Value, Option<Value>) {
    let no = |why: String| (json!({"ok": false, "error": why}), None);
    match op {
        "decision_note" => {
            let n = mem.objects_of("decision", KEEP * 2).iter().filter_map(|d| d["n"].as_i64()).max().unwrap_or(0) + 1;
            let mut d = json!({"n": n, "kind": text(&req["kind"], 40), "ask": text(&req["ask"], 300), "about": text(&req["about"], 600),
                "options": req["options"].as_array().cloned().unwrap_or_default(), "guess": text(&req["guess"], 40), "p": req["p"].as_f64(),
                "private": req["private"] != false});
            if !answers(&d).contains(&text(&d["guess"], 40)) {
                return no("the guess isn't one of the answers".into());
            }
            if req["outside"] != false {
                d["trust"] = json!("outside"); // it may quote an email or a page
            }
            mem.put_object_with_id(&id(n), "decision", &d);
            mem.forget_object(&id(n - KEEP));
            (json!({"ok": true, "n": n}), None)
        }
        "decisions" => {
            let mut list = mem.objects_of("decision", KEEP * 2);
            list.sort_by_key(|d| -d["n"].as_i64().unwrap_or(0));
            list.truncate(req["limit"].as_u64().unwrap_or(20) as usize);
            (json!({"ok": true, "decisions": list}), None)
        }
        "decision_recheck" => {
            // The same question asked again after what it was given changed: what it says now, beside what it said then.
            let n = req["n"].as_i64().unwrap_or(0);
            let Some(d) = mem.object(&id(n)) else { return no(format!("there's no decision {n}")) };
            let now = text(&req["now"], 40);
            if !answers(&d).contains(&now) {
                return no("that isn't one of the answers".into());
            }
            mem.patch_object(&id(n), &json!({"now": now, "now_p": req["p"].as_f64(), "leaned_on": text(&req["leaned_on"], 200)}));
            (json!({"ok": true}), None)
        }
        "folders" => (json!({"ok": true, "shared": shared(mem)}), None),
        "folder_share" => {
            if req["source"] != "human" {
                return no("only the human says which folders may leave this machine".into());
            }
            let folder = text(&req["folder"], 100).trim().to_string();
            if !crate::tasks::valid_category(&folder) {
                return no("which folder? It looks like watching, or freight/negotiate".into());
            }
            let mut list = shared(mem);
            list.retain(|f| *f != folder);
            if req["shared"] == true {
                list.push(folder);
            }
            mem.put_object_with_id("obj:setting/shared_folders", "shared_folders", &json!({"folders": list}));
            (json!({"ok": true, "shared": list}), None)
        }
        "decision_answer" => {
            if req["source"] != "human" {
                return no("only the human says what the right answer was".into());
            }
            let n = req["n"].as_i64().unwrap_or(0);
            let Some(d) = mem.object(&id(n)) else { return no(format!("there's no decision {n}; see: linuxai-core decisions")) };
            let right = text(&req["right"], 40).trim().to_lowercase();
            if !answers(&d).contains(&right) {
                return no(format!("the answers to that one are: {}", answers(&d).join(", ")));
            }
            let why = text(&req["why"], 300);
            mem.patch_object(&id(n), &json!({"right": right, "why": why}));
            let ev = json!({"n": n, "kind": d["kind"], "about": d["about"], "guess": d["guess"], "right": right, "why": why,
                            "private": d["private"], "by": "human"});
            (json!({"ok": true, "n": n, "was_right": d["guess"] == right.as_str()}), Some(ev))
        }
        _ => no(format!("unknown op {op}")),
    }
}

/// The list as the human reads it in a terminal.
pub fn show(list: &[Value]) -> String {
    if list.is_empty() {
        return "No guesses yet.".into();
    }
    list.iter().rev().map(|d| {
        let mut again = d["now"].as_str().map(|a| format!("\n      asked again: {a} ({:.0}% sure)", d["now_p"].as_f64().unwrap_or(0.0) * 100.0)).unwrap_or_default();
        if let Some(l) = d["leaned_on"].as_str().filter(|l| !l.is_empty()) {
            again.push_str(&format!("   {l}"));
        }
        let said = d["right"].as_str().map(|r| format!("   you said: {r}")).unwrap_or_default();
        format!("{:>4}  {}\n      {}\n      guessed: {} ({:.0}% sure)   answers: {}{said}{again}", d["n"], d["about"].as_str().unwrap_or("").replace('\n', " "),
                d["ask"].as_str().unwrap_or(""), d["guess"].as_str().unwrap_or(""), d["p"].as_f64().unwrap_or(0.0) * 100.0, answers(d).join(", "))
    }).collect::<Vec<_>>().join("\n") + "\n\nWrong, or worth teaching? linuxai-core decisions answer <number> <the right answer> [why, in your words]\nLet a hosted service read a folder: linuxai-core decisions share <folder> (or unshare)"
}
