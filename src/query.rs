use chrono::{Duration, Local, NaiveDate, TimeZone};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Chip {
    pub kind: &'static str,
    pub label: String,
    pub raw: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct ParsedQuery {
    pub terms: Vec<String>,
    pub kinds: Vec<String>,
    pub origin: Option<String>,
    pub folder: Option<String>,
    pub min_bytes: Option<u64>,
    pub max_bytes: Option<u64>,
    pub after_epoch: Option<i64>,
    pub before_epoch: Option<i64>,
    pub include_hidden: bool,
    pub chips: Vec<Chip>,
}

fn parse_size_bytes(s: &str) -> Option<u64> {
    let lower = s.trim().to_ascii_lowercase();
    let idx = lower.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let num: f64 = lower[..idx].parse().ok()?;
    let mult: f64 = match lower[idx..].trim() {
        "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((num * mult) as u64)
}

fn map_kind(tok: &str) -> Option<&'static str> {
    match tok {
        "pdf" | "pdfs" => Some("pdf"),
        "img" | "image" | "images" | "photo" | "photos" | "pic" | "pics" => Some("image"),
        "screenshot" | "screenshots" | "shot" | "shots" => Some("screenshot"),
        "video" | "videos" | "clip" | "clips" | "mp4" => Some("video"),
        "audio" | "music" | "song" | "songs" | "mp3" => Some("audio"),
        "doc" | "docs" | "document" | "documents" | "docx" => Some("document"),
        "archive" | "archives" | "zip" | "tar" => Some("archive"),
        "code" | "src" | "script" | "scripts" => Some("code"),
        _ => None,
    }
}

fn map_month(tok: &str) -> Option<u32> {
    match tok {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

pub fn parse_query(input: &str) -> ParsedQuery {
    let now = Local::now();
    parse_query_at(input, now.timestamp(), now.date_naive())
}

pub fn parse_query_at(input: &str, now_ts: i64, today: NaiveDate) -> ParsedQuery {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    let mut out = ParsedQuery::default();
    let mut i = 0;

    while i < tokens.len() {
        let raw = tokens[i];
        let low = raw.to_ascii_lowercase();

        if low == "hidden" || low == "dotfiles" || low == "--hidden" {
            out.include_hidden = true;
            out.chips.push(Chip {
                kind: "scope",
                label: "Include hidden".into(),
                raw: raw.into(),
            });
            i += 1;
            continue;
        }

        if let Some(k) = map_kind(&low) {
            if !out.kinds.iter().any(|x| x == k) {
                out.kinds.push(k.into());
                out.chips.push(Chip {
                    kind: "kind",
                    label: format!("Type: {k}"),
                    raw: raw.into(),
                });
            }
            i += 1;
            continue;
        }

        if low == "from" && i + 1 < tokens.len() {
            let next = tokens[i + 1].to_ascii_lowercase();
            if next == "last" && i + 2 < tokens.len() {
                i += 1;
                continue;
            }
            if next == "today" || next == "yesterday" {
                i += 1;
                continue;
            }
            out.origin = Some(next.clone());
            out.chips.push(Chip {
                kind: "origin",
                label: format!("From: {}", tokens[i + 1]),
                raw: format!("{} {}", raw, tokens[i + 1]),
            });
            i += 2;
            continue;
        }

        if low == "in" && i + 1 < tokens.len() {
            let next = tokens[i + 1].to_ascii_lowercase();
            if let Some(month) = map_month(&next) {
                let year = if month > today.format("%m").to_string().parse::<u32>().unwrap_or(12) {
                    today.format("%Y").to_string().parse::<i32>().unwrap_or(2026) - 1
                } else {
                    today.format("%Y").to_string().parse::<i32>().unwrap_or(2026)
                };
                if let Some(start) = NaiveDate::from_ymd_opt(year, month, 1) {
                    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
                    let end = NaiveDate::from_ymd_opt(ny, nm, 1).unwrap_or(start);
                    out.after_epoch = Local
                        .from_local_datetime(&start.and_hms_opt(0, 0, 0).unwrap())
                        .single()
                        .map(|dt| dt.timestamp());
                    out.before_epoch = Local
                        .from_local_datetime(&end.and_hms_opt(0, 0, 0).unwrap())
                        .single()
                        .map(|dt| dt.timestamp());
                    out.chips.push(Chip {
                        kind: "date",
                        label: format!("In {}", tokens[i + 1]),
                        raw: format!("{} {}", raw, tokens[i + 1]),
                    });
                    i += 2;
                    continue;
                }
            }
            out.folder = Some(next);
            out.chips.push(Chip {
                kind: "folder",
                label: format!("In: {}", tokens[i + 1]),
                raw: format!("{} {}", raw, tokens[i + 1]),
            });
            i += 2;
            continue;
        }

        if low == "today" {
            out.after_epoch = Some(now_ts - Duration::hours(24).num_seconds());
            out.chips.push(Chip { kind: "date", label: "Today".into(), raw: raw.into() });
            i += 1;
            continue;
        }

        if low == "yesterday" {
            out.after_epoch = Some(now_ts - Duration::hours(48).num_seconds());
            out.before_epoch = Some(now_ts - Duration::hours(24).num_seconds());
            out.chips.push(Chip { kind: "date", label: "Yesterday".into(), raw: raw.into() });
            i += 1;
            continue;
        }

        if low == "last" && i + 1 < tokens.len() {
            let unit = tokens[i + 1].to_ascii_lowercase();
            let days = match unit.as_str() {
                "day" => Some(1),
                "week" => Some(7),
                "month" => Some(30),
                "year" => Some(365),
                _ => None,
            };
            if let Some(d) = days {
                out.after_epoch = Some(now_ts - Duration::days(d).num_seconds());
                out.chips.push(Chip {
                    kind: "date",
                    label: format!("Last {unit}"),
                    raw: format!("{} {}", raw, tokens[i + 1]),
                });
                i += 2;
                continue;
            }
        }

        if (low == "over" || low == "above" || low == ">") && i + 1 < tokens.len() {
            if let Some(bytes) = parse_size_bytes(tokens[i + 1]) {
                out.min_bytes = Some(bytes);
                out.chips.push(Chip {
                    kind: "size",
                    label: format!("> {}", tokens[i + 1]),
                    raw: format!("{} {}", raw, tokens[i + 1]),
                });
                i += 2;
                continue;
            }
        }

        if (low == "under" || low == "below" || low == "<") && i + 1 < tokens.len() {
            if let Some(bytes) = parse_size_bytes(tokens[i + 1]) {
                out.max_bytes = Some(bytes);
                out.chips.push(Chip {
                    kind: "size",
                    label: format!("< {}", tokens[i + 1]),
                    raw: format!("{} {}", raw, tokens[i + 1]),
                });
                i += 2;
                continue;
            }
        }

        if let Some(rest) = low.strip_prefix('>') {
            if let Some(bytes) = parse_size_bytes(rest) {
                out.min_bytes = Some(bytes);
                out.chips.push(Chip { kind: "size", label: format!("> {rest}"), raw: raw.into() });
                i += 1;
                continue;
            }
        }

        if let Some(rest) = low.strip_prefix('<') {
            if let Some(bytes) = parse_size_bytes(rest) {
                out.max_bytes = Some(bytes);
                out.chips.push(Chip { kind: "size", label: format!("< {rest}"), raw: raw.into() });
                i += 1;
                continue;
            }
        }

        if low == "big" || low == "large" || low == "huge" {
            let threshold = if low == "huge" { 100 * 1024 * 1024 } else { 10 * 1024 * 1024 };
            out.min_bytes = Some(threshold);
            out.chips.push(Chip {
                kind: "size",
                label: if low == "huge" { "> 100 MB".into() } else { "> 10 MB".into() },
                raw: raw.into(),
            });
            i += 1;
            continue;
        }

        out.terms.push(raw.into());
        i += 1;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_natural_language_into_chips() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        let q = parse_query_at("pdfs from gmail last week >5mb invoice", 1_796_668_800, today);
        assert_eq!(q.kinds, vec!["pdf"]);
        assert_eq!(q.origin.as_deref(), Some("gmail"));
        assert_eq!(q.min_bytes, Some(5 * 1024 * 1024));
        assert!(q.after_epoch.is_some());
        assert_eq!(q.terms, vec!["invoice"]);
        assert_eq!(q.chips.len(), 4);
    }

    #[test]
    fn parses_hidden_and_folder_scope() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        let q = parse_query_at("hidden in downloads over 2mb", 1_796_668_800, today);
        assert!(q.include_hidden);
        assert_eq!(q.folder.as_deref(), Some("downloads"));
        assert_eq!(q.min_bytes, Some(2 * 1024 * 1024));
    }
}
