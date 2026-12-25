//! Training data for a local model: what LinuxAI has already seen and decided, as examples a small open model can be
//! fine-tuned on (the owner's question 2026-12-01: "shouldn't we be building our own local LLM?"; the answer was to
//! fine-tune a small open model on his own work once real data exists, and to collect that data from now on).
//!
//! `linuxai-core export-training --out DIR` asks the core for what it has recorded (`training_data`), reads each
//! email's raw text from the mail organ's folder, and writes JSON Lines files only the owner can read:
//!
//! - `reading_email.jsonl`: an email as the reading model was given it, and the form it filled in. Emails whose facts
//!   were later found wrong (`fact_verdict` contradicted) go to `needs_review.jsonl` instead, not into training.
//! - `human_answers.jsonl`: a question LinuxAI asked and what the human answered (theirs, so always included).
//! - `decisions.jsonl`: a situation (category and its variables), what was decided, and how it turned out.
//! - `manifest.json`: counts, and what was left out and why.
//!
//! Labels made by Claude (the email readings it made, the decisions it recorded) are left out unless asked for with
//! `--include-claude-labels`: Anthropic's terms may restrict using Claude's outputs to train another model, so that's
//! the owner's call. Readings by a local model, and the human's own answers, are always included.
//!
//! Nothing leaves the machine: the files are written where the owner says, and nothing is sent anywhere.

use crate::memory::Memory;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// What the core has recorded that can become examples (the `training_data` op).
pub fn gather(mem: &Memory) -> Value {
    let messages: Vec<Value> = mem
        .objects_query("message", "json_extract(fields, '$.reading') IS NOT NULL", vec![], false, None, |_| true)
        .into_iter()
        .map(|m| {
            let id = m["id"].as_str().unwrap_or("").to_string();
            let (confirmed, contradicted) = mem.verdicts_for_message(&id);
            // Thread metadata for the reviewed-data split (curation.rs); the export files don't carry it.
            let atts: Vec<Value> = m["attachments"].as_array().cloned().unwrap_or_default().iter().filter_map(|a| a["sha256"].as_str().map(|s| json!(s))).collect();
            json!({"id": id, "raw": m["source"]["raw_sha256"], "reading": m["reading"], "received": m["created"],
                   "confirmed": confirmed, "contradicted": contradicted,
                   "source": {"message_id": m["source"]["message_id"], "thread": m["source"]["thread"], "attachments": atts}})
        })
        .collect();
    let answers: Vec<Value> = mem.events_of_kind("plan.answered").into_iter().map(|e| {
        let mut d = e["data"].clone();
        d["at"] = e["ts"].clone();
        d
    }).collect();
    let cases = mem.objects_query("case", "", vec![], false, None, |_| true);
    let reviews = mem.objects_query("training_review", "", vec![], false, None, |_| true);
    // Every email's thread headers and attachments, readable or not: what ties a thread together for the split.
    let links: Vec<Value> = mem.objects_query("message", "", vec![], false, None, |_| true).into_iter().map(|m| {
        let atts: Vec<Value> = m["attachments"].as_array().cloned().unwrap_or_default().iter().filter_map(|a| a["sha256"].as_str().map(|s| json!(s))).collect();
        json!({"id": m["id"], "source": {"message_id": m["source"]["message_id"], "thread": m["source"]["thread"], "attachments": atts}})
    }).collect();
    json!({"ok": true, "messages": messages, "answers": answers, "cases": cases, "reviews": reviews, "links": links})
}

pub struct Opts {
    pub out: PathBuf,
    pub mail_dir: PathBuf,
    pub authserv_id: Option<String>,
    pub include_claude: bool,
}

/// Is this label from a model on this machine (and so free to train on)?
fn local_label(by: &str) -> bool {
    by.starts_with("local:")
}

