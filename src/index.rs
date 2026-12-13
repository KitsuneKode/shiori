use crate::origin::{load_browser_origins, origin_from_path_hint, origin_from_xattr};
use crate::query::ParsedQuery;
use crate::redact::redact_secrets;
use crate::thumb::cached_thumb;
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde::Serialize;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr_source: Option<&'static str>,
    pub thumb: Option<String>,
    pub snippet: String,
    pub score: f64,
    pub source: String,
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

pub const SCHEMA_VERSION: i64 = 3;
const HASH_HEAD: usize = 64 * 1024;

const SCHEMA: &str = "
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
        last_open INTEGER NOT NULL DEFAULT 0,
        path_tokens TEXT NOT NULL DEFAULT '',
        source TEXT NOT NULL DEFAULT 'file',
        fingerprint TEXT NOT NULL DEFAULT '',
        meta TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE IF NOT EXISTS image_exclusions (path TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS source_state (
        source TEXT PRIMARY KEY,
        fingerprint TEXT NOT NULL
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
";

const TRIGGERS: &str = "
    CREATE TRIGGER IF NOT EXISTS files_fts_ai AFTER INSERT ON files BEGIN
        INSERT INTO files_fts(rowid, name, path_tokens, origin_label, body)
        VALUES (new.id, new.name, new.path_tokens, new.origin_label, new.body);
        INSERT INTO files_tri(rowid, name) VALUES (new.id, new.name);
    END;
    CREATE TRIGGER IF NOT EXISTS files_fts_ad AFTER DELETE ON files BEGIN
        INSERT INTO files_fts(files_fts, rowid, name, path_tokens, origin_label, body)
        VALUES ('delete', old.id, old.name, old.path_tokens, old.origin_label, old.body);
        INSERT INTO files_tri(files_tri, rowid, name) VALUES ('delete', old.id, old.name);
    END;
    CREATE TRIGGER IF NOT EXISTS files_fts_au AFTER UPDATE OF name, path_tokens, origin_label, body ON files BEGIN
        INSERT INTO files_fts(files_fts, rowid, name, path_tokens, origin_label, body)
        VALUES ('delete', old.id, old.name, old.path_tokens, old.origin_label, old.body);
        INSERT INTO files_fts(rowid, name, path_tokens, origin_label, body)
        VALUES (new.id, new.name, new.path_tokens, new.origin_label, new.body);
    END;
    CREATE TRIGGER IF NOT EXISTS files_tri_au AFTER UPDATE OF name ON files BEGIN
        INSERT INTO files_tri(files_tri, rowid, name) VALUES ('delete', old.id, old.name);
        INSERT INTO files_tri(rowid, name) VALUES (new.id, new.name);
    END;
";

fn set_mode(path: &Path, mode: u32) {
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

fn secure_storage(path: &Path) {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        if let Some(up) = dir.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = fs::create_dir_all(up);
        }
        let _ = fs::DirBuilder::new().mode(0o700).create(dir);
        set_mode(dir, 0o700);
    }
    let _ = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path);
    secure_db_files(path);
}

pub fn secure_db_files(path: &Path) {
    set_mode(path, 0o600);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut side = path.as_os_str().to_owned();
        side.push(suffix);
        let side = PathBuf::from(side);
        if side.exists() {
            set_mode(&side, 0o600);
        }
    }
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<Vec<_>>>()?;
    Ok(names.iter().any(|n| n == column))
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let tx = conn.transaction()?;
    tx.execute_batch(SCHEMA)?;
    let mut rebuild = false;
    if !has_column(&tx, "files", "path_tokens")? {
        tx.execute_batch(
            "ALTER TABLE files ADD COLUMN path_tokens TEXT NOT NULL DEFAULT '';
             UPDATE files SET path_tokens =
                 replace(replace(replace(replace(path, '/', ' '), '_', ' '), '-', ' '), '.', ' ');",
        )?;
        rebuild = true;
    }
    for (column, ddl) in V3_COLUMNS {
        if !has_column(&tx, "files", column)? {
            tx.execute_batch(ddl)?;
        }
    }
    tx.execute_batch("CREATE INDEX IF NOT EXISTS idx_files_source ON files(source);")?;
    if version < 2 {
        redact_stored_bodies(&tx)?;
        rebuild = true;
    }
    tx.execute_batch(TRIGGERS)?;
    if rebuild {
        tx.execute_batch(
            "INSERT INTO files_fts(files_fts) VALUES('rebuild');
             INSERT INTO files_tri(files_tri) VALUES('rebuild');",
        )?;
    }
    if version < SCHEMA_VERSION {
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    tx.commit()
}

const V3_COLUMNS: [(&str, &str); 3] = [
    (
        "source",
        "ALTER TABLE files ADD COLUMN source TEXT NOT NULL DEFAULT 'file';",
    ),
    (
        "fingerprint",
        "ALTER TABLE files ADD COLUMN fingerprint TEXT NOT NULL DEFAULT '';",
    ),
    (
        "meta",
        "ALTER TABLE files ADD COLUMN meta TEXT NOT NULL DEFAULT '';",
    ),
];

fn redact_stored_bodies(conn: &Connection) -> Result<()> {
    let rows: Vec<(i64, String)> = conn
        .prepare("SELECT id, body FROM files WHERE body != ''")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_>>()?;
    let mut update = conn.prepare("UPDATE files SET body = ?1 WHERE id = ?2")?;
    for (id, body) in rows {
        if let Cow::Owned(clean) = redact_secrets(&body) {
            update.execute(params![clean, id])?;
        }
    }
    Ok(())
}

pub fn open_db(path: &Path) -> Result<Connection> {
    secure_storage(path);
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
    migrate(&mut conn)?;
    secure_db_files(path);
    Ok(conn)
}

pub fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "webp" | "avif" | "gif" | "svg" | "heic"
    )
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

fn run_text(cmd: &mut Command, limit: usize) -> Option<String> {
    let out = cmd.output().ok().filter(|o| o.status.success())?;
    Some(
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .chars()
            .take(limit)
            .collect(),
    )
}

fn extract_text(path: &Path, kind: &str, allow_ocr: bool) -> (String, bool) {
    let text = if kind == "pdf" {
        let mut cmd = Command::new("pdftotext");
        cmd.args(["-l", "15", "-q"]).arg(path).arg("-");
        run_text(&mut cmd, 16_000).filter(|t| !t.is_empty())
    } else if allow_ocr && (kind == "screenshot" || kind == "image") {
        let mut cmd = Command::new("nice");
        cmd.env("OMP_THREAD_LIMIT", "1")
            .args(["-n", "19", "timeout", "20s", "tesseract"])
            .arg(path)
            .args(["stdout", "--psm", "3", "-l", "eng"]);
        run_text(&mut cmd, 8_000)
    } else {
        None
    };
    match text {
        Some(text) => (redact_secrets(&text).into_owned(), true),
        None => (String::new(), false),
    }
}

