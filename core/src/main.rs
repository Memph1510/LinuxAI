//! linuxai-core: the LinuxAI system service.
//!
//!   linuxai-core daemon [--socket PATH] [--db PATH] [--group NAME]   run the core
//!   linuxai-core ctl '<json request>'                                talk to a running core
//!   linuxai-core follow                                              every event as it happens, one per line
//!   linuxai-core check PLAN.json                                     check a plan without running it
//!   linuxai-core snapshot                                            print what the host senses right now
//!   linuxai-core verbs                                               list verbs
//!   linuxai-core reach                                               message the human when they're needed
//!   linuxai-core mail ingest FILE.eml... | mail watch                email in, claims out (never instructions)
//!   linuxai-core browser [--headless] [--profile DIR]                 the browser the AI and the human share
//!   linuxai-core image caps | image do '<json>'                       make and edit pictures
//!   linuxai-core voice caps | listen | transcribe FILE | say          talk to it, hear it answer
//!   linuxai-core compositor                                          the screen, through Hyprland
//!   linuxai-core calendar import FILE.ics | calendar watch           subscribed calendars and invitations in

mod browser;
mod commit;
mod agreements;
mod blender;
mod calendar;
mod client;
mod compositor;
mod craft;
mod curation;
mod core;
mod crash;
mod engine;
mod handoff;
mod hands;
mod host;
mod jobs;
mod images;
mod mail;
mod mailsort;
mod memory;
mod peer;
mod models;
mod playbooks;
mod prompts;
mod reach;
mod safety;
mod send;
mod tasks;
mod training;
mod verbs;
mod voice;
mod watch;
mod workspace;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use crate::crash::Locked;

pub(crate) fn default_socket() -> PathBuf {
    if let Ok(p) = std::env::var("LINUXAI_CORE_SOCKET") {
        return p.into();
    }
    // The system core (on the OS) listens here; anyone in its socket group may use it.
    if system_core() || std::path::Path::new("/run/linuxai/core.sock").exists() {
        "/run/linuxai/core.sock".into()
    } else {
        let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
        PathBuf::from(dir).join("linuxai-core.sock")
    }
}

fn default_db() -> PathBuf {
    if let Ok(p) = std::env::var("LINUXAI_CORE_DB") {
        return p.into();
    }
    if system_core() {
        "/var/lib/linuxai/core.db".into()
    } else {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join(".local/share/linuxai/core.db")
    }
}

/// The system's core: run as root, or as its own account (`linuxai-core`, the image since review M4).
fn system_core() -> bool {
    // SAFETY: geteuid has no preconditions.
    is_root() || peer::user_id(peer::CORE_USER) == Some(unsafe { libc::geteuid() })
}

fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("Uid:")).map(|l| l.split_whitespace().nth(1) == Some("0")))
        .unwrap_or(false)
}

use peer::group_id;

fn arg(args: &[String], flag: &str) -> Option<String> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1).cloned())
}

fn serve(core: Arc<core::Core>, stream: UnixStream) {
    serve_with(core, stream, &peer::ai_uids())
}

