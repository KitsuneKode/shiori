use crate::origin::{load_browser_origins, origin_from_path_hint, origin_from_xattr};
use crate::query::ParsedQuery;
use crate::thumb::cached_thumb;
use rusqlite::{Connection, Result, params};
use serde::Serialize;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize)]
pub struct OriginInfo {
    pub kind: &'static str,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MatchInfo {
    pub field: &'static str,
    pub ranges: Vec<[usize; 2]>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub id: i64,
    pub path: String,
    pub name: String,
    pub kind: String,
    pub mime: String,
    pub size: u64,
    pub mtime: i64,
    pub origin_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<OriginInfo>,
    #[serde(rename = "match")]
    pub match_info: MatchInfo,
    pub thumb: Option<String>,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Serialize)]
pub struct DupGroup {
    pub size: u64,
    pub hash: String,
    pub paths: Vec<String>,
}

pub fn default_db_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/share"));
    base.join("kura").join("index.db")
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn open_db(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = NORMAL;
        CREATE TABLE IF NOT EXISTS files (
            id INTEGER PRIMARY KEY,
            path TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL,
            ext TEXT NOT NULL,
            kind TEXT NOT NULL,
            size INTEGER NOT NULL,
            mtime INTEGER NOT NULL,
            hidden INTEGER NOT NULL DEFAULT 0,
            origin_url TEXT NOT NULL DEFAULT '',
            origin_label TEXT NOT NULL DEFAULT '',
            body TEXT NOT NULL DEFAULT '',
            content_hash TEXT NOT NULL DEFAULT '',
            ocr_done INTEGER NOT NULL DEFAULT 0,
            open_count INTEGER NOT NULL DEFAULT 0,
            last_open INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_files_kind_mtime ON files(kind, mtime DESC);
        CREATE INDEX IF NOT EXISTS idx_files_size ON files(size);
        CREATE INDEX IF NOT EXISTS idx_files_origin ON files(origin_label);
        CREATE VIRTUAL TABLE IF NOT EXISTS files_fts USING fts5(
            name,
            path_tokens,
            origin_label,
            body,
            content='files',
            content_rowid='id',
            tokenize='unicode61 remove_diacritics 2'
        );
        CREATE VIRTUAL TABLE IF NOT EXISTS files_tri USING fts5(
            name,
            content='files',
            content_rowid='id',
            tokenize='trigram'
        );
        ",
    )?;
    Ok(conn)
}

pub fn classify_kind(path: &Path, ext: &str) -> &'static str {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "avif" | "gif")
        && (lower.contains("screenshot") || lower.contains("/reaper/") || lower.contains("shot-"))
    {
        return "screenshot";
    }
    match ext {
        "pdf" => "pdf",
        "png" | "jpg" | "jpeg" | "webp" | "avif" | "gif" | "svg" | "heic" => "image",
        "mp4" | "mkv" | "webm" | "mov" | "avi" => "video",
        "mp3" | "flac" | "ogg" | "wav" | "m4a" | "opus" => "audio",
        "doc" | "docx" | "odt" | "rtf" | "md" | "txt" | "pptx" | "xlsx" | "csv" => "document",
        "zip" | "tar" | "gz" | "xz" | "zst" | "7z" | "rar" => "archive",
        "rs" | "ts" | "tsx" | "js" | "mjs" | "py" | "lua" | "qml" | "sh" | "toml" | "json"
        | "yaml" | "yml" => "code",
        _ => "file",
    }
}

fn on_ac_power() -> bool {
    for name in ["ACAD", "AC", "AC0", "ADP0", "ADP1", "ACAD0"] {
        let p = format!("/sys/class/power_supply/{name}/online");
        if let Ok(v) = fs::read_to_string(p) {
            return v.trim() == "1";
        }
    }
    true
}