/// Write the example files from what `gather` returned. Returns the manifest.
pub fn write(data: &Value, o: &Opts) -> Result<Value, String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&o.out).map_err(|e| format!("{}: {e}", o.out.display()))?;
    let open = |name: &str| -> Result<std::fs::File, String> {
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(o.out.join(name))
            .map_err(|e| format!("{name}: {e}"))
    };
    let line = |f: &mut std::fs::File, v: &Value| -> Result<(), String> { writeln!(f, "{v}").map_err(|e| e.to_string()) };

    // Reading email.
    let (mut reading, mut review) = (open("reading_email.jsonl")?, open("needs_review.jsonl")?);
    let (mut n_read, mut n_review, mut skipped_claude, mut missing_raw) = (0, 0, 0, 0);
    for m in data["messages"].as_array().cloned().unwrap_or_default() {
        let by = m["reading"]["by"].as_str().unwrap_or("unknown").to_string();
        if !local_label(&by) && !o.include_claude {
            skipped_claude += 1;
            continue;
        }
        let Some(raw) = m["raw"].as_str().filter(|r| r.chars().all(|c| c.is_ascii_hexdigit()) && !r.is_empty())
            .and_then(|r| std::fs::read(o.mail_dir.join(format!("{r}.eml"))).ok()) else {
            missing_raw += 1;
            continue;
        };
        let Ok(info) = crate::mail::read_message(&raw, o.authserv_id.as_deref()) else {
            missing_raw += 1;
            continue;
        };
        let ex = json!({"message": m["id"], "input": crate::mail::extractor_input(&info), "output": m["reading"]["output"],
                        "labelled_by": by, "facts_confirmed": m["confirmed"], "facts_contradicted": m["contradicted"]});
        if m["contradicted"].as_i64().unwrap_or(0) > 0 {
            line(&mut review, &ex)?;
            n_review += 1;
        } else {
            line(&mut reading, &ex)?;
            n_read += 1;
        }
    }

    // The human's own answers.
    let mut answers = open("human_answers.jsonl")?;
    let mut n_answers = 0;
    for a in data["answers"].as_array().cloned().unwrap_or_default().into_iter().filter(|a| a["by"] == "human") {
        line(&mut answers, &json!({"plan": a["plan"], "input": {"question": a["question"], "why": a["why"], "lean": a["lean"],
            "options": a["opts"], "approval": a["approval"], "outside": a["outside"]}, "output": a["answer"], "at": a["at"],
            "labelled_by": "human"}))?;
        n_answers += 1;
    }

    // Decisions and how they turned out (recorded by the AI, so Claude's labels).
    let mut decisions = open("decisions.jsonl")?;
    let (mut n_cases, mut skipped_cases) = (0, 0);
    for c in data["cases"].as_array().cloned().unwrap_or_default() {
        if !o.include_claude {
            skipped_cases += 1;
            continue;
        }
        let skip = ["id", "type", "handle", "created", "category", "decision", "outcome", "trust", "source", "by"];
        let variables: serde_json::Map<String, Value> = c.as_object().map(|m| m.iter()
            .filter(|(k, _)| !skip.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
        line(&mut decisions, &json!({"case": c["id"], "input": {"category": c["category"], "variables": variables},
            "output": c["decision"], "outcome": c["outcome"], "labelled_by": "claude"}))?;
        n_cases += 1;
    }

    let manifest = json!({
        "made": crate::memory::now(),
        "files": {"reading_email.jsonl": n_read, "needs_review.jsonl": n_review, "human_answers.jsonl": n_answers,
                  "decisions.jsonl": n_cases},
        "left_out": {"claude_labelled_emails": skipped_claude, "claude_labelled_decisions": skipped_cases,
                     "emails_without_their_raw_text": missing_raw},
        "claude_labels_included": o.include_claude,
        "note": "Examples labelled by Claude are left out unless --include-claude-labels: Anthropic's terms may restrict \
                 training another model on Claude's outputs. needs_review.jsonl holds emails whose facts later proved \
                 wrong: correct them before any training. Events are pruned after a while, so export regularly."});
    let mut mf = open("manifest.json")?;
    writeln!(mf, "{}", serde_json::to_string_pretty(&manifest).unwrap_or_default()).map_err(|e| e.to_string())?;
    hand_over(&o.out);
    Ok(manifest)
}

/// Run with sudo (the raw mail is the mail organ's), the files go to the person who ran it, not root.
fn hand_over(dir: &Path) {
    let (Some(uid), Some(gid)) = (std::env::var("SUDO_UID").ok().and_then(|v| v.parse::<u32>().ok()),
                                  std::env::var("SUDO_GID").ok().and_then(|v| v.parse::<u32>().ok())) else { return };
    let paths = std::iter::once(dir.to_path_buf())
        .chain(std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()));
    for p in paths {
        let _ = std::os::unix::fs::chown(&p, Some(uid), Some(gid));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_email(subject: &str, body: &str) -> Vec<u8> {
        format!("From: Dana <dana@hollis-logistics.com>\r\nTo: ops@example.com\r\nSubject: {subject}\r\nDate: Mon, 30 Nov 2026 09:00:00 -0500\r\n\
                 Message-ID: <{subject}@x>\r\nContent-Type: text/plain\r\n\r\n{body}\r\n").into_bytes()
    }

    #[test]
    fn what_linuxai_saw_and_was_told_becomes_examples_kept_on_this_machine() {
        let dir = std::env::temp_dir().join(format!("lx-train-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mail_dir = dir.join("raw");
        let mem = Memory::open(Path::new(":memory:")).unwrap();
        // Three emails: one read by a local model, one by Claude, one by a local model whose facts proved wrong.
        let mut put_mail = |subject: &str, by: &str| -> String {
            let raw = raw_email(subject, &format!("Load {subject}: Dallas to Atlanta, $1,640."));
            let sha = crate::mail::store_raw(&raw, &mail_dir).unwrap();
            mem.put_object("message", None, &json!({"trust": "outside", "source": {"raw_sha256": sha}, "subject": subject,
                "reading": {"by": by, "output": {"category": "load_offer", "summary": format!("{subject} offer")}}}))
        };
        let local = put_mail("L1", "local:qwen3-4b");
        put_mail("C1", "claude-haiku-5-5");
        let wrong = put_mail("L2", "local:qwen3-4b");
        mem.put_object("load_offer", None, &json!({"trust": "outside", "source": {"message": wrong}, "verdict": "contradicted"}));
        mem.put_object("load_offer", None, &json!({"trust": "outside", "source": {"message": local}, "verdict": "confirmed"}));
        // A message without a reading (failed extraction) isn't an example.
        mem.put_object("message", None, &json!({"trust": "outside", "source": {"raw_sha256": "00"}, "subject": "x"}));
        // A question the human answered, one the AI relayed, and a recorded case.
        mem.add_event("plan.answered", &json!({"plan": "counter", "question": "Counter at $1,800?", "opts": ["yes", "no"],
                                               "answer": "no, hold at $1,900", "by": "human"}));
        mem.add_event("plan.answered", &json!({"plan": "x", "question": "q", "answer": "a", "by": "ai"}));
        mem.put_object("case", None, &json!({"category": "freight/negotiate", "broker": "Hollis", "decision": "countered",
                                             "outcome": "accepted", "trust": "outside"}));

        let data = gather(&mem);
        assert_eq!(data["messages"].as_array().unwrap().len(), 3, "{data}");
        let o = Opts { out: dir.join("out"), mail_dir: mail_dir.clone(), authserv_id: None, include_claude: false };
        let m = write(&data, &o).unwrap();
        assert_eq!(m["files"], json!({"reading_email.jsonl": 1, "needs_review.jsonl": 1, "human_answers.jsonl": 1, "decisions.jsonl": 0}), "{m}");
        assert_eq!(m["left_out"]["claude_labelled_emails"], 1);
        assert_eq!(m["left_out"]["claude_labelled_decisions"], 1);
        let read = |f: &str| std::fs::read_to_string(o.out.join(f)).unwrap();
        let ex: Value = serde_json::from_str(read("reading_email.jsonl").lines().next().unwrap()).unwrap();
        assert_eq!(ex["input"]["subject"], "L1");
        assert!(ex["input"]["text"].as_str().unwrap().contains("Dallas to Atlanta"), "the text the model was given: {ex}");
        assert_eq!((ex["output"]["summary"].as_str(), ex["labelled_by"].as_str()), (Some("L1 offer"), Some("local:qwen3-4b")));
        assert!(read("needs_review.jsonl").contains("\"L2\""), "facts proved wrong: held back for review");
        let a: Value = serde_json::from_str(read("human_answers.jsonl").trim()).unwrap();
        assert_eq!((a["input"]["question"].as_str(), a["output"].as_str()), (Some("Counter at $1,800?"), Some("no, hold at $1,900")));
        // Only the owner can read them.
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&o.out).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(o.out.join("reading_email.jsonl")).unwrap().permissions().mode() & 0o777, 0o600);

        // Asked for, Claude's labels are included too.
        let o2 = Opts { include_claude: true, out: dir.join("out2"), ..o };
        let m = write(&data, &o2).unwrap();
        assert_eq!((m["files"]["reading_email.jsonl"].as_i64(), m["files"]["decisions.jsonl"].as_i64()), (Some(2), Some(1)));
        let d: Value = serde_json::from_str(std::fs::read_to_string(o2.out.join("decisions.jsonl")).unwrap().trim()).unwrap();
        assert_eq!((d["input"]["variables"]["broker"].as_str(), d["output"].as_str(), d["outcome"].as_str()),
                   (Some("Hollis"), Some("countered"), Some("accepted")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
