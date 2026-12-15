use crate::index::{OCR_SIDECAR_SUFFIX, home_dir, ocr_sidecars, source_path};
use crate::sources::{DICTATION_SOURCE, MEETING_SOURCE, SourceRoots, kuwai_shots_path};
use rusqlite::{Connection, Result, params};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

// Normalize scan roots and rules alike, including paths that no longer exist.
pub fn absolute(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    // Resolve symlinked parents even for rules placed before a file is created.
    let (mut clean, suffix) = path
        .ancestors()
        .find_map(|parent| Some((parent.canonicalize().ok()?, path.strip_prefix(parent).ok()?)))
        .unwrap_or_else(|| (PathBuf::new(), &path));
    for part in suffix.components() {
        if part == Component::ParentDir {
            clean.pop();
        } else {
            clean.push(part);
        }
    }
    clean
}

pub struct Exclusions(HashSet<PathBuf>);

impl Exclusions {
    pub fn load(conn: &Connection) -> Result<Self> {
        // Keep the v3 table so existing image rules retain their effect.
        let paths = conn
            .prepare("SELECT path FROM image_exclusions")?
            .query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?
            .collect::<Result<_>>()?;
        Ok(Self(paths))
    }

    pub fn contains(&self, path: &Path) -> bool {
        !self.0.is_empty() && path.ancestors().any(|p| self.0.contains(p))
    }
}

pub fn set(conn: &mut Connection, path: &Path, exclude: bool, roots: &SourceRoots) -> Result<()> {
    let tx = conn.transaction()?;
    if exclude {
        tx.execute(
            "INSERT OR IGNORE INTO image_exclusions VALUES (?1)",
            [path.to_string_lossy()],
        )?;
        purge(&tx, path, roots)?;
    } else {
        tx.execute(
            "DELETE FROM image_exclusions WHERE path=?1",
            [path.to_string_lossy()],
        )?;
    }
    // A rule change can alter the visible rows of an otherwise unchanged source.
    tx.execute("UPDATE source_state SET fingerprint=''", [])?;
    tx.commit()
}

fn purge(tx: &Connection, rule: &Path, roots: &SourceRoots) -> Result<()> {
    // Virtual rows have no filesystem path. Use the last indexed location,
    // falling back to the configured source for pre-v4 databases.
    for (source, fallback) in [
        (MEETING_SOURCE, roots.meetings_db()),
        (DICTATION_SOURCE, roots.history()),
    ] {
        if source_path(tx, source)?
            .or(fallback)
            .is_some_and(|p| p.starts_with(rule))
        {
            tx.execute("DELETE FROM files WHERE source=?1", [source])?;
        }
    }

    if source_path(tx, "kuwai")?
        .unwrap_or_else(|| kuwai_shots_path(&home_dir()))
        .starts_with(rule)
    {
        tx.execute(
            "UPDATE files SET body='', ocr_done=0, fingerprint='withheld'
                    WHERE source='file' AND fingerprint GLOB '*|kuwai:*'",
            [],
        )?;
    }

    let sidecar_rule = rule.to_string_lossy().ends_with(OCR_SIDECAR_SUFFIX);
    let mut remove = Vec::new();
    let mut withhold = Vec::new();
    let mut stmt = tx.prepare(
        "SELECT id, path, kind, CASE WHEN source='meeting' AND json_valid(meta)
            THEN json_extract(meta, '$.storage_path') END FROM files",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let path = PathBuf::from(row.get::<_, String>(1)?);
        let storage: Option<String> = row.get(3)?;
        if path.starts_with(rule)
            || storage.is_some_and(|s| {
                absolute(Path::new(&s))
                    .join("transcript.json")
                    .starts_with(rule)
            })
        {
            remove.push(id);
        } else if sidecar_rule
            && matches!(row.get::<_, String>(2)?.as_str(), "image" | "screenshot")
            && ocr_sidecars(&path).iter().any(|p| p == rule)
        {
            withhold.push(id);
        }
    }
    let mut delete = tx.prepare("DELETE FROM files WHERE id=?1")?;
    for id in remove {
        delete.execute([id])?;
    }
    for id in withhold {
        tx.execute(
            "UPDATE files SET body='', ocr_done=0, fingerprint='withheld' WHERE id=?1",
            params![id],
        )?;
    }
    Ok(())
}