pub fn path_tokens(path: &Path) -> String {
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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct IndexStats {
    pub indexed: usize,
    pub skipped: usize,
    pub pruned: usize,
    pub hashed: usize,
    pub ocr_attempts: usize,
    pub ocr_completed: usize,
}

pub fn set_excluded(conn: &mut Connection, path: &str, excluded: bool) -> Result<()> {
    let tx = conn.transaction()?;
    if excluded {
        tx.execute("INSERT OR IGNORE INTO image_exclusions VALUES (?1)", [path])?;
        tx.execute(
            "DELETE FROM files WHERE path=?1 AND source='file' AND kind IN ('image','screenshot')",
            [path],
        )?;
    } else {
        tx.execute("DELETE FROM image_exclusions WHERE path=?1", [path])?;
    }
    tx.commit()
}

fn ocr_source(fp: &str, done: bool) -> Option<&'static str> {
    if !done {
        return None;
    }
    match fp.split_once('|')?.1 {
        "" => Some("tesseract"),
        s if s.starts_with("sidecar:") => Some("sidecar"),
        s if s.starts_with("kuwai:") => Some("kuwai"),
        _ => None,
    }
}

pub fn review_images(conn: &Connection) -> Result<Vec<serde_json::Value>> {
    conn.prepare(
        "SELECT path, fingerprint, ocr_done, length(body), 0 FROM files
         WHERE source='file' AND kind IN ('image','screenshot')
         UNION ALL SELECT path, '', 0, 0, 1 FROM image_exclusions ORDER BY path",
    )?
    .query_map([], |r| {
        let fp: String = r.get(1)?;
        let done = r.get(2)?;
        let chars: i64 = r.get(3)?;
        let status = if r.get::<_, bool>(4)? {
            "excluded"
        } else if done {
            if chars > 0 { "searchable" } else { "empty" }
        } else if fp.ends_with('|') {
            "pending"
        } else {
            "withheld"
        };
        Ok(
            serde_json::json!({"path": r.get::<_, String>(0)?, "status": status,
            "ocr_source": ocr_source(&fp, done), "characters": chars}),
        )
    })?
    .collect()
}

fn under_root(path: &str, root: &str) -> bool {
    let root = root.trim_end_matches('/');
    path.strip_prefix(root)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn prune_missing(tx: &Connection, roots: &[PathBuf]) -> Result<usize> {
    let live: Vec<String> = roots
        .iter()
        .filter(|r| r.is_dir())
        .map(|r| r.to_string_lossy().to_string())
        .collect();
    if live.is_empty() {
        return Ok(0);
    }
    let gone: Vec<i64> = tx
        .prepare("SELECT id, path FROM files WHERE source='file'")?
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .filter(|(_, p)| live.iter().any(|root| under_root(p, root)))
        .filter(|(_, p)| match fs::symlink_metadata(p) {
            Ok(meta) => !meta.is_file(),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        })
        .map(|(id, _)| id)
        .collect();
    let mut del = tx.prepare("DELETE FROM files WHERE id = ?1")?;
    for id in &gone {
        del.execute(params![id])?;
    }
    Ok(gone.len())
}

#[derive(Default)]
pub struct OcrOptions {
    pub all: bool,
    pub backfill: usize,
    pub kuwai: Option<Connection>,
}

enum OcrInput {
    Missing,
    Blocked,
    Sidecar(PathBuf),
    Kuwai(String),
}

fn ocr_input(path: &Path, meta: &fs::Metadata, cache: Option<&Connection>) -> (OcrInput, String) {
    let cached = if let Some(db) = cache {
        let seconds = meta.mtime() as f64 + meta.mtime_nsec() as f64 / 1e9;
        let row = db
            .prepare_cached(
                "SELECT coalesce(has_secret,1), substr(ocr,1,16000) FROM shots
             WHERE path=?1 AND size=?2 AND mtime=?3",
            )
            .and_then(|mut stmt| {
                stmt.query_row(params![path.to_str(), meta.len(), seconds], |r| {
                    Ok((
                        r.get::<_, i64>(0)? != 0,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    ))
                })
                .optional()
            });
        match row {
            Ok(row) => row,
            Err(_) => return (OcrInput::Blocked, "unreadable".into()),
        }
    } else {
        None
    };
    if matches!(cached, Some((true, _))) {
        return (OcrInput::Blocked, "flagged".into());
    }
    if let Some(side) = ocr_sidecar(path, meta) {
        return side;
    }
    if let Some((false, text)) = cached
        && !text.trim().is_empty()
    {
        let fp = format!("kuwai:{}", blake3::hash(text.as_bytes()));
        return (OcrInput::Kuwai(text), fp);
    }
    (OcrInput::Missing, String::new())
}

#[cfg(test)]
fn index_roots(
    conn: &mut Connection,
    roots: &[PathBuf],
    include_hidden: bool,
    with_ocr: bool,
    home: &Path,
    shot_dirs: &[PathBuf],
) -> Result<IndexStats> {
    index_with_ocr(
        conn,
        roots,
        include_hidden,
        OcrOptions {
            all: with_ocr,
            ..Default::default()
        },
        home,
        shot_dirs,
    )
}

pub fn index_with_ocr(
    conn: &mut Connection,
    roots: &[PathBuf],
    include_hidden: bool,
    mut options: OcrOptions,
    home: &Path,
    shot_dirs: &[PathBuf],
) -> Result<IndexStats> {
    let browser_origins = load_browser_origins(home);
    let mut stats = IndexStats::default();
    let tx = conn.transaction()?;
    let excluded = tx
        .prepare("SELECT path FROM image_exclusions")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<HashSet<_>>>()?;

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
            if name.ends_with(OCR_SIDECAR_SUFFIX) {
                continue;
            }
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
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let kind = match classify_kind(path, &ext) {
                "image" if shot_dirs.iter().any(|d| path.starts_with(d)) => "screenshot",
                other => other,
            };
            let image = is_image_ext(&ext);
            if image && excluded.contains(&path_str) {
                stats.skipped += 1;
                continue;
            }
            let (input, stamp) = if image {
                let cache = options.kuwai.as_ref().filter(|_| kind == "screenshot");
                ocr_input(path, &meta, cache)
            } else {
                (OcrInput::Missing, String::new())
            };
            let backfill = kind == "screenshot" && options.backfill > 0;
            let with_ocr = image && (options.all || backfill) && on_ac_power();
            let fingerprint = if image {
                format!("{}|{stamp}", revision(&meta))
            } else {
                String::new()
            };

            let existing: Option<(i64, i64, i64, String, String, String)> = tx
                .query_row(
                    "SELECT mtime, size, ocr_done, content_hash, source, fingerprint FROM files WHERE path = ?1",
                    params![path_str],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .optional()?;
            if existing.as_ref().is_some_and(|e| e.4 != FILE_SOURCE) {
                stats.skipped += 1;
                continue;
            }
            // A replaced image may inherit a neighbour's sidecar or a cache row
            // keyed only by path, size and mtime. Wait for that input to change.
            let same_input_on_replacement = existing.as_ref().is_some_and(|(_, _, _, _, _, fp)| {
                fp != &fingerprint && fp.split_once('|').is_some_and(|(_, old)| old == stamp)
            });
            if let Some((old_m, old_s, old_ocr, old_hash, _, old_fp)) = existing
                && old_m == mtime
                && old_s == size
                && old_fp == fingerprint
                && (!image || !with_ocr || old_ocr == 1 || !matches!(input, OcrInput::Missing))
            {
                if old_hash.is_empty()
                    && let Some(h) = head_hash(path)
                {
                    tx.execute(
                        "UPDATE files SET content_hash = ?1 WHERE path = ?2",
                        params![h, path_str],
                    )?;
                    stats.hashed += 1;
                }
                stats.skipped += 1;
                continue;
            }

            let (origin_url, origin_label) = origin_from_xattr(path)
                .or_else(|| browser_origins.get(path).cloned())
                .or_else(|| origin_from_path_hint(path))
                .unwrap_or_default();
            let (body, ocr_done) = match input {
                OcrInput::Missing => {
                    if with_ocr {
                        stats.ocr_attempts += 1;
                        if backfill {
                            options.backfill -= 1;
                        }
                    }
                    extract_text(path, kind, with_ocr)
                }
                _ if same_input_on_replacement => (String::new(), false),
                OcrInput::Sidecar(p) => read_ocr_sidecar(&p, &name)
                    .map(|text| (redact_secrets(&text).into_owned(), true))
                    .unwrap_or_default(),
                OcrInput::Kuwai(text) => (redact_secrets(&text).into_owned(), true),
                OcrInput::Blocked => (String::new(), false),
            };
            if image && ocr_done {
                stats.ocr_completed += 1;
            }
            let hash = head_hash(path).unwrap_or_default();
            if !hash.is_empty() {
                stats.hashed += 1;
            }

            tx.execute(
                "INSERT INTO files (path, name, ext, kind, size, mtime, hidden, origin_url, origin_label, body, ocr_done, content_hash, path_tokens, fingerprint)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                 ON CONFLICT(path) DO UPDATE SET
                   name=excluded.name, ext=excluded.ext, kind=excluded.kind,
                   size=excluded.size, mtime=excluded.mtime, hidden=excluded.hidden,
                   origin_url=excluded.origin_url, origin_label=excluded.origin_label,
                   body=excluded.body, ocr_done=excluded.ocr_done,
                   content_hash=excluded.content_hash,
                   path_tokens=excluded.path_tokens,
                   fingerprint=excluded.fingerprint
                 WHERE files.source = 'file'",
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
                    i32::from(ocr_done),
                    hash,
                    path_tokens(path),
                    fingerprint,
                ],
            )?;
            stats.indexed += 1;
        }
    }

    stats.pruned = prune_missing(&tx, roots)?;
    tx.commit()?;
    Ok(stats)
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

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn frecency(opens: i64, mtime: i64, now: i64) -> f64 {
    let age_days = (now - mtime).max(0) as f64 / 86400.0;
    (opens as f64 * 2.0) + 10.0 / (1.0 + age_days / 7.0)
}