/// `ai`: the AI's accounts (uids). A connection from one of them never speaks for the human.
fn serve_with(core: Arc<core::Core>, stream: UnixStream, ai: &[u32]) {
    let mut writer = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    // The AI's own account never speaks for the human, whatever a request says (review C1).
    let peer = peer::peer_uid(&stream);
    let from_ai = peer.map(|u| ai.contains(&u)).unwrap_or(false);
    let reader = BufReader::new(stream);
    for line in reader.lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let mut req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = writeln!(writer, "{}", json!({"ok": false, "error": format!("bad json: {e}")}));
                continue;
            }
        };
        if from_ai {
            peer::as_ai(&mut req);
        }
        // Who connected, as the kernel says: anything the client wrote there is dropped first.
        if let Some(m) = req.as_object_mut() {
            m.remove("_peer_uid");
            m.remove("_peer_ai");
            if let Some(uid) = peer {
                m.insert("_peer_uid".into(), json!(uid));
                m.insert("_peer_ai".into(), json!(from_ai));
            }
        }
        if req["op"] == "follow" {
            // Stream every event from now on, one JSON object per line. With `since` (the last event id the client
            // handled), first everything recorded after it, with no gap before the live stream and nothing twice: the
            // live subscription starts before the stored events are read, and live events already sent are skipped
            // (review 2026-11-30 #6: a client that reconnects after a core restart misses nothing).
            let (tx, rx) = mpsc::channel();
            core.subscribers.lk().push(tx);
            let _ = writeln!(writer, "{}", json!({"ok": true, "following": true}));
            let mut sent = i64::MIN;
            if let Some(mut since) = req["since"].as_i64() {
                loop {
                    let page = core.mem.events_since(since, 500);
                    for ev in &page {
                        if writeln!(writer, "{ev}").is_err() {
                            return;
                        }
                    }
                    match page.last().and_then(|e| e["id"].as_i64()) {
                        Some(id) => {
                            since = id;
                            sent = id;
                        }
                        None => break,
                    }
                }
            }
            for ev in rx {
                if ev["id"].as_i64().map(|id| id <= sent).unwrap_or(false) {
                    continue;
                }
                if writeln!(writer, "{ev}").is_err() {
                    return;
                }
            }
            return;
        }
        // One request hitting a bug fails alone: the caller gets an error, the human is told, the core keeps serving.
        let resp = match crash::catch(|| core.handle(&req)) {
            Ok(r) => r,
            Err(msg) => {
                let op = req["op"].as_str().unwrap_or("?").to_string();
                core.emit("linuxai.crash", crash::event("core", &format!("request '{op}'"), &msg));
                json!({"ok": false, "error": format!("LinuxAI hit an internal error handling '{op}' (recorded): {msg}")})
            }
        };
        if writeln!(writer, "{resp}").is_err() {
            return;
        }
    }
}

fn daemon(args: &[String]) -> std::io::Result<()> {
    let socket = arg(args, "--socket").map(PathBuf::from).unwrap_or_else(default_socket);
    let db = arg(args, "--db").map(PathBuf::from).unwrap_or_else(default_db);
    let interval: f64 = arg(args, "--interval").and_then(|s| s.parse().ok()).unwrap_or(2.0);
    let mem = memory::Memory::open(&db).map_err(|e| std::io::Error::other(e.to_string()))?;
    let mut core = core::Core::new(mem, Box::new(host::LinuxHost));
    core.background = true;
    core.playbook_dir = arg(args, "--playbooks").map(PathBuf::from)
        .or_else(|| std::env::var("LINUXAI_PLAYBOOKS").ok().map(PathBuf::from))
        .unwrap_or_else(|| db.parent().map(|d| d.join("playbooks")).unwrap_or_else(|| "playbooks".into()));
    core.prompt_dir = arg(args, "--prompts").map(PathBuf::from)
        .or_else(|| std::env::var("LINUXAI_PROMPTS").ok().map(PathBuf::from))
        .unwrap_or_else(|| db.parent().map(|d| d.join("prompts")).unwrap_or_else(|| "prompts".into()));
    core.file_gid = arg(args, "--group").or_else(|| std::env::var("LINUXAI_GROUP").ok()).as_deref().and_then(group_id);
    let core = Arc::new(core);
    core.recover();
    core.notice_unexpected_restarts();

    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    {
        use std::os::unix::fs::PermissionsExt;
        // The socket's group: everyone who may talk to the core (the human and the AI's own account on the image:
        // `linuxai-core`). Files the core writes keep `--group` (the human's).
        let group = arg(args, "--socket-group").or_else(|| arg(args, "--group")).or_else(|| std::env::var("LINUXAI_GROUP").ok());
        if let Some(gid) = group.as_deref().and_then(group_id) {
            let _ = std::os::unix::fs::chown(&socket, None, Some(gid));
            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o660))?;
        } else {
            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    eprintln!("linuxai-core {} listening on {} (memory: {})", env!("CARGO_PKG_VERSION"), socket.display(), db.display());

    // Senses + timers.
    let c = core.clone();
    std::thread::spawn(move || {
        let mut n: u64 = 0;
        loop {
            c.sense(n % 5 == 0);
            c.tick();
            // Prune old history at startup and then about once an hour.
            let every = std::env::var("LINUXAI_PRUNE_EVERY_SECS").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(3600.0);
            if n % ((every / interval).max(1.0) as u64) == 0 {
                c.handle(&serde_json::json!({"op": "prune"}));
            }
            n += 1;
            std::thread::sleep(Duration::from_secs_f64(interval));
        }
    });

    sd_notify_ready();
    for stream in listener.incoming().flatten() {
        let c = core.clone();
        std::thread::spawn(move || serve(c, stream));
    }
    Ok(())
}

