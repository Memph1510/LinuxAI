//! Sorting email on the server: junk, a folder, a label, read or unread, flagged, and (only through a plan the human
//! approves) the trash. The AI reads email as information; filing it away is housekeeping it may do by itself, the
//! way a person's mail app lets them drag a message to Junk. Nothing here sends anything or acts on what an email says.
//!
//! The commands go to the IMAP server with curl, the same way the mail organ fetches mail, using the settings in
//! `/etc/linuxai/mail.env` (the core reads that file too). A message is found again by its Message-ID header, so a
//! sort never depends on a server-side number that can change.

use crate::engine::Bus;
use crate::memory::Memory;
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};

/// What the AI may do to a message by itself. `trash` is not here: it goes through the `delete_email` verb.
pub const ACTIONS: &[&str] = &["junk", "not_junk", "move", "copy", "label", "read", "unread", "flag", "unflag", "archive"];

/// An IMAP mailbox name or header value as a quoted string. Refused when it can't be sent safely as one: a line break
/// or NUL would end the command and start another, and anything outside ASCII needs an encoding this doesn't do yet.
pub fn quote(s: &str) -> Result<String, String> {
    if s.is_empty() {
        return Err("an empty name".into());
    }
    if s.chars().any(|c| c == '\r' || c == '\n' || c == '\0' || !c.is_ascii()) {
        return Err(format!("'{}' has a line break or a character outside plain ASCII, which this can't send to the mail server",
                           s.escape_default()));
    }
    Ok(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// A mailbox name as it goes in an imaps:// address: everything but letters, digits and `-._~` percent-encoded.
pub fn url_mailbox(name: &str) -> String {
    name.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// The folders a LIST response names, with their special-use attributes (`\Junk`, `\Trash`, `\Archive`...).
pub fn parse_list(listing: &str) -> Vec<(String, Vec<String>)> {
    listing.lines().filter_map(|l| {
        let rest = l.trim().strip_prefix("* LIST ")?;
        let (attrs, rest) = rest.strip_prefix('(')?.split_once(')')?;
        let attrs: Vec<String> = attrs.split_whitespace().map(|a| a.to_lowercase()).collect();
        // After the attributes: the delimiter (quoted or NIL), then the name (quoted or bare).
        let rest = rest.trim_start();
        let rest = if let Some(r) = rest.strip_prefix("NIL") { r } else {
            let r = rest.strip_prefix('"')?;
            let end = r.find('"')?;
            &r[end + 1..]
        };
        let name = rest.trim();
        let name = if let Some(q) = name.strip_prefix('"').and_then(|n| n.strip_suffix('"')) {
            q.replace("\\\"", "\"").replace("\\\\", "\\")
        } else {
            name.to_string()
        };
        (!name.is_empty()).then_some((name, attrs))
    }).collect()
}

/// The folder for junk, trash or archive: the one the server marks for it, else the usual names.
pub fn special_folder(folders: &[(String, Vec<String>)], kind: &str) -> Option<String> {
    let attr = format!("\\{kind}");
    if let Some((n, _)) = folders.iter().find(|(_, a)| a.contains(&attr)) {
        return Some(n.clone());
    }
    let names: &[&str] = match kind {
        "junk" => &["Junk", "Spam", "[Gmail]/Spam", "Junk E-mail", "INBOX.Junk", "INBOX.Spam"],
        "trash" => &["Trash", "[Gmail]/Trash", "Deleted Items", "Deleted Messages", "INBOX.Trash"],
        "archive" => &["Archive", "[Gmail]/All Mail", "INBOX.Archive"],
        _ => &[],
    };
    names.iter().find_map(|w| folders.iter().find(|(n, _)| n.eq_ignore_ascii_case(w)).map(|(n, _)| n.clone()))
}

/// The UIDs a `UID SEARCH` answered.
pub fn parse_search(out: &str) -> Vec<String> {
    out.lines().filter(|l| l.starts_with("* SEARCH"))
        .flat_map(|l| l.split_whitespace().skip(2).filter(|u| u.chars().all(|c| c.is_ascii_digit())).map(String::from).collect::<Vec<_>>())
        .collect()
}

/// Talks to the server: `run(mailbox, command)` selects the mailbox (or none, for LIST) and sends one command,
/// returning what the server printed.
pub type Runner<'a> = &'a dyn Fn(Option<&str>, &str) -> Result<String, String>;

/// Do one sorting action on the message with this Message-ID in `mailbox`. Returns where the message is afterwards.
pub fn sort(run: Runner, message_id: &str, mailbox: &str, action: &str, folder: Option<&str>) -> Result<Value, String> {
    let special = |kind: &str| -> Result<String, String> {
        let folders = parse_list(&run(None, "LIST \"\" \"*\"")?);
        special_folder(&folders, kind).ok_or_else(|| format!("the mail server has no {kind} folder"))
    };
    let named = || folder.filter(|f| !f.trim().is_empty()).map(str::to_string)
        .ok_or_else(|| format!("'{action}' needs a folder (or label) name"));
    // Where it goes (for a move), or which flag changes.
    let (dest, store): (Option<String>, Option<&str>) = match action {
        "junk" => (Some(special("junk")?), None),
        "trash" => (Some(special("trash")?), None),
        "archive" => (Some(special("archive")?), None),
        "not_junk" => (Some(folder.filter(|f| !f.trim().is_empty()).unwrap_or("INBOX").to_string()), None),
        "move" => (Some(named()?), None),
        "copy" | "label" => (Some(named()?), None),
        "read" => (None, Some("+FLAGS (\\Seen)")),
        "unread" => (None, Some("-FLAGS (\\Seen)")),
        "flag" => (None, Some("+FLAGS (\\Flagged)")),
        "unflag" => (None, Some("-FLAGS (\\Flagged)")),
        other => return Err(format!("no sorting action '{other}' (one of: {}, or trash through a plan)", ACTIONS.join(", "))),
    };
    let id = quote(message_id).map_err(|e| format!("the message's id: {e}"))?;
    let uids = parse_search(&run(Some(mailbox), &format!("UID SEARCH HEADER Message-ID {id}"))?);
    if uids.is_empty() {
        return Err(format!("couldn't find that message in {mailbox} on the mail server (moved or deleted elsewhere?)"));
    }
    let set = uids.join(",");
    let copies = matches!(action, "copy" | "label");
    match (&dest, store) {
        (Some(d), _) if d == mailbox => return Ok(json!({"mailbox": mailbox, "unchanged": true})),
        (Some(d), _) => {
            let verb = if copies { "COPY" } else { "MOVE" };
            run(Some(mailbox), &format!("UID {verb} {set} {}", quote(d)?))?;
        }
        (None, Some(s)) => {
            run(Some(mailbox), &format!("UID STORE {set} {s}"))?;
        }
        (None, None) => unreachable!(),
    }
    let now_in = if copies || dest.is_none() { mailbox.to_string() } else { dest.clone().unwrap_or_default() };
    Ok(json!({"mailbox": now_in, "also_in": if copies { json!(dest) } else { Value::Null }, "uids": uids}))
}

/// The real server, from the same settings the mail organ uses. The password goes to curl on stdin.
pub fn curl_runner() -> Result<impl Fn(Option<&str>, &str) -> Result<String, String>, String> {
    let env = |k: &str| std::env::var(format!("LINUXAI_IMAP_{k}")).unwrap_or_default();
    let (host, user, pass) = (env("HOST"), env("USER"), env("PASSWORD"));
    if host.is_empty() || user.is_empty() || pass.is_empty() {
        return Err("email isn't set up (LINUXAI_IMAP_HOST, LINUXAI_IMAP_USER and LINUXAI_IMAP_PASSWORD in /etc/linuxai/mail.env)".into());
    }
    Ok(move |mailbox: Option<&str>, request: &str| -> Result<String, String> {
        let url = format!("imaps://{host}/{}", mailbox.map(url_mailbox).unwrap_or_default());
        let mut child = Command::new("curl").args(["-sS", "--config", "-", &url, "-X", request])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn().map_err(|e| format!("curl: {e}"))?;
        let cfgline = format!("user = \"{}:{}\"\n", user.replace('"', "\\\""), pass.replace('"', "\\\""));
        child.stdin.take().ok_or("no stdin")?.write_all(cfgline.as_bytes()).map_err(|e| e.to_string())?;
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("the mail server: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    })
}

/// Sort a stored message (its record in the core) and keep the record in step: which folder it's in now, and a short
/// history. `run` is the server (tests pass their own). Rehearsal records it without touching the server.
pub fn sort_stored(mem: &Memory, bus: &Bus, run: Option<Runner>, id: &str, action: &str, folder: Option<&str>, by: &str) -> Result<Value, String> {
    let m = mem.object(id).filter(|o| o["type"] == "message")
        .ok_or_else(|| format!("no email with the id '{id}' (use the id of a message record)"))?;
    let message_id = m["source"]["message_id"].as_str().unwrap_or("").to_string();
    if message_id.is_empty() {
        return Err("that email has no Message-ID, so it can't be found again on the server".into());
    }
    let mailbox = m["mailbox"].as_str().filter(|s| !s.is_empty()).map(String::from)
        .unwrap_or_else(|| std::env::var("LINUXAI_IMAP_MAILBOX").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "INBOX".into()));
    let result = if std::env::var("LINUXAI_REHEARSAL").map(|v| v == "1").unwrap_or(false) {
        json!({"rehearsal": true, "mailbox": mailbox})
    } else {
        match run {
            Some(r) => sort(r, &message_id, &mailbox, action, folder)?,
            None => {
                let real = curl_runner()?;
                sort(&real, &message_id, &mailbox, action, folder)?
            }
        }
    };
    let mut history = m["sorted"].as_array().cloned().unwrap_or_default();
    history.push(json!({"action": action, "folder": folder, "by": by, "at": chrono::Utc::now().to_rfc3339()}));
    let keep = history.len().saturating_sub(20);
    let mut patch = json!({"sorted": history[keep..].to_vec()});
    if result["rehearsal"] != true {
        patch["mailbox"] = result["mailbox"].clone();
    }
    match action {
        "read" => patch["seen"] = json!(true),
        "unread" => patch["seen"] = json!(false),
        "flag" => patch["flagged"] = json!(true),
        "unflag" => patch["flagged"] = json!(false),
        "junk" => patch["junk"] = json!(true),
        "not_junk" => patch["junk"] = json!(false),
        "trash" => patch["trashed"] = json!(true),
        _ => {}
    }
    mem.patch_object(id, &patch);
    bus.emit(mem, "mail.sorted", json!({"message": id, "action": action, "folder": folder, "mailbox": result["mailbox"],
                                        "by": by, "subject": m["subject"]}));
    Ok(json!({"message": id, "action": action, "mailbox": result["mailbox"], "rehearsal": result["rehearsal"] == true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn server(listing: &'static str) -> (RefCell<Vec<(Option<String>, String)>>, &'static str) {
        (RefCell::new(Vec::new()), listing)
    }

    #[test]
    fn quoting_refuses_what_would_start_another_command() {
        assert_eq!(quote("Receipts").unwrap(), "\"Receipts\"");
        assert_eq!(quote("a\"b\\c").unwrap(), "\"a\\\"b\\\\c\"");
        assert!(quote("Junk\r\nA1 DELETE INBOX").is_err());
        assert!(quote("Reçus").is_err());
        assert!(quote("").is_err());
        assert_eq!(url_mailbox("[Gmail]/Spam"), "%5BGmail%5D%2FSpam");
    }

    #[test]
    fn finds_junk_by_its_mark_then_by_name() {
        let l = "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n* LIST (\\HasNoChildren \\Junk) \"/\" \"Bulk Mail\"\r\n* LIST (\\Trash) \"/\" Trash\r\n";
        let f = parse_list(l);
        assert_eq!(special_folder(&f, "junk").as_deref(), Some("Bulk Mail"));
        assert_eq!(special_folder(&f, "trash").as_deref(), Some("Trash"));
        let f = parse_list("* LIST (\\HasNoChildren) \".\" \"INBOX.Spam\"\r\n");
        assert_eq!(special_folder(&f, "junk").as_deref(), Some("INBOX.Spam"));
        assert_eq!(special_folder(&f, "archive"), None);
    }

    #[test]
    fn sorting_sends_the_right_commands() {
        let (log, listing) = server("* LIST (\\Junk) \"/\" \"Spam\"\r\n");
        let run = |mb: Option<&str>, cmd: &str| -> Result<String, String> {
            log.borrow_mut().push((mb.map(String::from), cmd.to_string()));
            Ok(if cmd.starts_with("LIST") { listing.to_string() } else if cmd.starts_with("UID SEARCH") { "* SEARCH 41\r\n".into() } else { String::new() })
        };
        let r = sort(&run, "<abc@example.com>", "INBOX", "junk", None).unwrap();
        assert_eq!(r["mailbox"], "Spam");
        let cmds: Vec<String> = log.borrow().iter().map(|(_, c)| c.clone()).collect();
        assert_eq!(cmds, ["LIST \"\" \"*\"", "UID SEARCH HEADER Message-ID \"<abc@example.com>\"", "UID MOVE 41 \"Spam\""]);
        log.borrow_mut().clear();
        sort(&run, "<abc@example.com>", "INBOX", "read", None).unwrap();
        assert_eq!(log.borrow()[1].1, "UID STORE 41 +FLAGS (\\Seen)");
        log.borrow_mut().clear();
        let r = sort(&run, "<abc@example.com>", "INBOX", "label", Some("Loads")).unwrap();
        assert_eq!((r["mailbox"].as_str(), r["also_in"].as_str()), (Some("INBOX"), Some("Loads")));
        assert_eq!(log.borrow()[1].1, "UID COPY 41 \"Loads\"");
        // A folder name that would smuggle in a second command never reaches the server.
        log.borrow_mut().clear();
        assert!(sort(&run, "<abc@example.com>", "INBOX", "move", Some("X\r\nA9 DELETE INBOX")).is_err());
        assert!(log.borrow().iter().all(|(_, c)| !c.contains("DELETE")));
        assert!(sort(&run, "<abc@example.com>", "INBOX", "explode", None).is_err());
    }

    #[test]
    fn a_message_not_on_the_server_is_reported() {
        let run = |_: Option<&str>, _: &str| -> Result<String, String> { Ok("* SEARCH\r\n".into()) };
        let e = sort(&run, "<gone@example.com>", "INBOX", "read", None).unwrap_err();
        assert!(e.contains("couldn't find"), "{e}");
    }
}
