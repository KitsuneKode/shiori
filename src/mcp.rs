use crate::index::{SCHEMA_VERSION, home_dir, now_secs, search, secure_db_files};
use crate::query::{ParsedQuery, parse_query};
use crate::redact::redact_secrets;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const SUPPORTED_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const RESOURCE_NOT_FOUND: i64 = -32002;
const RESOURCE_LIMIT: usize = 15;
const JSON_MIME: &str = "application/json";
const NO_INDEX: &str = "No kura index yet. Run `kura index` to build it, then try again.";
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

type FileIdentity = (u64, u64);

pub struct Server {
    db_path: PathBuf,
    conn: Option<(Connection, FileIdentity)>,
}

struct ToolError(String);

type ToolResult = std::result::Result<Value, ToolError>;

struct RpcFailure {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcFailure {
    fn new(code: i64, message: impl Into<String>) -> RpcFailure {
        RpcFailure {
            code,
            message: message.into(),
            data: None,
        }
    }

    fn resource_not_found(uri: &str) -> RpcFailure {
        RpcFailure {
            code: RESOURCE_NOT_FOUND,
            message: "Resource not found".into(),
            data: Some(json!({ "uri": uri })),
        }
    }
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn rpc_failure(id: Value, failure: RpcFailure) -> Value {
    let mut error = json!({ "code": failure.code, "message": failure.message });
    if let Some(data) = failure.data {
        error["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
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

fn results_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "count": { "type": "integer", "minimum": 0, "description": "Number of entries in `results`." },
            "results": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "Stable index id; pass to kura_get_context or read kura://item/{id}." },
                        "uri": { "type": "string", "description": "Absolute path, or a source uri such as voxtype-meeting:<id>." },
                        "kind": { "type": "string", "description": "Index kind: screenshot, meeting, dictation, note, document, image, pdf, code, …" },
                        "source": { "type": "string", "description": "Indexer that produced the item (file, voxtype-meeting, reaper-notes, …)." },
                        "title": { "type": "string", "description": "Redacted title, at most 160 characters plus an ellipsis." },
                        "timestamp": { "type": "integer", "description": "Modification time, Unix seconds." },
                        "time": { "type": ["string", "null"], "description": "Local RFC 3339 form of `timestamp`." },
                        "snippet": { "type": "string", "description": "Redacted excerpt, at most 240 characters plus an ellipsis." },
                        "match_field": { "type": ["string", "null"], "description": "Primary matched field, null for filter-only results." },
                        "ocr_source": { "type": ["string", "null"], "description": "Image text provider: sidecar, kuwai or tesseract." },
                        "score": { "type": "number", "description": "Relevance or frecency score; higher ranks first." },
                        "origin": { "type": ["string", "null"], "description": "Where the item came from (e.g. a download site), if known." }
                    },
                    "required": ["id", "uri", "kind", "source", "title", "timestamp", "time", "snippet", "score", "origin"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["count", "results"],
        "additionalProperties": false
    })
}

fn context_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "integer" },
            "uri": { "type": "string" },
            "title": { "type": "string", "description": "Redacted title, at most 160 characters plus an ellipsis." },
            "kind": { "type": "string" },
            "source": { "type": "string" },
            "size": { "type": "integer", "minimum": 0, "description": "Size in bytes." },
            "timestamp": { "type": "integer", "description": "Modification time, Unix seconds." },
            "time": { "type": ["string", "null"], "description": "Local RFC 3339 form of `timestamp`." },
            "origin": { "type": ["string", "null"] },
            "origin_url": { "type": ["string", "null"], "description": "Redacted origin URL, if known." },
            "opens": { "type": "integer", "description": "How many times the item was opened from kura." },
            "last_open": { "type": ["integer", "null"], "description": "Last open, Unix seconds." },
            "meta": {
                "type": ["object", "array", "string", "number", "boolean", "null"],
                "description": "Source-specific metadata (e.g. duration_secs for meetings), or null."
            },
            "excerpt": { "type": ["string", "null"], "description": "Redacted text, at most `max_chars` characters plus an ellipsis." },
            "excerpt_from": {
                "type": ["string", "null"],
                "enum": ["transcript", "dictation", "notes", "ocr", "index", "file", null],
                "description": "Where the excerpt came from."
            },
            "truncated": { "type": "boolean", "description": "Whether the excerpt was cut at `max_chars`." }
        },
        "required": [
            "id", "uri", "title", "kind", "source", "size", "timestamp", "time", "origin",
            "origin_url", "opens", "last_open", "meta", "excerpt", "excerpt_from", "truncated"
        ],
        "additionalProperties": false
    })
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
            "outputSchema": results_schema(),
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
            "outputSchema": results_schema(),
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
            "outputSchema": context_schema(),
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        }
    ])
}