const FRECENCY_SQL: &str =
    "(f.open_count * 2.0 + 10.0 / (1.0 + (max(?{now} - f.mtime, 0) / 86400.0) / 7.0))";

pub fn fts_expression(terms: &[String]) -> Option<String> {
    let parts: Vec<String> = terms
        .iter()
        .map(|t| t.replace('"', ""))
        .filter(|t| t.chars().any(char::is_alphanumeric))
        .map(|t| format!("\"{t}\"*"))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

struct Row {
    id: i64,
    path: String,
    name: String,
    ext: String,
    kind: String,
    size: i64,
    mtime: i64,
    origin_label: String,
    origin_url: String,
    source: String,
    snippet: String,
    ocr_source: Option<&'static str>,
}

impl Row {
    fn read(r: &rusqlite::Row<'_>) -> Result<Row> {
        Ok(Row {
            id: r.get(0)?,
            path: r.get(1)?,
            name: r.get(2)?,
            ext: r.get(3)?,
            kind: r.get(4)?,
            size: r.get(5)?,
            mtime: r.get(6)?,
            origin_label: r.get(7)?,
            origin_url: r.get(8)?,
            source: r.get(9)?,
            ocr_source: ocr_source(&r.get::<_, String>(10)?, r.get(11)?),
            snippet: r.get(12)?,
        })
    }

    fn into_hit(self, terms: &[String], score: f64) -> Hit {
        let on_disk = self.source == FILE_SOURCE || self.source == REAPER_NOTES_SOURCE;
        let thumb = on_disk
            .then(|| cached_thumb(Path::new(&self.path)))
            .flatten();
        let origin = build_origin(&self.origin_label, &self.origin_url);
        let match_info = find_match_info(&self.name, &self.snippet, terms);
        let mime = if on_disk {
            mime_for_ext(&self.ext)
        } else {
            "text/plain"
        };
        Hit {
            id: self.id,
            mime: mime.to_string(),
            path: self.path,
            name: self.name,
            kind: self.kind,
            size: self.size.max(0) as u64,
            mtime: self.mtime,
            origin_label: self.origin_label,
            origin,
            match_info,
            ocr_source: self.ocr_source,
            thumb,
            snippet: self.snippet,
            score,
            source: self.source,
        }
    }
}

const COLUMNS: &str = "f.id, f.path, f.name, f.ext, f.kind, f.size, f.mtime, f.origin_label, f.origin_url, f.source, f.fingerprint, f.ocr_done";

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
    if !q.exclude_kinds.is_empty() {
        let ph: Vec<String> = q
            .exclude_kinds
            .iter()
            .map(|k| {
                values.push(k.clone().into());
                format!("?{}", values.len())
            })
            .collect();
        clauses.push(format!("f.kind NOT IN ({})", ph.join(",")));
    }
    if let Some(ref prefix) = q.path_prefix {
        values.push(prefix.clone().into());
        let p = values.len();
        clauses.push(format!("substr(f.path, 1, length(?{p})) = ?{p}"));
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

    let now = now_secs();
    let where_sql = if clauses.is_empty() {
        "1=1".to_string()
    } else {
        clauses.join(" AND ")
    };
    let filter_values = values.clone();

    let Some(fts_expr) = fts_expression(&q.terms) else {
        values.push(now.into());
        let now_idx = values.len();
        values.push((limit as i64).into());
        let sql = format!(
            "SELECT {COLUMNS}, substr(f.body, 1, 180), f.open_count
             FROM files f WHERE {where_sql}
             ORDER BY {frecency} DESC, f.mtime DESC LIMIT ?{lim}",
            frecency = FRECENCY_SQL.replace("{now}", &now_idx.to_string()),
            lim = values.len()
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut hits = stmt
            .query_map(rusqlite::params_from_iter(values.iter()), |r| {
                let row = Row::read(r)?;
                let opens: i64 = r.get(13)?;
                Ok((row, opens))
            })?
            .map(|res| {
                res.map(|(row, opens)| {
                    let score = frecency(opens, row.mtime, now);
                    row.into_hit(&[], score)
                })
            })
            .collect::<Result<Vec<_>>>()?;
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(b.mtime.cmp(&a.mtime)));
        return Ok(hits);
    };

    values.push(fts_expr.into());
    let fts_idx = values.len();
    values.push((limit as i64).into());
    let lim_idx = values.len();

    let sql = format!(
        "SELECT {COLUMNS},
                snippet(files_fts, 3, '', '', '…', 18),
                bm25(files_fts, 8.0, 2.0, 3.0, 1.5),
                f.open_count
         FROM files_fts
         JOIN files f ON f.id = files_fts.rowid
         WHERE files_fts MATCH ?{fts_idx} AND {where_sql}
         ORDER BY bm25(files_fts, 8.0, 2.0, 3.0, 1.5) ASC
         LIMIT ?{lim_idx}"
    );
    let now_f = now as f64;
    let mut stmt = conn.prepare(&sql)?;
    let mut hits = stmt
        .query_map(rusqlite::params_from_iter(values.iter()), |r| {
            let row = Row::read(r)?;
            let bm25: f64 = r.get(13)?;
            let opens: i64 = r.get(14)?;
            Ok((row, bm25, opens))
        })?
        .map(|res| {
            res.map(|(row, bm25, opens)| {
                let age_days = ((now_f - row.mtime as f64).max(0.0)) / 86400.0;
                let score = (-bm25) + (opens as f64 * 1.5) + 3.0 / (1.0 + age_days / 14.0);
                row.into_hit(&q.terms, score)
            })
        })
        .collect::<Result<Vec<_>>>()?;

    if hits.is_empty() && q.terms.len() == 1 && q.terms[0].chars().count() >= 3 {
        let mut tri_vals = filter_values;
        tri_vals.push(format!("\"{}\"", q.terms[0].replace('"', "")).into());
        let tri_idx = tri_vals.len();
        tri_vals.push((limit as i64).into());
        let tri_lim = tri_vals.len();
        let sql_tri = format!(
            "SELECT {COLUMNS}, substr(f.body, 1, 160)
             FROM files_tri JOIN files f ON f.id = files_tri.rowid
             WHERE files_tri MATCH ?{tri_idx} AND {where_sql}
             ORDER BY f.mtime DESC LIMIT ?{tri_lim}"
        );
        let mut s2 = conn.prepare(&sql_tri)?;
        let rows = s2
            .query_map(rusqlite::params_from_iter(tri_vals.iter()), Row::read)?
            .collect::<Result<Vec<_>>>()?;
        hits.extend(rows.into_iter().map(|row| row.into_hit(&q.terms, 1.0)));
    }

    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    Ok(hits)
}

pub const FILE_SOURCE: &str = "file";
pub const REAPER_NOTES_SOURCE: &str = "reaper-notes";
pub const OCR_SIDECAR_SUFFIX: &str = ".ocr.json";

pub struct Entry<'a> {
    pub path: &'a str,
    pub name: &'a str,
    pub kind: &'a str,
    pub source: &'a str,
    pub mtime: i64,
    pub origin_label: &'a str,
    pub body: &'a str,
    pub fingerprint: &'a str,
    pub meta: &'a str,
    pub path_tokens: &'a str,
}

