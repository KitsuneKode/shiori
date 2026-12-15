mod common;

use common::{SECRETS, Sandbox};
use rusqlite::Connection;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

fn write(path: PathBuf, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    path
}

// Exercise replacements for which size and mtime alone are insufficient.
fn replace(path: &Path, text: &str) {
    let old = path.metadata().unwrap();
    assert_eq!(old.len(), text.len() as u64);
    let tmp = path.with_extension("new");
    fs::write(&tmp, text).unwrap();
    fs::File::open(&tmp)
        .unwrap()
        .set_modified(old.modified().unwrap())
        .unwrap();
    fs::rename(tmp, path).unwrap();
}

fn verify(sb: &Sandbox, present: &[&str], absent: &[&str]) {
    let db = Connection::open(sb.db()).unwrap();
    for term in present {
        let result = sb.json(&["search", "--json", term]);
        assert_eq!(
            result["hits"].as_array().unwrap().len(),
            1,
            "{term}: {result}"
        );
    }
    for term in absent {
        assert_eq!(sb.json(&["search", term])["hits"], json!([]), "{term}");
        for table in ["files_fts", "files_tri"] {
            let count: i64 = db
                .query_row(
                    &format!("SELECT count(*) FROM {table} WHERE {table} MATCH ?1"),
                    [format!("\"{term}\"")],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 0, "{term} remains in {table}");
        }
    }
    // rank=1 also compares the inverted indexes with the external content table.
    db.execute_batch(
        "INSERT INTO files_fts(files_fts,rank) VALUES('integrity-check',1);
         INSERT INTO files_tri(files_tri,rank) VALUES('integrity-check',1);",
    )
    .unwrap();
}

fn meetings(sb: &Sandbox, storage: &Path) -> PathBuf {
    let db = sb.root.join("share/voxtype/meetings/index.db");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE meetings(id TEXT PRIMARY KEY,title TEXT,started_at INTEGER,ended_at INTEGER,
             duration_secs INTEGER,status TEXT,chunk_count INTEGER,storage_path TEXT);
         CREATE TABLE meeting_search(meeting_id TEXT,kind TEXT,text TEXT,speaker TEXT);
         CREATE TABLE meeting_search_state(meeting_id TEXT PRIMARY KEY,version INTEGER);
         INSERT INTO meetings VALUES('a','Ambercall',100,NULL,NULL,'active',1,NULL);
         INSERT INTO meeting_search VALUES('a','segment','macawtext',NULL);
         INSERT INTO meeting_search_state VALUES('a',1);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO meetings VALUES('b','Indigocall',101,NULL,NULL,'active',1,?1)",
        [storage.to_str().unwrap()],
    )
    .unwrap();
    db
}

