use crate::exclusions::{Exclusions, absolute};
use crate::index::{
    Entry, REAPER_NOTES_SOURCE, file_fingerprint, path_tokens, prune_source, set_source_state,
    source_state, stored_fingerprint, upsert_entry,
};
use crate::redact::redact_secrets;
use rusqlite::{Connection, OpenFlags, Result, params};
use serde::Serialize;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const MEETING_SOURCE: &str = "meeting";
pub const DICTATION_SOURCE: &str = "dictation";
const MEETING_PREFIX: &str = "voxtype-meeting:";
const DICTATION_PREFIX: &str = "voxtype-dictation:";
const BODY_MAX_BYTES: usize = 64 * 1024;
const TRANSCRIPT_MAX_BYTES: u64 = 8 * 1024 * 1024;
const HISTORY_LINE_MAX_BYTES: u64 = 8 * 1024 * 1024;
const PRIVATE_KEYS: [&str; 6] = [
    "private",
    "pp_private",
    "sensitive_field",
    "sensitive",
    "secret",
    "incognito",
];
const PRIVATE_MODES: [&str; 4] = ["private", "sensitive", "password", "secret"];

#[derive(Debug, Clone, Default)]
pub struct SourceRoots {
    pub reaper_dirs: Vec<PathBuf>,
    pub voxtype_dir: Option<PathBuf>,
    pub voxtype_state_dir: Option<PathBuf>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SourceStats {
    pub meetings: usize,
    pub dictations: usize,
    pub notes: usize,
    pub private_skipped: usize,
    pub unchanged: usize,
    pub pruned: usize,
}

fn env_dirs(var: &str) -> Option<Vec<PathBuf>> {
    let raw = std::env::var_os(var)?;
    Some(
        std::env::split_paths(&raw)
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| absolute(&p))
            .collect(),
    )
}

fn xdg(var: &str, home: &Path, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(fallback))
}

impl SourceRoots {
    pub fn meetings_db(&self) -> Option<PathBuf> {
        self.voxtype_dir
            .as_ref()
            .map(|dir| absolute(&dir.join("meetings")).join("index.db"))
    }

    pub fn history(&self) -> Option<PathBuf> {
        self.voxtype_state_dir
            .as_ref()
            .map(|dir| absolute(dir).join("history.jsonl"))
    }

    pub fn from_env(home: &Path) -> SourceRoots {
        let data = xdg("XDG_DATA_HOME", home, ".local/share");
        let state = xdg("XDG_STATE_HOME", home, ".local/state");
        SourceRoots {
            reaper_dirs: env_dirs("KURA_REAPER_DIR")
                .unwrap_or_else(|| vec![data.join("reaper/projects")]),
            voxtype_dir: env_dirs("KURA_VOXTYPE_DIR")
                .map(|d| d.into_iter().next())
                .unwrap_or_else(|| Some(data.join("voxtype"))),
            voxtype_state_dir: env_dirs("KURA_VOXTYPE_STATE_DIR")
                .map(|d| d.into_iter().next())
                .unwrap_or_else(|| Some(state.join("voxtype"))),
        }
    }
}

pub fn shot_dirs_from_env(home: &Path) -> Vec<PathBuf> {
    env_dirs("KURA_SHOTS_DIR").unwrap_or_else(|| {
        let pictures = std::env::var_os("XDG_PICTURES_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join("Pictures"));
        vec![absolute(&pictures.join("Screenshots"))]
    })
}

pub fn kuwai_shots_path(home: &Path) -> PathBuf {
    absolute(&xdg("XDG_CACHE_HOME", home, ".cache").join("kuwai")).join("shots-index.db")
}

pub fn kuwai_shots(path: &Path) -> Option<Connection> {
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    // Never use immutable mode here: newer privacy flags can be in the WAL.
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF")
        .ok()?;
    Some(db)
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no"
        ),
        Value::Null => false,
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub fn is_private(entry: &Value) -> bool {
    let Some(obj) = entry.as_object() else {
        return false;
    };
    if PRIVATE_KEYS.iter().any(|k| obj.get(*k).is_some_and(truthy)) {
        return true;
    }
    ["mode", "delivery_mode", "privacy"].iter().any(|k| {
        obj.get(*k)
            .and_then(Value::as_str)
            .is_some_and(|m| PRIVATE_MODES.contains(&m.trim().to_ascii_lowercase().as_str()))
    })
}

fn holds_secret(text: &str) -> bool {
    matches!(redact_secrets(text), Cow::Owned(_))
}

fn cap(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn one_line_title(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let cut: String = flat.chars().take(max_chars).collect();
        format!("{}…", cut.trim_end())
    }
}

fn first_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
}

fn read_capped(path: &Path, max: u64) -> Option<String> {
    let mut raw = Vec::new();
    File::open(path)
        .ok()?
        .take(max)
        .read_to_end(&mut raw)
        .ok()?;
    Some(String::from_utf8_lossy(&raw).into_owned())
}

fn sqlite_uri(path: &Path) -> String {
    let mut out = String::from("file:");
    for ch in path.to_string_lossy().chars() {
        match ch {
            '%' => out.push_str("%25"),
            '?' => out.push_str("%3f"),
            '#' => out.push_str("%23"),
            c => out.push(c),
        }
    }
    out
}