pub fn upsert_entry(conn: &Connection, e: &Entry<'_>) -> Result<()> {
    let body = redact_secrets(e.body);
    let name = redact_secrets(e.name);
    conn.execute(
        "INSERT INTO files (path, name, ext, kind, size, mtime, hidden, origin_label, body, path_tokens, source, fingerprint, meta)
         VALUES (?1, ?2, '', ?3, ?4, ?5, 0, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(path) DO UPDATE SET
           name=excluded.name, kind=excluded.kind, size=excluded.size, mtime=excluded.mtime,
           origin_label=excluded.origin_label, body=excluded.body, path_tokens=excluded.path_tokens,
           source=excluded.source, fingerprint=excluded.fingerprint, meta=excluded.meta",
        params![
            e.path,
            name,
            e.kind,
            body.len() as i64,
            e.mtime,
            e.origin_label,
            body,
            e.path_tokens,
            e.source,
            e.fingerprint,
            e.meta,
        ],
    )?;
    Ok(())
}

pub fn stored_fingerprint(conn: &Connection, path: &str) -> Option<String> {
    conn.query_row(
        "SELECT fingerprint FROM files WHERE path = ?1",
        params![path],
        |r| r.get(0),
    )
    .ok()
}

pub fn prune_source(
    conn: &Connection,
    source: &str,
    keep: &std::collections::HashSet<String>,
) -> Result<usize> {
    let gone: Vec<i64> = conn
        .prepare("SELECT id, path FROM files WHERE source = ?1")?
        .query_map(params![source], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .filter(|(_, p)| !keep.contains(p))
        .map(|(id, _)| id)
        .collect();
    let mut del = conn.prepare("DELETE FROM files WHERE id = ?1")?;
    for id in &gone {
        del.execute(params![id])?;
    }
    Ok(gone.len())
}

pub fn source_state(conn: &Connection, source: &str) -> Option<String> {
    conn.query_row(
        "SELECT fingerprint FROM source_state WHERE source = ?1",
        params![source],
        |r| r.get(0),
    )
    .ok()
}

pub fn set_source_state(conn: &Connection, source: &str, fingerprint: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO source_state (source, fingerprint) VALUES (?1, ?2)
         ON CONFLICT(source) DO UPDATE SET fingerprint = excluded.fingerprint",
        params![source, fingerprint],
    )?;
    Ok(())
}

pub fn file_fingerprint(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(format!("{mtime}:{}", meta.len()))
}

fn revision(meta: &fs::Metadata) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec()
    )
}