fn extract_text(path: &Path, kind: &str, allow_ocr: bool) -> (String, bool) {
    if kind == "pdf" {
        if let Ok(out) = Command::new("pdftotext")
            .args(["-l", "15", "-q"])
            .arg(path)
            .arg("-")
            .output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !text.is_empty() {
                return (text.chars().take(16_000).collect(), true);
            }
        }
        return (String::new(), false);
    }
    if allow_ocr
        && (kind == "screenshot" || kind == "image")
        && on_ac_power()
        && let Ok(out) = Command::new("nice")
            .args(["-n", "19", "tesseract"])
            .arg(path)
            .args(["stdout", "--psm", "3", "-l", "eng"])
            .output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return (text.chars().take(8_000).collect(), true);
    }
    (String::new(), false)
}

fn path_tokens(path: &Path) -> String {
    path.to_string_lossy().replace(['/', '_', '-', '.'], " ")
}

fn skip_dir(name: &str, include_hidden: bool) -> bool {
    if matches!(
        name,
        "node_modules"
            | "target"
            | ".git"
            | ".cache"
            | "dist"
            | "__pycache__"
            | ".venv"
            | ".cargo"
            | ".rustup"
    ) {
        return true;
    }
    !include_hidden && name.starts_with('.')
}

pub fn default_roots(home: &Path) -> Vec<PathBuf> {
    ["Downloads", "Documents", "Pictures", "Desktop", "Notes"]
        .into_iter()
        .map(|d| home.join(d))
        .filter(|p| p.is_dir())
        .collect()
}

pub fn index_roots(
    conn: &mut Connection,
    roots: &[PathBuf],
    include_hidden: bool,
    with_ocr: bool,
    home: &Path,
) -> Result<(usize, usize)> {
    let browser_origins = load_browser_origins(home);
    let mut indexed = 0usize;
    let mut skipped = 0usize;
    let tx = conn.transaction()?;

    for root in roots {
        let walker = WalkDir::new(root)
            .max_depth(8)
            .into_iter()
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                if e.file_type().is_dir() {
                    return !skip_dir(&e.file_name().to_string_lossy(), include_hidden);
                }
                true
            });

        for entry in walker.flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let hidden = path
                .components()
                .any(|c| c.as_os_str().to_string_lossy().starts_with('.'));
            if hidden && !include_hidden {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let size = meta.len() as i64;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let path_str = path.to_string_lossy().to_string();

            let existing: Option<(i64, i64, i64, i64)> = tx
                .query_row(
                    "SELECT id, mtime, size, ocr_done FROM files WHERE path = ?1",
                    params![path_str],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .ok();
            if let Some((_, old_m, old_s, old_ocr)) = existing
                && old_m == mtime
                && old_s == size
                && (!with_ocr || old_ocr == 1)
            {
                skipped += 1;
                continue;
            }

            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let kind = classify_kind(path, &ext);
            let (origin_url, origin_label) = origin_from_xattr(path)
                .or_else(|| browser_origins.get(path).cloned())
                .or_else(|| origin_from_path_hint(path))
                .unwrap_or_default();
            let (body, ocr_done) = extract_text(path, kind, with_ocr);

            tx.execute(
                "INSERT INTO files (path, name, ext, kind, size, mtime, hidden, origin_url, origin_label, body, ocr_done)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(path) DO UPDATE SET
                   name=excluded.name, ext=excluded.ext, kind=excluded.kind,
                   size=excluded.size, mtime=excluded.mtime, hidden=excluded.hidden,
                   origin_url=excluded.origin_url, origin_label=excluded.origin_label,
                   body=CASE WHEN excluded.body != '' THEN excluded.body ELSE files.body END,
                   ocr_done=CASE WHEN excluded.ocr_done = 1 THEN 1 ELSE files.ocr_done END",
                params![
                    path_str,
                    name,
                    ext,
                    kind,
                    size,
                    mtime,
                    i32::from(hidden),
                    origin_url,
                    origin_label,
                    body,
                    i32::from(ocr_done)
                ],
            )?;
            let row_id: i64 = tx.query_row(
                "SELECT id FROM files WHERE path = ?1",
                params![path_str],
                |r| r.get(0),
            )?;
            let ptoks = path_tokens(path);
            let _ = tx.execute("DELETE FROM files_fts WHERE rowid = ?1", params![row_id]);
            tx.execute(
                "INSERT INTO files_fts (rowid, name, path_tokens, origin_label, body) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![row_id, name, ptoks, origin_label, body],
            )?;
            let _ = tx.execute("DELETE FROM files_tri WHERE rowid = ?1", params![row_id]);
            tx.execute(
                "INSERT INTO files_tri (rowid, name) VALUES (?1, ?2)",
                params![row_id, name],
            )?;
            indexed += 1;
        }
    }

    tx.commit()?;
    Ok((indexed, skipped))
}

