mod index;
mod origin;
mod query;
mod redact;
mod serve;
mod thumb;

use index::{
    default_db_path, default_roots, find_duplicates, home_dir, index_roots, open_db, record_open,
    search,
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
        "index" => {
            let include_hidden = args.iter().any(|a| a == "--hidden");
            let with_ocr = args.iter().any(|a| a == "--ocr");
            let custom_roots: Vec<PathBuf> = args
                .iter()
                .skip(1)
                .filter(|a| !a.starts_with('-'))
                .map(|a| std::path::absolute(a).unwrap_or_else(|_| PathBuf::from(a)))
                .collect();
            let roots = if custom_roots.is_empty() {
                default_roots(&home)
            } else {
                custom_roots
            };
            let mut conn = open_db(&db_path).unwrap_or_else(|e| fail("open the index", e));
            let stats = index_roots(&mut conn, &roots, include_hidden, with_ocr, &home)
                .unwrap_or_else(|e| fail("index", e));
            println!(
                "{}",
                serde_json::json!({
                    "indexed": stats.indexed,
                    "skipped": stats.skipped,
                    "pruned": stats.pruned,
                    "hashed": stats.hashed,
                    "db": db_path,
                })
            );
        }
        "search" | "kuwai" => {
            let qtext = args.iter().skip(1).cloned().collect::<Vec<_>>().join(" ");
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
        "dups" => {
            let conn = open_db(&db_path).unwrap_or_else(|e| fail("open the index", e));
            let dups =
                find_duplicates(&conn, 64 * 1024).unwrap_or_else(|e| fail("find duplicates", e));
            println!("{}", serde_json::to_string_pretty(&dups).unwrap());
        }
        _ => {
            eprintln!("kura: local visual file finder & retrieval engine");
            eprintln!("  kura index [--hidden] [--ocr] [DIRS...]");
            eprintln!("  kura search <natural-language query>");
            eprintln!("  kura kuwai <query>   (kuwai-ext launcher provider JSON)");
            eprintln!("  kura serve --stdio   (JSON-lines query & thumbnail server)");
            eprintln!("  kura dups            (exact BLAKE3 duplicates >= 64 KB)");
            eprintln!("  kura open <path>     (log open frecency + xdg-open)");
        }
    }
}
