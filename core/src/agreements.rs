//! What was agreed, and documents checked against it. When a deal is settled the AI records it (`agree`); when a
//! rate confirmation or invoice comes in citing the same reference, the core compares the numbers. A match is filed
//! with no model involved; only a difference is brought up, spelled out.

use crate::memory::Memory;
use serde_json::{json, Value};

pub fn id(reference: &str) -> String {
    let slug: String = reference.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect();
    format!("obj:agreement/{}", slug.to_lowercase())
}

fn same(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => (x - y).abs() < 0.5,
        _ => crate::engine::display(a).trim().eq_ignore_ascii_case(crate::engine::display(b).trim()),
    }
}

/// For each claim that cites a reference with an agreement: which agreed terms it states and matches, which it
/// leaves out, and which differ, with exactly what it stated. It matches only if it states every agreed term and each
/// is the same (review 2026-11-30 #1: a confirmation naming only the destination was filed as matching the rate).
/// The agreement is marked confirmed (a full match) or disputed (a difference); a partial one changes nothing but is
/// linked. The human's terms are never touched here.
pub fn check(mem: &Memory, claims: &[Value], document: &Value) -> Vec<Value> {
    let mut out = vec![];
    for c in claims {
        let Some(reference) = c["reference"].as_str().filter(|r| !r.is_empty()) else { continue };
        let aid = id(reference);
        let Some(a) = mem.object(&aid) else { continue };
        let terms = a["terms"].as_object().cloned().unwrap_or_default();
        let (mut matched, mut missing, mut differences) = (vec![], vec![], vec![]);
        let mut stated = serde_json::Map::new();
        for (field, agreed) in &terms {
            // An invoice states an amount; the agreement may call the same money a rate.
            let claimed = c.get(field).filter(|v| !v.is_null()).or_else(|| match field.as_str() {
                "rate_cents" => c.get("amount_cents"),
                "amount_cents" => c.get("rate_cents"),
                _ => None,
            }).filter(|v| !v.is_null());
            let Some(claimed) = claimed else {
                missing.push(field.clone());
                continue;
            };
            stated.insert(field.clone(), claimed.clone());
            if same(agreed, claimed) {
                matched.push(field.clone());
            } else {
                differences.push(json!({"field": field, "agreed": agreed, "claimed": claimed}));
            }
        }
        let matches = !terms.is_empty() && missing.is_empty() && differences.is_empty();
        let human = a["confirmed_by_human"] != false; // records from before this field existed were the human's
        // The same document checked again (a retried email) replaces its own entry, not a second one.
        let mut docs: Vec<Value> = a["documents"].as_array().cloned().unwrap_or_default().into_iter()
            .filter(|d| !(d["document"] == *document && d["claim"] == c["id"])).collect();
        docs.push(json!({"document": document, "claim": c["id"], "matches": matches, "missing": missing, "differences": differences}));
        // A proposed agreement isn't confirmed by a document agreeing with it: the document may be where it came from.
        let status = if !differences.is_empty() { "disputed" } else if matches && human { "confirmed" } else { a["status"].as_str().unwrap_or("agreed") };
        mem.patch_object(&aid, &json!({"documents": docs, "status": status}));
        let compared: Vec<String> = matched.iter().cloned().chain(differences.iter().map(|d| d["field"].as_str().unwrap_or("").to_string())).collect();
        out.push(json!({"agreement": aid, "reference": reference, "with": a["with"], "terms": terms, "stated": stated,
                        "matched": matched, "missing": missing, "compared": compared, "differences": differences,
                        "matches": matches, "confirmed_by_human": human, "claim": c["id"]}));
    }
    out
}

/// The human confirming (or correcting) a proposed agreement.
pub fn confirm(mem: &Memory, reference: &str, terms: Option<&Value>) -> Value {
    let aid = id(reference);
    if mem.object(&aid).is_none() {
        return json!({"ok": false, "error": format!("no agreement on {reference}")});
    }
    // The human's word settles it, including any change the AI proposed meanwhile.
    let mut patch = json!({"confirmed_by_human": true, "status": "agreed", "confirmed": crate::memory::now(), "proposed_change": null});
    if let Some(t) = terms.filter(|t| t.is_object()) {
        patch["terms"] = t.clone();
    }
    json!({"ok": mem.patch_object(&aid, &patch), "agreement": aid})
}
