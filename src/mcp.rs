use crate::index::{SCHEMA_VERSION, home_dir, now_secs, search, secure_db_files};
use crate::query::{ParsedQuery, parse_query};
use crate::redact::redact_secrets;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};

const SUPPORTED_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const KINDS: [&str; 6] = ["all", "file", "screenshot", "meeting", "dictation", "note"];
const SOURCE_KINDS: [&str; 4] = ["screenshot", "meeting", "dictation", "note"];
const SNIPPET_MAX: usize = 240;
const TITLE_MAX: usize = 160;
const CONTEXT_DEFAULT: usize = 2000;
const CONTEXT_MAX: usize = 8192;
const TEXT_EXTS: [&str; 16] = [
    "txt", "md", "csv", "json", "toml", "yaml", "yml", "rs", "ts", "tsx", "js", "mjs", "py", "lua",
    "qml", "sh",
];

pub struct Server {
    db_path: PathBuf,
    conn: Option<Connection>,
}

struct ToolError(String);

type ToolResult = std::result::Result<Value, ToolError>;

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn bounded(text: &str, max_chars: usize) -> (String, bool) {
    let clean = redact_secrets(text);
    let mut out: String = clean.chars().take(max_chars).collect();
    let cut = clean.chars().nth(max_chars).is_some();
    if cut {
        out.push('…');
    }
    (out, cut)
}

fn iso_time(epoch: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(epoch, 0).map(|d| d.with_timezone(&chrono::Local).to_rfc3339())
}

fn tool_specs() -> Value {
    let kind = json!({
        "type": "string",
        "enum": KINDS,
        "description": "Restrict results: all (default), file (ordinary files), screenshot (incl. OCR text), meeting (Shuush/voxtype transcripts), dictation (clean, non-private dictations), note (Reaper capture notes).",
    });
    json!([
        {
            "name": "kura_search",
            "title": "Search local memory",
            "description": "Search the local Shiori/kura index (files, screenshots with OCR text, meeting transcripts, dictations, capture notes). Natural-language filters such as 'pdfs from gmail last week' are understood. Read-only; snippets are redacted.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words to look for, optionally with natural-language filters." },
                    "kind": kind,
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 10 },
                    "path_prefix": { "type": "string", "description": "Only results whose path starts with this (absolute or ~/...)." },
                    "since_days": { "type": "number", "minimum": 0, "description": "Only items from the last N days." }
                },
                "required": ["query"],
                "additionalProperties": false
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "kura_recent",
            "title": "Recent items",
            "description": "List the most recent and most often opened items in the local index, optionally of one kind.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": kind,
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 15 }
                },
                "additionalProperties": false
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "kura_get_context",
            "title": "Get item context",
            "description": "Fetch bounded metadata and a redacted excerpt (text, OCR, transcript) for one indexed item by its id or path, as returned by kura_search or kura_recent.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "Result id from kura_search or kura_recent." },
                    "path": { "type": "string", "description": "Result path/uri from kura_search or kura_recent." },
                    "max_chars": { "type": "integer", "minimum": 1, "maximum": CONTEXT_MAX, "default": CONTEXT_DEFAULT }
                },
                "additionalProperties": false
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        }
    ])
}

fn arg_limit(
    args: &Value,
    key: &str,
    default: usize,
    max: usize,
) -> std::result::Result<usize, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            let n = v
                .as_f64()
                .ok_or_else(|| ToolError(format!("`{key}` must be a number")))?;
            Ok((n.round().max(1.0) as usize).min(max))
        }
    }
}

fn arg_str<'a>(args: &'a Value, key: &str) -> std::result::Result<Option<&'a str>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(ToolError(format!("`{key}` must be a string"))),
    }
}

fn apply_kind(q: &mut ParsedQuery, kind: Option<&str>) -> std::result::Result<(), ToolError> {
    let kind = kind.map(|k| k.trim().to_ascii_lowercase());
    match kind.as_deref() {
        None | Some("all") | Some("") => {}
        Some("file") => {
            q.kinds.retain(|k| !SOURCE_KINDS.contains(&k.as_str()));
            q.exclude_kinds = SOURCE_KINDS.iter().map(|k| k.to_string()).collect();
        }
        Some(k) if SOURCE_KINDS.contains(&k) => q.kinds = vec![k.to_string()],
        Some(other) => {
            return Err(ToolError(format!(
                "Unknown kind `{other}`; use one of: {}",
                KINDS.join(", ")
            )));
        }
    }
    Ok(())
}

