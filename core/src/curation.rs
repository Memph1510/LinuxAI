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

/// Is the quote in the email, verbatim (spacing and case aside), and not cut inside a word or a number ("$2,05" of
/// "$2,050")?
fn quoted_in(haystack: &str, quote: &str) -> bool {
    let (h, q) = (norm(haystack), norm(quote));
    let (first, last) = (q.chars().next(), q.chars().last());
    let word = |c: Option<char>| c.map(char::is_alphanumeric).unwrap_or(false);
    let digit = |c: Option<char>| c.map(|c| c.is_ascii_digit()).unwrap_or(false);
    h.match_indices(&q).any(|(i, _)| {
        let mut before = h[..i].chars().rev();
        let mut after = h[i + q.len()..].chars();
        let (b1, b2, a1, a2) = (before.next(), before.next(), after.next(), after.next());
        let cut = |edge: Option<char>, near: Option<char>, far: Option<char>| {
            (word(edge) && word(near)) || (digit(edge) && matches!(near, Some('.' | ',')) && digit(far))
        };
        !cut(first, b1, b2) && !cut(last, a1, a2)
    })
}

/// A number written in a quote, whole: its value in hundredths, and how it's written.
struct Written {
    hundredths: i64,
    money: bool,
    per_mile: bool,
    unit: String,
}

/// Every whole number in a (normalized) quote, leaving out digits that are part of a reference, date, time or phone
/// number ("AX-2050", "12/18", "08:00", "555-0142").
fn numbers(q: &str) -> Vec<Written> {
    let c: Vec<char> = q.chars().collect();
    let digit = |i: usize| c.get(i).map(|x| x.is_ascii_digit()).unwrap_or(false);
    let (mut out, mut i) = (vec![], 0);
    while i < c.len() {
        if !digit(i) {
            i += 1;
            continue;
        }
        let start = i;
        while digit(i) || (matches!(c.get(i), Some(',' | '.')) && digit(i + 1)) {
            i += 1;
        }
        let before = start.checked_sub(1).map(|k| c[k]);
        let joined_before = before.map(|b| b.is_alphanumeric() || matches!(b, '-' | '/' | ':' | '#' | '_')).unwrap_or(false);
        let joined_after = matches!(c.get(i), Some('-' | '/' | ':')) && digit(i + 1);
        let rest: String = c[i..].iter().collect();
        let unit: String = rest.trim_start().chars().take_while(|x| x.is_alphabetic()).collect();
        let stuck = c.get(i).map(|x| x.is_alphabetic()).unwrap_or(false) && !["lb", "lbs", "mi", "miles", "usd"].contains(&unit.as_str());
        let raw: String = c[start..i].iter().filter(|x| **x != ',').collect();
        let (whole, frac) = raw.split_once('.').unwrap_or((&raw, ""));
        if joined_before || joined_after || stuck || frac.len() > 2 || frac.contains('.') {
            continue;
        }
        if let Ok(w) = whole.parse::<i64>() {
            let f: i64 = format!("{frac:0<2}").parse().unwrap_or(0);
            let r = rest.trim_start();
            let ahead: String = c[..start].iter().collect::<String>().trim_end().to_string();
            out.push(Written {
                hundredths: w.saturating_mul(100).saturating_add(f),
                money: ahead.ends_with('$') || ahead.ends_with("usd") || ["usd", "dollars"].contains(&unit.as_str()),
                per_mile: ["/mi", "/ mi", "per mi", "a mile", "rpm"].iter().any(|p| r.starts_with(p)),
                unit,
            });
        }
    }
    out
}

