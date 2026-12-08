//! Reviewed training data: the separate, explicit step between the raw export and anything a model could be taught.
//!
//! The raw export (`linuxai-core export-training`, training.rs) is a review queue, not ground truth: a row whose facts
//! nobody contradicted is not a row anybody confirmed, and a human's answer to one question isn't approval of a whole
//! extraction. So nothing is promoted from it without this step:
//!
//! 1. `linuxai-core training review-template --export DIR` lists, for each exported email, every critical field of
//!    the reading (category, contradictions, and each load's, payment's and appointment's key fields) as `pending`.
//! 2. The human marks each one `confirmed`, `corrected` (with the right value and a verbatim quote from the email
//!    that shows it), `unknown` (the email doesn't say) or `not_applicable` (a whole item that shouldn't exist, or a
//!    field that doesn't apply), and sets `complete: true` to attest nothing critical is missing.
//! 3. `linuxai-core training review-submit FILE` records the reviews in the core (`training_review`), stamped with who
//!    submitted them (the kernel's word, SO_PEERCRED) and when; the AI's own account can't submit one. History is kept.
//! 4. `linuxai-core training curate --export DIR --out DIR --manifest FILE` promotes only rows whose every critical
//!    field was reviewed, whose corrections are verified against the email's own text, whose contradictions were
//!    resolved by a verified correction, and whose provenance is known. Everything else is held out, with the reason.
//!    The export folder is read, never written: its files are hashed before and after.
//! 5. Promoted rows are split into train and test by whole thread or load (message ids and thread headers, load and
//!    invoice references, duplicate or quoted text, shared attachments), never by single message, against a frozen
//!    manifest: a group keeps its split for good; a row that would join groups in both splits is held out.

use crate::memory::Memory;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// The fields of a reading that must each be reviewed before the row may teach a model.
pub const LOAD_FIELDS: &[&str] = &["reference", "origin", "destination", "pickup", "delivery", "equipment", "weight_lb",
                                   "rate_cents", "rate_per_mile_cents"];
pub const MONEY_FIELDS: &[&str] = &["amount_cents", "direction", "reference"];
pub const SCHEDULE_FIELDS: &[&str] = &["title", "start", "end"];
const STATUSES: &[&str] = &["pending", "confirmed", "corrected", "unknown", "not_applicable"];

/// Every critical field path of a reading: `category`, `self_contradictions`, `loads[0].rate_cents`, ...
pub fn critical_paths(form: &Value) -> Vec<String> {
    let mut out = vec!["category".to_string(), "self_contradictions".to_string()];
    for (list, fields) in [("loads", LOAD_FIELDS), ("money", MONEY_FIELDS), ("schedule", SCHEDULE_FIELDS)] {
        for i in 0..form[list].as_array().map(Vec::len).unwrap_or(0) {
            out.extend(fields.iter().map(|f| format!("{list}[{i}].{f}")));
        }
    }
    out
}

/// A path's steps: `loads[1].rate_cents` -> [("loads", Some(1)), ("rate_cents", None)].
fn steps(path: &str) -> Option<Vec<(String, Option<usize>)>> {
    path.split('.').map(|seg| match seg.split_once('[') {
        Some((name, rest)) => rest.strip_suffix(']').and_then(|n| n.parse().ok()).map(|i| (name.to_string(), Some(i))),
        None => Some((seg.to_string(), None)),
    }).filter(|s| s.as_ref().map(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).unwrap_or(false))
      .collect()
}

pub fn get<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = v;
    for (name, idx) in steps(path)? {
        cur = cur.get(&name)?;
        if let Some(i) = idx {
            cur = cur.get(i)?;
        }
    }
    Some(cur)
}

fn set(v: &mut Value, path: &str, val: Value) -> Result<(), String> {
    let st = steps(path).ok_or_else(|| format!("bad field path {path:?}"))?;
    set_at(v, &st, val, path)
}

fn set_at(cur: &mut Value, st: &[(String, Option<usize>)], val: Value, path: &str) -> Result<(), String> {
    let Some(((name, idx), rest)) = st.split_first() else {
        *cur = val;
        return Ok(());
    };
    if !cur.is_object() {
        *cur = json!({});
    }
    let slot = cur.as_object_mut().unwrap().entry(name.clone()).or_insert(Value::Null);
    match idx {
        None => set_at(slot, rest, val, path),
        Some(i) => {
            if !slot.is_array() {
                *slot = json!([]);
            }
            let arr = slot.as_array_mut().unwrap();
            if *i > arr.len() {
                return Err(format!("{path}: item {i} skips item {}", arr.len()));
            }
            if *i == arr.len() {
                arr.push(json!({}));
            }
            set_at(&mut arr[*i], rest, val, path)
        }
    }
}

/// The row's identity: what a review is bound to. A re-export of the same email with the same reading has the same one.
pub fn row_sha(row: &Value) -> String {
    sha256_hex(json!({"message": row["message"], "input": row["input"], "output": row["output"]}).to_string().as_bytes())
}

