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

/// `decision_note` (the mind), `decisions` (anyone) and `decision_answer` (the human). Returns the reply, and the event
/// to emit when the human answered.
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
        let said = d["right"].as_str().map(|r| format!("   you said: {r}")).unwrap_or_default();
        format!("{:>4}  {}\n      {}\n      guessed: {} ({:.0}% sure)   answers: {}{said}", d["n"], d["about"].as_str().unwrap_or("").replace('\n', " "),
                d["ask"].as_str().unwrap_or(""), d["guess"].as_str().unwrap_or(""), d["p"].as_f64().unwrap_or(0.0) * 100.0, answers(d).join(", "))
    }).collect::<Vec<_>>().join("\n") + "\n\nWrong, or worth teaching? linuxai-core decisions answer <number> <the right answer> [why, in your words]"
}