/// Does the quote give this ISO date, its time if it has one, and its zone if it has one?
fn states_when(value: &str, q: &str) -> Result<(), String> {
    let iso = regex::Regex::new(r"^(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::\d{2}(?:\.\d+)?)?\s*(Z|[+-]\d{2}:?\d{2})?)?$").expect("pattern");
    let lower = norm(q);
    let Some(m) = iso.captures(value.trim()) else {
        return if quoted_in(q, value) { Ok(()) } else { Err(format!("the quote doesn't state {value:?}")) };
    };
    let n = |i: usize| m.get(i).and_then(|x| x.as_str().parse::<u32>().ok());
    let (year, month, day) = (n(1).unwrap_or(0), n(2).unwrap_or(0), n(3).unwrap_or(0));
    let full = |y: u32| if y < 100 { 2000 + y } else { y };
    let get = |c: &regex::Captures, i: usize| c.get(i).and_then(|x| x.as_str().parse::<u32>().ok());
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let name = r"(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?";
    let re = |p: String| regex::Regex::new(&p).expect("pattern");
    let same = |mo: Option<u32>, d: Option<u32>, y: Option<u32>| mo == Some(month) && d == Some(day) && y.map(|y| full(y) == year).unwrap_or(true);
    let of = |s: Option<regex::Match>| s.and_then(|s| MONTHS.iter().position(|x| *x == s.as_str())).map(|i| i as u32 + 1);
    let dated = re(r"\b(\d{4})-(\d{1,2})-(\d{1,2})".into()).captures_iter(&lower).any(|c| same(get(&c, 2), get(&c, 3), get(&c, 1)))
        || re(r"(?:^|[^\d/-])(\d{1,2})[/-](\d{1,2})(?:[/-](\d{4}|\d{2}))?(?:[^\d/-]|$)".into()).captures_iter(&lower).any(|c| same(get(&c, 1), get(&c, 2), get(&c, 3)))
        || re(format!(r"\b{name}\s+(\d{{1,2}})(?:st|nd|rd|th)?\b(?:,?\s+(\d{{4}})\b)?")).captures_iter(&lower).any(|c| same(of(c.get(1)), get(&c, 2), get(&c, 3)))
        || re(format!(r"\b(\d{{1,2}})(?:st|nd|rd|th)?\s+{name}(?:,?\s+(\d{{4}})\b)?")).captures_iter(&lower).any(|c| same(of(c.get(2)), get(&c, 1), get(&c, 3)));
    if !dated {
        return Err(format!("the quote doesn't state the date {value:?}"));
    }
    if let (Some(h), Some(min)) = (n(4), n(5)) {
        let clock = re(r"\b(\d{1,2})(?::(\d{2}))?(?::\d{2})?\s*(a\.?m|p\.?m)?\b".into());
        let timed = clock.captures_iter(&lower).any(|c| {
            let (Some(ch), cm, half) = (get(&c, 1), get(&c, 2), c.get(3).map(|x| x.as_str().starts_with('p'))) else { return false };
            if c.get(2).is_none() && half.is_none() {
                return false; // a bare number isn't a time
            }
            let ch = match half { Some(true) if ch < 12 => ch + 12, Some(false) if ch == 12 => 0, _ => ch };
            ch == h && cm.unwrap_or(0) == min
        }) || (h, min) == (12, 0) && re(r"\bnoon\b".into()).is_match(&lower)
            || lower.contains(&format!("t{h:02}:{min:02}"));
        if !timed {
            return Err(format!("the quote doesn't state the time in {value:?}"));
        }
        if m.get(6).is_some() && !crate::mail::states_time_zone(q) {
            return Err(format!("the quote states no time zone for {value:?}"));
        }
    }
    Ok(())
}

/// Does a correction stand on the email itself? The quote must really be in the email and state that field's own value:
/// the whole amount (not part of a number, a weight or a reference), the number, that date and time, or every word of a
/// place, name or reference.
fn verified(path: &str, value: &Value, quote: &Value, haystack: &str) -> Result<(), String> {
    let q = quote.as_str().map(str::trim).filter(|q| q.len() >= 3).ok_or("no quote from the email")?;
    if !quoted_in(haystack, q) {
        return Err(format!("the quote {q:?} isn't in the email"));
    }
    let leaf = path.rsplit('.').next().unwrap_or(path);
    match value {
        Value::Number(n) => {
            let n = n.as_i64().ok_or("not a whole number")?;
            let weight = |w: &Written| ["lb", "lbs", "pounds", "k"].contains(&w.unit.as_str());
            let miles = |w: &Written| ["mi", "mile", "miles"].contains(&w.unit.as_str());
            let ok = numbers(&norm(q)).iter().any(|w| match leaf {
                "rate_per_mile_cents" => w.hundredths == n && (w.money || w.per_mile),
                l if l.ends_with("_cents") => w.hundredths == n && !weight(w) && !miles(w) && (l != "rate_cents" || !w.per_mile),
                "weight_lb" => w.hundredths == n * 100 && !w.money && !miles(w),
                _ => w.hundredths == n * 100 && !w.money && !weight(w),
            });
            if !ok {
                return Err(format!("the quote doesn't state {n}"));
            }
        }
        Value::String(s) if ["pickup", "delivery", "start", "end"].contains(&leaf) => states_when(s, q)?,
        Value::String(s) if leaf != "direction" => {
            let words = |t: &str| -> Vec<String> { norm(t).split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect() };
            let (want, have) = (words(s), words(q));
            if want.is_empty() || !want.iter().all(|w| have.contains(w)) {
                return Err(format!("the quote doesn't state {s:?}"));
            }
        }
        Value::String(_) | Value::Array(_) => return Err("a quote can't state this by itself".into()),
        _ => return Err("a correction needs a value".into()),
    }
    Ok(())
}