fn norm(s: &str) -> String {
    s.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

fn digits(s: &str) -> String {
    s.chars().filter(char::is_ascii_digit).collect()
}

/// Does a correction stand on the email itself? The quote must be in the email, verbatim (spacing and case aside), and
/// carry the corrected value: the amount's digits, the number, or the words of a place or reference. Dates, times,
/// directions and contradictions are judged by the human, but still need their quote.
fn verified(path: &str, value: &Value, quote: &Value, haystack: &str) -> Result<(), String> {
    let q = quote.as_str().map(str::trim).filter(|q| q.len() >= 3).ok_or("no quote from the email")?;
    if !norm(haystack).contains(&norm(q)) {
        return Err(format!("the quote {q:?} isn't in the email"));
    }
    let leaf = path.rsplit('.').next().unwrap_or(path);
    let qd = digits(q);
    match value {
        Value::Number(n) => {
            let n = n.as_i64().ok_or("not a whole number")?;
            let ok = if leaf.ends_with("_cents") {
                qd.contains(&n.to_string()) || (n % 100 == 0 && qd.contains(&(n / 100).to_string()))
            } else {
                qd.contains(&n.to_string())
            };
            if !ok {
                return Err(format!("the quote doesn't state {n}"));
            }
        }
        Value::String(s) if ["pickup", "delivery", "start", "end", "direction", "title"].contains(&leaf) => {
            if s.trim().is_empty() {
                return Err("empty value".into());
            }
        }
        Value::String(s) => {
            let nq = norm(q);
            let words: Vec<String> = norm(s).split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() >= 2).map(String::from).collect();
            if words.is_empty() || !words.iter().all(|w| nq.contains(w.as_str())) {
                return Err(format!("the quote doesn't state {s:?}"));
            }
        }
        Value::Array(_) => {}
        _ => return Err("a correction needs a value".into()),
    }
    Ok(())
}

// ---- the review record, in the core -------------------------------------------------------------------------------

fn user_name(uid: u32) -> Option<String> {
    std::fs::read_to_string("/etc/passwd").ok()?.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.get(2) == Some(&uid.to_string().as_str())).then(|| f[0].to_string())
    })
}

/// `training_review`: one human review of one exported row, as submitted. The caller is the human's side (the core
/// refuses the AI's own account before this); who it was comes from the socket, never from the request.
pub fn record_review(mem: &Memory, req: &Value) -> Value {
    let r = &req["review"];
    let err = |e: String| json!({"ok": false, "error": e});
    let Some(message) = r["message"].as_str().filter(|m| !m.is_empty()) else { return err("review.message is required".into()) };
    let Some(row) = r["row_sha256"].as_str().filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())) else {
        return err("review.row_sha256 (from the template) is required".into());
    };
    let Some(fields) = r["fields"].as_object() else { return err("review.fields is required".into()) };
    for (path, f) in fields {
        if steps(path).is_none() {
            return err(format!("bad field path {path:?}"));
        }
        let status = f["status"].as_str().unwrap_or("");
        if !STATUSES.contains(&status) {
            return err(format!("{path}: status must be one of {}", STATUSES.join(", ")));
        }
    }
    let reviewer = match req["_peer_uid"].as_u64() {
        Some(uid) => json!({"kind": "human", "uid": uid, "name": user_name(uid as u32)}),
        None => json!({"kind": "human", "uid": null, "name": "in-process"}),
    };
    let id = mem.put_object("training_review", Some(message), &json!({
        "message": message, "row_sha256": row, "fields": fields, "complete": r["complete"] == true,
        "note": r["note"], "reviewer": reviewer, "at": crate::memory::now()}));
    json!({"ok": true, "id": id})
}

// ---- template ------------------------------------------------------------------------------------------------------

pub fn read_rows(export: &Path) -> Result<Vec<(Value, bool)>, String> {
    let mut out = vec![];
    for (file, contradicted) in [("reading_email.jsonl", false), ("needs_review.jsonl", true)] {
        let p = export.join(file);
        let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
            let v: Value = serde_json::from_str(line).map_err(|e| format!("{file} line {}: {e}", n + 1))?;
            out.push((v, contradicted));
        }
    }
    Ok(out)
}

pub fn review_template(export: &Path) -> Result<Vec<Value>, String> {
    Ok(read_rows(export)?.into_iter().map(|(row, contradicted)| {
        let fields: Map<String, Value> = critical_paths(&row["output"]).into_iter().map(|p| {
            let model = get(&row["output"], &p).cloned().unwrap_or(Value::Null);
            (p, json!({"model": model, "status": "pending", "value": null, "quote": null, "note": null}))
        }).collect();
        json!({"message": row["message"], "row_sha256": row_sha(&row), "labelled_by": row["labelled_by"],
               "facts_contradicted": row["facts_contradicted"], "in_needs_review": contradicted,
               "subject": row["input"]["subject"], "complete": false, "fields": fields,
               "how": "For each field set status: confirmed | corrected (value + a verbatim quote from the email) | unknown \
                       (the email doesn't say) | not_applicable (a whole item like loads[1] that shouldn't exist). Add paths \
                       for anything the reading missed (e.g. loads[1].rate_cents). Set complete: true only when nothing \
                       critical is missing."})
    }).collect())
}