fn expand_home(raw: &str) -> String {
    match raw.strip_prefix("~/") {
        Some(rest) => home_dir().join(rest).to_string_lossy().to_string(),
        None if raw == "~" => home_dir().to_string_lossy().to_string(),
        None => raw.to_string(),
    }
}

impl Server {
    pub fn new(db_path: &Path) -> Server {
        Server {
            db_path: db_path.to_path_buf(),
            conn: None,
        }
    }

    fn connection(&mut self) -> std::result::Result<&Connection, ToolError> {
        if self.conn.is_none() {
            self.conn = Some(open_read_only(&self.db_path)?);
        }
        Ok(self.conn.as_ref().expect("connection just opened"))
    }

    pub fn handle_line(&mut self, line: &str) -> Option<Value> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Err(_) => Some(rpc_error(Value::Null, PARSE_ERROR, "Parse error")),
            Ok(Value::Array(batch)) => {
                if batch.is_empty() {
                    return Some(rpc_error(Value::Null, INVALID_REQUEST, "Empty batch"));
                }
                let out: Vec<Value> = batch.into_iter().filter_map(|m| self.handle(m)).collect();
                (!out.is_empty()).then_some(Value::Array(out))
            }
            Ok(msg) => self.handle(msg),
        }
    }

    fn handle(&mut self, msg: Value) -> Option<Value> {
        let Some(obj) = msg.as_object() else {
            return Some(rpc_error(Value::Null, INVALID_REQUEST, "Invalid request"));
        };
        let id = obj.get("id").cloned();
        let valid_id = matches!(
            id,
            None | Some(Value::String(_)) | Some(Value::Number(_)) | Some(Value::Null)
        );
        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || !valid_id {
            return Some(rpc_error(
                id.filter(|_| valid_id).unwrap_or(Value::Null),
                INVALID_REQUEST,
                "Invalid request",
            ));
        }
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            if obj.contains_key("result") || obj.contains_key("error") {
                return None;
            }
            return Some(rpc_error(
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "Invalid request",
            ));
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        let id = id?;
        let outcome = match method {
            "initialize" => Ok(self.initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_specs() })),
            "tools/call" => self.call(&params),
            _ => Err((METHOD_NOT_FOUND, format!("Method not found: {method}"))),
        };
        Some(match outcome {
            Ok(result) => rpc_result(id, result),
            Err((code, message)) => rpc_error(id, code, &message),
        })
    }

    fn initialize(&self, params: &Value) -> Value {
        let requested = params.get("protocolVersion").and_then(Value::as_str);
        let version = requested
            .filter(|v| SUPPORTED_VERSIONS.contains(v))
            .unwrap_or(SUPPORTED_VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": {
                "name": "kura",
                "title": "Shiori (kura) local memory",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "instructions": "Read-only access to the user's local Shiori/kura index: files, screenshots (with OCR text), meeting transcripts, clean dictations and capture notes. Use kura_search to find things, kura_recent for what was recent, and kura_get_context to read a bounded, redacted excerpt of one result.",
        })
    }

    fn call(&mut self, params: &Value) -> std::result::Result<Value, (i64, String)> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err((INVALID_PARAMS, "tools/call needs a tool `name`".into()));
        };
        let args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => return Err((INVALID_PARAMS, "`arguments` must be an object".into())),
        };
        let outcome = match name {
            "kura_search" => self.tool_search(&args),
            "kura_recent" => self.tool_recent(&args),
            "kura_get_context" => self.tool_context(&args),
            other => return Err((INVALID_PARAMS, format!("Unknown tool: {other}"))),
        };
        Ok(match outcome {
            Ok(structured) => json!({
                "resultType": "complete",
                "content": [{ "type": "text", "text": structured.to_string() }],
                "structuredContent": structured,
                "isError": false,
            }),
            Err(ToolError(message)) => json!({
                "resultType": "complete",
                "content": [{ "type": "text", "text": message }],
                "isError": true,
            }),
        })
    }

    fn run_query(&mut self, q: &ParsedQuery, limit: usize) -> ToolResult {
        let conn = self.connection()?;
        let hits = search(conn, q, limit)
            .map_err(|e| ToolError(format!("Couldn't search the index: {e}")))?;
        let results: Vec<Value> = hits
            .into_iter()
            .take(limit)
            .map(|h| {
                let (title, _) = bounded(&h.name, TITLE_MAX);
                let (snippet, _) = bounded(&h.snippet, SNIPPET_MAX);
                json!({
                    "id": h.id,
                    "uri": h.path,
                    "kind": h.kind,
                    "source": h.source,
                    "title": title,
                    "timestamp": h.mtime,
                    "time": iso_time(h.mtime),
                    "snippet": snippet,
                    "score": (h.score * 1000.0).round() / 1000.0,
                    "origin": (!h.origin_label.is_empty()).then_some(h.origin_label),
                })
            })
            .collect();
        Ok(json!({ "count": results.len(), "results": results }))
    }

    fn tool_search(&mut self, args: &Value) -> ToolResult {
        let query =
            arg_str(args, "query")?.ok_or_else(|| ToolError("`query` is required".into()))?;
        let limit = arg_limit(args, "limit", 10, 50)?;
        let mut q = parse_query(query);
        apply_kind(&mut q, arg_str(args, "kind")?)?;
        if let Some(prefix) = arg_str(args, "path_prefix")?
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            q.path_prefix = Some(expand_home(prefix));
        }
        if let Some(v) = args.get("since_days").filter(|v| !v.is_null()) {
            let days = v
                .as_f64()
                .filter(|d| d.is_finite() && *d >= 0.0)
                .ok_or_else(|| ToolError("`since_days` must be a non-negative number".into()))?;
            let after = now_secs() - (days.min(36_500.0) * 86_400.0) as i64;
            q.after_epoch = Some(q.after_epoch.map_or(after, |a| a.max(after)));
        }
        self.run_query(&q, limit)
    }

    fn tool_recent(&mut self, args: &Value) -> ToolResult {
        let limit = arg_limit(args, "limit", 15, 50)?;
        let mut q = ParsedQuery::default();
        apply_kind(&mut q, arg_str(args, "kind")?)?;
        self.run_query(&q, limit)
    }

    fn tool_context(&mut self, args: &Value) -> ToolResult {
        let max_chars = arg_limit(args, "max_chars", CONTEXT_DEFAULT, CONTEXT_MAX)?;
        let by_id = match args.get("id") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                    .ok_or_else(|| ToolError("`id` must be an integer".into()))?,
            ),
        };
        let by_path = arg_str(args, "path")?
            .map(str::trim)
            .filter(|p| !p.is_empty());
        let conn = self.connection()?;
        let select = "SELECT id, path, name, ext, kind, size, mtime, origin_label, origin_url, body, source, meta, open_count, last_open FROM files";
        let row = match (by_id, by_path) {
            (Some(id), _) => conn
                .query_row(
                    &format!("{select} WHERE id = ?1"),
                    params![id],
                    ContextRow::read,
                )
                .optional(),
            (None, Some(path)) => conn
                .query_row(
                    &format!("{select} WHERE path = ?1"),
                    params![expand_home(path)],
                    ContextRow::read,
                )
                .optional(),
            (None, None) => return Err(ToolError("Give an `id` or a `path`".into())),
        }
        .map_err(|e| ToolError(format!("Couldn't read the index: {e}")))?
        .ok_or_else(|| ToolError("Nothing in the index has that id or path".into()))?;
        Ok(row.into_context(max_chars))
    }
}