/// Tell systemd we're up (Type=notify), without a libsystemd dependency.
fn sd_notify_ready() {
    if let Ok(path) = std::env::var("NOTIFY_SOCKET") {
        if let Ok(sock) = std::os::unix::net::UnixDatagram::unbound() {
            let addr = if let Some(abs) = path.strip_prefix('@') {
                use std::os::linux::net::SocketAddrExt;
                std::os::unix::net::SocketAddr::from_abstract_name(abs.as_bytes()).ok()
            } else {
                std::os::unix::net::SocketAddr::from_pathname(&path).ok()
            };
            if let Some(a) = addr {
                let _ = sock.send_to_addr(b"READY=1", &a);
            }
        }
    }
}

fn ctl(args: &[String]) -> std::io::Result<()> {
    let socket = arg(args, "--socket").map(PathBuf::from).unwrap_or_else(default_socket);
    let req = args.iter().skip(2).find(|a| a.starts_with('{')).cloned().unwrap_or_else(|| "{\"op\":\"ping\"}".into());
    let mut s = UnixStream::connect(&socket)?;
    writeln!(s, "{req}")?;
    let mut reader = BufReader::new(s);
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let v: Value = serde_json::from_str(&line).unwrap_or(Value::String(line.clone()));
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
        if !req.contains("\"follow\"") {
            break;
        }
        line.clear();
    }
    Ok(())
}