// ---- curation ------------------------------------------------------------------------------------------------------

pub struct CurateOpts {
    pub export: PathBuf,
    pub out: PathBuf,
    pub manifest: PathBuf,
    pub test_fraction: f64,
    pub include_claude: bool,
}

fn hash_dir(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten() {
        if e.path().is_file() {
            let b = std::fs::read(e.path()).map_err(|x| x.to_string())?;
            out.insert(e.file_name().to_string_lossy().to_string(), sha256_hex(&b));
        }
    }
    Ok(out)
}

/// Promote one row, or say why not. Returns the reviewed row (the reading with the human's corrections applied).
pub fn decide(row: &Value, contradicted_file: bool, review: Option<&Value>, include_claude: bool) -> Result<Value, Vec<String>> {
    let mut why = vec![];
    let by = row["labelled_by"].as_str().unwrap_or("");
    if by.is_empty() || by == "unknown" {
        why.push("unknown provenance: no record of which model made the reading".to_string());
    } else if !by.starts_with("local:") && !include_claude {
        why.push(format!("labelled by {by}: Claude's labels need --include-claude-labels (the owner's call)"));
    }
    let contradicted = match row["facts_contradicted"].as_i64() {
        Some(n) => n > 0 || contradicted_file,
        None => {
            why.push("verdict status missing: can't tell whether its facts were contradicted".to_string());
            true
        }
    };
    let text = row["input"]["text"].as_str().unwrap_or("");
    if text.is_empty() {
        why.push("the email's text is missing".to_string());
    }
    let Some(r) = review else {
        why.push("no human review".to_string());
        return Err(why);
    };
    if r["reviewer"]["kind"] != "human" {
        why.push("the review isn't recorded as the human's".to_string());
    }
    if r["row_sha256"].as_str() != Some(row_sha(row).as_str()) {
        why.push("the review is for a different version of this row (re-review it)".to_string());
        return Err(why);
    }
    let haystack = format!("{}\n{}", row["input"]["subject"].as_str().unwrap_or(""), text);
    let model = &row["output"];
    let mut target = model.clone();
    let fields = r["fields"].as_object().cloned().unwrap_or_default();
    let (mut corrected_facts, mut removals) = (0, vec![]);
    for (path, f) in &fields {
        let status = f["status"].as_str().unwrap_or("pending");
        let had = get(model, path).cloned().unwrap_or(Value::Null);
        let item = path.ends_with(']');
        match status {
            "pending" => why.push(format!("{path}: not reviewed yet")),
            "confirmed" => {
                if item {
                    continue;
                }
                if had.is_null() {
                    why.push(format!("{path}: nothing to confirm; say unknown or not_applicable, or correct it"));
                } else if !f["value"].is_null() && f["value"] != had {
                    why.push(format!("{path}: confirmed, but the value given differs from the reading (mark it corrected)"));
                }
            }
            "corrected" => {
                let v = &f["value"];
                if v.is_null() {
                    why.push(format!("{path}: corrected to nothing (mark it unknown or not_applicable)"));
                } else if *v == had {
                    why.push(format!("{path}: marked corrected but the value is unchanged"));
                } else if path == "category" {
                    if f["note"].as_str().map(str::trim).unwrap_or("").is_empty() {
                        why.push("category: a corrected category needs a note saying why".to_string());
                    } else if let Err(e) = set(&mut target, path, v.clone()) {
                        why.push(e);
                    }
                } else {
                    match verified(path, v, &f["quote"], &haystack) {
                        Ok(()) => match set(&mut target, path, v.clone()) {
                            Ok(()) => corrected_facts += 1,
                            Err(e) => why.push(e),
                        },
                        Err(e) => why.push(format!("{path}: correction not verified ({e})")),
                    }
                }
            }
            "unknown" | "not_applicable" => {
                if path == "category" {
                    why.push("category: must be decided, not unknown".to_string());
                } else if item {
                    if status == "not_applicable" {
                        removals.push(path.clone());
                        if !had.is_null() {
                            corrected_facts += 1; // an invented item, removed: a correction
                        }
                    } else {
                        why.push(format!("{path}: a whole item can be not_applicable, not unknown"));
                    }
                } else {
                    let empty = if path == "self_contradictions" { json!([]) } else { Value::Null };
                    if let Err(e) = set(&mut target, path, empty) {
                        why.push(e);
                    }
                }
            }
            other => why.push(format!("{path}: unknown status {other:?}")),
        }
    }
    // Completeness: every critical field of the reading as reviewed (corrections and added items included, before
    // removals shift any index) was reviewed, apart from items removed whole; and the human attests nothing's missing.
    for p in critical_paths(&target) {
        let item_of = p.split('.').next().unwrap_or("");
        if !removals.iter().any(|r| r == item_of) && !fields.get(&p).map(|f| f["status"] != "pending").unwrap_or(false) {
            why.push(format!("{p}: not reviewed"));
        }
    }
    // Items marked not_applicable go, highest index first so the others keep theirs.
    removals.sort_by(|a, b| b.cmp(a));
    for p in &removals {
        if let Some((list, idx)) = p.rsplit_once('[').and_then(|(l, i)| i.strip_suffix(']').and_then(|i| i.parse::<usize>().ok()).map(|i| (l, i))) {
            if let Some(arr) = get_mut(&mut target, list).and_then(Value::as_array_mut) {
                if idx < arr.len() {
                    arr.remove(idx);
                }
            }
        }
    }
    if r["complete"] != true {
        why.push("the review isn't marked complete (no attestation that nothing critical is missing)".to_string());
    }
    if contradicted && corrected_facts == 0 {
        why.push("contradiction unresolved: a fact was contradicted, so the row needs a verified correction, \
                  not just a cleared flag".to_string());
    }
    if !why.is_empty() {
        return Err(why);
    }
    Ok(json!({"message": row["message"], "row_sha256": row_sha(row), "input": row["input"], "output": target,
              "labelled_by": format!("human-reviewed:{by}"), "model_output": model,
              "review": {"id": r["id"], "reviewer": r["reviewer"], "at": r["at"], "fields": fields}}))
}