pub fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "heic" => "image/heic",
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "opus" => "audio/opus",
        "md" => "text/markdown",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "gz" => "application/gzip",
        "zst" => "application/zstd",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

fn origin_kind_for(label: &str, url: &str) -> &'static str {
    let low = label.to_ascii_lowercase();
    let u = url.to_ascii_lowercase();
    if low.contains("gmail") || u.contains("mail.google") {
        "gmail"
    } else if low.contains("whatsapp") || u.contains("whatsapp") {
        "whatsapp"
    } else if low.contains("github") || u.contains("github.com") {
        "github"
    } else if u.starts_with("local://screenshot") {
        "screenshot"
    } else if !url.is_empty() {
        "web"
    } else {
        "folder"
    }
}

fn build_origin(label: &str, url: &str) -> Option<OriginInfo> {
    if label.is_empty() && url.is_empty() {
        return None;
    }
    Some(OriginInfo {
        kind: origin_kind_for(label, url),
        label: if label.is_empty() {
            url.to_string()
        } else {
            label.to_string()
        },
        url: if url.is_empty() {
            None
        } else {
            Some(url.to_string())
        },
    })
}

fn find_match_info(name: &str, snippet: &str, terms: &[String]) -> MatchInfo {
    if terms.is_empty() {
        return MatchInfo {
            field: "name",
            ranges: Vec::new(),
        };
    }
    let name_low = name.to_ascii_lowercase();
    let mut ranges = Vec::new();
    for term in terms {
        let t = term.to_ascii_lowercase();
        if t.is_empty() {
            continue;
        }
        if let Some(pos) = name_low.find(&t) {
            ranges.push([pos, pos + t.len()]);
        }
    }
    if !ranges.is_empty() {
        ranges.sort_by_key(|r| r[0]);
        return MatchInfo {
            field: "name",
            ranges,
        };
    }
    let snip_low = snippet.to_ascii_lowercase();
    for term in terms {
        let t = term.to_ascii_lowercase();
        if t.is_empty() {
            continue;
        }
        if let Some(pos) = snip_low.find(&t) {
            ranges.push([pos, pos + t.len()]);
        }
    }
    ranges.sort_by_key(|r| r[0]);
    MatchInfo {
        field: if ranges.is_empty() { "path" } else { "body" },
        ranges,
    }
}