/// linuxai-core mail ingest FILE.eml... | linuxai-core mail watch
/// linuxai-core training review-template|review-submit|curate|split: the reviewed-data step between the raw export and
/// anything a model is taught (curation.rs, docs/LOCAL_MODEL.md).
fn training_cmd(args: &[String]) -> std::io::Result<()> {
    let other = |e: String| std::io::Error::other(e);
    let socket = || arg(args, "--socket").map(PathBuf::from).unwrap_or_else(default_socket);
    let usage = "usage: linuxai-core training review-template --export DIR\n\
                 \x20      linuxai-core training review-submit FILE\n\
                 \x20      linuxai-core training curate --export DIR --out DIR --manifest FILE [--test-fraction 0.2] [--include-claude-labels]\n\
                 \x20      linuxai-core training split --rows FILE --manifest FILE [--all-test] [--test-fraction 0.2]";
    match args.get(2).map(String::as_str) {
        Some("review-template") => {
            let export = arg(args, "--export").ok_or_else(|| other(usage.into()))?;
            for t in curation::review_template(Path::new(&export)).map_err(other)? {
                println!("{t}");
            }
            Ok(())
        }
        Some("review-submit") => {
            // One review per line (the template, filled in). Each is recorded by the core with who sent it.
            let file = args.get(3).filter(|a| !a.starts_with("--")).ok_or_else(|| other(usage.into()))?;
            let c = client::Client::new(socket());
            let text = std::fs::read_to_string(file)?;
            let (mut ok, mut failed) = (0, 0);
            for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
                let review: serde_json::Value = serde_json::from_str(line).map_err(|e| other(format!("line {}: {e}", n + 1)))?;
                let r = c.request("training_review", serde_json::json!({"review": review}))?;
                if r["ok"] == true {
                    ok += 1;
                } else {
                    failed += 1;
                    eprintln!("line {}: {}", n + 1, r["error"].as_str().unwrap_or("refused"));
                }
            }
            println!("{}", serde_json::json!({"recorded": ok, "refused": failed}));
            if failed > 0 { std::process::exit(1) } else { Ok(()) }
        }
        Some("curate") => {
            let (Some(export), Some(out), Some(manifest)) = (arg(args, "--export"), arg(args, "--out"), arg(args, "--manifest")) else {
                return Err(other(usage.into()));
            };
            let data = client::Client::new(socket()).request("training_data", serde_json::json!({}))?;
            if data["ok"] != true {
                return Err(other(data["error"].as_str().unwrap_or("the core said no").to_string()));
            }
            let o = curation::CurateOpts { export: export.into(), out: out.into(), manifest: manifest.into(),
                test_fraction: arg(args, "--test-fraction").and_then(|f| f.parse().ok()).unwrap_or(0.2),
                include_claude: args.iter().any(|a| a == "--include-claude-labels") };
            let m = curation::curate(&data, &o).map_err(other)?;
            println!("{}", serde_json::to_string_pretty(&m).unwrap_or_default());
            Ok(())
        }
        Some("split") => {
            // Rows (one JSON per line: message, input, output, source{message_id, thread, attachments}) grouped by whole
            // thread or load and assigned against the frozen manifest. --all-test freezes new groups as test (an eval set).
            let (Some(rows), Some(manifest)) = (arg(args, "--rows"), arg(args, "--manifest")) else { return Err(other(usage.into())) };
            let text = std::fs::read_to_string(&rows)?;
            let rows: Vec<serde_json::Value> = text.lines().filter(|l| !l.trim().is_empty())
                .map(|l| serde_json::from_str(l).map_err(|e| other(e.to_string()))).collect::<Result<_, _>>()?;
            let items: Vec<curation::Item> = rows.iter().map(|r| curation::item(r, &r["source"])).collect();
            let mp = Path::new(&manifest);
            let mut m = curation::load_manifest(mp).map_err(other)?;
            let fraction = arg(args, "--test-fraction").and_then(|f| f.parse().ok()).unwrap_or(0.2);
            let s = curation::assign(&items, &mut m, fraction, args.iter().any(|a| a == "--all-test"));
            m["rule"] = serde_json::json!("whole threads and loads: message ids and thread headers, load and payment references, \
                                           duplicate or quoted text, shared attachments; a group keeps its split for good");
            std::fs::write(mp, serde_json::to_string_pretty(&m).unwrap_or_default())?;
            for (r, s) in rows.iter().zip(s) {
                println!("{}", serde_json::json!({"message": r["message"], "split": s.as_ref().ok(), "held": s.err()}));
            }
            Ok(())
        }
        _ => Err(other(usage.into())),
    }
}