struct ContextRow {
    id: i64,
    path: String,
    name: String,
    ext: String,
    kind: String,
    size: i64,
    mtime: i64,
    origin_label: String,
    origin_url: String,
    body: String,
    source: String,
    meta: String,
    open_count: i64,
    last_open: i64,
}

impl ContextRow {
    fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<ContextRow> {
        Ok(ContextRow {
            id: r.get(0)?,
            path: r.get(1)?,
            name: r.get(2)?,
            ext: r.get(3)?,
            kind: r.get(4)?,
            size: r.get(5)?,
            mtime: r.get(6)?,
            origin_label: r.get(7)?,
            origin_url: r.get(8)?,
            body: r.get(9)?,
            source: r.get(10)?,
            meta: r.get(11)?,
            open_count: r.get(12)?,
            last_open: r.get(13)?,
        })
    }

    fn file_excerpt(&self, max_chars: usize) -> Option<String> {
        if self.source != "file" || !TEXT_EXTS.contains(&self.ext.as_str()) {
            return None;
        }
        let path = Path::new(&self.path);
        if !std::fs::symlink_metadata(path).ok()?.is_file() {
            return None;
        }
        let window = (max_chars * 4 + 4096) as u64;
        let mut raw = Vec::new();
        File::open(path)
            .ok()?
            .take(window)
            .read_to_end(&mut raw)
            .ok()?;
        if raw.contains(&0) {
            return None;
        }
        Some(String::from_utf8_lossy(&raw).into_owned())
    }