fn ocr_sidecar(image: &Path, meta: &fs::Metadata) -> Option<(OcrInput, String)> {
    let mut beside = image.as_os_str().to_owned();
    beside.push(OCR_SIDECAR_SUFFIX);
    let candidates = [
        PathBuf::from(beside),
        image.with_extension(OCR_SIDECAR_SUFFIX.trim_start_matches('.')),
    ];
    for (i, p) in candidates.into_iter().enumerate() {
        let side = match fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Some((OcrInput::Blocked, "unreadable".into())),
        };
        let usable = side.is_file()
            && side.len() <= SIDECAR_MAX_BYTES
            && (side.mtime(), side.mtime_nsec()) >= (meta.mtime(), meta.mtime_nsec());
        let input = if usable {
            OcrInput::Sidecar(p)
        } else {
            OcrInput::Blocked
        };
        return Some((input, format!("sidecar:{i}:{}", revision(&side))));
    }
    None
}

const SIDECAR_MAX_BYTES: u64 = 4 * 1024 * 1024;
const SIDECAR_MAX_CHARS: usize = 16_000;

fn read_ocr_sidecar(path: &Path, image: &str) -> Option<String> {
    let mut raw = String::new();
    File::open(path)
        .ok()?
        .take(SIDECAR_MAX_BYTES)
        .read_to_string(&mut raw)
        .ok()?;
    let doc: serde_json::Value = serde_json::from_str(&raw).ok()?;
    if crate::sources::is_private(&doc) || doc.get("image").is_some_and(|v| v != image) {
        return None;
    }
    let text = doc
        .get("text")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let words: Vec<&str> = doc
                .get("words")?
                .as_array()?
                .iter()
                .filter_map(|w| w.get("text").and_then(|t| t.as_str()))
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .collect();
            (!words.is_empty()).then(|| words.join(" "))
        })?;
    Some(text.chars().take(SIDECAR_MAX_CHARS).collect())
}

pub fn find_duplicates_for(conn: &Connection, target_path: &str) -> Result<Vec<String>> {
    let target = Path::new(target_path);
    let Ok(meta) = fs::metadata(target) else {
        return Ok(Vec::new());
    };
    let size = meta.len() as i64;
    let Some(target_head) = head_hash(target) else {
        return Ok(Vec::new());
    };
    let mut target_full: Option<String> = None;
    let mut stmt =
        conn.prepare("SELECT path, content_hash FROM files WHERE size = ?1 AND path != ?2")?;
    let rows = stmt
        .query_map(params![size, target_path], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for (p, stored) in rows {
        if !stored.is_empty() && stored != target_head {
            continue;
        }
        let full = target_full.get_or_insert_with(|| full_hash(target).unwrap_or_default());
        if !full.is_empty() && full_hash(Path::new(&p)).as_deref() == Some(full.as_str()) {
            out.push(p);
        }
    }
    Ok(out)
}

pub fn remove_path(conn: &Connection, path: &str) -> Result<bool> {
    Ok(conn.execute("DELETE FROM files WHERE path = ?1", params![path])? > 0)
}

pub fn record_open(conn: &Connection, path: &str) -> Result<()> {
    conn.execute(
        "UPDATE files SET open_count = open_count + 1, last_open = ?1 WHERE path = ?2",
        params![now_secs(), path],
    )?;
    Ok(())
}

pub fn head_hash(path: &Path) -> Option<String> {
    let f = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(HASH_HEAD);
    f.take(HASH_HEAD as u64).read_to_end(&mut buf).ok()?;
    Some(blake3::hash(&buf).to_hex().to_string())
}

fn full_hash(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut f, &mut hasher).ok()?;
    Some(hasher.finalize().to_hex().to_string())
}