pub fn search(conn: &Connection, q: &ParsedQuery, limit: usize) -> Result<Vec<Hit>> {
    let mut clauses: Vec<String> = Vec::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();

    if !q.include_hidden {
        clauses.push("f.hidden = 0".into());
    }
    if !q.kinds.is_empty() {
        let ph: Vec<String> = q
            .kinds
            .iter()
            .map(|k| {
                values.push(k.clone().into());
                format!("?{}", values.len())
            })
            .collect();
        clauses.push(format!("f.kind IN ({})", ph.join(",")));
    }
    if let Some(ref origin) = q.origin {
        values.push(format!("%{}%", origin.to_ascii_lowercase()).into());
        let p = values.len();
        clauses.push(format!(
            "(lower(f.origin_label) LIKE ?{p} OR lower(f.origin_url) LIKE ?{p})"
        ));
    }
    if let Some(ref folder) = q.folder {
        values.push(format!("%/{}/%", folder.to_ascii_lowercase()).into());
        clauses.push(format!("lower(f.path) LIKE ?{}", values.len()));
    }
    if let Some(min_b) = q.min_bytes {
        values.push((min_b as i64).into());
        clauses.push(format!("f.size >= ?{}", values.len()));
    }
    if let Some(max_b) = q.max_bytes {
        values.push((max_b as i64).into());
        clauses.push(format!("f.size <= ?{}", values.len()));
    }
    if let Some(after) = q.after_epoch {
        values.push(after.into());
        clauses.push(format!("f.mtime >= ?{}", values.len()));
    }
    if let Some(before) = q.before_epoch {
        values.push(before.into());
        clauses.push(format!("f.mtime < ?{}", values.len()));
    }

    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as f64)
        .unwrap_or(0.0);

    let where_sql = if clauses.is_empty() {
        "1=1".to_string()
    } else {
        clauses.join(" AND ")
    };

    let mut hits = Vec::new();
    if q.terms.is_empty() {
        values.push((limit as i64).into());
        let sql = format!(
            "SELECT f.id, f.path, f.name, f.ext, f.kind, f.size, f.mtime, f.origin_label, f.origin_url, substr(f.body, 1, 180), f.open_count
             FROM files f WHERE {where_sql}
             ORDER BY f.mtime DESC LIMIT ?{}",
            values.len()
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values.iter()), |r| {
            let id: i64 = r.get(0)?;
            let path: String = r.get(1)?;
            let name: String = r.get(2)?;
            let ext: String = r.get(3)?;
            let kind: String = r.get(4)?;
            let mtime: i64 = r.get(6)?;
            let origin_label: String = r.get(7)?;
            let origin_url: String = r.get(8)?;
            let snippet: String = r.get(9)?;
            let opens: i64 = r.get(10)?;
            let age_days = ((now_s - mtime as f64).max(0.0)) / 86400.0;
            let score = (opens as f64 * 2.0) + 10.0 / (1.0 + age_days / 7.0);
            let thumb = cached_thumb(Path::new(&path));
            let origin = build_origin(&origin_label, &origin_url);
            let match_info = find_match_info(&name, &snippet, &q.terms);
            Ok(Hit {
                id,
                path,
                name,
                kind,
                mime: mime_for_ext(&ext).to_string(),
                size: r.get::<_, i64>(5)? as u64,
                mtime,
                origin_label,
                origin,
                match_info,
                thumb,
                snippet,
                score,
            })
        })?;
        for row in rows.flatten() {
            hits.push(row);
        }
        return Ok(hits);
    }

    let fts_expr = q
        .terms
        .iter()
        .map(|t| format!("\"{}\"*", t.replace('"', "")))
        .collect::<Vec<_>>()
        .join(" AND ");
    values.push(fts_expr.into());
    let fts_idx = values.len();
    values.push((limit as i64).into());
    let lim_idx = values.len();

    let sql = format!(
        "SELECT f.id, f.path, f.name, f.ext, f.kind, f.size, f.mtime, f.origin_label, f.origin_url,
                snippet(files_fts, 3, '', '', '…', 18),
                bm25(files_fts, 8.0, 2.0, 3.0, 1.5),
                f.open_count
         FROM files_fts
         JOIN files f ON f.id = files_fts.rowid
         WHERE files_fts MATCH ?{fts_idx} AND {where_sql}
         ORDER BY bm25(files_fts, 8.0, 2.0, 3.0, 1.5) ASC
         LIMIT ?{lim_idx}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(values.iter()), |r| {
        let id: i64 = r.get(0)?;
        let path: String = r.get(1)?;
        let name: String = r.get(2)?;
        let ext: String = r.get(3)?;
        let kind: String = r.get(4)?;
        let mtime: i64 = r.get(6)?;
        let origin_label: String = r.get(7)?;
        let origin_url: String = r.get(8)?;
        let snippet: String = r.get(9)?;
        let bm25: f64 = r.get(10)?;
        let opens: i64 = r.get(11)?;
        let age_days = ((now_s - mtime as f64).max(0.0)) / 86400.0;
        let score = (-bm25) + (opens as f64 * 1.5) + 3.0 / (1.0 + age_days / 14.0);
        let thumb = cached_thumb(Path::new(&path));
        let origin = build_origin(&origin_label, &origin_url);
        let match_info = find_match_info(&name, &snippet, &q.terms);
        Ok(Hit {
            id,
            path,
            name,
            kind,
            mime: mime_for_ext(&ext).to_string(),
            size: r.get::<_, i64>(5)? as u64,
            mtime,
            origin_label,
            origin,
            match_info,
            thumb,
            snippet,
            score,
        })
    })?;
    for row in rows.flatten() {
        hits.push(row);
    }

    if hits.is_empty() && q.terms.len() == 1 && q.terms[0].len() >= 3 {
        let mut tri_vals = values[..values.len() - 2].to_vec();
        tri_vals.push(format!("\"{}\"", q.terms[0].replace('"', "")).into());
        let tri_idx = tri_vals.len();
        tri_vals.push((limit as i64).into());
        let tri_lim = tri_vals.len();
        let sql_tri = format!(
            "SELECT f.id, f.path, f.name, f.ext, f.kind, f.size, f.mtime, f.origin_label, f.origin_url, substr(f.body, 1, 160)
             FROM files_tri JOIN files f ON f.id = files_tri.rowid
             WHERE files_tri MATCH ?{tri_idx} AND {where_sql}
             ORDER BY f.mtime DESC LIMIT ?{tri_lim}"
        );
        if let Ok(mut s2) = conn.prepare(&sql_tri)
            && let Ok(rows2) = s2.query_map(rusqlite::params_from_iter(tri_vals.iter()), |r| {
                let id: i64 = r.get(0)?;
                let path: String = r.get(1)?;
                let name: String = r.get(2)?;
                let ext: String = r.get(3)?;
                let kind: String = r.get(4)?;
                let origin_label: String = r.get(7)?;
                let origin_url: String = r.get(8)?;
                let snippet: String = r.get(9)?;
                let thumb = cached_thumb(Path::new(&path));
                let origin = build_origin(&origin_label, &origin_url);
                let match_info = find_match_info(&name, &snippet, &q.terms);
                Ok(Hit {
                    id,
                    path,
                    name,
                    kind,
                    mime: mime_for_ext(&ext).to_string(),
                    size: r.get::<_, i64>(5)? as u64,
                    mtime: r.get(6)?,
                    origin_label,
                    origin,
                    match_info,
                    thumb,
                    snippet,
                    score: 1.0,
                })
            })
        {
            for row in rows2.flatten() {
                hits.push(row);
            }
        }
    }

    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(hits)
}

