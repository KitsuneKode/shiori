use crate::index::{find_duplicates_for, open_db, record_open, remove_path, search};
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

pub fn run_stdio(db_path: &Path) -> io::Result<()> {
    let conn = open_db(db_path).map_err(|e| io::Error::other(e.to_string()))?;
    let stdout = Arc::new(Mutex::new(io::stdout()));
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
                write_line(
                    &stdout,
                    &serde_json::json!({ "op": "error", "message": e.to_string() }),
                );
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
                let hits = search(&conn, &parsed, limit.clamp(1, 200)).unwrap_or_default();
                let pending_thumbs: Vec<(i64, PathBuf, String)> = hits
                    .iter()
                    .filter(|h| h.thumb.is_none() && can_thumb(&h.kind))
                    .take(18)
                    .map(|h| (h.id, PathBuf::from(&h.path), h.kind.clone()))
                    .collect();

                write_line(
                    &stdout,
                    &serde_json::json!({
                        "op": "result",
                        "id": id,
                        "chips": parsed.chips,
                        "hits": hits,
                    }),
                );

                if !pending_thumbs.is_empty() {
                    let _ = tx.send(ThumbJob {
                        query_id: id,
                        items: pending_thumbs,
                    });
                }
            }
            Request::Opened { path } => {
                let _ = record_open(&conn, &path);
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
                let paths = find_duplicates_for(&conn, &path).unwrap_or_default();
                write_line(
                    &stdout,
                    &serde_json::json!({
                        "op": "dups",
                        "id": id,
                        "path": path,
                        "paths": paths,
                    }),
                );
            }
        }
    }

    drop(tx);
    let _ = worker.join();
    Ok(())
}