/// What a quote can't state by itself (a relative date, who owes whom, a contradiction, a title in other words) may
/// stand on the human's explicit word: `attested: true` and a note saying why, with a quote that's really in the email.
/// Never a number, a place or a reference: those the email states or it doesn't.
fn attested(path: &str, f: &Value, haystack: &str) -> bool {
    let leaf = path.rsplit('.').next().unwrap_or(path);
    ["pickup", "delivery", "start", "end", "title", "direction", "self_contradictions"].contains(&leaf)
        && f["attested"] == true && f["note"].as_str().map(|n| !n.trim().is_empty()).unwrap_or(false)
        && f["quote"].as_str().map(str::trim).map(|q| q.len() >= 3 && quoted_in(haystack, q)).unwrap_or(false)
        && match &f["value"] { Value::String(s) => !s.trim().is_empty(), Value::Array(_) => true, _ => false }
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
               "how": "For each field set status: confirmed | corrected (value + a verbatim quote from the email stating \
                       that value; a date, direction, title or contradiction the quote can't state by itself also takes \
                       attested: true and a note saying why) | unknown \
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
    let (mut corrected_facts, mut removals, mut evidence) = (0, vec![], Map::new());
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
                            Ok(()) => {
                                corrected_facts += 1;
                                evidence.insert(path.clone(), json!("stated"));
                            }
                            Err(e) => why.push(e),
                        },
                        // On the human's word: used and labelled as such, but it doesn't settle a contradicted fact.
                        Err(_) if attested(path, f, &haystack) => match set(&mut target, path, v.clone()) {
                            Ok(()) => {
                                evidence.insert(path.clone(), json!("attested"));
                            }
                            Err(e) => why.push(e),
                        },
                        Err(e) => why.push(format!("{path}: correction not verified ({e}); a date, direction, title or \
                                                    contradiction can be attested instead: attested true, with a note")),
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
              "labelled_by": format!("human-reviewed:{by}"), "model_output": model, "evidence": evidence,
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
    /// Not a row being placed, only an email that ties others together (held out, or never exported).
    link_only: bool,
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
    Item { message, row_sha256: row_sha(row), keys, body, quoted, link_only: false }
}

