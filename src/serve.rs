use crate::index::{Hit, find_duplicates_for, open_db, record_open, remove_path, search};
use crate::query::parse_query_filtered;
use crate::thumb::{can_thumb, ensure_thumb};
use serde::Deserialize;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Request {
    Query {
        id: u64,
        text: String,
        #[serde(default)]
        removed: Vec<String>,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    Opened {
        path: String,
    },
    Dups {
        id: u64,
        path: String,
    },
    Trash {
        path: String,
    },
}

fn default_limit() -> usize {
    40
}

struct ThumbJob {
    query_id: u64,
    items: Vec<(i64, PathBuf, String)>,
}

fn write_line(out: &Arc<Mutex<io::Stdout>>, val: &serde_json::Value) {
    if let Ok(mut guard) = out.lock() {
        let _ = writeln!(guard, "{val}");
        let _ = guard.flush();
    }
}

pub fn failure(what: &str, err: &impl std::fmt::Display) -> serde_json::Value {
    serde_json::json!({ "message": format!("Couldn't {what}"), "detail": err.to_string() })
}

pub fn result_line(
    id: u64,
    chips: &serde_json::Value,
    outcome: &Result<Vec<Hit>, rusqlite::Error>,
) -> serde_json::Value {
    match outcome {
        Ok(hits) => serde_json::json!({ "op": "result", "id": id, "chips": chips, "hits": hits }),
        Err(e) => serde_json::json!({
            "op": "result",
            "id": id,
            "chips": chips,
            "hits": [],
            "error": failure("search the index", e),
        }),
    }
}

pub fn run_stdio(db_path: &Path) -> io::Result<()> {
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let conn = match open_db(db_path) {
        Ok(conn) => conn,
        Err(e) => {
            let mut line = failure("open the index", &e);
            line["op"] = "error".into();
            line["fatal"] = true.into();
            write_line(&stdout, &line);
            return Err(io::Error::other(e.to_string()));
        }
    };
    let latest_query = Arc::new(AtomicU64::new(0));
    let (tx, rx) = mpsc::channel::<ThumbJob>();

    let worker_out = Arc::clone(&stdout);
    let worker_latest = Arc::clone(&latest_query);
    let worker = thread::spawn(move || {
        while let Ok(job) = rx.recv() {
            for (hit_id, path, kind) in job.items {
                if worker_latest.load(Ordering::Acquire) != job.query_id {
                    break;
                }
                if let Some(file) = ensure_thumb(&path, &kind) {
                    if worker_latest.load(Ordering::Acquire) != job.query_id {
                        break;
                    }
                    write_line(
                        &worker_out,
                        &serde_json::json!({
                            "op": "thumb",
                            "id": job.query_id,
                            "hitId": hit_id,
                            "file": file,
                        }),
                    );
                }
            }
        }
    });

    write_line(
        &stdout,
        &serde_json::json!({
            "kura": 1,
            "caps": ["query", "chips", "thumbs", "opened", "dups", "trash"],
        }),
    );

    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let Ok(raw) = line else { break };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let mut line = failure("read that request", &e);
                line["op"] = "error".into();
                write_line(&stdout, &line);
                continue;
            }
        };
        match req {
            Request::Query {
                id,
                text,
                removed,
                limit,
            } => {
                latest_query.store(id, Ordering::Release);
                let parsed = parse_query_filtered(&text, &removed);
                let outcome = search(&conn, &parsed, limit.clamp(1, 200));
                let pending_thumbs: Vec<(i64, PathBuf, String)> = outcome
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .filter(|h| h.thumb.is_none() && can_thumb(&h.kind))
                    .take(18)
                    .map(|h| (h.id, PathBuf::from(&h.path), h.kind.clone()))
                    .collect();

                let chips = serde_json::to_value(&parsed.chips).unwrap_or_default();
                write_line(&stdout, &result_line(id, &chips, &outcome));

                if !pending_thumbs.is_empty() {
                    let _ = tx.send(ThumbJob {
                        query_id: id,
                        items: pending_thumbs,
                    });
                }
            }
            Request::Opened { path } => {
                if let Err(e) = record_open(&conn, &path) {
                    let mut line = failure("remember that open", &e);
                    line["op"] = "error".into();
                    write_line(&stdout, &line);
                }
            }
            Request::Trash { path } => {
                let removed =
                    !Path::new(&path).exists() && remove_path(&conn, &path).unwrap_or(false);
                write_line(
                    &stdout,
                    &serde_json::json!({ "op": "trashed", "path": path, "removed": removed }),
                );
            }
            Request::Dups { id, path } => {
                let line = match find_duplicates_for(&conn, &path) {
                    Ok(paths) => {
                        serde_json::json!({ "op": "dups", "id": id, "path": path, "paths": paths })
                    }
                    Err(e) => serde_json::json!({
                        "op": "dups",
                        "id": id,
                        "path": path,
                        "paths": [],
                        "error": failure("look for copies", &e),
                    }),
                };
                write_line(&stdout, &line);
            }
        }
    }

    drop(tx);
    let _ = worker.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_failures_are_reported_not_swallowed() {
        let chips = serde_json::json!([]);
        let err = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(1),
            Some("no such column: T.path_tokens".into()),
        );
        let line = result_line(9, &chips, &Err(err));
        assert_eq!(line["op"], "result");
        assert_eq!(line["id"], 9);
        assert_eq!(line["hits"], serde_json::json!([]));
        assert_eq!(line["error"]["message"], "Couldn't search the index");
        assert!(
            line["error"]["detail"]
                .as_str()
                .unwrap()
                .contains("path_tokens")
        );
        let ok = result_line(9, &chips, &Ok(Vec::new()));
        assert!(ok.get("error").is_none());
    }
}