fn resource_specs() -> Value {
    json!([
        {
            "uri": "kura://status",
            "name": "status",
            "title": "Index status",
            "description": "Read-only summary of the local kura index: schema version, item counts by kind, newest item time and database size.",
            "mimeType": JSON_MIME,
            "annotations": { "audience": ["assistant", "user"], "priority": 0.5 }
        },
        {
            "uri": "kura://recent",
            "name": "recent",
            "title": "Recent items",
            "description": "The 15 most recent and most often opened items, redacted and bounded like kura_recent.",
            "mimeType": JSON_MIME,
            "annotations": { "audience": ["assistant"], "priority": 0.7 }
        }
    ])
}

fn resource_template_specs() -> Value {
    json!([
        {
            "uriTemplate": "kura://item/{id}",
            "name": "item",
            "title": "Item context",
            "description": "Bounded, redacted metadata and excerpt for one indexed item by its integer id, like kura_get_context.",
            "mimeType": JSON_MIME
        },
        {
            "uriTemplate": "kura://recent/{kind}",
            "name": "recent-by-kind",
            "title": "Recent items of one kind",
            "description": "The 15 most recent items of one kind: file, screenshot, meeting, dictation or note.",
            "mimeType": JSON_MIME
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
        let Ok(meta) = std::fs::metadata(&self.db_path) else {
            self.conn = None;
            return Err(ToolError(NO_INDEX.into()));
        };
        let identity = (meta.dev(), meta.ino());
        if self.conn.as_ref().is_none_or(|(_, held)| *held != identity) {
            self.conn = None;
            self.conn = Some((open_read_only(&self.db_path)?, identity));
        }
        Ok(&self.conn.as_ref().expect("connection just opened").0)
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
            "resources/list" => Ok(json!({ "resources": resource_specs() })),
            "resources/templates/list" => {
                Ok(json!({ "resourceTemplates": resource_template_specs() }))
            }
            "resources/read" => self.read_resource(&params),
            _ => Err(RpcFailure::new(
                METHOD_NOT_FOUND,
                format!("Method not found: {method}"),
            )),
        };
        Some(match outcome {
            Ok(result) => rpc_result(id, result),
            Err(failure) => rpc_failure(id, failure),
        })
    }

    fn initialize(&self, params: &Value) -> Value {
        let requested = params.get("protocolVersion").and_then(Value::as_str);
        let version = requested
            .filter(|v| SUPPORTED_VERSIONS.contains(v))
            .unwrap_or(SUPPORTED_VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": {
                "tools": { "listChanged": false },
                "resources": { "subscribe": false, "listChanged": false },
            },
            "serverInfo": {
                "name": "kura",
                "title": "Shiori (kura) local memory",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "instructions": "Read-only access to the user's local Shiori/kura index: files, screenshots (with OCR text), meeting transcripts, clean dictations and capture notes. Use kura_search to find things, kura_recent for what was recent, and kura_get_context to read a bounded, redacted excerpt of one result. The same data is readable as resources: kura://status (index summary), kura://recent (and kura://recent/{kind}) and kura://item/{id}.",
        })
    }

    fn call(&mut self, params: &Value) -> std::result::Result<Value, RpcFailure> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err(RpcFailure::new(
                INVALID_PARAMS,
                "tools/call needs a tool `name`",
            ));
        };
        let args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => {
                return Err(RpcFailure::new(
                    INVALID_PARAMS,
                    "`arguments` must be an object",
                ));
            }
        };
        let outcome = match name {
            "kura_search" => self.tool_search(&args),
            "kura_recent" => self.tool_recent(&args),
            "kura_get_context" => self.tool_context(&args),
            other => {
                return Err(RpcFailure::new(
                    INVALID_PARAMS,
                    format!("Unknown tool: {other}"),
                ));
            }
        };
        Ok(match outcome {
            Ok(structured) => json!({
                "content": [{ "type": "text", "text": structured.to_string() }],
                "structuredContent": structured,
                "isError": false,
            }),
            Err(ToolError(message)) => json!({
                "content": [{ "type": "text", "text": message }],
                "isError": true,
            }),
        })
    }

    fn read_resource(&mut self, params: &Value) -> std::result::Result<Value, RpcFailure> {
        let Some(uri) = params.get("uri").and_then(Value::as_str) else {
            return Err(RpcFailure::new(
                INVALID_PARAMS,
                "resources/read needs a string `uri`",
            ));
        };
        let not_found = || RpcFailure::resource_not_found(uri);
        let internal = |ToolError(message)| RpcFailure::new(INTERNAL_ERROR, message);
        let path = uri.strip_prefix("kura://").ok_or_else(not_found)?;
        let body = match path.split_once('/') {
            None if path == "status" => self.index_status().map_err(internal)?,
            None if path == "recent" => self.recent_items(None).map_err(internal)?,
            Some(("recent", kind)) if KINDS[1..].contains(&kind) => {
                self.recent_items(Some(kind)).map_err(internal)?
            }
            Some(("item", raw)) if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) => {
                let id: i64 = raw.parse().map_err(|_| not_found())?;
                self.item_context(id, CONTEXT_DEFAULT)
                    .map_err(internal)?
                    .ok_or_else(not_found)?
            }
            _ => return Err(not_found()),
        };
        Ok(json!({
            "contents": [{ "uri": uri, "mimeType": JSON_MIME, "text": body.to_string() }]
        }))
    }

    fn recent_items(&mut self, kind: Option<&str>) -> ToolResult {
        let mut q = ParsedQuery::default();
        apply_kind(&mut q, kind)?;
        self.run_query(&q, RESOURCE_LIMIT)
    }

    fn index_status(&mut self) -> ToolResult {
        let db_bytes: u64 = ["", "-wal"]
            .iter()
            .filter_map(|suffix| {
                let mut side = self.db_path.as_os_str().to_owned();
                side.push(suffix);
                std::fs::metadata(PathBuf::from(side)).ok().map(|m| m.len())
            })
            .sum();
        let conn = self.connection()?;
        let fail = |e: rusqlite::Error| ToolError(format!("Couldn't read the index: {e}"));
        let schema_version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(fail)?;
        let mut stmt = conn
            .prepare(
                "SELECT kind, COUNT(*), MAX(mtime) FROM files WHERE hidden = 0 GROUP BY kind ORDER BY kind",
            )
            .map_err(fail)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            })
            .map_err(fail)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(fail)?;
        let mut by_kind = serde_json::Map::new();
        for k in &KINDS[1..] {
            by_kind.insert((*k).to_string(), json!(0));
        }
        let mut file_kinds = serde_json::Map::new();
        let mut total: i64 = 0;
        let mut latest: Option<i64> = None;
        for (kind, count, newest) in rows {
            total += count;
            latest = latest.max(newest);
            let bucket = if SOURCE_KINDS.contains(&kind.as_str()) {
                kind.as_str()
            } else {
                file_kinds.insert(redact_secrets(&kind).into_owned(), json!(count));
                "file"
            };
            let slot = by_kind.entry(bucket).or_insert(json!(0));
            *slot = json!(slot.as_i64().unwrap_or(0) + count);
        }
        Ok(json!({
            "schema_version": schema_version,
            "total_items": total,
            "by_kind": by_kind,
            "file_kinds": file_kinds,
            "latest_timestamp": latest,
            "latest_time": latest.and_then(iso_time),
            "db_bytes": db_bytes,
        }))
    }

    fn item_context(
        &mut self,
        id: i64,
        max_chars: usize,
    ) -> std::result::Result<Option<Value>, ToolError> {
        let conn = self.connection()?;
        conn.query_row(
            &format!("{CONTEXT_SELECT} WHERE id = ?1"),
            params![id],
            ContextRow::read,
        )
        .optional()
        .map_err(|e| ToolError(format!("Couldn't read the index: {e}")))
        .map(|row| row.map(|r| r.into_context(max_chars)))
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
                    "match_field": (!q.terms.is_empty()).then_some(h.match_info.field),
                    "ocr_source": h.ocr_source,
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
        let found = match (by_id, by_path) {
            (Some(id), _) => self.item_context(id, max_chars)?,
            (None, Some(path)) => {
                let conn = self.connection()?;
                conn.query_row(
                    &format!("{CONTEXT_SELECT} WHERE path = ?1"),
                    params![expand_home(path)],
                    ContextRow::read,
                )
                .optional()
                .map_err(|e| ToolError(format!("Couldn't read the index: {e}")))?
                .map(|row| row.into_context(max_chars))
            }
            (None, None) => return Err(ToolError("Give an `id` or a `path`".into())),
        };
        found.ok_or_else(|| ToolError("Nothing in the index has that id or path".into()))
    }
}

