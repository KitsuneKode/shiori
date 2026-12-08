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
