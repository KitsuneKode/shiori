use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub fn label_for_url(url: &str) -> String {
    let lower = url.to_ascii_lowercase();
    let host = lower
        .split("://")
        .nth(1)
        .unwrap_or(&lower)
        .split('/')
        .next()
        .unwrap_or("");
    if host.contains("mail.google.com") || host.contains("googleusercontent.com") {
        "Gmail".into()
    } else if host.contains("drive.google.com") {
        "Google Drive".into()
    } else if host.contains("slack.com") || host.contains("slack-files.com") {
        "Slack".into()
    } else if host.contains("whatsapp") {
        "WhatsApp".into()
    } else if host.contains("chatgpt.com") || host.contains("oaiusercontent.com") {
        "ChatGPT".into()
    } else if host.contains("github.com") || host.contains("githubusercontent.com") {
        "GitHub".into()
    } else if host.contains("x.com") || host.contains("twimg.com") || host.contains("twitter.com") {
        "X".into()
    } else if host.contains("canva.com") {
        "Canva".into()
    } else if !host.is_empty() {
        host.trim_start_matches("www.").to_string()
    } else {
        String::new()
    }
}

pub fn origin_from_path_hint(path: &Path) -> Option<(String, String)> {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.contains("/downloads/whatsapp/") || lower.contains("/whatsapp/") {
        return Some(("folder://whatsapp".into(), "WhatsApp".into()));
    }
    if lower.contains("/screenshots/") || lower.contains("/reaper/") {
        return Some(("local://screenshot".into(), "Screenshot".into()));
    }
    None
}

pub fn origin_from_xattr(path: &Path) -> Option<(String, String)> {
    let raw = xattr::get(path, "user.xdg.origin.url").ok().flatten()?;
    let url = String::from_utf8(raw).ok()?.trim().to_string();
    if url.is_empty() {
        return None;
    }
    let label = label_for_url(&url);
    Some((url, label))
}

fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let stripped = uri.strip_prefix("file://")?;
    let mut bytes = Vec::with_capacity(stripped.len());
    let raw = stripped.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let Ok(hex) = std::str::from_utf8(&raw[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    let decoded = String::from_utf8(bytes).ok()?;
    Some(PathBuf::from(decoded))
}

pub fn load_browser_origins(home: &Path) -> HashMap<PathBuf, (String, String)> {
    let mut map = HashMap::new();
    for root in [home.join(".zen"), home.join(".mozilla/firefox")] {
        let Ok(entries) = std::fs::read_dir(&root) else { continue };
        for entry in entries.flatten() {
            let db = entry.path().join("places.sqlite");
            if !db.is_file() {
                continue;
            }
            let uri = format!("file:{}?mode=ro&immutable=1", db.display());
            let Ok(conn) = Connection::open_with_flags(
                &uri,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
            ) else {
                continue;
            };
            let sql = "
                SELECT a.content, p.url
                FROM moz_annos a
                JOIN moz_anno_attributes attr ON a.anno_attribute_id = attr.id
                JOIN moz_places p ON a.place_id = p.id
                WHERE attr.name = 'downloads/destinationFileURI'
            ";
            if let Ok(mut stmt) = conn.prepare(sql) {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                }) {
                    for row in rows.flatten() {
                        if let Some(path) = decode_file_uri(&row.0) {
                            let label = label_for_url(&row.1);
                            map.insert(path, (row.1, label));
                        }
                    }
                }
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_common_download_hosts() {
        assert_eq!(label_for_url("https://mail.google.com/mail/u/0/att"), "Gmail");
        assert_eq!(label_for_url("https://objects.githubusercontent.com/a"), "GitHub");
        assert_eq!(label_for_url("https://files.slack.com/x.pdf"), "Slack");
    }

    #[test]
    fn decodes_percent_encoded_file_uri() {
        let p = decode_file_uri("file:///home/u/Downloads/My%20File%20%281%29.pdf").unwrap();
        assert_eq!(p, PathBuf::from("/home/u/Downloads/My File (1).pdf"));
    }
}
