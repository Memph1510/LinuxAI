//! Reach: when the AI is undecided it doesn't sit and wait; it reaches the human.
//!
//! Follows the core's events and sends a message whenever a plan needs the human (a question, an approval),
//! a follow-up is due, a task is blocked, or the AI has something to tell them. No AI model is involved, so
//! it works even when the AI is offline. Messages go out through LINUXAI_NOTIFY_CMD: any command that reads
//! the message on stdin (an SMS gateway, a push service), until the LinuxAI Android app exists.

use crate::client::Client;
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};

fn when(ts: f64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_opt(ts as i64, 0).single() {
        Some(t) => {
            let today = Local::now().date_naive();
            let day = if t.date_naive() == today {
                String::new()
            } else if t.date_naive() == today.succ_opt().unwrap_or(today) {
                "tomorrow ".into()
            } else {
                t.format("%a %b %-d ").to_string()
            };
            format!("{day}{}", t.format("%-I:%M%P"))
        }
        None => String::new(),
    }
}

/// The text sent to the human for a core event, or None if it isn't worth a message.
pub fn message_for(ev: &Value) -> Option<String> {
    let kind = ev["kind"].as_str().unwrap_or("");
    let d = &ev["data"];
    let w = &d["wait"];
    match kind {
        "plan.waiting" | "plan.reminder" if w["question"].is_string() => {
            let mut lines = vec![format!("{}LinuxAI needs you: {}", if kind == "plan.reminder" { "Reminder: " } else { "" },
                                         w["question"].as_str().unwrap_or(""))];
            if let Some(why) = w["why"].as_str() {
                lines.push(format!("Why I'm unsure: {why}"));
            }
            if let Some(lean) = w["lean"].as_str() {
                lines.push(format!("I'd lean: {lean}"));
            }
            let opts: Vec<String> = w["opts"].as_array().map(|a| a.iter().filter_map(|o| o.as_str().map(String::from)).collect()).unwrap_or_default();
            if !opts.is_empty() {
                lines.push(format!("Reply: {}", opts.join(" / ")));
            }
            match (w["fallback"].as_str(), w["until"].as_f64()) {
                (Some(f), Some(u)) => lines.push(format!("If I don't hear back by {}, I'll go with: {f}", when(u))),
                (Some(f), None) => lines.push(format!("If I don't hear back, I'll go with: {f}")),
                _ => {}
            }
            lines.push(format!("[{}]", d["plan_id"].as_str().unwrap_or("")));
            Some(lines.join("\n"))
        }
        // A repeat folded into a message already sent: the screen updates that one; no new text.
        "ai.tell" if !d["folds"].is_null() => None,
        "ai.tell" => d["text"].as_str().filter(|t| !t.is_empty()).map(|t| format!("LinuxAI: {t}")),
        "task.failed" => Some(format!("LinuxAI: blocked on '{}': {}. I'm looking at what to do next and will check with you before trying anything new.",
                                      d["title"].as_str().unwrap_or(""), d["error"].as_str().unwrap_or("unknown"))),
        "calendar.soon" => Some(format!("LinuxAI: in {} min: {}{}", d["minutes"].as_i64().unwrap_or(0), d["title"].as_str().unwrap_or(""),
                                          d["where"].as_str().filter(|w| !w.is_empty()).map(|w| format!(" at {w}")).unwrap_or_default())),
        "calendar.invite_cancelled" => Some(format!("LinuxAI: \"{}\" was cancelled by the organizer; it's off your calendar.",
                                                    d["title"].as_str().unwrap_or(""))),
        "browser.handoff" => {
            let note = d["note"].as_str().filter(|n| !n.is_empty()).unwrap_or("I need you to take over here");
            Some(format!("LinuxAI: {note}. It's open in the browser: {} ({}). Give the tab back when you're done.",
                         d["title"].as_str().unwrap_or(""), d["url"].as_str().unwrap_or("")))
        }
        // A bug in LinuxAI itself (a caught panic, or the core restarting after a crash). One text per incident.
        "linuxai.crash" => Some(format!("LinuxAI: internal error in {} ({}): {}", d["component"].as_str().unwrap_or("?"),
                                        d["what"].as_str().unwrap_or("?"), d["message"].as_str().unwrap_or("unknown"))),
        // A plan stopped by an internal error is already reported as linuxai.crash.
        "plan.failed" if d["error"].as_str().map(|e| e.starts_with("LinuxAI hit an internal error")).unwrap_or(false) => None,
        "mail.failed" if d["kept"] == true => Some(format!("LinuxAI: an email in {} didn't come in yet ({}). I've kept it and will keep trying.",
                                      d["mailbox"].as_str().unwrap_or("your inbox"), d["error"].as_str().unwrap_or("unknown"))),
        "mail.failed" => Some(format!("LinuxAI: an email in {} couldn't be read ({}). The server already marks it read, so look for it there.",
                                      d["mailbox"].as_str().unwrap_or("your inbox"), d["error"].as_str().unwrap_or("unknown"))),
        "plan.failed" => Some(format!("LinuxAI: '{}' failed: {}. I'll look into it.", d["plan"].as_str().unwrap_or(""),
                                      d["error"].as_str().unwrap_or("unknown"))),
        _ => None,
    }
}

