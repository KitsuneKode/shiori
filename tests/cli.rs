use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const SECRETS: [&str; 4] = [
    "sk-proj-abcdefghijklmnopqrstuvwx1234",
    "ghp_0123456789abcdefghijABCDEFGHIJ012345",
    "AKIAIOSFODNN7EXAMPLE",
    "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
];

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(tag: &str) -> Sandbox {
        let root = std::env::temp_dir().join(format!("kura-cli-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["home/Documents", "bin", "share", "cache", "state"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let fake = root.join("bin/pdftotext");
        let text = format!(
            "Invoice from Cursor for the Pro plan\nAPI key {}\ntoken {} aws {}\nsession {}\n",
            SECRETS[0], SECRETS[1], SECRETS[2], SECRETS[3]
        );
        fs::write(&fake, format!("#!/bin/sh\ncat <<'EOF'\n{text}EOF\n")).unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        Sandbox { root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn db(&self) -> PathBuf {
        self.root.join("share/kura/index.db")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kura"));
        cmd.args(args)
            .env_clear()
            .env("HOME", self.home())
            .env("XDG_DATA_HOME", self.root.join("share"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            );
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        let out = self.command(args).output().unwrap();
        assert!(
            out.status.success(),
            "kura {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        serde_json::from_slice(&self.run(args).stdout).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn exclusion_is_reversible_and_never_edits_the_image_or_sidecar() {
    let sb = Sandbox::new("exclude");
    let image = sb.home().join("Documents/example.png");
    let sidecar = image.with_extension("png.ocr.json");
    fs::write(&image, b"image").unwrap();
    fs::write(&sidecar, r#"{"text":"kingfisher"}"#).unwrap();
    sb.run(&["index"]);
    let review = || sb.json(&["review"])["images"][0].clone();
    assert_eq!(review()["ocr_source"], "sidecar");
    assert!(!review().to_string().contains("kingfisher"));
    sb.run(&["exclude", image.to_str().unwrap()]);
    assert_eq!(
        sb.json(&["search", "kingfisher"])["hits"],
        serde_json::json!([])
    );
    sb.run(&["index"]);
    assert_eq!(review()["status"], "excluded");
    assert_eq!(
        sb.json(&["search", "example"])["hits"],
        serde_json::json!([])
    );
    sb.run(&["include", image.to_str().unwrap()]);
    sb.run(&["index"]);
    assert_eq!(review()["status"], "searchable");
    assert_eq!(fs::read(&image).unwrap(), b"image");
    assert_eq!(
        fs::read_to_string(&sidecar).unwrap(),
        r#"{"text":"kingfisher"}"#
    );
}

#[test]
fn backfill_is_bounded_and_never_bypasses_a_private_sidecar() {
    let sb = Sandbox::new("backfill");
    let fake = sb.root.join("bin/tesseract");
    fs::write(&fake, "#!/bin/sh\necho kingfisher\n").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let shots = sb.home().join("Pictures/Screenshots");
    fs::create_dir_all(&shots).unwrap();
    for name in ["a.png", "b.png", "c.png"] {
        fs::write(shots.join(name), b"image").unwrap();
    }
    fs::write(shots.join("a.png.ocr.json"), r#"{"text":"oldword"}"#).unwrap();
    assert_eq!(sb.json(&["index"])["ocr_attempts"], 0);
    fs::write(
        shots.join("a.png.ocr.json"),
        r#"{"private":true,"text":"oldword"}"#,
    )
    .unwrap();
    let stats = sb.json(&["index", "--backfill=1"]);
    assert_eq!(
        sb.json(&["search", "oldword"])["hits"],
        serde_json::json!([])
    );
    assert_eq!(sb.json(&["review"])["images"][0]["status"], "withheld");
    if stats["ocr_attempts"] == 1 {
        assert_eq!(stats["ocr_completed"], 1);
        sb.run(&["index"]);
        assert_eq!(
            sb.json(&["search", "kingfisher"])["hits"][0]["ocr_source"],
            "tesseract"
        );
        assert_eq!(sb.json(&["index", "--ocr"])["ocr_attempts"], 1);
    } else {
        assert_eq!(stats["ocr_attempts"], 0, "battery operation skips backfill");
    }
}

#[test]
fn cached_shot_refreshes_without_image_changes() {
    let sb = Sandbox::new("kuwai");
    let shots = sb.home().join("Pictures/Screenshots");
    let cache = sb.root.join("cache/kuwai");
    fs::create_dir_all(&shots).unwrap();
    fs::create_dir_all(&cache).unwrap();
    let image = shots.join("example.png");
    fs::write(&image, b"image").unwrap();
    let modified = image.metadata().unwrap().modified().unwrap();
    let seconds = modified
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    sb.run(&["index"]);
    let db = rusqlite::Connection::open(cache.join("shots-index.db")).unwrap();
    db.execute_batch("CREATE TABLE shots(path TEXT PRIMARY KEY, size INTEGER, mtime REAL, ocr TEXT, has_secret INTEGER)").unwrap();
    db.execute(
        "INSERT INTO shots VALUES(?1,5,?2,'kingfisher',0)",
        (image.to_str().unwrap(), seconds),
    )
    .unwrap();
    let hits = |term| sb.json(&["search", term])["hits"].as_array().unwrap().len();
    assert_eq!(sb.json(&["index"])["indexed"], 1);
    assert_eq!(hits("kingfisher"), 1);
    assert_eq!(sb.json(&["index"])["indexed"], 0);
    db.execute("UPDATE shots SET ocr='egret'", []).unwrap();
    sb.run(&["index"]);
    assert_eq!(hits("kingfisher"), 0);
    assert_eq!(hits("egret"), 1);
    db.execute("UPDATE shots SET has_secret=1", []).unwrap();
    sb.run(&["index"]);
    assert_eq!(hits("egret"), 0);
    db.execute("UPDATE shots SET has_secret=0,mtime=mtime-1", [])
        .unwrap();
    sb.run(&["index"]);
    assert_eq!(hits("egret"), 0);
}

#[test]
fn replacement_with_same_size_and_mtime_cannot_reuse_sidecar() {
    let sb = Sandbox::new("replace");
    let image = sb.home().join("Documents/example.png");
    fs::write(&image, b"image").unwrap();
    let modified = image.metadata().unwrap().modified().unwrap();
    let sidecar = image.with_extension("png.ocr.json");
    fs::write(&sidecar, r#"{"text":"kingfisher"}"#).unwrap();
    sb.run(&["index"]);
    let replacement = image.with_extension("tmp");
    fs::write(&replacement, b"other").unwrap();
    fs::File::open(&replacement)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::rename(&replacement, &image).unwrap();
    sb.run(&["index"]);
    sb.run(&["index"]);
    assert_eq!(
        sb.json(&["search", "kingfisher"])["hits"],
        serde_json::json!([])
    );
    fs::write(&sidecar, r#"{"text":"bluebird"}"#).unwrap();
    sb.run(&["index"]);
    assert_eq!(
        sb.json(&["search", "bluebird"])["hits"][0]["match"]["field"],
        "body"
    );
}

#[test]
fn removed_sidecar_invalidates_search_and_completion() {
    let sb = Sandbox::new("invalidate");
    let sidecar = sb.home().join("Documents/example.png.ocr.json");
    fs::write(sb.home().join("Documents/example.png"), b"image").unwrap();
    fs::write(&sidecar, r#"{"text":"kingfisher"}"#).unwrap();
    sb.run(&["index"]);
    let search = || sb.json(&["search", "kingfisher"])["hits"].clone();
    assert_eq!(search().as_array().unwrap().len(), 1);
    fs::remove_file(sidecar).unwrap();
    sb.run(&["index"]);
    assert_eq!(search(), serde_json::json!([]));
    let db = rusqlite::Connection::open(sb.db()).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT ocr_done FROM files WHERE name='example.png'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn index_search_redact_and_prune_end_to_end() {
    let sb = Sandbox::new("e2e");
    let docs = sb.home().join("Documents");
    fs::write(docs.join("statement-march.pdf"), b"%PDF-1.4 fake").unwrap();
    fs::write(docs.join("cursor-invoice.txt"), b"plain").unwrap();
    fs::write(docs.join("old-note.txt"), b"gone soon").unwrap();

    let stats = sb.json(&["index"]);
    assert_eq!(stats["indexed"], 3);
    assert_eq!(stats["hashed"], 3);

    assert_eq!(mode(&sb.root.join("share/kura")), 0o700);
    assert_eq!(mode(&sb.db()), 0o600);

    let found = sb.json(&["search", "invoice", "cursor"]);
    let hits = found["hits"].as_array().unwrap();
    let names: Vec<&str> = hits.iter().map(|h| h["name"].as_str().unwrap()).collect();
    assert_eq!(hits.len(), 2, "{names:?}");
    let pdf = hits
        .iter()
        .find(|h| h["name"] == "statement-march.pdf")
        .unwrap();
    assert!(pdf["snippet"].as_str().unwrap().contains("Cursor"), "{pdf}");

    let raw = String::from_utf8(sb.run(&["search", "api", "key"]).stdout).unwrap();
    assert!(raw.contains("[redacted]"), "{raw}");
    for secret in SECRETS {
        assert!(
            !raw.contains(secret),
            "secret leaked into search output: {secret}"
        );
    }

    let conn = rusqlite::Connection::open(sb.db()).unwrap();
    let body: String = conn
        .query_row(
            "SELECT body FROM files WHERE name = 'statement-march.pdf'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    for secret in SECRETS {
        assert!(!body.contains(secret), "secret stored in index: {secret}");
    }
    let leaked: i64 = conn
        .query_row(
            "SELECT count(*) FROM files_fts WHERE files_fts MATCH '\"AKIAIOSFODNN7EXAMPLE\"'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0);
    drop(conn);

    fs::remove_file(docs.join("old-note.txt")).unwrap();
    let again = sb.json(&["index"]);
    assert_eq!(again["pruned"], 1);
    assert_eq!(again["skipped"], 2);
    let none = sb.json(&["search", "old", "note"]);
    assert!(none["hits"].as_array().unwrap().is_empty());
}

#[test]
fn serve_answers_multi_word_queries_without_error() {
    let sb = Sandbox::new("serve");
    fs::write(
        sb.home().join("Documents/statement-march.pdf"),
        b"%PDF-1.4 fake",
    )
    .unwrap();
    sb.run(&["index"]);

    let mut child = sb
        .command(&["serve", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let hello: serde_json::Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(hello["kura"], 1);

    writeln!(stdin, r#"{{"op":"query","id":1,"text":"invoice cursor"}}"#).unwrap();
    stdin.flush().unwrap();
    let result: serde_json::Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(result["op"], "result");
    assert_eq!(result["id"], 1);
    assert!(result.get("error").is_none(), "{result}");
    assert_eq!(result["hits"].as_array().unwrap().len(), 1);

    writeln!(stdin, "not json").unwrap();
    stdin.flush().unwrap();
    let err: serde_json::Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(err["op"], "error");
    assert!(err["message"].as_str().unwrap().starts_with("Couldn't"));

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

fn seed_loop_c(sb: &Sandbox) {
    let shots = sb.home().join("Pictures/Screenshots");
    fs::create_dir_all(&shots).unwrap();
    fs::write(shots.join("shot-7.png"), b"\x89PNG fake").unwrap();
    fs::write(
        shots.join("shot-7.png.ocr.json"),
        format!(
            r#"{{"text":"pelican deploy dashboard token {}","lang":"eng","words":[]}}"#,
            SECRETS[1]
        ),
    )
    .unwrap();

    let reaper = sb.root.join("reaper-projects/vid-demo");
    fs::create_dir_all(&reaper).unwrap();
    fs::write(
        reaper.join("notes.jsonl"),
        "{\"chapter\":\"Intro\",\"text\":\"walk through the heron flow\"}\n",
    )
    .unwrap();

    let history = sb.root.join("state/voxtype/history.jsonl");
    fs::create_dir_all(history.parent().unwrap()).unwrap();
    fs::write(
        &history,
        concat!(
            "{\"ts\":\"2026-12-01T10:00:00+05:30\",\"raw\":\"um\",\"clean\":\"Book the otter budget review\"}\n",
            "{\"ts\":\"2026-12-01T10:01:00+05:30\",\"raw\":\"p\",\"clean\":\"my lynx passcode\",\"pp_private\":true}\n",
        ),
    )
    .unwrap();

    let meetings = sb.root.join("share/voxtype/meetings");
    fs::create_dir_all(&meetings).unwrap();
    let conn = rusqlite::Connection::open(meetings.join("index.db")).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE meetings (id TEXT PRIMARY KEY, title TEXT, started_at INTEGER NOT NULL, ended_at INTEGER,
            duration_secs INTEGER, status TEXT NOT NULL DEFAULT 'active', chunk_count INTEGER NOT NULL DEFAULT 0,
            storage_path TEXT);
         CREATE VIRTUAL TABLE meeting_search USING fts5(text, meeting_id UNINDEXED, kind UNINDEXED,
            segment_id UNINDEXED, start_ms UNINDEXED, speaker UNINDEXED, speaker_key UNINDEXED);
         INSERT INTO meetings VALUES ('m1', 'Budget review', 1796200000, 1796203600, 3600, 'completed', 4, NULL);
         INSERT INTO meeting_search (text, meeting_id, kind, speaker)
            VALUES ('the otter budget doubles next quarter, key {}', 'm1', 'segment', 'Mira');",
        SECRETS[2]
    ))
    .unwrap();
}

fn mcp_session(sb: &Sandbox, requests: &[serde_json::Value]) -> (Vec<serde_json::Value>, String) {
    let mut child = sb
        .command(&["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for req in requests {
        writeln!(stdin, "{req}").unwrap();
    }
    writeln!(stdin, "this is not json").unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let replies = stdout
        .lines()
        .map(|l| {
            serde_json::from_str::<serde_json::Value>(l).expect("every stdout line is JSON-RPC")
        })
        .collect();
    (replies, String::from_utf8_lossy(&out.stderr).into_owned())
}

fn tool_call(id: i64, name: &str, args: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": args } })
}

#[test]
fn loop_c_sources_index_and_serve_over_mcp() {
    let sb = Sandbox::new("loopc");
    seed_loop_c(&sb);
    let reaper_dir = sb.root.join("reaper-projects");
    let index = |sb: &Sandbox| -> serde_json::Value {
        let out = sb
            .command(&["index"])
            .env("KURA_REAPER_DIR", &reaper_dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let stats = index(&sb);
    assert_eq!(stats["sources"]["meetings"], 1, "{stats}");
    assert_eq!(stats["sources"]["dictations"], 1, "{stats}");
    assert_eq!(stats["sources"]["notes"], 1, "{stats}");
    assert_eq!(stats["sources"]["private_skipped"], 1, "{stats}");
    let again = index(&sb);
    assert_eq!(again["sources"]["meetings"], 0, "{again}");
    assert_eq!(again["sources"]["unchanged"], 3, "{again}");

    let found = sb.json(&["search", "--json", "meetings", "otter"]);
    let hits = found["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{found}");
    assert_eq!(hits[0]["kind"], "meeting");
    assert_eq!(hits[0]["source"], "meeting");
    assert_eq!(hits[0]["name"], "Budget review");

    let db_before = fs::read(sb.db()).unwrap();
    let (replies, stderr) = mcp_session(
        &sb,
        &[
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "cli-test", "version": "0" } } }),
            serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            tool_call(
                3,
                "kura_search",
                serde_json::json!({ "query": "pelican", "kind": "screenshot" }),
            ),
            tool_call(4, "kura_search", serde_json::json!({ "query": "otter" })),
            tool_call(5, "kura_recent", serde_json::json!({ "kind": "dictation" })),
            tool_call(
                6,
                "kura_get_context",
                serde_json::json!({ "path": "voxtype-meeting:m1" }),
            ),
        ],
    );
    assert!(stderr.contains("read-only"), "{stderr}");
    assert_eq!(replies.len(), 7, "{replies:?}");
    assert!(replies.iter().all(|r| r["jsonrpc"] == "2.0"));
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(replies[1]["result"]["tools"].as_array().unwrap().len(), 3);

    let shot = &replies[2]["result"]["structuredContent"]["results"];
    assert_eq!(shot.as_array().unwrap().len(), 1, "{shot}");
    assert_eq!(shot[0]["kind"], "screenshot");
    assert_eq!(shot[0]["match_field"], "body");
    assert_eq!(shot[0]["ocr_source"], "sidecar");
    assert!(
        shot[0]["uri"]
            .as_str()
            .unwrap()
            .ends_with("Screenshots/shot-7.png")
    );

    let kinds: Vec<&str> = replies[3]["result"]["structuredContent"]["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["kind"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"meeting") && kinds.contains(&"dictation"),
        "{kinds:?}"
    );

    let recent = &replies[4]["result"]["structuredContent"]["results"];
    assert_eq!(recent.as_array().unwrap().len(), 1);
    assert_eq!(recent[0]["title"], "Book the otter budget review");

    let ctx = &replies[5]["result"]["structuredContent"];
    assert_eq!(ctx["meta"]["duration_secs"], 3600);
    assert!(
        ctx["excerpt"]
            .as_str()
            .unwrap()
            .contains("Mira: the otter budget")
    );
    assert_eq!(replies[6]["error"]["code"], -32700);

    let wire = serde_json::to_string(&replies).unwrap();
    for secret in SECRETS {
        assert!(!wire.contains(secret), "secret leaked over MCP: {secret}");
    }
    assert!(!wire.contains("lynx"), "private dictation leaked");
    assert_eq!(
        fs::read(sb.db()).unwrap(),
        db_before,
        "mcp must not write the index"
    );
}

#[test]
fn mcp_without_an_index_reports_a_tool_error_and_creates_nothing() {
    let sb = Sandbox::new("mcp-empty");
    let (replies, _) = mcp_session(
        &sb,
        &[tool_call(
            1,
            "kura_search",
            serde_json::json!({ "query": "x" }),
        )],
    );
    assert_eq!(replies[0]["result"]["isError"], true);
    assert!(!sb.db().exists());
    assert!(!sb.root.join("share/kura").exists());
}