fn get_mut<'a>(v: &'a mut Value, path: &str) -> Option<&'a mut Value> {
    let mut cur = v;
    for (name, idx) in steps(path)? {
        cur = cur.get_mut(&name)?;
        if let Some(i) = idx {
            cur = cur.get_mut(i)?;
        }
    }
    Some(cur)
}

// ---- grouping and the frozen split ---------------------------------------------------------------------------------

/// What ties rows together: they go to the same split or not at all.
pub struct Item {
    pub message: String,
    pub row_sha256: String,
    pub keys: BTreeSet<String>,
    body: String,
    quoted: String,
}

fn quote_split(text: &str) -> (String, String) {
    let (mut body, mut quoted, mut in_quote) = (vec![], vec![], false);
    let head = regex::Regex::new(r"(?i)^\s*(-{2,}\s*(original message|forwarded message)|on .{3,200} wrote:\s*$|begin forwarded message)").unwrap();
    for line in text.lines() {
        if head.is_match(line) {
            in_quote = true;
            continue;
        }
        let t = line.trim_start();
        if t.starts_with('>') {
            quoted.push(t.trim_start_matches(['>', ' ']).to_string());
        } else if in_quote {
            quoted.push(line.to_string());
        } else {
            body.push(line.to_string());
        }
    }
    let clean = |v: Vec<String>| norm(&v.join(" ").chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect::<String>());
    (clean(body), clean(quoted))
}

fn reference_key(r: &str) -> Option<String> {
    let k: String = r.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_uppercase();
    (k.len() >= 3).then(|| format!("ref:{k}"))
}

pub fn item(row: &Value, source: &Value) -> Item {
    let mut keys = BTreeSet::new();
    let message = row["message"].as_str().unwrap_or("").to_string();
    keys.insert(format!("row:{message}"));
    // Message ids, from the message's own header and its thread headers (In-Reply-To, References), with or without
    // angle brackets, however many.
    for h in [&source["message_id"], &source["thread"]] {
        for tok in h.as_str().unwrap_or("").split(|c: char| c.is_whitespace() || c == ',') {
            let id = tok.trim().trim_matches(['<', '>']).to_lowercase();
            if id.contains('@') && id.len() >= 3 {
                keys.insert(format!("msgid:{id}"));
            }
        }
    }
    for out in [&row["output"], &row["model_output"]] {
        for (list, field) in [("loads", "reference"), ("money", "reference")] {
            for x in out[list].as_array().cloned().unwrap_or_default() {
                if let Some(k) = x[field].as_str().and_then(reference_key) {
                    keys.insert(k);
                }
            }
        }
    }
    for a in source["attachments"].as_array().cloned().unwrap_or_default() {
        if let Some(s) = a["sha256"].as_str().or(a.as_str()) {
            keys.insert(format!("att:{s}"));
        }
    }
    let text = format!("{}\n{}", row["input"]["subject"].as_str().unwrap_or(""), row["input"]["text"].as_str().unwrap_or(""));
    let (body, quoted) = quote_split(row["input"]["text"].as_str().unwrap_or(""));
    if body.len() >= 40 {
        keys.insert(format!("body:{}", &sha256_hex(body.as_bytes())[..32]));
    }
    let _ = text;
    Item { message, row_sha256: row_sha(row), keys, body, quoted }
}