pub fn send(text: &str, cmd: &str) -> bool {
    if cmd.trim().is_empty() {
        return false;
    }
    let Ok(mut child) = Command::new("sh").args(["-c", cmd]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

/// Where reach keeps the id of the last event it handled, so a restart of the core (or of reach) loses nothing.
pub fn cursor_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("LINUXAI_REACH_CURSOR") {
        return p.into();
    }
    let state = std::env::var("XDG_STATE_HOME").map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".local/state"));
    state.join("linuxai").join("reach.cursor")
}

fn load_cursor(p: &std::path::Path) -> Option<i64> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

fn save_cursor(p: &std::path::Path, id: i64) {
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, id.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, p);
    }
}

/// A question that was waiting while reach was away is said only if it still waits (it may have been answered).
fn still_waiting(client: &Client, ev: &Value) -> bool {
    if ev["kind"] != "plan.waiting" {
        return true;
    }
    let Some(id) = ev["data"]["plan_id"].as_str() else { return true };
    match client.request("plan", json!({"plan_id": id})) {
        Ok(r) => r["plan"]["status"].as_str().map(|s| s.starts_with("waiting")).unwrap_or(true),
        Err(_) => true,
    }
}

/// Follows the core for good: when the core restarts (its stream ends or the socket goes away) reach reconnects with
/// backoff and picks up after the last event it handled (review 2026-11-30 #6: it used to stop there).
pub fn run(client: Client) -> std::io::Result<()> {
    let cmd = std::env::var("LINUXAI_NOTIFY_CMD").unwrap_or_default();
    let path = cursor_path();
    let mut cursor = load_cursor(&path);
    let mut pause = 1u64;
    loop {
        client.wait_until_up();
        eprintln!("linuxai reach: connected; channel: {}", if cmd.is_empty() { "session only (set LINUXAI_NOTIFY_CMD)" } else { "command" });
        if cursor.is_none() {
            // First start: anything already waiting gets one message, so nothing sits unseen; then what's new.
            let last = client.request("events", json!({"since": 0, "limit": 0})).ok().and_then(|r| r["last"].as_i64());
            if let Ok(r) = client.request("waiting", json!({})) {
                for p in r["plans"].as_array().cloned().unwrap_or_default() {
                    if let Some(t) = message_for(&json!({"kind": "plan.waiting", "data": p})) {
                        send(&t, &cmd);
                    }
                }
            }
            if let Some(last) = last {
                cursor = Some(last);
                save_cursor(&path, last);
            }
        }
        let connected = crate::memory::now();
        match client.follow(cursor) {
            Ok(events) => {
                for ev in events {
                    pause = 1;
                    let caught_up = ev["ts"].as_f64().map(|t| t < connected).unwrap_or(false);
                    if let Some(t) = message_for(&ev).filter(|_| !caught_up || still_waiting(&client, &ev)) {
                        if !send(&t, &cmd) && !cmd.is_empty() {
                            eprintln!("linuxai reach: could not send through LINUXAI_NOTIFY_CMD");
                        }
                    }
                    if let Some(id) = ev["id"].as_i64() {
                        cursor = Some(id);
                        save_cursor(&path, id);
                    }
                }
                eprintln!("linuxai reach: the core went away; reconnecting");
            }
            Err(e) => eprintln!("linuxai reach: couldn't follow the core ({e}); retrying"),
        }
        std::thread::sleep(std::time::Duration::from_secs(pause));
        pause = (pause * 2).min(60);
    }
}