#[test]
fn file_and_ocr_replacements_and_deleted_roots_remove_old_hits() {
    let sb = Sandbox::new("revisions");
    fs::write(sb.root.join("bin/pdftotext"), "#!/bin/sh\ncat \"$4\"\n").unwrap();
    let pdf = write(sb.home().join("Documents/ravenfile.pdf"), "jetblack");
    let image = write(sb.home().join("Pictures/Screenshots/finchshot.png"), "test");
    let side = write(image.with_extension("ocr.json"), r#"{"text":"bluebill"}"#);
    sb.run(&["index"]);
    verify(
        &sb,
        &["ravenfile", "jetblack", "finchshot", "bluebill"],
        &[],
    );
    replace(&pdf, "moonbeam");
    replace(&side, r#"{"text":"spoonfin"}"#);
    sb.run(&["index"]);
    verify(&sb, &["moonbeam", "spoonfin"], &["jetblack", "bluebill"]);
    fs::remove_file(&side).unwrap();
    sb.run(&["index"]);
    verify(&sb, &["finchshot"], &["spoonfin"]);
    fs::remove_dir_all(sb.home().join("Documents")).unwrap();
    fs::remove_file(&image).unwrap();
    sb.run(&["index"]);
    verify(&sb, &[], &["ravenfile", "moonbeam", "finchshot"]);
}

#[test]
fn folder_rules_cover_nested_and_explicit_roots_but_leave_siblings_and_child_rules_intact() {
    let sb = Sandbox::new("folders");
    let dir = sb.home().join("Pictures/Private_%");
    let image = write(dir.join("nested/parrotshot.png"), "image");
    let side = write(
        image.with_extension("png.ocr.json"),
        r#"{"text":"sunbird"}"#,
    );
    let file = write(dir.join("grousefile.txt"), "file");
    write(
        sb.home().join("Pictures/Private_%2/siblingbird.txt"),
        "file",
    );
    sb.run(&["index"]);
    verify(
        &sb,
        &["parrotshot", "sunbird", "grousefile", "siblingbird"],
        &[],
    );
    sb.run(&["exclude", "~/Pictures/Private_%/"]);
    verify(
        &sb,
        &["siblingbird"],
        &["parrotshot", "sunbird", "grousefile"],
    );
    write(dir.join("nested/newwing.pdf"), "file");
    sb.run(&[
        "index",
        "--ocr",
        dir.join("nested/../nested").to_str().unwrap(),
    ]);
    sb.run(&["index"]);
    verify(
        &sb,
        &["siblingbird"],
        &["parrotshot", "sunbird", "grousefile", "newwing"],
    );
    sb.run(&["exclude", file.to_str().unwrap()]);
    sb.run(&["include", dir.to_str().unwrap()]);
    sb.run(&["index"]);
    verify(&sb, &["sunbird", "newwing"], &["grousefile"]);
    sb.run(&["exclude", side.to_str().unwrap()]);
    verify(&sb, &["parrotshot"], &["sunbird"]);
    sb.run(&["index", "--ocr"]);
    verify(&sb, &["parrotshot"], &["sunbird"]);
    sb.run(&["include", side.to_str().unwrap()]);
    sb.run(&["index"]);
    verify(&sb, &["sunbird"], &["grousefile"]);
}

#[test]
fn jsonl_sources_refresh_prune_private_rows_and_forget_missing_sources() {
    let sb = Sandbox::new("jsonl");
    let notes = write(
        sb.root.join("share/reaper/projects/first/notes.jsonl"),
        r#"{"chapter":"honeyeater"}"#,
    );
    let history = write(
        sb.root.join("state/voxtype/history.jsonl"),
        r#"{"take_id":"x","clean":"puffin"}"#,
    );
    sb.run(&["index"]);
    verify(&sb, &["honeyeater", "puffin"], &[]);
    replace(&notes, r#"{"chapter":"flycatcher"}"#);
    replace(&history, r#"{"take_id":"x","clean":"curlew"}"#);
    sb.run(&["index"]);
    verify(&sb, &["flycatcher", "curlew"], &["honeyeater", "puffin"]);
    fs::write(&notes, r#"{"text":"flycatcher","private":true}"#).unwrap();
    fs::write(
        &history,
        r#"{"take_id":"x","clean":"curlew","sensitive":true}"#,
    )
    .unwrap();
    sb.run(&["index"]);
    verify(&sb, &[], &["flycatcher", "curlew"]);
    fs::write(&notes, r#"{"text":"warbler"}"#).unwrap();
    fs::write(&history, r#"{"clean":"kingbird"}"#).unwrap();
    sb.run(&["index"]);
    verify(&sb, &["warbler", "kingbird"], &[]);
    fs::remove_dir_all(sb.root.join("share/reaper/projects")).unwrap();
    fs::remove_file(history).unwrap();
    sb.run(&["index"]);
    verify(&sb, &[], &["warbler", "kingbird"]);
}

#[test]
fn meetings_refresh_external_transcripts_and_wal_edits_without_version_bumps() {
    let sb = Sandbox::new("meetings");
    let dir = sb.root.join("recordings");
    let transcript = write(
        dir.join("transcript.json"),
        r#"{"segments":[{"text":"sandpiper"}]}"#,
    );
    let db = meetings(&sb, &dir);
    sb.run(&["index"]);
    verify(
        &sb,
        &["ambercall", "macawtext", "indigocall", "sandpiper"],
        &[],
    );
    replace(&transcript, r#"{"segments":[{"text":"albatross"}]}"#);
    sb.run(&["index"]);
    verify(&sb, &["albatross"], &["sandpiper"]);
    let writer = Connection::open(&db).unwrap();
    writer
        .execute("UPDATE meeting_search SET text='bellbird'", [])
        .unwrap();
    sb.run(&["index"]);
    verify(&sb, &["bellbird"], &["macawtext"]);
    fs::remove_file(transcript).unwrap();
    sb.run(&["index"]);
    verify(&sb, &["indigocall"], &["albatross"]);
    // A stale on-disk transcript must not resurrect deleted indexed segments.
    write(
        dir.join("transcript.json"),
        r#"{"segments":[{"text":"obsoletebird"}]}"#,
    );
    writer
        .execute(
            "UPDATE meetings SET storage_path=?1 WHERE id='a'",
            [dir.to_str().unwrap()],
        )
        .unwrap();
    writer
        .execute_batch(
            "UPDATE meetings SET title='Silvercall' WHERE id='a';
             DELETE FROM meeting_search;
             DELETE FROM meetings WHERE id='b';",
        )
        .unwrap();
    sb.run(&["index"]);
    verify(
        &sb,
        &["silvercall"],
        &["ambercall", "indigocall", "bellbird", "obsoletebird"],
    );
    drop(writer);
    fs::remove_file(db).unwrap();
    sb.run(&["index"]);
    verify(&sb, &[], &["silvercall"]);
}

#[test]
fn source_exclusions_purge_immediately_and_include_reindexes_unchanged_inputs() {
    let sb = Sandbox::new("sources");
    let project = sb.root.join("share/reaper/projects/demo");
    write(project.join("notes.jsonl"), r#"{"text":"waxwing"}"#);
    write(
        project.join("transcript.json"),
        r#"{"segments":[{"text":"greenshank"}]}"#,
    );
    let db = meetings(&sb, &project);
    let history = write(
        sb.root.join("state/voxtype/history.jsonl"),
        r#"{"clean":"woodlark"}"#,
    );
    let all = [
        "ambercall",
        "macawtext",
        "indigocall",
        "greenshank",
        "woodlark",
        "waxwing",
    ];
    sb.run(&["index"]);
    verify(&sb, &all, &[]);
    sb.run(&["exclude", project.to_str().unwrap()]);
    verify(
        &sb,
        &["ambercall", "woodlark"],
        &["indigocall", "greenshank", "waxwing"],
    );
    sb.run(&["exclude", history.to_str().unwrap()]);
    sb.run(&["exclude", db.parent().unwrap().to_str().unwrap()]);
    verify(&sb, &[], &all);
    sb.run(&["index"]);
    verify(&sb, &[], &all);
    for path in [project.as_path(), history.as_path(), db.parent().unwrap()] {
        sb.run(&["include", path.to_str().unwrap()]);
    }
    sb.run(&["index"]);
    verify(&sb, &all, &[]);
}

#[test]
fn secrets_are_absent_from_search_and_stored_text_titles_metadata_and_fingerprints() {
    let sb = Sandbox::new("secrets");
    let secret = SECRETS[2];
    write(sb.home().join("Documents/statement.pdf"), "pdf");
    let image = write(sb.home().join("Pictures/Screenshots/shot.png"), "image");
    write(
        image.with_extension("ocr.json"),
        &json!({"text":format!("grebe {secret}")}).to_string(),
    );
    write(
        sb.root.join("share/reaper/projects/demo/notes.jsonl"),
        &json!({"project":secret,"chapter":secret,"text":format!("plover {secret}")}).to_string(),
    );
    write(
        sb.root.join("state/voxtype/history.jsonl"),
        &format!(
            "{}\n{}",
            json!({"clean":format!("bittern {secret}")}),
            json!({"clean":"goshawk","raw":secret})
        ),
    );
    let conn = Connection::open(meetings(&sb, &sb.root.join("recordings"))).unwrap();
    conn.execute("UPDATE meetings SET title=?1 WHERE id='a'", [secret])
        .unwrap();
    conn.execute(
        "UPDATE meeting_search SET text=?1",
        [format!("swallow {secret}")],
    )
    .unwrap();
    sb.run(&["index"]);
    verify(
        &sb,
        &["invoice", "grebe", "plover", "swallow", "goshawk"],
        &[secret, "bittern"],
    );
    let db = Connection::open(sb.db()).unwrap();
    let leaked: i64 = db
        .query_row(
            "SELECT count(*) FROM files WHERE instr(name || body || meta || fingerprint,?1)>0",
            [secret],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0);
    let marked: i64 = db
        .query_row(
            "SELECT count(*) FROM files WHERE instr(body,'[redacted]')>0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(marked, 4);
}

#[test]
fn legacy_image_rules_survive_upgrade_and_cache_exclusions_withhold_only_text() {
    let sb = Sandbox::new("migration");
    let dir = sb.home().join("Pictures/Screenshots");
    let image = write(dir.join("gannet.png"), "image");
    let legacy = write(dir.join("oriole.png"), "image");
    let cache = sb.root.join("cache/kuwai");
    fs::create_dir_all(&cache).unwrap();
    let conn = Connection::open(cache.join("shots-index.db")).unwrap();
    conn.execute_batch("CREATE TABLE shots(path TEXT PRIMARY KEY,size INTEGER,mtime REAL,ocr TEXT,has_secret INTEGER)").unwrap();
    let mtime = image
        .metadata()
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    conn.execute(
        "INSERT INTO shots VALUES(?1,5,?2,'petrel',0)",
        (image.to_str().unwrap(), mtime),
    )
    .unwrap();
    sb.run(&["exclude", legacy.to_str().unwrap()]);
    let db = Connection::open(sb.db()).unwrap();
    db.execute_batch("ALTER TABLE source_state DROP COLUMN path; PRAGMA user_version=3;")
        .unwrap();
    sb.run(&["index"]);
    verify(&sb, &["gannet", "petrel"], &["oriole"]);
    sb.run(&["exclude", cache.to_str().unwrap()]);
    verify(&sb, &["gannet"], &["petrel", "oriole"]);
    sb.run(&["index"]);
    verify(&sb, &["gannet"], &["petrel", "oriole"]);
    sb.run(&["include", cache.to_str().unwrap()]);
    sb.run(&["include", legacy.to_str().unwrap()]);
    sb.run(&["index"]);
    verify(&sb, &["gannet", "petrel", "oriole"], &[]);
}

#[test]
fn custom_source_paths_are_remembered_when_the_exclude_command_has_no_overrides() {
    let sb = Sandbox::new("custom");
    let dir = sb.root.join("custom");
    let history = write(
        dir.join("history.jsonl"),
        r#"{"take_id":"a","clean":"redpoll"}"#,
    );
    let index = || {
        let result = sb
            .command(&["index"])
            .env("KURA_VOXTYPE_STATE_DIR", &dir)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    };
    index();
    verify(&sb, &["redpoll"], &[]);
    sb.run(&["exclude", dir.to_str().unwrap()]);
    verify(&sb, &[], &["redpoll"]);
    index();
    verify(&sb, &[], &["redpoll"]);
    sb.run(&["include", dir.to_str().unwrap()]);
    index();
    verify(&sb, &["redpoll"], &[]);
    fs::write(
        history,
        concat!(
            "{\"take_id\":\"a\",\"clean\":\"redpoll\"}\n",
            "{\"take_id\":\"a\",\"private\":true}\n",
            "{\"take_id\":\"b\",\"clean\":\"bunting\"}\n",
            "{\"take_id\":\"b\",\"clean\":\"woodcock\"}\n",
        ),
    )
    .unwrap();
    index();
    verify(&sb, &["woodcock"], &["redpoll", "bunting"]);
}

#[test]
fn future_paths_under_symlinked_roots_and_missing_sibling_roots_are_distinct() {
    let sb = Sandbox::new("future");
    let docs = sb.home().join("Documents");
    let alias = sb.root.join("alias");
    std::os::unix::fs::symlink(&docs, &alias).unwrap();
    let rule = alias.join("Private");
    sb.run(&["exclude", rule.to_str().unwrap()]);
    write(docs.join("Private/hiddenswift.txt"), "private");
    let sibling = write(docs.join("Private2/visibleswift.txt"), "public");
    sb.run(&["index"]);
    verify(&sb, &["visibleswift"], &["hiddenswift"]);
    fs::remove_file(sibling).unwrap();
    fs::remove_dir_all(&rule).unwrap();
    sb.run(&["index", rule.to_str().unwrap()]);
    verify(&sb, &["visibleswift"], &["hiddenswift"]);
    sb.run(&["index"]);
    verify(&sb, &[], &["visibleswift", "hiddenswift"]);
}