const CONTEXT_SELECT: &str = "SELECT id, path, name, ext, kind, size, mtime, origin_label, origin_url, body, source, meta, open_count, last_open FROM files";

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
        return Err(ToolError(NO_INDEX.into()));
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

    fn read(server: &mut Server, uri: Value) -> Value {
        call(server, 8, "resources/read", json!({ "uri": uri }))
    }

    fn read_json(server: &mut Server, uri: &str) -> Value {
        let reply = read(server, json!(uri));
        let contents = reply["result"]["contents"]
            .as_array()
            .unwrap_or_else(|| panic!("{reply}"));
        assert_eq!(contents.len(), 1);
        assert_eq!(contents[0]["uri"], uri);
        assert_eq!(contents[0]["mimeType"], JSON_MIME);
        serde_json::from_str(contents[0]["text"].as_str().unwrap()).unwrap()
    }

    fn json_type(v: &Value) -> &'static str {
        match v {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        }
    }

    fn conforms(schema: &Value, v: &Value, at: &str) {
        let allowed: Vec<&str> = match &schema["type"] {
            Value::String(t) => vec![t.as_str()],
            Value::Array(ts) => ts.iter().map(|t| t.as_str().unwrap()).collect(),
            other => panic!("{at}: schema without a type: {other}"),
        };
        let actual = json_type(v);
        let ok = allowed
            .iter()
            .any(|t| *t == actual || (*t == "number" && actual == "integer"));
        assert!(ok, "{at}: {actual} not in {allowed:?} ({v})");
        if let Some(choices) = schema["enum"].as_array() {
            assert!(choices.contains(v), "{at}: {v} not in enum");
        }
        if let (Some(min), Some(n)) = (schema["minimum"].as_f64(), v.as_f64()) {
            assert!(n >= min, "{at}: {n} < {min}");
        }
        if let (Some(props), Some(obj)) = (schema["properties"].as_object(), v.as_object()) {
            for key in schema["required"].as_array().unwrap() {
                assert!(
                    obj.contains_key(key.as_str().unwrap()),
                    "{at}: missing {key}"
                );
            }
            if schema["additionalProperties"] == false {
                for key in obj.keys() {
                    assert!(props.contains_key(key), "{at}: undeclared {key}");
                }
            }
            for (key, value) in obj {
                if let Some(sub) = props.get(key) {
                    conforms(sub, value, &format!("{at}.{key}"));
                }
            }
        }
        if let (Some(items), Some(arr)) = (schema.get("items"), v.as_array()) {
            for (i, item) in arr.iter().enumerate() {
                conforms(items, item, &format!("{at}[{i}]"));
            }
        }
    }

    fn output_schema(name: &str) -> Value {
        tool_specs()
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap()["outputSchema"]
            .clone()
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
        assert_eq!(
            init["result"]["capabilities"]["resources"],
            json!({ "subscribe": false, "listChanged": false })
        );
        assert!(
            init["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("kura://item/{id}")
        );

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
            assert_eq!(t["outputSchema"]["type"], "object", "{t}");
            assert_eq!(t["outputSchema"]["additionalProperties"], false);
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

        let missing = call(&mut server, 5, "prompts/list", json!({}));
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
        assert!(all.get("resultType").is_none(), "{all}");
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
        assert!(missing.get("resultType").is_none(), "{missing}");
        assert!(missing.get("structuredContent").is_none());
    }

    #[test]
    fn structured_content_matches_the_declared_output_schemas() {
        let (_dir, mut server) = seeded("schema");
        let search_schema = output_schema("kura_search");
        let recent_schema = output_schema("kura_recent");
        let context_schema = output_schema("kura_get_context");
        for args in [
            json!({ "query": "budget" }),
            json!({ "query": "budget", "kind": "meeting" }),
            json!({ "query": "nothing-matches-this" }),
        ] {
            let out = tool(&mut server, "kura_search", args);
            conforms(&search_schema, &out["structuredContent"], "kura_search");
        }
        let recent = tool(&mut server, "kura_recent", json!({}));
        assert_eq!(recent["structuredContent"]["count"], 4);
        conforms(&recent_schema, &recent["structuredContent"], "kura_recent");
        for item in recent["structuredContent"]["results"].as_array().unwrap() {
            let ctx = tool(&mut server, "kura_get_context", json!({ "id": item["id"] }));
            assert_eq!(ctx["isError"], false, "{ctx}");
            conforms(
                &context_schema,
                &ctx["structuredContent"],
                "kura_get_context",
            );
        }
        let resource = read_json(&mut server, "kura://recent");
        conforms(&recent_schema, &resource, "kura://recent");
    }

    #[test]
    fn resources_list_templates_and_read_are_redacted_and_bounded() {
        let (_dir, mut server) = seeded("resources");
        let list = call(&mut server, 1, "resources/list", json!({}));
        let uris: Vec<&str> = list["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["uri"].as_str().unwrap())
            .collect();
        assert_eq!(uris, ["kura://status", "kura://recent"]);
        for r in list["result"]["resources"].as_array().unwrap() {
            assert_eq!(r["mimeType"], JSON_MIME);
            assert!(r["name"].is_string());
        }
        let templates = call(&mut server, 2, "resources/templates/list", Value::Null);
        let shapes: Vec<&str> = templates["result"]["resourceTemplates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["uriTemplate"].as_str().unwrap())
            .collect();
        assert_eq!(shapes, ["kura://item/{id}", "kura://recent/{kind}"]);

        let status = read_json(&mut server, "kura://status");
        assert_eq!(status["schema_version"], SCHEMA_VERSION);
        assert_eq!(status["total_items"], 4);
        assert_eq!(
            status["by_kind"],
            json!({ "file": 1, "screenshot": 1, "meeting": 1, "dictation": 1, "note": 0 })
        );
        assert_eq!(status["file_kinds"], json!({ "document": 1 }));
        assert!(status["latest_timestamp"].as_i64().unwrap() >= now_secs() - 120);
        assert!(status["latest_time"].is_string());
        assert!(status["db_bytes"].as_u64().unwrap() > 0);

        let raw = read(&mut server, json!("kura://recent"));
        let text = raw["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(!text.contains("ghp_0123456789"), "{text}");
        let recent = read_json(&mut server, "kura://recent");
        assert_eq!(recent["count"], 4);
        for item in recent["results"].as_array().unwrap() {
            assert!(item["snippet"].as_str().unwrap().chars().count() <= SNIPPET_MAX + 1);
        }

        let shots = read_json(&mut server, "kura://recent/screenshot");
        assert_eq!(shots["count"], 1);
        assert_eq!(shots["results"][0]["kind"], "screenshot");
        let files = read_json(&mut server, "kura://recent/file");
        assert_eq!(files["results"][0]["kind"], "document");
        assert_eq!(files["count"], 1);
        let notes = read_json(&mut server, "kura://recent/note");
        assert_eq!(notes["count"], 0);

        let meeting_id = tool(
            &mut server,
            "kura_get_context",
            json!({ "path": "voxtype-meeting:m1" }),
        )["structuredContent"]["id"]
            .as_i64()
            .unwrap();
        let uri = format!("kura://item/{meeting_id}");
        let raw = read(&mut server, json!(uri));
        let text = raw["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(!text.contains("ghp_0123456789"), "{text}");
        let item = read_json(&mut server, &uri);
        assert_eq!(item["kind"], "meeting");
        assert_eq!(item["excerpt_from"], "transcript");
        let excerpt = item["excerpt"].as_str().unwrap();
        assert!(excerpt.contains("[redacted]"), "{excerpt}");
        assert!(excerpt.chars().count() <= CONTEXT_DEFAULT + 1);
        conforms(&output_schema("kura_get_context"), &item, "kura://item");
    }

    #[test]
    fn resource_read_errors_use_mcp_codes() {
        let (_dir, mut server) = seeded("resource-errors");
        for bad in [
            "kura://nope",
            "kura://item/99999",
            "kura://item/abc",
            "kura://item/-1",
            "kura://item/",
            "kura://item/1/2",
            "kura://recent/secrets",
            "kura://recent/all",
            "kura://status/extra",
            "file:///etc/passwd",
            "",
        ] {
            let reply = read(&mut server, json!(bad));
            assert_eq!(reply["error"]["code"], RESOURCE_NOT_FOUND, "{bad}: {reply}");
            assert_eq!(reply["error"]["data"]["uri"], bad);
        }
        for params in [json!({}), json!({ "uri": 5 }), Value::Null] {
            let reply = call(&mut server, 9, "resources/read", params);
            assert_eq!(reply["error"]["code"], INVALID_PARAMS, "{reply}");
        }

        let dir = Scratch::new("resource-missing");
        let mut empty = Server::new(&dir.0.join("index.db"));
        let reply = read(&mut empty, json!("kura://status"));
        assert_eq!(reply["error"]["code"], INTERNAL_ERROR);
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains("kura index")
        );
    }

    #[test]
    fn a_replaced_or_late_index_is_reopened() {
        let dir = Scratch::new("reopen");
        let db = dir.0.join("index.db");
        let mut server = Server::new(&db);
        assert_eq!(tool(&mut server, "kura_recent", json!({}))["isError"], true);

        let write = |path: &Path, name: &str| {
            let conn = open_db(path).unwrap();
            upsert_entry(
                &conn,
                &Entry {
                    path: &format!("voxtype-dictation:{name}"),
                    name,
                    kind: "dictation",
                    source: "dictation",
                    mtime: now_secs(),
                    origin_label: "",
                    body: name,
                    fingerprint: "",
                    meta: "",
                    path_tokens: "",
                },
            )
            .unwrap();
        };
        write(&db, "alpha");
        let titles = |server: &mut Server| -> Vec<String> {
            let out = tool(server, "kura_recent", json!({}));
            out["structuredContent"]["results"]
                .as_array()
                .unwrap_or_else(|| panic!("{out}"))
                .iter()
                .map(|r| r["title"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(titles(&mut server), ["alpha"]);

        let next = dir.0.join("next.db");
        write(&next, "bravo");
        std::fs::rename(&next, &db).unwrap();
        assert_eq!(titles(&mut server), ["bravo"]);
        let status = read_json(&mut server, "kura://status");
        assert_eq!(status["total_items"], 1);

        std::fs::remove_file(&db).unwrap();
        assert_eq!(tool(&mut server, "kura_recent", json!({}))["isError"], true);
        write(&db, "charlie");
        assert_eq!(titles(&mut server), ["charlie"]);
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