/// Union-find groups over shared keys and quoted or duplicated text.
pub fn groups(items: &[Item]) -> Vec<Vec<usize>> {
    let mut parent: Vec<usize> = (0..items.len()).collect();
    fn find(p: &mut Vec<usize>, i: usize) -> usize {
        if p[i] != i {
            let r = find(p, p[i]);
            p[i] = r;
        }
        p[i]
    }
    let mut by_key: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, it) in items.iter().enumerate() {
        for k in &it.keys {
            match by_key.get(k.as_str()) {
                Some(&j) => {
                    let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                    parent[a] = b;
                }
                None => {
                    by_key.insert(k, i);
                }
            }
        }
    }
    for i in 0..items.len() {
        for j in 0..items.len() {
            if i != j && items[j].body.len() >= 40 && !items[i].quoted.is_empty() && items[i].quoted.contains(&items[j].body) {
                let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                parent[a] = b;
            }
        }
    }
    let mut out: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..items.len() {
        let r = find(&mut parent, i);
        out.entry(r).or_default().push(i);
    }
    out.into_values().collect()
}

pub fn load_manifest(p: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(p) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({"version": 1, "groups": []})),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// Assign each item a split (or a reason it can't have one), keeping every frozen group in its split. New groups are
/// added to the manifest; `all_test` freezes them all as test (an evaluation set).
pub fn assign(items: &[Item], manifest: &mut Value, test_fraction: f64, all_test: bool) -> Vec<Result<String, String>> {
    let mut result: Vec<Result<String, String>> = vec![Err("unassigned".into()); items.len()];
    for g in groups(items) {
        let keys: BTreeSet<&String> = g.iter().flat_map(|&i| items[i].keys.iter()).collect();
        let frozen = manifest["groups"].as_array().cloned().unwrap_or_default();
        let hits: Vec<usize> = frozen.iter().enumerate().filter(|(_, fg)| {
            fg["keys"].as_array().map(|ks| ks.iter().any(|k| k.as_str().map(|k| keys.iter().any(|x| x.as_str() == k)).unwrap_or(false))).unwrap_or(false)
        }).map(|(n, _)| n).collect();
        let splits: BTreeSet<String> = hits.iter().filter_map(|&n| frozen[n]["split"].as_str().map(String::from)).collect();
        if splits.len() > 1 {
            let names: Vec<String> = hits.iter().filter_map(|&n| frozen[n]["id"].as_str().map(String::from)).collect();
            for &i in &g {
                result[i] = Err(format!("would leak across splits: it ties groups {} in both train and test", names.join(", ")));
            }
            continue;
        }
        let members: Vec<Value> = g.iter().map(|&i| json!({"message": items[i].message, "row_sha256": items[i].row_sha256})).collect();
        let split = match hits.first() {
            Some(&n) => {
                let fg = &mut manifest["groups"][n];
                let mut ks: BTreeSet<String> = fg["keys"].as_array().cloned().unwrap_or_default().iter().filter_map(|k| k.as_str().map(String::from)).collect();
                ks.extend(keys.iter().map(|k| k.to_string()));
                fg["keys"] = json!(ks);
                let mut ms = fg["members"].as_array().cloned().unwrap_or_default();
                for m in members {
                    if !ms.contains(&m) {
                        ms.push(m);
                    }
                }
                fg["members"] = json!(ms);
                fg["split"].as_str().unwrap_or("test").to_string()
            }
            None => {
                let first = keys.iter().next().map(|k| k.to_string()).unwrap_or_default();
                let h = sha256_hex(first.as_bytes());
                let bucket = u64::from_str_radix(&h[..8], 16).unwrap_or(0) as f64 / u32::MAX as f64;
                let split = if all_test || bucket < test_fraction { "test" } else { "train" };
                if let Some(arr) = manifest["groups"].as_array_mut() {
                    arr.push(json!({"id": format!("g-{}", &h[..12]), "split": split, "keys": keys, "members": members}));
                }
                split.to_string()
            }
        };
        for &i in &g {
            result[i] = Ok(split.clone());
        }
    }
    result
}

fn write_atomic(p: &Path, text: &str) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = p.with_extension("tmp");
    {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::io::Write::write_all(&mut f, text.as_bytes()).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, p).map_err(|e| format!("{}: {e}", p.display()))
}

/// A path made absolute through its nearest existing ancestor, symlinks resolved (it may not exist yet).
fn resolved(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
    let mut rest = vec![];
    let mut cur = abs.as_path();
    loop {
        if let Ok(c) = cur.canonicalize() {
            return rest.iter().rev().fold(c, |acc: PathBuf, part| acc.join(part));
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                cur = parent;
            }
            _ => return abs,
        }
    }
}

fn inside(a: &Path, b: &Path) -> bool {
    let (a, b) = (resolved(a), resolved(b));
    a == b || a.starts_with(&b)
}