    fn into_context(self, max_chars: usize) -> Value {
        let (text, from) = if !self.body.trim().is_empty() {
            let from = match self.kind.as_str() {
                "meeting" => "transcript",
                "dictation" => "dictation",
                "note" => "notes",
                "screenshot" | "image" => "ocr",
                _ => "index",
            };
            (Some(self.body.clone()), from)
        } else {
            (self.file_excerpt(max_chars), "file")
        };
        let excerpt = text.map(|t| bounded(&t, max_chars));
        let meta: Value = serde_json::from_str(&self.meta).unwrap_or(Value::Null);
        let (title, _) = bounded(&self.name, TITLE_MAX);
        json!({
            "id": self.id,
            "uri": self.path,
            "title": title,
            "kind": self.kind,
            "source": self.source,
            "size": self.size.max(0),
            "timestamp": self.mtime,
            "time": iso_time(self.mtime),
            "origin": (!self.origin_label.is_empty()).then_some(self.origin_label),
            "origin_url": (!self.origin_url.is_empty()).then(|| redact_secrets(&self.origin_url).into_owned()),
            "opens": self.open_count,
            "last_open": (self.last_open > 0).then_some(self.last_open),
            "meta": meta,
            "excerpt": excerpt.as_ref().map(|(t, _)| t.clone()),
            "excerpt_from": excerpt.as_ref().map(|_| from),
            "truncated": excerpt.as_ref().is_some_and(|(_, cut)| *cut),
        })
    }
}

fn open_read_only(path: &Path) -> std::result::Result<Connection, ToolError> {
    if !path.is_file() {
        return Err(ToolError(
            "No kura index yet. Run `kura index` to build it, then try again.".into(),
        ));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| ToolError(format!("Couldn't open the index read-only: {e}")))?;
    secure_db_files(path);
    let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
    let _ = conn.execute_batch("PRAGMA query_only = ON");
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| ToolError(format!("Couldn't read the index: {e}")))?;
    if version < SCHEMA_VERSION {
        return Err(ToolError(format!(
            "The index uses an older layout (v{version}, need v{SCHEMA_VERSION}). Run `kura index` once to upgrade it."
        )));
    }
    Ok(conn)
}