pub fn open_foreign_read_only(path: &Path, probe: &str) -> Option<Connection> {
    if !path.is_file() {
        return None;
    }
    let base = sqlite_uri(path);
    // Immutable SQLite connections ignore WAL changes, including deletions.
    let immutable = (!wal_path(path).exists()).then_some("mode=ro&immutable=1");
    for query in std::iter::once("mode=ro").chain(immutable) {
        let uri = format!("{base}?{query}");
        let Ok(conn) = Connection::open_with_flags(
            &uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            continue;
        };
        let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
        if conn.execute_batch("PRAGMA query_only = ON").is_ok()
            && conn.prepare(probe).and_then(|mut s| s.exists([])).is_ok()
        {
            return Some(conn);
        }
    }
    None
}

pub fn index_sources(conn: &mut Connection, roots: &SourceRoots) -> Result<SourceStats> {
    let mut stats = SourceStats::default();
    let tx = conn.transaction()?;
    let excluded = Exclusions::load(&tx)?;
    index_reaper_notes(&tx, &roots.reaper_dirs, &excluded, &mut stats)?;
    if let Some(db) = roots.meetings_db() {
        index_meetings(&tx, &db, &excluded, &mut stats)?;
    }
    if let Some(history) = roots.history() {
        index_dictations(&tx, &history, &excluded, &mut stats)?;
    }
    tx.commit()?;
    Ok(stats)
}

fn clear_source(tx: &Connection, source: &str, stats: &mut SourceStats) -> Result<()> {
    stats.pruned += tx.execute("DELETE FROM files WHERE source=?1", [source])?;
    tx.execute("DELETE FROM source_state WHERE source=?1", [source])?;
    Ok(())
}

fn index_reaper_notes(
    tx: &Connection,
    dirs: &[PathBuf],
    excluded: &Exclusions,
    stats: &mut SourceStats,
) -> Result<()> {
    if dirs.is_empty() {
        return Ok(());
    }
    let mut seen = HashSet::new();
    for dir in dirs {
        let notes = WalkDir::new(absolute(dir))
            .max_depth(4)
            .into_iter()
            .filter_entry(|e| !excluded.contains(e.path()))
            .flatten()
            .filter(|e| e.file_type().is_file() && e.file_name() == "notes.jsonl");
        for entry in notes {
            let path = entry.path();
            let path_str = path.to_string_lossy().to_string();
            let Some(fp) = file_fingerprint(path) else {
                continue;
            };
            let fp = format!("notes:{fp}");
            if stored_fingerprint(tx, &path_str).as_deref() == Some(fp.as_str()) {
                seen.insert(path_str);
                stats.unchanged += 1;
                continue;
            }
            let Some(note) = read_reaper_notes(path, stats) else {
                // The ordinary file walk may also cover this project.
                tx.execute(
                    "DELETE FROM files WHERE path=?1 AND source='file'",
                    [&path_str],
                )?;
                continue;
            };
            let mtime = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let meta = serde_json::json!({ "project": note.project, "entries": note.entries });
            upsert_entry(
                tx,
                &Entry {
                    path: &path_str,
                    name: &note.title,
                    kind: "note",
                    source: REAPER_NOTES_SOURCE,
                    mtime,
                    origin_label: "Reaper",
                    body: &note.body,
                    fingerprint: &fp,
                    meta: &meta.to_string(),
                    path_tokens: &path_tokens(path),
                },
            )?;
            seen.insert(path_str);
            stats.notes += 1;
        }
    }
    stats.pruned += prune_source(tx, REAPER_NOTES_SOURCE, &seen)?;
    Ok(())
}

struct ReaperNotes {
    project: String,
    title: String,
    body: String,
    entries: usize,
}

fn fmt_offset(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

fn read_reaper_notes(path: &Path, stats: &mut SourceStats) -> Option<ReaperNotes> {
    let raw = read_capped(path, TRANSCRIPT_MAX_BYTES)?;
    let mut project = path
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "Reaper".into());
    let mut lines = Vec::new();
    let mut chapter_title: Option<String> = None;
    for line in raw.lines() {
        let Ok(obj) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if is_private(&obj) {
            stats.private_skipped += 1;
            continue;
        }
        if let Some(p) = first_str(&obj, &["project", "project_title"]) {
            project = p.to_string();
        }
        let chapter = first_str(&obj, &["chapter", "title", "heading"]);
        let text = first_str(&obj, &["text", "note", "narration", "body", "caption"]);
        if chapter_title.is_none() {
            chapter_title = chapter.map(str::to_string);
        }
        let at = ["at_ms", "t_ms", "time_ms", "offset_ms"]
            .iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_i64))
            .map(fmt_offset);
        let mut out = String::new();
        if let Some(at) = at {
            out.push_str(&format!("[{at}] "));
        }
        match (chapter, text) {
            (Some(c), Some(t)) => out.push_str(&format!("{c}: {t}")),
            (Some(c), None) => out.push_str(c),
            (None, Some(t)) => out.push_str(t),
            (None, None) => continue,
        }
        lines.push(out);
    }
    if lines.is_empty() {
        return None;
    }
    let project = redact_secrets(&project).into_owned();
    let title = match chapter_title {
        Some(c) => format!("{project} · {}", one_line_title(&redact_secrets(&c), 60)),
        None => format!("{project} notes"),
    };
    Some(ReaperNotes {
        entries: lines.len(),
        project,
        title,
        body: cap(lines.join("\n"), BODY_MAX_BYTES),
    })
}

