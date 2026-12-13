mod index;
mod mcp;
mod origin;
mod query;
mod redact;
mod serve;
mod sources;
mod thumb;

use index::{
    default_db_path, default_roots, find_duplicates, home_dir, index_with_ocr, open_db,
    record_open, search,
};
use query::parse_query;
use serde::Serialize;
use std::path::PathBuf;

#[derive(Serialize)]
struct KuwaiItem {
    title: String,
    sub: String,
    glyph: &'static str,
    run: Vec<String>,
}

fn glyph_for(kind: &str) -> &'static str {
    match kind {
        "pdf" => "\u{f0226}",
        "screenshot" | "image" => "\u{f02e9}",
        "video" => "\u{f0567}",
        "audio" => "\u{f0387}",
        "archive" => "\u{f003c}",
        "code" => "\u{f0174}",
        "meeting" | "dictation" => "\u{f036c}",
        _ => "\u{f0214}",
    }
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn fail(what: &str, err: impl std::fmt::Display) -> ! {
    eprintln!("kura: couldn't {what}: {err}");
    std::process::exit(1);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    let db_path = default_db_path();
    let home = home_dir();

    match cmd {
        "review" => {
            let conn = open_db(&db_path).unwrap_or_else(|e| fail("open the index", e));
            let images = index::review_images(&conn).unwrap_or_else(|e| fail("review images", e));
            println!("{}", serde_json::json!({"images": images}));
        }
        "exclude" | "include" => {
            if args.len() != 2 {
                fail(cmd, "expected one image path");
            }
            let path = std::path::absolute(&args[1]).unwrap_or_else(|e| fail(cmd, e));
            if !index::is_image_ext(
                &path
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase(),
            ) {
                fail(cmd, "expected an image path");
            }
            let mut conn = open_db(&db_path).unwrap_or_else(|e| fail("open the index", e));
            index::set_excluded(&mut conn, &path.to_string_lossy(), cmd == "exclude")
                .unwrap_or_else(|e| fail(cmd, e));
            println!(
                "{}",
                serde_json::json!({"path":path, "excluded":cmd == "exclude"})
            );
        }
        "index" => {
            let include_hidden = args.iter().any(|a| a == "--hidden");
            let backfill = args
                .iter()
                .find_map(|a| a.strip_prefix("--backfill="))
                .map(|n| {
                    n.parse::<usize>()
                        .ok()
                        .filter(|v| (1..=100).contains(v))
                        .unwrap_or_else(|| fail("backfill", "expected --backfill=1..100"))
                })
                .unwrap_or_default();
            if args
                .iter()
                .any(|a| a == "--backfill" || (a == "--ocr" && backfill > 0))
            {
                fail("index", "use --backfill=1..100 or --ocr");
            }
            let want_sources = args.iter().any(|a| a == "--sources");
            let no_sources = args.iter().any(|a| a == "--no-sources");
            let custom_roots: Vec<PathBuf> = args
                .iter()
                .skip(1)
                .filter(|a| !a.starts_with('-'))
                .map(|a| std::path::absolute(a).unwrap_or_else(|_| PathBuf::from(a)))
                .collect();
            let shot_dirs = sources::shot_dirs_from_env(&home);
            let run_sources = !no_sources && (want_sources || custom_roots.is_empty());
            let roots = if custom_roots.is_empty() {
                let mut roots = default_roots(&home);
                for dir in shot_dirs.iter().filter(|d| d.is_dir()) {
                    if !roots.iter().any(|r| dir.starts_with(r)) {
                        roots.push(dir.clone());
                    }
                }
                roots
            } else {
                custom_roots
            };
            let mut conn = open_db(&db_path).unwrap_or_else(|e| fail("open the index", e));
            let stats = index_with_ocr(
                &mut conn,
                &roots,
                include_hidden,
                index::OcrOptions {
                    all: args.iter().any(|a| a == "--ocr"),
                    backfill,
                    kuwai: run_sources.then(|| sources::kuwai_shots(&home)).flatten(),
                },
                &home,
                &shot_dirs,
            )
            .unwrap_or_else(|e| fail("index", e));
            let source_stats = if run_sources {
                let roots = sources::SourceRoots::from_env(&home);
                Some(
                    sources::index_sources(&mut conn, &roots)
                        .unwrap_or_else(|e| fail("index meetings, dictations and notes", e)),
                )
            } else {
                None
            };
            println!(
                "{}",
                serde_json::json!({
                    "indexed": stats.indexed,
                    "skipped": stats.skipped,
                    "pruned": stats.pruned,
                    "hashed": stats.hashed,
                    "ocr_attempts": stats.ocr_attempts,
                    "ocr_completed": stats.ocr_completed,
                    "sources": source_stats,
                    "db": db_path,
                })
            );
        }
        "search" | "kuwai" => {
            let qtext = args
                .iter()
                .skip(1)
                .filter(|a| a.as_str() != "--json")
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            let parsed = parse_query(&qtext);
            let conn = open_db(&db_path).unwrap_or_else(|e| fail("open the index", e));
            let hits = search(&conn, &parsed, 15).unwrap_or_else(|e| fail("search", e));
            if cmd == "kuwai" {
                let exe = std::env::current_exe()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| "kura".into());
                let items: Vec<KuwaiItem> = hits
                    .into_iter()
                    .map(|h| {
                        let mut parts = vec![human_size(h.size)];
                        if h.match_info.field == "body" && h.ocr_source.is_some() {
                            parts.push("Matched image text".into());
                        }
                        if !h.origin_label.is_empty() {
                            parts.push(format!("from {}", h.origin_label));
                        }
                        if let Some(parent) = PathBuf::from(&h.path).parent() {
                            let rel = parent.to_string_lossy().replacen(
                                &home.to_string_lossy().to_string(),
                                "~",
                                1,
                            );
                            parts.push(rel);
                        }
                        KuwaiItem {
                            title: h.name,
                            sub: parts.join(" · "),
                            glyph: glyph_for(&h.kind),
                            run: vec![exe.clone(), "open".into(), h.path],
                        }
                    })
                    .collect();
                println!("{}", serde_json::to_string(&items).unwrap());
            } else {
                println!(
                    "{}",
                    serde_json::json!({ "chips": parsed.chips, "hits": hits })
                );
            }
        }
        "open" => {
            if let Some(path) = args.get(1) {
                if let Ok(conn) = open_db(&db_path) {
                    let _ = record_open(&conn, path);
                }
                let _ = std::process::Command::new("xdg-open").arg(path).spawn();
            }
        }
        "serve" => {
            if let Err(e) = serve::run_stdio(&db_path) {
                eprintln!("kura serve error: {e}");
                std::process::exit(1);
            }
        }
        "mcp" => {
            if let Err(e) = mcp::run_stdio(&db_path) {
                eprintln!("kura mcp error: {e}");
                std::process::exit(1);
            }
        }
        "dups" => {
            let conn = open_db(&db_path).unwrap_or_else(|e| fail("open the index", e));
            let dups =
                find_duplicates(&conn, 64 * 1024).unwrap_or_else(|e| fail("find duplicates", e));
            println!("{}", serde_json::to_string_pretty(&dups).unwrap());
        }
        _ => {
            eprintln!("kura: local visual file finder & retrieval engine");
            eprintln!(
                "  kura index [--hidden] [--ocr|--backfill=N] [--sources|--no-sources] [DIRS...]"
            );
            eprintln!("  kura search [--json] <natural-language query>");
            eprintln!("  kura review | kura exclude IMAGE | kura include IMAGE");
            eprintln!("  kura kuwai <query>   (kuwai-ext launcher provider JSON)");
            eprintln!("  kura serve --stdio   (JSON-lines query & thumbnail server)");
            eprintln!("  kura mcp             (read-only MCP memory server over stdio)");
            eprintln!("  kura dups            (exact BLAKE3 duplicates >= 64 KB)");
            eprintln!("  kura open <path>     (log open frecency + xdg-open)");
        }
    }
}