pub fn run_stdio(db_path: &Path) -> io::Result<()> {
    eprintln!("kura mcp: serving {} read-only", db_path.display());
    let mut server = Server::new(db_path);
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if let Some(reply) = server.handle_line(&line) {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{Entry, open_db, upsert_entry};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "kura-mcp-{tag}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn call(server: &mut Server, id: i64, method: &str, params: Value) -> Value {
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        server.handle_line(&msg.to_string()).expect("a reply")
    }

    fn tool(server: &mut Server, name: &str, args: Value) -> Value {
        let reply = call(
            server,
            7,
            "tools/call",
            json!({ "name": name, "arguments": args }),
        );
        reply["result"].clone()
    }

    fn seeded(tag: &str) -> (Scratch, Server) {
        let dir = Scratch::new(tag);
        let db = dir.0.join("share/kura/index.db");
        let conn = open_db(&db).unwrap();
        let now = now_secs();
        let rows = [
            (
                "voxtype-meeting:m1",
                "Budget sync",
                "meeting",
                "meeting",
                now - 3600,
                "Alex: we agreed the budget is 40k\nSam: token ghp_0123456789abcdefghijABCDEFGHIJ012345 shared by mistake",
            ),
            (
                "voxtype-dictation:d1",
                "remember to email the landlord",
                "dictation",
                "dictation",
                now - 60,
                "remember to email the landlord about the budget",
            ),
            (
                "/h/Pictures/Screenshots/shot-1.png",
                "shot-1.png",
                "screenshot",
                "file",
                now - 120,
                "Error: connection refused budget dashboard",
            ),
            (
                "/h/Documents/plan.md",
                "plan.md",
                "document",
                "file",
                now - 86_400 * 40,
                "Quarterly budget plan",
            ),
        ];
        for (path, name, kind, source, mtime, body) in rows {
            upsert_entry(
                &conn,
                &Entry {
                    path,
                    name,
                    kind,
                    source,
                    mtime,
                    origin_label: "",
                    body,
                    fingerprint: "",
                    meta: r#"{"duration_secs":1800}"#,
                    path_tokens: "",
                },
            )
            .unwrap();
        }
        drop(conn);
        let server = Server::new(&db);
        (dir, server)
    }

    #[test]
    fn initialize_list_and_ping_follow_the_protocol() {
        let (_dir, mut server) = seeded("init");
        let init = call(
            &mut server,
            1,
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }),
        );
        assert_eq!(init["jsonrpc"], "2.0");
        assert_eq!(init["id"], 1);
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(init["result"]["serverInfo"]["name"], "kura");
        assert!(init["result"]["capabilities"]["tools"].is_object());

        let odd = call(
            &mut server,
            2,
            "initialize",
            json!({ "protocolVersion": "1999-01-01" }),
        );
        assert_eq!(odd["result"]["protocolVersion"], SUPPORTED_VERSIONS[0]);

        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(server.handle_line(&note.to_string()).is_none());

        let tools = call(&mut server, 3, "tools/list", json!({}));
        let names: Vec<&str> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["kura_search", "kura_recent", "kura_get_context"]);
        for t in tools["result"]["tools"].as_array().unwrap() {
            assert_eq!(t["inputSchema"]["type"], "object");
            assert_eq!(t["annotations"]["readOnlyHint"], true);
        }

        let pong = call(&mut server, 4, "ping", Value::Null);
        assert_eq!(pong["result"], json!({}));
    }

    #[test]
    fn protocol_errors_use_json_rpc_codes() {
        let (_dir, mut server) = seeded("errors");
        let parse = server.handle_line("{not json").unwrap();
        assert_eq!(parse["error"]["code"], PARSE_ERROR);
        assert_eq!(parse["id"], Value::Null);

        let no_version = server.handle_line(r#"{"id":1,"method":"ping"}"#).unwrap();
        assert_eq!(no_version["error"]["code"], INVALID_REQUEST);
        assert_eq!(no_version["id"], 1);

        let missing = call(&mut server, 5, "resources/list", json!({}));
        assert_eq!(missing["error"]["code"], METHOD_NOT_FOUND);

        let unknown = call(&mut server, 6, "tools/call", json!({ "name": "rm_rf" }));
        assert_eq!(unknown["error"]["code"], INVALID_PARAMS);

        let unknown_note = json!({ "jsonrpc": "2.0", "method": "notifications/whatever" });
        assert!(server.handle_line(&unknown_note.to_string()).is_none());
        assert!(server.handle_line("   ").is_none());
        assert!(
            server
                .handle_line(r#"{"jsonrpc":"2.0","id":9,"result":{}}"#)
                .is_none()
        );

        let batch = server
            .handle_line(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"}]"#)
            .unwrap();
        assert_eq!(batch.as_array().unwrap().len(), 1);
        assert_eq!(
            server.handle_line("[]").unwrap()["error"]["code"],
            INVALID_REQUEST
        );

        let bad_kind = tool(
            &mut server,
            "kura_search",
            json!({ "query": "x", "kind": "secrets" }),
        );
        assert_eq!(bad_kind["isError"], true);
        let no_query = tool(&mut server, "kura_search", json!({}));
        assert_eq!(no_query["isError"], true);
        let no_target = tool(&mut server, "kura_get_context", json!({}));
        assert_eq!(no_target["isError"], true);
    }

    #[test]
    fn search_filters_by_kind_and_redacts_snippets() {
        let (_dir, mut server) = seeded("search");
        let all = tool(&mut server, "kura_search", json!({ "query": "budget" }));
        assert_eq!(all["isError"], false);
        let results = all["structuredContent"]["results"].as_array().unwrap();
        assert_eq!(results.len(), 4, "{all}");
        let text = all["content"][0]["text"].as_str().unwrap();
        assert!(!text.contains("ghp_0123456789"), "{text}");

        let meetings = tool(
            &mut server,
            "kura_search",
            json!({ "query": "budget", "kind": "meeting", "limit": 500 }),
        );
        let only = meetings["structuredContent"]["results"].as_array().unwrap();
        assert_eq!(only.len(), 1);
        assert_eq!(only[0]["kind"], "meeting");
        assert_eq!(only[0]["uri"], "voxtype-meeting:m1");
        assert!(only[0]["snippet"].as_str().unwrap().chars().count() <= SNIPPET_MAX + 1);

        let files = tool(
            &mut server,
            "kura_search",
            json!({ "query": "budget", "kind": "file" }),
        );
        let kinds: Vec<&str> = files["structuredContent"]["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["document"]);

        let recent_only = tool(
            &mut server,
            "kura_search",
            json!({ "query": "budget", "since_days": 7, "path_prefix": "/h/Pictures" }),
        );
        let r = recent_only["structuredContent"]["results"]
            .as_array()
            .unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["kind"], "screenshot");

        let shot = tool(
            &mut server,
            "kura_search",
            json!({ "query": "connection refused" }),
        );
        assert_eq!(
            shot["structuredContent"]["results"][0]["kind"],
            "screenshot"
        );
    }

    #[test]
    fn recent_and_context_are_bounded_and_redacted() {
        let (_dir, mut server) = seeded("context");
        let recent = tool(&mut server, "kura_recent", json!({ "limit": 2 }));
        let items = recent["structuredContent"]["results"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        let dictations = tool(
            &mut server,
            "kura_recent",
            json!({ "kind": "dictation", "limit": 0 }),
        );
        assert_eq!(dictations["structuredContent"]["count"], 1);

        let meeting = tool(
            &mut server,
            "kura_get_context",
            json!({ "path": "voxtype-meeting:m1", "max_chars": 50 }),
        );
        let ctx = &meeting["structuredContent"];
        assert_eq!(ctx["kind"], "meeting");
        assert_eq!(ctx["excerpt_from"], "transcript");
        assert_eq!(ctx["truncated"], true);
        assert!(ctx["excerpt"].as_str().unwrap().chars().count() <= 51);
        assert_eq!(ctx["meta"]["duration_secs"], 1800);

        let full = tool(
            &mut server,
            "kura_get_context",
            json!({ "id": ctx["id"], "max_chars": 100000 }),
        );
        let excerpt = full["structuredContent"]["excerpt"].as_str().unwrap();
        assert!(excerpt.contains("[redacted]"), "{excerpt}");
        assert!(!excerpt.contains("ghp_0123456789"));

        let missing = tool(&mut server, "kura_get_context", json!({ "id": 99_999 }));
        assert_eq!(missing["isError"], true);
    }

    #[test]
    fn missing_or_old_index_is_a_tool_error_not_a_crash() {
        let dir = Scratch::new("missing");
        let db = dir.0.join("nothing/index.db");
        let mut server = Server::new(&db);
        let reply = tool(&mut server, "kura_search", json!({ "query": "x" }));
        assert_eq!(reply["isError"], true);
        assert!(
            reply["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("kura index")
        );
        assert!(!db.exists(), "the server must never create an index");
        assert!(!db.parent().unwrap().exists());

        let old = dir.0.join("old.db");
        let conn = open_db(&old).unwrap();
        conn.execute("PRAGMA user_version = 2", []).unwrap();
        drop(conn);
        let mut server = Server::new(&old);
        let reply = tool(&mut server, "kura_recent", json!({}));
        assert_eq!(reply["isError"], true);
        let v: i64 = Connection::open(&old)
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 2, "read-only server must not migrate");
    }
}