pub fn find_duplicates_for(conn: &Connection, target_path: &str) -> Result<Vec<String>> {
    let target = Path::new(target_path);
    let Ok(meta) = fs::metadata(target) else {
        return Ok(Vec::new());
    };
    let size = meta.len() as i64;
    let Some(target_full) = full_hash(target) else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare("SELECT path FROM files WHERE size = ?1 AND path != ?2")?;
    let rows = stmt.query_map(params![size, target_path], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for p in rows.flatten() {
        if full_hash(Path::new(&p)).as_deref() == Some(&target_full) {
            out.push(p);
        }
    }
    Ok(out)
}

pub fn remove_path(conn: &Connection, path: &str) -> Result<bool> {
    let row: Option<(i64, String, String, String)> = conn
        .query_row(
            "SELECT id, name, origin_label, body FROM files WHERE path = ?1",
            params![path],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok();
    let Some((id, name, origin_label, body)) = row else {
        return Ok(false);
    };
    let ptoks = path_tokens(Path::new(path));
    let _ = conn.execute(
        "INSERT INTO files_fts (files_fts, rowid, name, path_tokens, origin_label, body) VALUES ('delete', ?1, ?2, ?3, ?4, ?5)",
        params![id, name, ptoks, origin_label, body],
    );
    let _ = conn.execute(
        "INSERT INTO files_tri (files_tri, rowid, name) VALUES ('delete', ?1, ?2)",
        params![id, name],
    );
    conn.execute("DELETE FROM files WHERE id = ?1", params![id])?;
    Ok(true)
}

pub fn record_open(conn: &Connection, path: &str) -> Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    conn.execute(
        "UPDATE files SET open_count = open_count + 1, last_open = ?1 WHERE path = ?2",
        params![now, path],
    )?;
    Ok(())
}

fn partial_hash(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let mut buf = vec![0u8; 65536];
    let n = f.read(&mut buf).ok()?;
    Some(blake3::hash(&buf[..n]).to_hex().to_string())
}

fn full_hash(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut f, &mut hasher).ok()?;
    Some(hasher.finalize().to_hex().to_string())
}