pub fn find_duplicates(conn: &Connection, min_bytes: u64) -> Result<Vec<DupGroup>> {
    let mut stmt = conn.prepare(
        "SELECT path, size, content_hash FROM files
         WHERE size >= ?1 AND size IN (
             SELECT size FROM files WHERE size >= ?1 GROUP BY size HAVING COUNT(*) > 1
         ) ORDER BY size DESC",
    )?;
    let mut by_head: HashMap<(u64, String), Vec<PathBuf>> = HashMap::new();
    let rows = stmt
        .query_map(params![min_bytes as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? as u64,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>>>()?;
    for (p, size, stored) in rows {
        let path = PathBuf::from(p);
        let head = if stored.is_empty() {
            head_hash(&path)
        } else {
            Some(stored)
        };
        if let Some(head) = head {
            by_head.entry((size, head)).or_default().push(path);
        }
    }
    let mut out = Vec::new();
    for ((size, _), candidates) in by_head {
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
        for (hash, mut group) in by_full {
            if group.len() > 1 {
                group.sort();
                out.push(DupGroup {
                    size,
                    hash,
                    paths: group,
                });
            }
        }
    }
    out.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.paths.cmp(&b.paths)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::parse_query;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "kura-{tag}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn write(&self, rel: &str, body: &[u8]) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, body).unwrap();
            p
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn insert_doc(conn: &Connection, path: &str, kind: &str, body: &str) -> i64 {
        let p = Path::new(path);
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        conn.execute(
            "INSERT INTO files (path, name, ext, kind, size, mtime, body, path_tokens)
             VALUES (?1, ?2, ?3, ?4, 10, ?5, ?6, ?7)",
            params![path, name, kind, kind, now_secs(), body, path_tokens(p)],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn set_mtime(p: &Path, secs_ago: u64) {
        let t = SystemTime::now() - Duration::from_secs(secs_ago);
        File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    #[test]
    fn indexes_and_searches_with_nl_chips_and_duplicates() {
        let dir = Scratch::new("basic");
        let f1 = dir.write(
            "Downloads/Whatsapp/invoice-march.txt",
            b"March invoice total 500",
        );
        dir.write("Downloads/invoice-copy.txt", b"March invoice total 500");

        let mut conn = open_db(&dir.0.join("kura.db")).unwrap();
        let stats = index_roots(
            &mut conn,
            &[dir.0.join("Downloads")],
            false,
            false,
            &dir.0,
            &[],
        )
        .unwrap();
        assert_eq!((stats.indexed, stats.skipped, stats.pruned), (2, 0, 0));

        let hits = search(&conn, &parse_query("from whatsapp invoice"), 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].origin_label, "WhatsApp");

        let dups = find_duplicates(&conn, 1).unwrap();
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].paths.len(), 2);

        let gone = f1.to_string_lossy().to_string();
        assert!(remove_path(&conn, &gone).unwrap());
        assert!(!remove_path(&conn, &gone).unwrap());
        let left = search(&conn, &parse_query("invoice"), 10).unwrap();
        assert_eq!(left.len(), 1);
        assert!(left.iter().all(|h| h.path != gone));
        let fts_left: i64 = conn
            .query_row(
                "SELECT count(*) FROM files_fts WHERE files_fts MATCH 'whatsapp'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fts_left, 0);
        conn.execute_batch("INSERT INTO files_fts(files_fts) VALUES('integrity-check')")
            .unwrap();
    }

    #[test]
    fn multi_word_queries_match_across_columns_with_snippets() {
        let dir = Scratch::new("multi");
        let conn = open_db(&dir.0.join("kura.db")).unwrap();
        insert_doc(
            &conn,
            "/h/Paperwork/receipt-2026.pdf",
            "pdf",
            "Invoice from Cursor for the Pro plan, paid in full.",
        );
        insert_doc(&conn, "/h/Paperwork/cursor-notes.md", "document", "");
        insert_doc(
            &conn,
            "/h/Downloads/invoice-cursor-march.txt",
            "document",
            "",
        );
        insert_doc(
            &conn,
            "/h/Downloads/unrelated.pdf",
            "pdf",
            "Invoice from a bakery",
        );

        let hits = search(&conn, &parse_query("invoice cursor"), 10).unwrap();
        let names: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(hits.len(), 2, "{names:?}");
        assert!(names.contains(&"receipt-2026.pdf"));
        assert!(names.contains(&"invoice-cursor-march.txt"));

        let body_hit = hits.iter().find(|h| h.name == "receipt-2026.pdf").unwrap();
        assert!(body_hit.snippet.contains("Cursor"), "{}", body_hit.snippet);
        assert_eq!(body_hit.match_info.field, "body");
        assert!(hits.windows(2).all(|w| w[0].score >= w[1].score));

        let three = search(&conn, &parse_query("invoice cursor pro"), 10).unwrap();
        assert_eq!(three.len(), 1);
        assert_eq!(three[0].name, "receipt-2026.pdf");

        let by_folder = search(&conn, &parse_query("paperwork cursor"), 10).unwrap();
        assert_eq!(by_folder.len(), 2);

        assert!(search(&conn, &parse_query("invoice \" cursor"), 10).is_ok());
        assert!(search(&conn, &parse_query("\" * -"), 10).is_ok());
    }

    #[test]
    fn migrates_an_old_schema_without_path_tokens() {
        let dir = Scratch::new("migrate");
        let db = dir.0.join("index.db");
        {
            let old = Connection::open(&db).unwrap();
            old.execute_batch(
                "CREATE TABLE files (
                    id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, name TEXT NOT NULL, ext TEXT NOT NULL,
                    kind TEXT NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL,
                    hidden INTEGER NOT NULL DEFAULT 0, origin_url TEXT NOT NULL DEFAULT '',
                    origin_label TEXT NOT NULL DEFAULT '', body TEXT NOT NULL DEFAULT '',
                    content_hash TEXT NOT NULL DEFAULT '', ocr_done INTEGER NOT NULL DEFAULT 0,
                    open_count INTEGER NOT NULL DEFAULT 0, last_open INTEGER NOT NULL DEFAULT 0);
                 CREATE VIRTUAL TABLE files_fts USING fts5(name, path_tokens, origin_label, body,
                    content='files', content_rowid='id', tokenize='unicode61 remove_diacritics 2');
                 CREATE VIRTUAL TABLE files_tri USING fts5(name, content='files', content_rowid='id', tokenize='trigram');
                 INSERT INTO files (id, path, name, ext, kind, size, mtime, body)
                    VALUES (1, '/h/Paperwork/receipt.pdf', 'receipt.pdf', 'pdf', 'pdf', 10, 0,
                            'Invoice from Cursor. key sk-proj-abcdefghijklmnopqrstuvwx1234');
                 INSERT INTO files_fts (rowid, name, path_tokens, origin_label, body)
                    VALUES (1, 'receipt.pdf', ' h Paperwork receipt pdf', '',
                            'Invoice from Cursor. key sk-proj-abcdefghijklmnopqrstuvwx1234');
                 INSERT INTO files_tri (rowid, name) VALUES (1, 'receipt.pdf');",
            )
            .unwrap();
            let broken = old.query_row(
                "SELECT snippet(files_fts, 3, '', '', '…', 18) FROM files_fts WHERE files_fts MATCH 'invoice AND cursor'",
                [],
                |r| r.get::<_, String>(0),
            );
            assert!(broken.is_err(), "the old schema should reproduce the bug");
        }

        let conn = open_db(&db).unwrap();
        assert!(has_column(&conn, "files", "path_tokens").unwrap());
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let toks: String = conn
            .query_row("SELECT path_tokens FROM files WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(toks, " h Paperwork receipt pdf");

        let q = parse_query("invoice cursor");
        let hits = search(&conn, &q, 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("Cursor"));
        assert!(!hits[0].snippet.contains("sk-proj"), "{}", hits[0].snippet);
        let leaked: i64 = conn
            .query_row("SELECT count(*) FROM files_fts WHERE files_fts MATCH 'abcdefghijklmnopqrstuvwx1234'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(leaked, 0);
        assert_eq!(
            search(&conn, &parse_query("paperwork receipt"), 10)
                .unwrap()
                .len(),
            1
        );
        drop(conn);

        let again = open_db(&db).unwrap();
        assert_eq!(
            search(&again, &parse_query("invoice cursor"), 10)
                .unwrap()
                .len(),
            1
        );
        again
            .execute_batch("INSERT INTO files_fts(files_fts) VALUES('integrity-check')")
            .unwrap();
    }

    #[test]
    fn data_dir_and_database_are_private() {
        let dir = Scratch::new("perms");
        let data = dir.0.join("share/kura");
        let db = data.join("index.db");
        let conn = open_db(&db).unwrap();
        insert_doc(&conn, "/h/a.pdf", "pdf", "private text");
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&db), 0o600);
        for side in ["index.db-wal", "index.db-shm"] {
            let p = data.join(side);
            if p.exists() {
                assert_eq!(mode(&p), 0o600, "{side}");
            }
        }
        drop(conn);

        fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();
        let _conn = open_db(&db).unwrap();
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&db), 0o600);
        let wal = data.join("index.db-wal");
        if wal.exists() {
            assert_eq!(mode(&wal), 0o600);
        }
    }

    #[test]
    fn stored_text_is_redacted_on_migration_and_ingest() {
        let dir = Scratch::new("redact");
        let conn = open_db(&dir.0.join("kura.db")).unwrap();
        insert_doc(&conn, "/h/a.pdf", "pdf", "Bearer abcdefghijklmnop1234");
        conn.execute("PRAGMA user_version = 1", []).unwrap();
        drop(conn);
        let conn = open_db(&dir.0.join("kura.db")).unwrap();
        let stored: String = conn
            .query_row("SELECT body FROM files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, "Bearer [redacted]");
    }

    #[test]
    fn empty_query_ranks_by_frecency() {
        let dir = Scratch::new("frecency");
        let old = dir.write("Docs/old-but-loved.txt", b"a");
        let new = dir.write("Docs/new-untouched.txt", b"b");
        let mid = dir.write("Docs/month-old.txt", b"c");
        set_mtime(&old, 365 * 86400);
        set_mtime(&new, 60);
        set_mtime(&mid, 30 * 86400);
        let mut conn = open_db(&dir.0.join("kura.db")).unwrap();
        index_roots(&mut conn, &[dir.0.join("Docs")], false, false, &dir.0, &[]).unwrap();
        for _ in 0..6 {
            record_open(&conn, &old.to_string_lossy()).unwrap();
        }

        let hits = search(&conn, &parse_query(""), 10).unwrap();
        let names: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(
            names,
            ["old-but-loved.txt", "new-untouched.txt", "month-old.txt"]
        );
        assert!(hits.windows(2).all(|w| w[0].score >= w[1].score));

        let top = search(&conn, &parse_query(""), 1).unwrap();
        assert_eq!(top[0].name, "old-but-loved.txt");
        let now = now_secs();
        assert!(frecency(6, now - 365 * 86400, now) > frecency(0, now, now));
    }

    #[test]
    fn reindex_prunes_deleted_files_and_hashes_content() {
        let dir = Scratch::new("prune");
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let keep = dir.write("Downloads/keep.bin", &big);
        let twin = dir.write("Downloads/sub/twin.bin", &big);
        let small = dir.write("Downloads/note.txt", b"small note");
        let doomed = dir.write("Downloads/doomed.txt", b"bye");
        let outside = "/nonexistent-root/elsewhere.txt";

        let mut conn = open_db(&dir.0.join("kura.db")).unwrap();
        insert_doc(&conn, outside, "document", "");
        let first = index_roots(
            &mut conn,
            &[dir.0.join("Downloads")],
            false,
            false,
            &dir.0,
            &[],
        )
        .unwrap();
        assert_eq!((first.indexed, first.hashed), (4, 4));

        let hash_of = |conn: &Connection, p: &Path| -> String {
            conn.query_row(
                "SELECT content_hash FROM files WHERE path = ?1",
                params![p.to_string_lossy()],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            hash_of(&conn, &keep),
            blake3::hash(&big[..HASH_HEAD]).to_hex().to_string()
        );
        assert_eq!(hash_of(&conn, &keep), hash_of(&conn, &twin));
        assert_eq!(
            hash_of(&conn, &small),
            blake3::hash(b"small note").to_hex().to_string()
        );

        fs::remove_file(&doomed).unwrap();
        let second = index_roots(
            &mut conn,
            &[dir.0.join("Downloads")],
            false,
            false,
            &dir.0,
            &[],
        )
        .unwrap();
        assert_eq!((second.indexed, second.skipped, second.pruned), (0, 3, 1));
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM files WHERE path = ?1",
                params![doomed.to_string_lossy()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
        assert!(
            search(&conn, &parse_query("doomed"), 10)
                .unwrap()
                .is_empty()
        );
        let kept_outside: i64 = conn
            .query_row(
                "SELECT count(*) FROM files WHERE path = ?1",
                params![outside],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kept_outside, 1);
        conn.execute_batch("INSERT INTO files_fts(files_fts) VALUES('integrity-check')")
            .unwrap();

        conn.execute("UPDATE files SET content_hash = ''", [])
            .unwrap();
        let third = index_roots(
            &mut conn,
            &[dir.0.join("Downloads")],
            false,
            false,
            &dir.0,
            &[],
        )
        .unwrap();
        assert_eq!((third.skipped, third.hashed), (3, 3));
        assert!(!hash_of(&conn, &small).is_empty());

        let dups = find_duplicates(&conn, 64 * 1024).unwrap();
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].paths.len(), 2);
        let mine = find_duplicates_for(&conn, &keep.to_string_lossy()).unwrap();
        assert_eq!(mine, vec![twin.to_string_lossy().to_string()]);
    }

    #[test]
    fn root_prefixes_do_not_bleed_into_siblings() {
        assert!(under_root("/h/Downloads/a.txt", "/h/Downloads"));
        assert!(under_root("/h/Downloads/a.txt", "/h/Downloads/"));
        assert!(!under_root("/h/Downloads2/a.txt", "/h/Downloads"));
        assert!(!under_root("/h/Downloads", "/h/Downloads"));
    }

    #[test]
    fn fts_expressions_drop_empty_terms() {
        assert_eq!(
            fts_expression(&["invoice".into(), "cursor".into()]).as_deref(),
            Some("\"invoice\"* AND \"cursor\"*")
        );
        assert_eq!(fts_expression(&["\"".into(), "*".into()]), None);
        assert_eq!(fts_expression(&["a\"b".into()]).as_deref(), Some("\"ab\"*"));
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

#[cfg(test)]
mod loop_c_tests {
    use super::*;
    use crate::query::parse_query;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            let dir = std::env::temp_dir().join(format!("kura-lc-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn write(&self, rel: &str, body: &[u8]) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, body).unwrap();
            p
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn migrates_v2_to_v3_keeping_rows_and_fts() {
        let dir = Scratch::new("v3");
        let db = dir.0.join("index.db");
        {
            let old = Connection::open(&db).unwrap();
            old.execute_batch(
                "CREATE TABLE files (
                    id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, name TEXT NOT NULL, ext TEXT NOT NULL,
                    kind TEXT NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL,
                    hidden INTEGER NOT NULL DEFAULT 0, origin_url TEXT NOT NULL DEFAULT '',
                    origin_label TEXT NOT NULL DEFAULT '', body TEXT NOT NULL DEFAULT '',
                    content_hash TEXT NOT NULL DEFAULT '', ocr_done INTEGER NOT NULL DEFAULT 0,
                    open_count INTEGER NOT NULL DEFAULT 0, last_open INTEGER NOT NULL DEFAULT 0,
                    path_tokens TEXT NOT NULL DEFAULT '');
                 CREATE VIRTUAL TABLE files_fts USING fts5(name, path_tokens, origin_label, body,
                    content='files', content_rowid='id', tokenize='unicode61 remove_diacritics 2');
                 CREATE VIRTUAL TABLE files_tri USING fts5(name, content='files', content_rowid='id', tokenize='trigram');
                 INSERT INTO files (id, path, name, ext, kind, size, mtime, body, open_count, path_tokens)
                    VALUES (1, '/h/Docs/tapir-plan.pdf', 'tapir-plan.pdf', 'pdf', 'pdf', 10, 5, 'The tapir roadmap', 4,
                            ' h Docs tapir plan pdf');
                 INSERT INTO files_fts (rowid, name, path_tokens, origin_label, body)
                    VALUES (1, 'tapir-plan.pdf', ' h Docs tapir plan pdf', '', 'The tapir roadmap');
                 INSERT INTO files_tri (rowid, name) VALUES (1, 'tapir-plan.pdf');
                 PRAGMA user_version = 2;",
            )
            .unwrap();
        }
        let conn = open_db(&db).unwrap();
        for col in ["source", "fingerprint", "meta"] {
            assert!(has_column(&conn, "files", col).unwrap(), "{col}");
        }
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 3);
        let (source, opens): (String, i64) = conn
            .query_row(
                "SELECT source, open_count FROM files WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((source.as_str(), opens), ("file", 4));
        let hits = search(&conn, &parse_query("tapir roadmap"), 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "file");
        assert_eq!(search(&conn, &parse_query("tapi"), 10).unwrap().len(), 1);
        conn.execute_batch("INSERT INTO files_fts(files_fts) VALUES('integrity-check')")
            .unwrap();
        assert!(source_state(&conn, "meeting").is_none());
        drop(conn);
        let again = open_db(&db).unwrap();
        assert_eq!(search(&again, &parse_query("tapir"), 10).unwrap().len(), 1);
    }

    #[test]
    fn ocr_sidecars_make_screenshots_searchable_by_what_they_show() {
        let dir = Scratch::new("ocr");
        let shots = dir.0.join("Shots");
        let rich = dir.write("Shots/capture-01.png", b"\x89PNG fake one");
        dir.write(
            "Shots/capture-01.png.ocr.json",
            serde_json::json!({
                "text": "Deploy failed: pelican service unreachable\nkey ghp_0123456789abcdefghijABCDEFGHIJ012345",
                "lang": "eng",
                "words": [{ "text": "Deploy", "x": 1, "y": 2, "w": 3, "h": 4 }]
            })
            .to_string()
            .as_bytes(),
        );
        let legacy = dir.write("Shots/capture-02.png", b"\x89PNG fake two");
        dir.write(
            "Shots/capture-02.ocr.json",
            br#"{"text":"invoice from the heron bakery"}"#,
        );
        let words_only = dir.write("Shots/capture-03.png", b"\x89PNG fake three");
        dir.write(
            "Shots/capture-03.png.ocr.json",
            br#"{"words":[{"text":"quantum"},{"text":"lemur"}]}"#,
        );
        let private = dir.write("Shots/capture-04.png", b"\x89PNG fake four");
        dir.write(
            "Shots/capture-04.png.ocr.json",
            br#"{"text":"bank login iguana","private":true}"#,
        );

        let mut conn = open_db(&dir.0.join("kura.db")).unwrap();
        let shot_dirs = vec![shots.clone()];
        let stats = index_roots(
            &mut conn,
            std::slice::from_ref(&shots),
            false,
            false,
            &dir.0,
            &shot_dirs,
        )
        .unwrap();
        assert_eq!(stats.indexed, 4, "sidecars are not entries of their own");

        let hits = search(&conn, &parse_query("pelican unreachable"), 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, rich.to_string_lossy());
        assert_eq!(hits[0].kind, "screenshot");
        assert_eq!(hits[0].match_info.field, "body");
        assert_eq!(
            search(&conn, &parse_query("screenshots heron"), 10).unwrap()[0].path,
            legacy.to_string_lossy()
        );
        assert_eq!(
            search(&conn, &parse_query("quantum lemur"), 10).unwrap()[0].path,
            words_only.to_string_lossy()
        );
        assert!(
            search(&conn, &parse_query("iguana"), 10)
                .unwrap()
                .is_empty()
        );
        let body: String = conn
            .query_row(
                "SELECT body FROM files WHERE path = ?1",
                params![rich.to_string_lossy()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            body.contains("[redacted]") && !body.contains("ghp_"),
            "{body}"
        );
        assert!(private.exists());

        let unchanged = index_roots(
            &mut conn,
            std::slice::from_ref(&shots),
            false,
            false,
            &dir.0,
            &shot_dirs,
        )
        .unwrap();
        assert_eq!((unchanged.indexed, unchanged.skipped), (0, 4));

        std::thread::sleep(std::time::Duration::from_millis(20));
        dir.write(
            "Shots/capture-02.ocr.json",
            br#"{"text":"receipt from the kestrel cafe"}"#,
        );
        let refreshed = index_roots(
            &mut conn,
            std::slice::from_ref(&shots),
            false,
            false,
            &dir.0,
            &shot_dirs,
        )
        .unwrap();
        assert_eq!(refreshed.indexed, 1);
        assert_eq!(search(&conn, &parse_query("kestrel"), 10).unwrap().len(), 1);
    }

    #[test]
    fn file_walk_never_clobbers_rows_owned_by_a_source() {
        let dir = Scratch::new("own");
        let notes = dir.write("Proj/notes.jsonl", b"{}");
        let mut conn = open_db(&dir.0.join("kura.db")).unwrap();
        upsert_entry(
            &conn,
            &Entry {
                path: &notes.to_string_lossy(),
                name: "Launch notes",
                kind: "note",
                source: REAPER_NOTES_SOURCE,
                mtime: 1,
                origin_label: "Reaper",
                body: "chapter one",
                fingerprint: "fp",
                meta: "",
                path_tokens: "",
            },
        )
        .unwrap();
        let stats =
            index_roots(&mut conn, &[dir.0.join("Proj")], false, false, &dir.0, &[]).unwrap();
        assert_eq!((stats.indexed, stats.skipped), (0, 1));
        let (kind, name): (String, String) = conn
            .query_row("SELECT kind, name FROM files", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((kind.as_str(), name.as_str()), ("note", "Launch notes"));
    }
}