/// An email that isn't promoted still ties its thread together (independent check of PR 36: with a held reply left out,
/// the emails on either side of it could land in different splits). Only what the email itself carries links it: headers,
/// attachments, and its text; never the unreviewed reading's own guesses, such as a load reference.
fn link(message: &str, input: &Value, source: &Value) -> Item {
    Item { link_only: true, ..item(&json!({"message": message, "input": input, "output": {}}), source) }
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
        if g.iter().all(|&i| items[i].link_only) {
            continue; // nothing to place: a group is frozen when its first row is promoted
        }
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
        let members: Vec<Value> = g.iter().filter(|&&i| !items[i].link_only).map(|&i| json!({"message": items[i].message, "row_sha256": items[i].row_sha256})).collect();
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
    let sources: BTreeMap<String, Value> = data["links"].as_array().cloned().unwrap_or_default().into_iter()
        .chain(data["messages"].as_array().cloned().unwrap_or_default())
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
    let source_of = |m: &str| sources.get(m).unwrap_or(&Value::Null);
    let mut items: Vec<Item> = promoted.iter().map(|r| item(r, source_of(r["message"].as_str().unwrap_or("")))).collect();
    // Grouped with every other email the core knows, held or never exported: first the ones in the export (with text).
    let mut seen: BTreeSet<String> = items.iter().map(|i| i.message.clone()).collect();
    for (row, _) in &rows {
        let m = row["message"].as_str().unwrap_or("");
        if seen.insert(m.to_string()) {
            items.push(link(m, &row["input"], source_of(m)));
        }
    }
    for (m, src) in &sources {
        if seen.insert(m.clone()) {
            items.push(link(m, &Value::Null, src));
        }
    }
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
        f.insert("money[0].direction".into(), json!({"status": "corrected", "value": "offered_to_us", "quote": "We can do $2,050", "attested": true, "note": "their offer to us"}));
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

    #[test]
    fn a_correction_s_quote_must_state_that_field_s_own_value() {
        // Independent probes of PR 36 (project summary, 2026-12-08): a real but irrelevant quote passed for a date, and
        // part of a number passed for an amount.
        let mail = "Load AX-2050, 12,050 lb, 612 miles. Pick up 12/18 at 08:00, deliver Mon Dec 21 by 2 PM. Rate $3,100 all in, \
                    $2.35/mile. Detention $75/hour. Call 555-0142.";
        let ok = |p: &str, v: Value, q: &str| verified(p, &v, &json!(q), mail).is_ok();
        // Amounts: the whole number, as money.
        assert!(ok("loads[0].rate_cents", json!(310000), "Rate $3,100 all in"));
        assert!(!ok("loads[0].rate_cents", json!(10000), "Rate $3,100 all in"), "100 is part of 3,100");
        assert!(!ok("loads[0].rate_cents", json!(31000), "Rate $3,10"), "a quote cut inside the number");
        assert!(!ok("loads[0].rate_cents", json!(205000), "Load AX-2050"), "part of a reference");
        assert!(!ok("loads[0].rate_cents", json!(1205000), "12,050 lb"), "a weight");
        assert!(!ok("loads[0].rate_cents", json!(235), "$2.35/mile"), "a per-mile rate isn't the all-in rate");
        assert!(ok("loads[0].rate_per_mile_cents", json!(235), "$2.35/mile") && ok("money[0].amount_cents", json!(7500), "Detention $75/hour"));
        assert!(ok("loads[0].weight_lb", json!(12050), "12,050 lb") && !ok("loads[0].weight_lb", json!(2050), "12,050 lb"));
        assert!(ok("loads[0].miles", json!(612), "612 miles") && !ok("loads[0].miles", json!(3100), "Rate $3,100"));
        // Dates and times: that date, that time, and a zone only if it's stated.
        assert!(ok("loads[0].pickup", json!("2026-12-18T08:00"), "Pick up 12/18 at 08:00"));
        assert!(ok("loads[0].delivery", json!("2026-12-21T14:00:00"), "deliver Mon Dec 21 by 2 PM"));
        assert!(!ok("loads[0].pickup", json!("2026-12-18T08:00"), "Rate $3,100 all in"), "a real quote about something else");
        assert!(!ok("loads[0].pickup", json!("2026-12-19T08:00"), "Pick up 12/18 at 08:00"));
        assert!(!ok("loads[0].pickup", json!("2026-12-18T09:00"), "Pick up 12/18 at 08:00"));
        assert!(!ok("loads[0].pickup", json!("2026-12-18T08:00"), "Pick up 12/18"), "the quote gives no time");
        assert!(!ok("loads[0].pickup", json!("2026-12-18T08:00:00-06:00"), "Pick up 12/18 at 08:00"), "no zone stated");
        // References: whole words, short ones too.
        assert!(ok("loads[0].reference", json!("AX-2050"), "Load AX-2050") && !ok("loads[0].reference", json!("AX-205"), "Load AX-2050"));
    }

    #[test]
    fn what_a_quote_can_t_state_needs_the_human_s_own_attestation() {
        let text = "Pick up tomorrow morning at the yard. Rate $3,100.";
        let out = json!({"category": "load_offer", "self_contradictions": [], "loads": [{"reference": null, "pickup": "2026-12-14T08:15", "rate_cents": 310000}]});
        let r = row("m1", text, out, "local:qwen3-4b", 0);
        let fix = |extra: Value| {
            let mut rv = review_all(&r, "confirmed");
            let mut f = json!({"status": "corrected", "value": "2026-12-15", "quote": "Pick up tomorrow morning"});
            f.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            rv["fields"]["loads[0].pickup"] = f;
            rv
        };
        assert!(decide(&r, false, Some(&fix(json!({}))), false).unwrap_err().iter().any(|w| w.contains("attested")));
        assert!(decide(&r, false, Some(&fix(json!({"attested": true}))), false).is_err(), "an attestation says why");
        let yes = fix(json!({"attested": true, "note": "sent Dec 14, so tomorrow is Dec 15"}));
        let got = decide(&r, false, Some(&yes), false).unwrap();
        assert_eq!(got["evidence"]["loads[0].pickup"], "attested", "{got}");
        // The quote still has to be in the email, a number is never attested, and an attestation alone doesn't settle a
        // fact that was contradicted.
        let mut bad = yes.clone();
        bad["fields"]["loads[0].pickup"]["quote"] = json!("Pick up Dec 15");
        assert!(decide(&r, false, Some(&bad), false).is_err());
        let mut money = review_all(&r, "confirmed");
        money["fields"]["loads[0].rate_cents"] = json!({"status": "corrected", "value": 320000, "quote": "Rate $3,100", "attested": true, "note": "x"});
        assert!(decide(&r, false, Some(&money), false).is_err());
        let mut c = r.clone();
        c["facts_contradicted"] = json!(1);
        assert!(decide(&c, true, Some(&yes), false).unwrap_err().iter().any(|w| w.starts_with("contradiction unresolved")));
    }

    #[test]
    fn a_held_email_still_ties_its_thread_together() {
        // Independent source check of PR 36 (2026-12-08): A and C are promoted, B (which links them) isn't. Grouping only
        // the promoted rows put A and C in separate groups, free to land in different splits.
        let dir = std::env::temp_dir().join(format!("lx-curate-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let export = dir.join("export");
        std::fs::create_dir_all(&export).unwrap();
        let mk = |m: &str, t: &str| row(m, t, json!({"category": "other", "self_contradictions": []}), "local:qwen3-4b", 0);
        let (a, b, c) = (mk("A", "First note."), mk("B", "Second note."), mk("C", "Third note."));
        std::fs::write(export.join("reading_email.jsonl"), format!("{a}\n{b}\n{c}\n")).unwrap();
        std::fs::write(export.join("needs_review.jsonl"), "").unwrap();
        let src = |id: &str, thread: &str| json!({"message_id": id, "thread": thread});
        let data = json!({"reviews": [review_all(&a, "confirmed"), review_all(&c, "confirmed")], "messages": [
            {"id": "A", "source": src("a@x", "")}, {"id": "B", "source": src("b@x", "a@x")}, {"id": "C", "source": src("c@x", "b@x")}]});
        let o = CurateOpts { export: export.clone(), out: dir.join("out"), manifest: dir.join("m.json"), test_fraction: 0.5, include_claude: false };
        let r = curate(&data, &o).unwrap();
        assert_eq!((r["held_out"].as_i64(), r["train"].as_i64().unwrap() + r["test"].as_i64().unwrap()), (Some(1), 2), "{r}");
        let m = load_manifest(&o.manifest).unwrap();
        assert_eq!(m["groups"].as_array().unwrap().len(), 1, "one thread, one group: {m}");
        assert_eq!(m["groups"][0]["members"].as_array().unwrap().len(), 2, "the held row isn't a member");
        // Also when the linking email isn't in the export at all, only known to the core.
        std::fs::write(export.join("reading_email.jsonl"), format!("{a}\n{c}\n")).unwrap();
        let o = CurateOpts { manifest: dir.join("m2.json"), ..o };
        curate(&data, &o).unwrap();
        assert_eq!(load_manifest(&o.manifest).unwrap()["groups"].as_array().unwrap().len(), 1);
        // If the two ends were frozen apart before the link was known, neither is used.
        std::fs::write(&o.manifest, json!({"version": 1, "groups": [{"id": "g1", "split": "train", "keys": ["msgid:a@x"], "members": []},
            {"id": "g2", "split": "test", "keys": ["msgid:c@x"], "members": []}]}).to_string()).unwrap();
        let r = curate(&data, &o).unwrap();
        assert_eq!((r["train"].as_i64(), r["test"].as_i64()), (Some(0), Some(0)), "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