pub fn find_duplicates(conn: &Connection, min_bytes: u64) -> Result<Vec<DupGroup>> {
    let mut stmt = conn.prepare(
        "SELECT path, size FROM files
         WHERE size >= ?1 AND size IN (
             SELECT size FROM files WHERE size >= ?1 GROUP BY size HAVING COUNT(*) > 1
         ) ORDER BY size DESC",
    )?;
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    let rows = stmt.query_map(params![min_bytes as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
    })?;
    for (p, sz) in rows.flatten() {
        by_size.entry(sz).or_default().push(PathBuf::from(p));
    }
    let mut out = Vec::new();
    for (size, paths) in by_size {
        let mut by_partial: HashMap<String, Vec<PathBuf>> = HashMap::new();
        for p in paths {
            if let Some(h) = partial_hash(&p) {
                by_partial.entry(h).or_default().push(p);
            }
        }
        for (_, candidates) in by_partial {
            if candidates.len() < 2 {
                continue;
            }
            let mut by_full: HashMap<String, Vec<String>> = HashMap::new();
            for p in candidates {
                if let Some(h) = full_hash(&p) {
                    by_full
                        .entry(h)
                        .or_default()
                        .push(p.to_string_lossy().to_string());
                }
            }
            for (hash, group) in by_full {
                if group.len() > 1 {
                    out.push(DupGroup {
                        size,
                        hash,
                        paths: group,
                    });
                }
            }
        }
    }
    out.sort_by_key(|g| std::cmp::Reverse(g.size));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::parse_query;

    #[test]
    fn indexes_and_searches_with_nl_chips_and_duplicates() {
        let dir = std::env::temp_dir().join(format!("kura-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Downloads/Whatsapp")).unwrap();
        let f1 = dir.join("Downloads/Whatsapp/invoice-march.txt");
        let f2 = dir.join("Downloads/invoice-copy.txt");
        fs::write(&f1, "March invoice total 500").unwrap();
        fs::write(&f2, "March invoice total 500").unwrap();

        let db_path = dir.join("kura.db");
        let mut conn = open_db(&db_path).unwrap();
        let (n, _) = index_roots(&mut conn, &[dir.join("Downloads")], false, false, &dir).unwrap();
        assert_eq!(n, 2);

        let q = parse_query("from whatsapp invoice");
        let hits = search(&conn, &q, 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].origin_label, "WhatsApp");

        let dups = find_duplicates(&conn, 1).unwrap();
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].paths.len(), 2);

        let gone = f1.to_string_lossy().to_string();
        assert!(remove_path(&conn, &gone).unwrap());
        assert!(!remove_path(&conn, &gone).unwrap());
        assert!(
            search(&conn, &parse_query("invoice"), 10)
                .unwrap()
                .iter()
                .all(|h| h.path != gone)
        );
        assert_eq!(search(&conn, &parse_query("invoice"), 10).unwrap().len(), 1);
        let fts_left: i64 = conn
            .query_row(
                "SELECT count(*) FROM files_fts WHERE files_fts MATCH 'whatsapp'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fts_left, 0);

        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod origin_kind_tests {
    use super::*;

    #[test]
    fn screenshots_are_their_own_origin_kind() {
        assert_eq!(
            origin_kind_for("Screenshot", "local://screenshot"),
            "screenshot"
        );
        assert_eq!(origin_kind_for("WhatsApp", "folder://whatsapp"), "whatsapp");
        assert_eq!(origin_kind_for("x.com", "https://x.com/a"), "web");
        assert_eq!(origin_kind_for("", ""), "folder");
    }
}