struct MeetingRow {
    id: String,
    title: Option<String>,
    started_at: i64,
    ended_at: Option<i64>,
    duration_secs: Option<i64>,
    status: String,
    storage_path: Option<String>,
}

fn row_fingerprint(fields: &[&str]) -> String {
    let mut hash = blake3::Hasher::new();
    for field in fields {
        hash.update(&field.len().to_le_bytes());
        hash.update(field.as_bytes());
    }
    hash.finalize().to_string()
}

fn wal_path(db: &Path) -> PathBuf {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    wal.into()
}

fn db_fingerprint(db: &Path) -> Option<String> {
    let main = file_fingerprint(db)?;
    let wal = wal_path(db);
    let wal = match std::fs::metadata(&wal) {
        Ok(m) if m.len() > 0 => file_fingerprint(&wal).unwrap_or_default(),
        _ => String::new(),
    };
    Some(format!("{main}|{wal}"))
}

fn index_meetings(
    tx: &Connection,
    db: &Path,
    excluded: &Exclusions,
    stats: &mut SourceStats,
) -> Result<()> {
    if excluded.contains(db) {
        return clear_source(tx, MEETING_SOURCE, stats);
    }
    let Some(db_fp) = db_fingerprint(db) else {
        return clear_source(tx, MEETING_SOURCE, stats);
    };
    let Some(src) = open_foreign_read_only(db, "SELECT id FROM meetings LIMIT 1") else {
        return clear_source(tx, MEETING_SOURCE, stats);
    };
    src.execute_batch("BEGIN")?;
    let rows: Vec<MeetingRow> = match src.prepare(
        "SELECT id, title, started_at, ended_at, duration_secs, status, storage_path
         FROM meetings ORDER BY started_at, id",
    ) {
        Ok(mut stmt) => stmt
            .query_map([], |r| {
                Ok(MeetingRow {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    started_at: r.get(2)?,
                    ended_at: r.get(3)?,
                    duration_secs: r.get(4)?,
                    status: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                    storage_path: r.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>>>()?,
        Err(_) => return clear_source(tx, MEETING_SOURCE, stats),
    };
    // Transcript edits do not necessarily touch SQLite. Check those revisions
    // before skipping the source, without reading unchanged transcript bodies.
    let mut revision = blake3::Hasher::new();
    revision.update(db.as_os_str().as_encoded_bytes());
    revision.update(db_fp.as_bytes());
    let mut visible = Vec::new();
    for mut m in rows {
        m.storage_path = m.storage_path.filter(|s| !s.is_empty());
        if let Some(storage) = m.storage_path.as_deref() {
            let dir = absolute(Path::new(storage));
            let transcript = dir.join("transcript.json");
            if excluded.contains(&transcript) {
                continue;
            }
            m.storage_path = Some(dir.to_string_lossy().into_owned());
            revision.update(transcript.as_os_str().as_encoded_bytes());
            revision.update(file_fingerprint(&transcript).unwrap_or_default().as_bytes());
        }
        revision.update(m.id.as_bytes());
        visible.push(m);
    }
    let fp = revision.finalize().to_string();
    if source_state(tx, MEETING_SOURCE).as_deref() == Some(&fp) {
        stats.unchanged += 1;
        return Ok(());
    }
    let mut seen = HashSet::new();
    for m in visible {
        let path = format!("{MEETING_PREFIX}{}", m.id);
        seen.insert(path.clone());
        let body = meeting_text(&src, &m);
        let title = m
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| one_line_title(&redact_secrets(t), 120))
            .unwrap_or_else(|| {
                chrono::DateTime::from_timestamp(m.started_at, 0)
                    .map(|d| {
                        d.with_timezone(&chrono::Local)
                            .format("Meeting %Y-%m-%d %H:%M")
                            .to_string()
                    })
                    .unwrap_or_else(|| "Meeting".into())
            });
        let meta = serde_json::json!({
            "meeting_id": m.id,
            "started_at": m.started_at,
            "ended_at": m.ended_at,
            "duration_secs": m.duration_secs,
            "status": m.status,
            "storage_path": m.storage_path,
        })
        .to_string();
        // Search rows may change independently of meeting_search_state.version.
        let row_fp = row_fingerprint(&[&title, &body, &meta]);
        if stored_fingerprint(tx, &path).as_deref() == Some(&row_fp) {
            stats.unchanged += 1;
            continue;
        }
        upsert_entry(
            tx,
            &Entry {
                path: &path,
                name: &title,
                kind: "meeting",
                source: MEETING_SOURCE,
                mtime: m.started_at,
                origin_label: "Meetings",
                body: &body,
                fingerprint: &row_fp,
                meta: &meta,
                path_tokens: "",
            },
        )?;
        stats.meetings += 1;
    }
    stats.pruned += prune_source(tx, MEETING_SOURCE, &seen)?;
    set_source_state(tx, MEETING_SOURCE, db, &fp)?;
    Ok(())
}

fn meeting_text(src: &Connection, m: &MeetingRow) -> String {
    let indexed = indexed_meeting_text(src, &m.id).unwrap_or_default();
    // A completed search index can legitimately have no remaining segments.
    let text = if indexed.is_empty()
        && src
            .query_row(
                "SELECT 1 FROM meeting_search_state WHERE meeting_id=?1",
                [&m.id],
                |_| Ok(()),
            )
            .is_err()
    {
        m.storage_path
            .as_deref()
            .and_then(|dir| transcript_text(src, &m.id, Path::new(dir)))
            .unwrap_or_default()
    } else {
        indexed
    };
    cap(text, BODY_MAX_BYTES)
}

fn indexed_meeting_text(src: &Connection, id: &str) -> Result<String> {
    let mut stmt = src.prepare(
        "SELECT kind, text, speaker FROM meeting_search WHERE meeting_id = ?1 ORDER BY rowid",
    )?;
    let rows = stmt
        .query_map(params![id], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>>>()?;
    let mut lines = Vec::new();
    for (kind, text, speaker) in rows {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        match kind.as_str() {
            "title" => {}
            "notes" => lines.push(format!("Notes: {text}")),
            "summary" => lines.push(format!("Summary: {text}")),
            _ => match speaker.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(s) => lines.push(format!("{s}: {text}")),
                None => lines.push(text.to_string()),
            },
        }
        if lines.iter().map(String::len).sum::<usize>() > BODY_MAX_BYTES {
            break;
        }
    }
    Ok(lines.join("\n"))
}

fn id_text_map(src: &Connection, sql: &str, id: &str) -> HashMap<i64, String> {
    src.prepare(sql)
        .and_then(|mut s| {
            s.query_map(params![id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<HashMap<_, _>>>()
        })
        .unwrap_or_default()
}

fn transcript_text(src: &Connection, id: &str, dir: &Path) -> Option<String> {
    let path = dir.join("transcript.json");
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let raw = read_capped(&path, TRANSCRIPT_MAX_BYTES)?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    let edits = id_text_map(
        src,
        "SELECT segment_id, text FROM segment_text_edits WHERE meeting_id = ?1",
        id,
    );
    let notes = id_text_map(
        src,
        "SELECT segment_id, text FROM segment_annotations WHERE meeting_id = ?1",
        id,
    );
    let deleted: HashSet<i64> = id_text_map(
        src,
        "SELECT segment_id, '' FROM segment_deletions WHERE meeting_id = ?1",
        id,
    )
    .into_keys()
    .collect();
    let mut lines = Vec::new();
    for seg in doc.get("segments")?.as_array()? {
        let seg_id = seg.get("id").and_then(Value::as_i64).unwrap_or(-1);
        if seg.get("deleted").is_some_and(truthy) || deleted.contains(&seg_id) {
            continue;
        }
        let text = edits
            .get(&seg_id)
            .map(String::as_str)
            .or_else(|| seg.get("text").and_then(Value::as_str))
            .unwrap_or("")
            .trim();
        if text.is_empty() {
            continue;
        }
        match first_str(seg, &["speaker_label", "speaker_id"]) {
            Some(s) => lines.push(format!("{s}: {text}")),
            None => lines.push(text.to_string()),
        }
        let note = notes
            .get(&seg_id)
            .map(String::as_str)
            .or_else(|| {
                seg.get("annotation")
                    .and_then(|a| a.get("text"))
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|n| !n.is_empty());
        if let Some(note) = note {
            lines.push(format!("Note: {note}"));
        }
        if lines.iter().map(String::len).sum::<usize>() > BODY_MAX_BYTES {
            break;
        }
    }
    Some(lines.join("\n"))
}

fn parse_ts(ts: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(ts.trim())
        .ok()
        .map(|d| d.timestamp())
}

fn read_history_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> std::io::Result<usize> {
    line.clear();
    let n = reader
        .take(HISTORY_LINE_MAX_BYTES + 1)
        .read_until(b'\n', line)?;
    if line.ends_with(b"\n") {
        line.pop();
    } else if line.len() as u64 > HISTORY_LINE_MAX_BYTES {
        reader.skip_until(b'\n')?;
    }
    Ok(n)
}

fn index_dictations(
    tx: &Connection,
    history: &Path,
    excluded: &Exclusions,
    stats: &mut SourceStats,
) -> Result<()> {
    if excluded.contains(history) {
        return clear_source(tx, DICTATION_SOURCE, stats);
    }
    let Some(fp) = file_fingerprint(history) else {
        return clear_source(tx, DICTATION_SOURCE, stats);
    };
    // Old fingerprints could describe a scan that stopped at 64 MiB.
    let fp = format!("jsonl-v2:{fp}");
    if source_state(tx, DICTATION_SOURCE).as_deref() == Some(fp.as_str())
        && crate::index::source_path(tx, DICTATION_SOURCE)?.as_deref() == Some(history)
    {
        stats.unchanged += 1;
        return Ok(());
    }
    let Ok(file) = File::open(history) else {
        return clear_source(tx, DICTATION_SOURCE, stats);
    };
    tx.execute_batch("CREATE TEMP TABLE dictation_seen(path TEXT PRIMARY KEY) WITHOUT ROWID")?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        match read_history_line(&mut reader, &mut line) {
            Ok(0) => break,
            Err(_) => {
                tx.execute_batch("DROP TABLE dictation_seen")?;
                return clear_source(tx, DICTATION_SOURCE, stats);
            }
            Ok(_) => {}
        }
        if line.len() as u64 > HISTORY_LINE_MAX_BYTES {
            // The missing ID could revoke any earlier take. Resume at the next record.
            tx.execute("DELETE FROM dictation_seen", [])?;
            continue;
        }
        let Ok(obj) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let id = first_str(&obj, &["history_id", "take_id"])
            .map(|key| format!("{DICTATION_PREFIX}{key}"));
        // Later revisions of a take, including private ones, supersede earlier lines.
        if let Some(path) = &id {
            tx.execute("DELETE FROM dictation_seen WHERE path = ?1", [path])?;
        }
        if is_private(&obj)
            || obj.get("redacted").is_some_and(truthy)
            || obj.get("deleted").is_some_and(truthy)
        {
            stats.private_skipped += 1;
            continue;
        }
        let Some(clean) = first_str(&obj, &["clean", "text"]) else {
            continue;
        };
        if holds_secret(clean) {
            stats.private_skipped += 1;
            continue;
        }
        let ts = first_str(&obj, &["ts", "at", "created_at"]).unwrap_or("");
        let digest = blake3::hash(clean.as_bytes()).to_hex();
        let path = id.unwrap_or_else(|| format!("{DICTATION_PREFIX}{ts}-{}", &digest[..12]));
        tx.execute("INSERT OR IGNORE INTO dictation_seen VALUES (?1)", [&path])?;
        let mtime = parse_ts(ts).unwrap_or(0);
        let meta = serde_json::json!({
            "ts": ts,
            "mode": obj.get("mode").and_then(Value::as_str),
            "chars": clean.chars().count(),
        })
        .to_string();
        let row_fp = row_fingerprint(&[&digest, &meta]);
        if stored_fingerprint(tx, &path).as_deref() == Some(&row_fp) {
            continue;
        }
        upsert_entry(
            tx,
            &Entry {
                path: &path,
                name: &one_line_title(clean, 72),
                kind: "dictation",
                source: DICTATION_SOURCE,
                mtime,
                origin_label: "Dictation",
                body: &cap(clean.to_string(), BODY_MAX_BYTES),
                fingerprint: &row_fp,
                meta: &meta,
                path_tokens: "",
            },
        )?;
        stats.dictations += 1;
    }
    stats.pruned += tx.execute(
        "DELETE FROM files WHERE source = ?1 AND path NOT IN (SELECT path FROM dictation_seen)",
        [DICTATION_SOURCE],
    )?;
    tx.execute_batch("DROP TABLE dictation_seen")?;
    set_source_state(tx, DICTATION_SOURCE, history, &fp)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{open_db, search};
    use crate::query::parse_query;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TOKEN: &str = "ghp_0123456789abcdefghijABCDEFGHIJ012345";

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "kura-src-{tag}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn write(&self, rel: &str, body: &str) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, body).unwrap();
            p
        }

        fn roots(&self) -> SourceRoots {
            SourceRoots {
                reaper_dirs: vec![self.0.join("reaper/projects")],
                voxtype_dir: Some(self.0.join("voxtype")),
                voxtype_state_dir: Some(self.0.join("state/voxtype")),
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn all_bodies(conn: &Connection) -> String {
        conn.prepare("SELECT name || ' ' || body FROM files")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn count(conn: &Connection, source: &str) -> i64 {
        conn.query_row(
            "SELECT count(*) FROM files WHERE source = ?1",
            params![source],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn seed_meetings(dir: &Scratch) -> PathBuf {
        let db = dir.0.join("voxtype/meetings/index.db");
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        let folder = dir.0.join("voxtype/meetings/2026-12-01-retro");
        fs::create_dir_all(&folder).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE meetings (id TEXT PRIMARY KEY, title TEXT, started_at INTEGER NOT NULL,
                ended_at INTEGER, duration_secs INTEGER, status TEXT NOT NULL DEFAULT 'active',
                chunk_count INTEGER NOT NULL DEFAULT 0, storage_path TEXT, audio_retained INTEGER NOT NULL DEFAULT 0,
                model TEXT, synced_at INTEGER, created_at INTEGER NOT NULL DEFAULT 0, url TEXT);
             CREATE TABLE segment_text_edits (meeting_id TEXT NOT NULL, segment_id INTEGER NOT NULL, text TEXT NOT NULL,
                updated_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (meeting_id, segment_id));
             CREATE TABLE segment_deletions (meeting_id TEXT NOT NULL, segment_id INTEGER NOT NULL,
                deleted_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (meeting_id, segment_id));
             CREATE TABLE segment_annotations (meeting_id TEXT NOT NULL, segment_id INTEGER NOT NULL, text TEXT NOT NULL,
                highlight INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (meeting_id, segment_id));
             CREATE VIRTUAL TABLE meeting_search USING fts5(text, meeting_id UNINDEXED, kind UNINDEXED,
                segment_id UNINDEXED, start_ms UNINDEXED, speaker UNINDEXED, speaker_key UNINDEXED);
             CREATE TABLE meeting_search_state (meeting_id TEXT PRIMARY KEY, version INTEGER NOT NULL);
             INSERT INTO meetings (id, title, started_at, ended_at, duration_secs, status, chunk_count, storage_path)
                VALUES ('m-standup', 'Design standup', 1796200000, 1796201800, 1800, 'completed', 6, NULL);
             INSERT INTO meeting_search (text, meeting_id, kind) VALUES ('Design standup', 'm-standup', 'title');
             INSERT INTO meeting_search (text, meeting_id, kind, segment_id, speaker)
                VALUES ('the notch animation ships on friday', 'm-standup', 'segment', 1, 'Mira');
             INSERT INTO meeting_search (text, meeting_id, kind, segment_id, speaker)
                VALUES ('my token is {TOKEN} oops', 'm-standup', 'segment', 2, 'Kai');
             INSERT INTO meeting_search (text, meeting_id, kind) VALUES ('follow up on glass ladder', 'm-standup', 'notes');
             INSERT INTO meeting_search_state VALUES ('m-standup', 3);
             INSERT INTO meetings (id, title, started_at, ended_at, duration_secs, status, chunk_count, storage_path)
                VALUES ('m-retro', NULL, 1796300000, NULL, NULL, 'active', 2, '{folder}');
             INSERT INTO segment_text_edits VALUES ('m-retro', 1, 'we should rewrite the pelican importer', 0);
             INSERT INTO segment_deletions VALUES ('m-retro', 2, 0);
             INSERT INTO segment_annotations VALUES ('m-retro', 1, 'owner: Kai', 0, 0);",
            folder = folder.display()
        ))
        .unwrap();
        fs::write(
            folder.join("transcript.json"),
            serde_json::json!({
                "segments": [
                    { "id": 1, "start_ms": 0, "end_ms": 900, "text": "we should rewrite the pelican importr", "source": "mic", "speaker_label": "Ana", "chunk_id": 0 },
                    { "id": 2, "start_ms": 900, "end_ms": 1900, "text": "deleted line about zeppelins", "source": "mic", "chunk_id": 0 },
                    { "id": 3, "start_ms": 1900, "end_ms": 2900, "text": "tombstoned walrus", "source": "loopback", "deleted": true, "chunk_id": 0 },
                    { "id": 4, "start_ms": 2900, "end_ms": 3900, "text": "agreed, next sprint", "source": "loopback", "speaker_id": "SPEAKER_1", "chunk_id": 1 }
                ],
                "total_chunks": 2
            })
            .to_string(),
        )
        .unwrap();
        db
    }

    #[test]
    fn meetings_index_read_only_with_edits_and_redaction() {
        let dir = Scratch::new("meet");
        let src_db = seed_meetings(&dir);
        let before = fs::read(&src_db).unwrap();
        let mut conn = open_db(&dir.0.join("kura/index.db")).unwrap();

        let stats = index_sources(&mut conn, &dir.roots()).unwrap();
        assert_eq!(stats.meetings, 2);
        assert_eq!(count(&conn, MEETING_SOURCE), 2);
        assert_eq!(
            fs::read(&src_db).unwrap(),
            before,
            "voxtype db must not change"
        );

        let hits = search(&conn, &parse_query("notch animation"), 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].kind, "meeting");
        assert_eq!(hits[0].name, "Design standup");
        assert_eq!(hits[0].path, "voxtype-meeting:m-standup");
        assert_eq!(hits[0].mtime, 1796200000);
        assert_eq!(hits[0].source, "meeting");

        let pelican = search(&conn, &parse_query("pelican importer"), 10).unwrap();
        assert_eq!(pelican.len(), 1, "edited text is what gets indexed");
        assert!(
            pelican[0].name.starts_with("Meeting "),
            "{}",
            pelican[0].name
        );
        assert!(
            search(&conn, &parse_query("zeppelins"), 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            search(&conn, &parse_query("walrus"), 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            search(&conn, &parse_query("owner kai"), 10).unwrap().len(),
            1
        );
        assert_eq!(
            search(&conn, &parse_query("meetings glass ladder"), 10)
                .unwrap()
                .len(),
            1
        );

        let stored = all_bodies(&conn);
        assert!(!stored.contains(TOKEN), "{stored}");
        assert!(stored.contains("Mira: the notch animation"));

        let again = index_sources(&mut conn, &dir.roots()).unwrap();
        assert_eq!((again.meetings, again.unchanged), (0, 1));

        let w = Connection::open(&src_db).unwrap();
        w.execute("DELETE FROM meetings WHERE id = 'm-retro'", [])
            .unwrap();
        w.execute(
            "UPDATE meetings SET title = 'Design sync' WHERE id = 'm-standup'",
            [],
        )
        .unwrap();
        drop(w);
        let third = index_sources(&mut conn, &dir.roots()).unwrap();
        assert_eq!((third.meetings, third.pruned), (1, 1));
        assert_eq!(count(&conn, MEETING_SOURCE), 1);
        assert_eq!(
            search(&conn, &parse_query("design sync"), 10)
                .unwrap()
                .len(),
            1
        );
        conn.execute_batch("INSERT INTO files_fts(files_fts) VALUES('integrity-check')")
            .unwrap();
    }

    #[test]
    fn private_revision_after_64_mib_removes_search_hit() {
        use std::io::Write;

        let dir = Scratch::new("dict-large");
        let history = dir.write(
            "state/voxtype/history.jsonl",
            "{\"take_id\":\"a\",\"clean\":\"narwhal\"}\n",
        );
        let mut conn = open_db(&dir.0.join("kura/index.db")).unwrap();
        index_sources(&mut conn, &dir.roots()).unwrap();
        let hits = |db: &Connection, term| search(db, &parse_query(term), 10).unwrap().len();
        assert_eq!(hits(&conn, "narwhal"), 1);

        let mut file = fs::OpenOptions::new().append(true).open(&history).unwrap();
        let padding = format!("{{}}{}\n", " ".repeat(64 * 1024));
        for _ in 0..1024 {
            file.write_all(padding.as_bytes()).unwrap();
        }
        file.write_all(b"{\"take_id\":\"a\",\"private\":true}\n{\"clean\":\"quokka\"}")
            .unwrap();
        index_sources(&mut conn, &dir.roots()).unwrap();
        assert_eq!(hits(&conn, "narwhal"), 0);
        assert_eq!(hits(&conn, "quokka"), 1);
        assert_eq!(index_sources(&mut conn, &dir.roots()).unwrap().unchanged, 1);
        assert_eq!(hits(&conn, "narwhal"), 0);
    }

    #[test]
    fn legacy_history_fingerprint_cannot_keep_a_redacted_hit() {
        let dir = Scratch::new("dict-old");
        let history = dir.write(
            "state/voxtype/history.jsonl",
            "{\"history_id\":\"a\",\"clean\":\"narwhal\"}\n",
        );
        let mut conn = open_db(&dir.0.join("kura/index.db")).unwrap();
        index_sources(&mut conn, &dir.roots()).unwrap();
        fs::write(&history, r#"{"history_id":"a","private":true}"#).unwrap();
        set_source_state(
            &conn,
            DICTATION_SOURCE,
            &history,
            &file_fingerprint(&history).unwrap(),
        )
        .unwrap();

        index_sources(&mut conn, &dir.roots()).unwrap();
        assert_eq!(count(&conn, DICTATION_SOURCE), 0);
    }

    #[test]
    fn oversized_revision_is_never_indexed_in_pieces() {
        use std::io::Write;

        let dir = Scratch::new("dict-oversize");
        let history = dir.write(
            "state/voxtype/history.jsonl",
            "{\"take_id\":\"a\",\"clean\":\"narwhal\"}\n",
        );
        let mut file = fs::OpenOptions::new().append(true).open(&history).unwrap();
        std::io::copy(
            &mut std::io::repeat(b' ').take(HISTORY_LINE_MAX_BYTES + 1),
            &mut file,
        )
        .unwrap();
        file.write_all(b"{\"clean\":\"wombat\"}\n\xff\n{\"clean\":\"quokka\"}\n")
            .unwrap();
        let mut conn = open_db(&dir.0.join("kura/index.db")).unwrap();
        index_sources(&mut conn, &dir.roots()).unwrap();
        assert_eq!(count(&conn, DICTATION_SOURCE), 1);
        assert_eq!(search(&conn, &parse_query("quokka"), 10).unwrap().len(), 1);
    }

    #[test]
    fn deletion_and_redaction_supersede_text_even_if_the_revision_retains_it() {
        let dir = Scratch::new("dict-revoke");
        dir.write(
            "state/voxtype/history.jsonl",
            r#"{"take_id":"a","clean":"narwhal"}
{"take_id":"b","clean":"wombat"}
{"take_id":"a","clean":"narwhal","deleted":true}
{"take_id":"b","clean":"wombat","redacted":true}"#,
        );
        let mut conn = open_db(&dir.0.join("kura/index.db")).unwrap();
        index_sources(&mut conn, &dir.roots()).unwrap();
        assert_eq!(count(&conn, DICTATION_SOURCE), 0);
    }

    #[test]
    fn dictations_skip_private_and_secret_entries() {
        let dir = Scratch::new("dict");
        let lines = [
            serde_json::json!({ "ts": "2026-12-01T10:00:00+05:30", "mode": "default", "raw": "uh remind me the quokka budget", "clean": "Remind me about the quokka budget." }),
            serde_json::json!({ "ts": "2026-12-01T10:01:00+05:30", "mode": "terminal", "raw": "x", "clean": "git push the narwhal branch", "take_id": "t-2" }),
            serde_json::json!({ "ts": "2026-12-01T10:02:00+05:30", "raw": "p", "clean": "my bank pin is ocelot", "pp_private": true }),
            serde_json::json!({ "ts": "2026-12-01T10:03:00+05:30", "raw": "p", "clean": "wombat password field", "sensitive_field": "1" }),
            serde_json::json!({ "ts": "2026-12-01T10:04:00+05:30", "raw": "p", "clean": "private axolotl diary", "private": true }),
            serde_json::json!({ "ts": "2026-12-01T10:05:00+05:30", "raw": "p", "clean": format!("paste {TOKEN} into the config") }),
            serde_json::json!({ "ts": "2026-12-01T10:06:00+05:30", "raw": "p", "clean": "secret mode capybara", "mode": "private" }),
            serde_json::json!({ "ts": "2026-12-01T10:07:00+05:30", "raw": "only raw platypus", "clean": "" }),
        ];
        let body: String =
            lines.iter().map(|l| format!("{l}\n")).collect::<String>() + "not json\n";
        let history = dir.write("state/voxtype/history.jsonl", &body);
        let mut conn = open_db(&dir.0.join("kura/index.db")).unwrap();

        let stats = index_sources(&mut conn, &dir.roots()).unwrap();
        assert_eq!(stats.dictations, 2);
        assert_eq!(stats.private_skipped, 5);
        let stored = all_bodies(&conn);
        for word in [
            "ocelot",
            "wombat",
            "axolotl",
            "capybara",
            "platypus",
            "uh remind",
            TOKEN,
        ] {
            assert!(!stored.contains(word), "{word} leaked: {stored}");
        }
        let hits = search(&conn, &parse_query("quokka"), 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].kind, "dictation");
        assert_eq!(
            hits[0].mtime,
            chrono::DateTime::parse_from_rfc3339("2026-12-01T10:00:00+05:30")
                .unwrap()
                .timestamp()
        );
        assert_eq!(
            search(&conn, &parse_query("dictations narwhal"), 10)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(index_sources(&mut conn, &dir.roots()).unwrap().unchanged, 1);

        let mut flipped = lines[0].clone();
        flipped["private"] = true.into();
        fs::write(&history, format!("{flipped}\n{}\n", lines[1])).unwrap();
        let later = index_sources(&mut conn, &dir.roots()).unwrap();
        assert_eq!(later.pruned, 1);
        assert!(
            search(&conn, &parse_query("quokka"), 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(count(&conn, DICTATION_SOURCE), 1);
    }

    #[test]
    fn reaper_notes_are_searchable_and_private_lines_skipped() {
        let dir = Scratch::new("reaper");
        let notes = dir.write(
            "reaper/projects/vid-launch/notes.jsonl",
            &[
                serde_json::json!({ "at_ms": 65_000, "chapter": "Intro", "text": "show the flamingo transition" }),
                serde_json::json!({ "at_ms": 90_000, "narration": "then the gecko settings panel" }),
                serde_json::json!({ "text": "hidden marmot", "private": true }),
                serde_json::json!({ "text": format!("api token {TOKEN}") }),
            ]
            .iter()
            .map(|l| format!("{l}\n"))
            .collect::<String>(),
        );
        let mut conn = open_db(&dir.0.join("kura/index.db")).unwrap();
        let stats = index_sources(&mut conn, &dir.roots()).unwrap();
        assert_eq!((stats.notes, stats.private_skipped), (1, 1));

        let hits = search(&conn, &parse_query("type:note flamingo"), 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, notes.to_string_lossy());
        assert_eq!(hits[0].name, "vid-launch · Intro");
        assert_eq!(search(&conn, &parse_query("gecko"), 10).unwrap().len(), 1);
        let stored = all_bodies(&conn);
        assert!(
            stored.contains("[01:05] Intro: show the flamingo"),
            "{stored}"
        );
        assert!(!stored.contains("marmot") && !stored.contains(TOKEN));

        assert_eq!(index_sources(&mut conn, &dir.roots()).unwrap().unchanged, 1);
        fs::remove_file(&notes).unwrap();
        assert_eq!(index_sources(&mut conn, &dir.roots()).unwrap().pruned, 1);
        assert_eq!(count(&conn, REAPER_NOTES_SOURCE), 0);
    }

    #[test]
    fn missing_sources_are_a_quiet_no_op() {
        let dir = Scratch::new("none");
        let mut conn = open_db(&dir.0.join("kura/index.db")).unwrap();
        let stats = index_sources(&mut conn, &dir.roots()).unwrap();
        assert_eq!(stats, SourceStats::default());
        dir.write("voxtype/meetings/index.db", "not a database");
        assert_eq!(
            index_sources(&mut conn, &dir.roots()).unwrap(),
            SourceStats::default()
        );
    }

    #[test]
    fn privacy_markers_cover_known_shapes() {
        for v in [
            serde_json::json!({ "pp_private": true }),
            serde_json::json!({ "pp_private": "1" }),
            serde_json::json!({ "sensitive_field": 1 }),
            serde_json::json!({ "private": "yes" }),
            serde_json::json!({ "mode": "Private" }),
        ] {
            assert!(is_private(&v), "{v}");
        }
        for v in [
            serde_json::json!({ "private": false }),
            serde_json::json!({ "pp_private": "0" }),
            serde_json::json!({ "mode": "terminal" }),
            serde_json::json!("text"),
        ] {
            assert!(!is_private(&v), "{v}");
        }
    }
}