fn mail_cmd(args: &[String]) -> std::io::Result<()> {
    let client = client::Client::new(arg(args, "--socket").map(PathBuf::from).unwrap_or_else(default_socket));
    let cfg = mail::MailConfig::from_env();
    match args.get(2).map(String::as_str) {
        Some("ingest") => {
            // Files are the arguments that aren't a --flag or a flag's value.
            let mut files = Vec::new();
            let mut it = args.iter().skip(3);
            while let Some(a) = it.next() {
                if a.starts_with("--") {
                    it.next();
                } else {
                    files.push(a);
                }
            }
            for f in files {
                let raw = std::fs::read(f)?;
                match mail::ingest(&raw, &client, &cfg) {
                    Ok(r) => println!("{f}: {}", r),
                    Err(e) => eprintln!("{f}: {e}"),
                }
            }
            Ok(())
        }
        Some("check") => {
            // stdin {"subject", "text", "form"}: the form as the core would store it (the second check by code, the time-zone check, then the
            // code check for steering or payment-redirect wording). For measuring extractors (tests/extract_eval.py).
            let mut input = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
            let v: serde_json::Value = serde_json::from_str(&input).unwrap_or_default();
            let mut form = mail::check_form(&v["form"]);
            mail::apply_time_zone_check(&mut form, v["subject"].as_str().unwrap_or(""), v["text"].as_str().unwrap_or(""));
            mail::apply_code_check(&mut form, v["subject"].as_str().unwrap_or(""), v["text"].as_str().unwrap_or(""));
            println!("{form}");
            Ok(())
        }
        Some("watch") => {
            // Without our own server's authserv-id no sender can be verified, and a forged header could be taken as
            // proof (review M2): refuse to run rather than mark mail "sender verified" on the sender's word.
            if cfg.authserv_id.is_none() {
                eprintln!("linuxai mail: set LINUXAI_AUTHSERV_ID (your mail server's name in its Authentication-Results headers)");
                std::process::exit(2);
            }
            client.wait_until_up();
            let every: u64 = std::env::var("LINUXAI_MAIL_EVERY").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
            loop {
                match mail::poll_imap(&client, &cfg) {
                    Ok(0) => {}
                    Ok(n) => eprintln!("linuxai mail: ingested {n} message(s)"),
                    Err(e) => eprintln!("linuxai mail: {e}"),
                }
                std::thread::sleep(Duration::from_secs(every));
            }
        }
        _ => {
            eprintln!("usage: linuxai-core mail ingest FILE.eml... | linuxai-core mail watch");
            std::process::exit(2);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    crash::install(args.get(1).map(String::as_str).unwrap_or("linuxai-core"));
    let result = match args.get(1).map(String::as_str) {
        Some("daemon") => daemon(&args),
        Some("ctl") => ctl(&args),
        Some("follow") => (|| -> std::io::Result<()> {
            // Every event from now on, one JSON object per line (for the screen's always-on layer).
            let c = client::Client::new(arg(&args, "--socket").map(PathBuf::from).unwrap_or_else(default_socket));
            c.wait_until_up();
            let mut out = std::io::stdout().lock();
            for ev in c.follow(None)? {
                if writeln!(out, "{ev}").and_then(|_| out.flush()).is_err() {
                    break;
                }
            }
            Ok(())
        })(),
        Some("check") => {
            // linuxai-core check [FILE.json | '<plan json>']   (no argument: the plan on stdin)
            let given = args.get(2).map(String::as_str).unwrap_or("/dev/stdin");
            let text = if given.trim_start().starts_with('{') { given.to_string() } else {
                match std::fs::read_to_string(given) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("linuxai-core check: can't read {given}: {e}");
                        std::process::exit(2);
                    }
                }
            };
            let plan: Value = match serde_json::from_str(&text) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("linuxai-core check: that plan isn't valid JSON: {e}");
                    std::process::exit(2);
                }
            };
            let mem = memory::Memory::in_memory();
            let r = engine::check(&plan, &mem, "ai", 0.8);
            println!("{}", serde_json::to_string_pretty(&r).unwrap());
            Ok(())
        }
        Some("reach") => reach::run(client::Client::new(arg(&args, "--socket").map(PathBuf::from).unwrap_or_else(default_socket))),
        Some("mail") => mail_cmd(&args),
        Some("training") => training_cmd(&args),
        Some("export-training") => (|| -> std::io::Result<()> {
            // linuxai-core export-training --out DIR [--include-claude-labels] [--mail-dir DIR]: examples for teaching a
            // local model, from what LinuxAI recorded (docs/LOCAL_MODEL.md). Run with sudo: the raw mail is the mail
            // organ's; the files are handed to whoever ran it.
            let Some(out) = arg(&args, "--out") else {
                eprintln!("usage: linuxai-core export-training --out DIR [--include-claude-labels] [--mail-dir DIR]");
                std::process::exit(2);
            };
            let c = client::Client::new(arg(&args, "--socket").map(PathBuf::from).unwrap_or_else(default_socket));
            let data = c.request("training_data", serde_json::json!({}))?;
            if data["ok"] != true {
                return Err(std::io::Error::other(data["error"].as_str().unwrap_or("the core said no").to_string()));
            }
            let image_mail = PathBuf::from("/var/lib/linuxai-mail/raw");
            let mail_dir = arg(&args, "--mail-dir").map(PathBuf::from)
                .or_else(|| std::env::var("LINUXAI_MAIL_DIR").ok().map(PathBuf::from))
                .unwrap_or_else(|| if image_mail.is_dir() { image_mail } else { mail::MailConfig::from_env().mail_dir });
            let o = training::Opts { out: PathBuf::from(out), mail_dir, authserv_id: std::env::var("LINUXAI_AUTHSERV_ID").ok(),
                                     include_claude: args.iter().any(|a| a == "--include-claude-labels") };
            let m = training::write(&data, &o).map_err(std::io::Error::other)?;
            println!("{}", serde_json::to_string_pretty(&m).unwrap_or_default());
            Ok(())
        })(),
        Some("models") => {
            // linuxai-core models local | linuxai-core models fetch <name>: small models that run on this machine.
            let r = match args.get(2).map(String::as_str) {
                Some("fetch") => match args.get(3) {
                    Some(name) => models::fetch_local_model(name, &models::curl_download).unwrap_or_else(|e| serde_json::json!({"ok": false, "error": e})),
                    None => serde_json::json!({"ok": false, "error": "which model? see: linuxai-core models local"}),
                },
                _ => models::local_models(),
            };
            println!("{}", serde_json::to_string_pretty(&r).unwrap());
            Ok(())
        }
        Some("browser") => browser::run(
            arg(&args, "--socket").map(PathBuf::from).unwrap_or_else(browser::default_socket),
            arg(&args, "--profile").map(PathBuf::from).unwrap_or_else(browser::default_profile),
            args.iter().any(|a| a == "--headless"),
            Some(client::Client::new(arg(&args, "--core").map(PathBuf::from).unwrap_or_else(default_socket))),
        ),
        Some("image") => {
            let client = client::Client::new(arg(&args, "--socket").map(PathBuf::from).unwrap_or_else(default_socket));
            let cfg = images::ImageConfig::from_env();
            let req: Value = match args.get(2).map(String::as_str) {
                Some("caps") => json!({"op": "caps"}),
                Some("do") => serde_json::from_str(args.get(3).map(String::as_str).unwrap_or("")).unwrap_or(json!({})),
                _ => {
                    eprintln!("usage: linuxai-core image caps | image do '<json>'");
                    std::process::exit(2);
                }
            };
            println!("{}", images::handle(&req, &client, &cfg));
            Ok(())
        }
        Some("craft") => {
            // linuxai-core craft [--socket PATH]  |  craft do '<json>'  |  craft apps
            let socket = arg(&args, "--socket").map(PathBuf::from).unwrap_or_else(craft::default_socket);
            match args.get(2).map(String::as_str) {
                Some("do") => {
                    let req: Value = serde_json::from_str(args.get(3).map(String::as_str).unwrap_or("")).unwrap_or(json!({}));
                    println!("{}", craft::request(&socket, &req));
                    Ok(())
                }
                Some("apps") => {
                    println!("{}", craft::Organ::new(craft::CraftConfig::from_env(), None).handle(&json!({"op": "apps"})));
                    Ok(())
                }
                _ => {
                    let core = client::Client::new(arg(&args, "--core").map(PathBuf::from).unwrap_or_else(default_socket));
                    craft::run(socket, Some(Box::new(core)))
                }
            }
        }
        Some("blender") => {
            let client = client::Client::new(arg(&args, "--socket").map(PathBuf::from).unwrap_or_else(default_socket));
            let cfg = blender::BlenderConfig::from_env();
            let req: Value = match args.get(2).map(String::as_str) {
                Some("caps") => json!({"op": "caps"}),
                Some("do") => serde_json::from_str(args.get(3).map(String::as_str).unwrap_or("")).unwrap_or(json!({})),
                _ => {
                    eprintln!("usage: linuxai-core blender caps | blender do '<json>'");
                    std::process::exit(2);
                }
            };
            println!("{}", blender::handle(&req, &client, &cfg));
            Ok(())
        }
        Some("voice") => {
            let r = match args.get(2).map(String::as_str) {
                Some("caps") => voice::caps(),
                Some("listen") => voice::listen(std::time::Duration::from_secs(arg(&args, "--max").and_then(|m| m.parse().ok()).unwrap_or(60))),
                Some("transcribe") => match voice::transcribe(std::path::Path::new(args.get(3).map(String::as_str).unwrap_or(""))) {
                    Ok(t) => json!({"ok": true, "text": t}),
                    Err(e) => json!({"ok": false, "error": e}),
                },
                Some("say") => {
                    let mut text = String::new();
                    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut text);
                    match voice::say(&text) {
                        Ok(()) => json!({"ok": true}),
                        Err(e) => json!({"ok": false, "error": e}),
                    }
                }
                _ => {
                    eprintln!("usage: linuxai-core voice caps | listen [--max SECS] | transcribe FILE | say");
                    std::process::exit(2);
                }
            };
            println!("{r}");
            Ok(())
        }
        Some("calendar") => (|| -> std::io::Result<()> {
            // linuxai-core calendar import FILE.ics [--name NAME] [--invite] | calendar watch
            let client = client::Client::new(arg(&args, "--socket").map(PathBuf::from).unwrap_or_else(default_socket));
            match args.get(2).map(String::as_str) {
                Some("import") => {
                    let file = args.get(3).ok_or_else(|| std::io::Error::other("which .ics file?"))?;
                    let ics = std::fs::read_to_string(file)?;
                    let invite = args.iter().any(|a| a == "--invite");
                    let name = arg(&args, "--name").unwrap_or_else(|| std::path::Path::new(file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default());
                    let r = client.request("calendar_import", json!({"ics": ics, "kind": if invite { "invite" } else { "feed" },
                        "source": {"name": name, "file": file}}))?;
                    println!("{r}");
                    Ok(())
                }
                Some("watch") => {
                    // Subscribed calendars: LINUXAI_CALENDARS="work=https://...ics;school=https://...ics", every 15 min.
                    client.wait_until_up();
                    let every: u64 = std::env::var("LINUXAI_CALENDAR_EVERY").ok().and_then(|v| v.parse().ok()).unwrap_or(900);
                    loop {
                        for pair in std::env::var("LINUXAI_CALENDARS").unwrap_or_default().split(';').filter(|p| !p.trim().is_empty()) {
                            let (name, url) = pair.split_once('=').unwrap_or(("subscribed", pair));
                            match std::process::Command::new("curl").args(["-fsSL", "--max-time", "60", url.trim()]).output() {
                                Ok(o) if o.status.success() => {
                                    let r = client.request("calendar_import", json!({"ics": String::from_utf8_lossy(&o.stdout), "kind": "feed",
                                        "source": {"name": name.trim(), "url": url.trim()}}));
                                    eprintln!("linuxai calendar: {}: {}", name.trim(), r.map(|v| v.to_string()).unwrap_or_else(|e| e.to_string()));
                                }
                                Ok(o) => eprintln!("linuxai calendar: {}: {}", name.trim(), String::from_utf8_lossy(&o.stderr).trim()),
                                Err(e) => eprintln!("linuxai calendar: {e}"),
                            }
                        }
                        std::thread::sleep(Duration::from_secs(every));
                    }
                }
                _ => {
                    eprintln!("usage: linuxai-core calendar import FILE.ics [--name NAME] [--invite] | calendar watch");
                    std::process::exit(2);
                }
            }
        })(),
        Some("compositor") => compositor::run(
            arg(&args, "--socket").map(PathBuf::from).unwrap_or_else(compositor::default_socket),
            Some(client::Client::new(arg(&args, "--core").map(PathBuf::from).unwrap_or_else(default_socket))),
        ),
        Some("snapshot") => {
            println!("{}", serde_json::to_string_pretty(&host::snapshot(true, &Value::Null)).unwrap());
            Ok(())
        }
        Some("verbs") => {
            println!("{}", serde_json::to_string_pretty(&verbs::registry_json()).unwrap());
            Ok(())
        }
        _ => {
            eprintln!("usage: linuxai-core daemon|ctl|check|snapshot|verbs|reach|mail|browser|image|voice|compositor|calendar|blender|craft  (see source header)");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("linuxai-core: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