/// The curation step. `data` is the core's `training_data` (reviews and each message's thread metadata).
pub fn curate(data: &Value, o: &CurateOpts) -> Result<Value, String> {
    use std::os::unix::fs::DirBuilderExt;
    // Checked before anything is created: the export folder is never written, not even an empty folder.
    if inside(&o.out, &o.export) || inside(&o.export, &o.out) {
        return Err("the reviewed output must be outside the export folder (the export is never written)".into());
    }
    if inside(&o.manifest, &o.export) {
        return Err("the split manifest must be outside the export folder".into());
    }
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&o.out).map_err(|e| format!("{}: {e}", o.out.display()))?;
    let before = hash_dir(&o.export)?;
    let rows = read_rows(&o.export)?;
    // The latest review of each message wins; earlier ones stay in the core's history.
    let mut reviews: BTreeMap<String, Value> = BTreeMap::new();
    let mut history: BTreeMap<String, usize> = BTreeMap::new();
    for r in data["reviews"].as_array().cloned().unwrap_or_default() {
        let m = r["message"].as_str().unwrap_or("").to_string();
        *history.entry(m.clone()).or_default() += 1;
        if reviews.get(&m).map(|old| old["at"].as_f64() <= r["at"].as_f64()).unwrap_or(true) {
            reviews.insert(m, r);
        }
    }
    let sources: BTreeMap<String, Value> = data["messages"].as_array().cloned().unwrap_or_default().into_iter()
        .filter_map(|m| m["id"].as_str().map(|id| (id.to_string(), m["source"].clone()))).collect();

    let (mut promoted, mut held): (Vec<Value>, Vec<Value>) = (vec![], vec![]);
    for (row, in_review_file) in &rows {
        let m = row["message"].as_str().unwrap_or("");
        match decide(row, *in_review_file, reviews.get(m), o.include_claude) {
            Ok(r) => promoted.push(r),
            Err(why) => held.push(json!({"message": m, "row_sha256": row_sha(row), "labelled_by": row["labelled_by"],
                                         "reasons": why, "reviews_recorded": history.get(m).copied().unwrap_or(0)})),
        }
    }
    // Split by whole thread or load, against the frozen manifest.
    let mut manifest = load_manifest(&o.manifest)?;
    let items: Vec<Item> = promoted.iter().map(|r| item(r, sources.get(r["message"].as_str().unwrap_or("")).unwrap_or(&Value::Null))).collect();
    let splits = assign(&items, &mut manifest, o.test_fraction, false);
    let (mut train, mut test) = (String::new(), String::new());
    for (r, s) in promoted.iter().zip(&splits) {
        match s {
            Ok(s) if s == "train" => train.push_str(&format!("{r}\n")),
            Ok(_) => test.push_str(&format!("{r}\n")),
            Err(e) => held.push(json!({"message": r["message"], "row_sha256": r["row_sha256"], "labelled_by": r["labelled_by"],
                                       "reasons": [e]})),
        }
    }
    let held_text: String = held.iter().map(|h| format!("{h}\n")).collect();
    write_atomic(&o.out.join("train.jsonl"), &train)?;
    write_atomic(&o.out.join("test.jsonl"), &test)?;
    write_atomic(&o.out.join("held_out.jsonl"), &held_text)?;
    manifest["rule"] = json!("whole threads and loads: message ids and thread headers, load and payment references, \
                              duplicate or quoted text, shared attachments; a group keeps its split for good");
    manifest["test_fraction"] = json!(o.test_fraction);
    write_atomic(&o.manifest, &serde_json::to_string_pretty(&manifest).unwrap_or_default())?;
    let after = hash_dir(&o.export)?;
    if after != before {
        return Err("the export folder changed while curating; nothing it holds may be trusted".into());
    }
    let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
    for h in &held {
        for r in h["reasons"].as_array().cloned().unwrap_or_default() {
            let s = r.as_str().unwrap_or("");
            let key = s.split_once(": ").filter(|(p, _)| p.contains('[') || *p == "category" || *p == "self_contradictions")
                .map(|(_, rest)| rest).unwrap_or(s);
            let key: String = key.split(" (").next().unwrap_or(key).to_string();
            *reasons.entry(key).or_default() += 1;
        }
    }
    let count = |t: &str| t.lines().count();
    let report = json!({"made": crate::memory::now(), "export": o.export, "export_files_sha256": before, "export_unchanged": true,
        "rows": rows.len(), "train": count(&train), "test": count(&test), "held_out": held.len(), "held_out_reasons": reasons,
        "manifest": o.manifest, "claude_labels_included": o.include_claude,
        "note": "Only rows whose every critical field a human reviewed, with verified corrections and known provenance, \
                 are here. The raw export is a review queue, never training data on its own."});
    write_atomic(&o.out.join("curation_manifest.json"), &serde_json::to_string_pretty(&report).unwrap_or_default())?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(msg: &str, text: &str, output: Value, by: &str, contradicted: i64) -> Value {
        json!({"message": msg, "input": {"subject": "Load AX-3101", "text": text}, "output": output, "labelled_by": by,
               "facts_confirmed": 0, "facts_contradicted": contradicted})
    }

    fn review_all(r: &Value, status: &str) -> Value {
        // Empty fields are explicitly unknown: there's nothing in them to confirm.
        let fields: Map<String, Value> = critical_paths(&r["output"]).into_iter().map(|p| {
            let st = if get(&r["output"], &p).map(Value::is_null).unwrap_or(true) { "unknown" } else { status };
            (p, json!({"status": st}))
        }).collect();
        json!({"message": r["message"], "row_sha256": row_sha(r), "fields": fields, "complete": true, "reviewer": {"kind": "human"}})
    }

    #[test]
    fn only_fully_reviewed_rows_with_verified_corrections_are_promoted() {
        let text = "We can do $2,050 on AX-3101 from Dallas, TX to Memphis, TN. That replaces the $1,900 quote.";
        let out = json!({"category": "load_offer", "self_contradictions": [],
                         "loads": [{"reference": "AX-3101", "origin": "Dallas, TX", "destination": "Memphis, TN", "rate_cents": 190000}]});
        let r = row("m1", text, out.clone(), "local:qwen3-4b", 0);
        // No review, zero verdicts: held (a row nobody contradicted isn't a row anybody confirmed).
        assert!(decide(&r, false, None, false).unwrap_err().iter().any(|w| w == "no human review"));
        // Partial review: held, naming what's missing.
        let mut partial = review_all(&r, "confirmed");
        partial["fields"].as_object_mut().unwrap().remove("loads[0].rate_cents");
        let why = decide(&r, false, Some(&partial), false).unwrap_err();
        assert!(why.iter().any(|w| w.starts_with("loads[0].rate_cents: not reviewed")), "{why:?}");
        // Not attested complete: held.
        let mut open = review_all(&r, "confirmed");
        open["complete"] = json!(false);
        assert!(decide(&r, false, Some(&open), false).unwrap_err().iter().any(|w| w.contains("isn't marked complete")));
        // A correction without a quote, or with a quote the email doesn't contain, or one that doesn't state the value: held.
        for (quote, expect) in [(Value::Null, "no quote"), (json!("We can do $2,100"), "isn't in the email"),
                                (json!("That replaces the $1,900 quote"), "doesn't state 205000")] {
            let mut rv = review_all(&r, "confirmed");
            rv["fields"]["loads[0].rate_cents"] = json!({"status": "corrected", "value": 205000, "quote": quote});
            let why = decide(&r, false, Some(&rv), false).unwrap_err();
            assert!(why.iter().any(|w| w.contains(expect)), "{expect}: {why:?}");
        }
        // A verified correction is applied; unknown fields become null; the trail is kept.
        let mut rv = review_all(&r, "confirmed");
        rv["fields"]["loads[0].rate_cents"] = json!({"status": "corrected", "value": 205000, "quote": "we can do $2,050 on AX-3101"});
        rv["fields"]["loads[0].pickup"] = json!({"status": "unknown"});
        let ok = decide(&r, false, Some(&rv), false).unwrap();
        assert_eq!(ok["output"]["loads"][0]["rate_cents"], 205000);
        assert_eq!(ok["model_output"]["loads"][0]["rate_cents"], 190000);
        assert_eq!(ok["labelled_by"], "human-reviewed:local:qwen3-4b");
        // An invented second load removed whole, and a missed payment added with its fields reviewed: both count.
        let mut two = out.clone();
        two["loads"].as_array_mut().unwrap().push(json!({"reference": "ZZ-1", "origin": "Nowhere"}));
        let r2 = row("m9", text, two, "local:qwen3-4b", 0);
        let mut rv2 = review_all(&r2, "confirmed");
        let f = rv2["fields"].as_object_mut().unwrap();
        f.retain(|k, _| !k.starts_with("loads[1]."));
        f.insert("loads[1]".into(), json!({"status": "not_applicable"}));
        f.insert("money[0].amount_cents".into(), json!({"status": "corrected", "value": 205000, "quote": "We can do $2,050"}));
        f.insert("money[0].direction".into(), json!({"status": "corrected", "value": "offered_to_us", "quote": "We can do $2,050"}));
        let why = decide(&r2, false, Some(&rv2), false).unwrap_err();
        assert_eq!(why, vec!["money[0].reference: not reviewed".to_string()], "the added item's every field is reviewed too");
        rv2["fields"]["money[0].reference"] = json!({"status": "corrected", "value": "AX-3101", "quote": "$2,050 on AX-3101"});
        let ok2 = decide(&r2, false, Some(&rv2), false).unwrap();
        assert_eq!(ok2["output"]["loads"].as_array().unwrap().len(), 1);
        assert_eq!(ok2["output"]["money"][0]["amount_cents"], 205000);
        // A stale review (the row changed since) is held.
        let mut other = r.clone();
        other["output"]["loads"][0]["rate_cents"] = json!(195000);
        assert!(decide(&other, false, Some(&rv), false).unwrap_err().iter().any(|w| w.contains("different version")));
        // Unknown provenance, and Claude's labels without the flag: held.
        let anon = row("m2", text, out.clone(), "unknown", 0);
        assert!(decide(&anon, false, Some(&review_all(&anon, "confirmed")), false).unwrap_err().iter().any(|w| w.contains("unknown provenance")));
        let claude = row("m3", text, out.clone(), "claude-haiku-5-5", 0);
        assert!(decide(&claude, false, Some(&review_all(&claude, "confirmed")), false).is_err());
        assert!(decide(&claude, false, Some(&review_all(&claude, "confirmed")), true).is_ok());
    }

    #[test]
    fn a_contradicted_row_needs_a_verified_correction_not_a_cleared_flag() {
        let text = "Rate confirmation RC-5150, Laredo TX to Midway IL. Total carrier pay: $2,450.00.";
        let out = json!({"category": "rate_confirmation", "self_contradictions": [],
                         "loads": [{"reference": "RC-5150", "origin": "Laredo TX", "destination": "Midway IL", "rate_cents": 260000}]});
        let r = row("m1", text, out, "local:qwen3-4b", 1);
        let why = decide(&r, true, Some(&review_all(&r, "confirmed")), false).unwrap_err();
        assert!(why.iter().any(|w| w.starts_with("contradiction unresolved")), "{why:?}");
        let mut rv = review_all(&r, "confirmed");
        rv["fields"]["loads[0].rate_cents"] = json!({"status": "corrected", "value": 245000, "quote": "Total carrier pay: $2,450.00"});
        assert_eq!(decide(&r, true, Some(&rv), false).unwrap()["output"]["loads"][0]["rate_cents"], 245000);
        // Missing verdict status: can't be promoted on a confirmation alone either.
        let mut unknown_verdict = r.clone();
        unknown_verdict.as_object_mut().unwrap().remove("facts_contradicted");
        let rv2 = review_all(&unknown_verdict, "confirmed");
        assert!(decide(&unknown_verdict, false, Some(&rv2), false).unwrap_err().iter().any(|w| w.contains("verdict status missing")));
    }

    #[test]
    fn threads_loads_and_quoted_text_stay_in_one_split_for_good() {
        let mk = |msg: &str, id: &str, thread: &str, text: &str, refs: &[&str]| {
            let loads: Vec<Value> = refs.iter().map(|r| json!({"reference": r})).collect();
            let r = json!({"message": msg, "input": {"subject": "s", "text": text}, "output": {"loads": loads}});
            item(&r, &json!({"message_id": id, "thread": thread}))
        };
        let first = "Hi, I have a dry van load Dallas to Memphis picking up Tuesday morning, paying nineteen hundred.";
        let items = vec![
            mk("a", "<a@x>", "", first, &["AX-3101"]),
            mk("b", "<b@x>", "<a@x>", "Counter at 2050.", &[]),                                       // reply by header
            mk("c", "<c@x>", "", &format!("Forwarding this.\n> {first}"), &[]),                         // quotes a
            mk("d", "<d@x>", "", "Invoice for load AX 3101 attached.", &["AX 3101"]),                    // same load
            mk("e", "<e@x>", "", "Unrelated: fuel card statement for November, nothing to do with loads.", &[]),
        ];
        let g = groups(&items);
        assert_eq!(g.len(), 2, "a-d together, e alone: {:?}", g);
        let mut manifest = json!({"version": 1, "groups": []});
        let s = assign(&items, &mut manifest, 0.5, false);
        assert!(s[..4].iter().all(|x| x == &s[0]), "{s:?}");
        // Frozen: a later run keeps every group's split, and a new reply joins its thread's split.
        let later = vec![mk("f", "<f@x>", "<b@x> <a@x>", "Agreed.", &[])];
        let s2 = assign(&later, &mut manifest, 0.5, false);
        assert_eq!(s2[0], s[0]);
        // A row tying a train group to a test group is held, not placed.
        let groups_now = manifest["groups"].as_array().unwrap().clone();
        let a_split = s[0].clone().unwrap();
        let other = if a_split == "train" { "test" } else { "train" };
        manifest["groups"].as_array_mut().unwrap().push(json!({"id": "g-x", "split": other, "keys": ["msgid:z@x"], "members": []}));
        // (Thread headers come as the parser gives them: several ids, brackets or not.)
        let bridge = vec![mk("g", "g@x", "a@x a@x z@x", "Both threads.", &[])];
        assert!(assign(&bridge, &mut manifest, 0.5, false)[0].as_ref().unwrap_err().contains("leak across splits"));
        assert_eq!(manifest["groups"].as_array().unwrap().len(), groups_now.len() + 1, "nothing new frozen for a held row");
    }
}
