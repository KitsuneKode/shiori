use chrono::{Duration, Local, NaiveDate, TimeZone};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Chip {
    pub id: String,
    pub kind: &'static str,
    pub label: String,
    pub raw: String,
    pub span: [usize; 2],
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_prefix: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_kinds: Vec<String>,
}

struct Token<'a> {
    raw: &'a str,
    start: usize,
    end: usize,
}

fn tokenize(input: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in input.char_indices() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                out.push(Token {
                    raw: &input[s..idx],
                    start: s,
                    end: idx,
                });
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(s) = start {
        out.push(Token {
            raw: &input[s..],
            start: s,
            end: input.len(),
        });
    }
    out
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
        "meeting" | "meetings" => Some("meeting"),
        "dictation" | "dictations" | "dictated" => Some("dictation"),
        _ => None,
    }
}

fn map_typed_kind(tok: &str) -> Option<&'static str> {
    map_kind(tok).or(match tok {
        "note" | "notes" => Some("note"),
        _ => None,
    })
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
    parse_query_filtered(input, &[])
}

pub fn parse_query_filtered(input: &str, removed: &[String]) -> ParsedQuery {
    let now = Local::now();
    parse_query_at_filtered(input, now.timestamp(), now.date_naive(), removed)
}

#[cfg(test)]
pub fn parse_query_at(input: &str, now_ts: i64, today: NaiveDate) -> ParsedQuery {
    parse_query_at_filtered(input, now_ts, today, &[])
}

pub fn parse_query_at_filtered(
    input: &str,
    now_ts: i64,
    today: NaiveDate,
    removed: &[String],
) -> ParsedQuery {
    let tokens = tokenize(input);
    let mut out = ParsedQuery::default();
    let is_removed = |id: &str| removed.iter().any(|r| r == id);
    let mut i = 0;

    while i < tokens.len() {
        let tok = &tokens[i];
        let raw = tok.raw;
        let low = raw.to_ascii_lowercase();

        if let Some(val) = low.strip_prefix("type:")
            && let Some(k) = map_typed_kind(val)
        {
            let id = format!("kind:{k}");
            if !is_removed(&id) && !out.kinds.iter().any(|x| x == k) {
                out.kinds.push(k.into());
                out.chips.push(Chip {
                    id,
                    kind: "kind",
                    label: format!("Type: {k}"),
                    raw: raw.into(),
                    span: [tok.start, tok.end],
                });
            }
            i += 1;
            continue;
        }

        if let Some(val) = low.strip_prefix("from:")
            && !val.is_empty()
        {
            let id = format!("origin:{val}");
            if !is_removed(&id) {
                out.origin = Some(val.into());
                out.chips.push(Chip {
                    id,
                    kind: "origin",
                    label: format!("From: {}", &raw[5..]),
                    raw: raw.into(),
                    span: [tok.start, tok.end],
                });
            }
            i += 1;
            continue;
        }

        if let Some(val) = low.strip_prefix("in:")
            && !val.is_empty()
        {
            let id = format!("folder:{val}");
            if !is_removed(&id) {
                out.folder = Some(val.into());
                out.chips.push(Chip {
                    id,
                    kind: "folder",
                    label: format!("In: {}", &raw[3..]),
                    raw: raw.into(),
                    span: [tok.start, tok.end],
                });
            }
            i += 1;
            continue;
        }

        if low == "hidden" || low == "dotfiles" || low == "--hidden" {
            let id = "scope:hidden".to_string();
            if !is_removed(&id) {
                out.include_hidden = true;
                out.chips.push(Chip {
                    id,
                    kind: "scope",
                    label: "Include hidden".into(),
                    raw: raw.into(),
                    span: [tok.start, tok.end],
                });
            }
            i += 1;
            continue;
        }

        if let Some(k) = map_kind(&low) {
            let id = format!("kind:{k}");
            if !is_removed(&id) && !out.kinds.iter().any(|x| x == k) {
                out.kinds.push(k.into());
                out.chips.push(Chip {
                    id,
                    kind: "kind",
                    label: format!("Type: {k}"),
                    raw: raw.into(),
                    span: [tok.start, tok.end],
                });
            }
            i += 1;
            continue;
        }

        if low == "from" && i + 1 < tokens.len() {
            let next_tok = &tokens[i + 1];
            let next = next_tok.raw.to_ascii_lowercase();
            if next == "last" && i + 2 < tokens.len() {
                i += 1;
                continue;
            }
            if next == "today" || next == "yesterday" {
                i += 1;
                continue;
            }
            let id = format!("origin:{next}");
            if !is_removed(&id) {
                out.origin = Some(next);
                out.chips.push(Chip {
                    id,
                    kind: "origin",
                    label: format!("From: {}", next_tok.raw),
                    raw: input[tok.start..next_tok.end].into(),
                    span: [tok.start, next_tok.end],
                });
            }
            i += 2;
            continue;
        }

        if low == "in" && i + 1 < tokens.len() {
            let next_tok = &tokens[i + 1];
            let next = next_tok.raw.to_ascii_lowercase();
            if let Some(month) = map_month(&next) {
                let year = if month > today.format("%m").to_string().parse::<u32>().unwrap_or(12) {
                    today
                        .format("%Y")
                        .to_string()
                        .parse::<i32>()
                        .unwrap_or(2026)
                        - 1
                } else {
                    today
                        .format("%Y")
                        .to_string()
                        .parse::<i32>()
                        .unwrap_or(2026)
                };
                if let Some(start) = NaiveDate::from_ymd_opt(year, month, 1) {
                    let id = format!("date:month-{month}");
                    if !is_removed(&id) {
                        let (ny, nm) = if month == 12 {
                            (year + 1, 1)
                        } else {
                            (year, month + 1)
                        };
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
                            id,
                            kind: "date",
                            label: format!("In {}", next_tok.raw),
                            raw: input[tok.start..next_tok.end].into(),
                            span: [tok.start, next_tok.end],
                        });
                    }
                    i += 2;
                    continue;
                }
            }
            let id = format!("folder:{next}");
            if !is_removed(&id) {
                out.folder = Some(next);
                out.chips.push(Chip {
                    id,
                    kind: "folder",
                    label: format!("In: {}", next_tok.raw),
                    raw: input[tok.start..next_tok.end].into(),
                    span: [tok.start, next_tok.end],
                });
            }
            i += 2;
            continue;
        }

        if low == "today" {
            let id = "date:today".to_string();
            if !is_removed(&id) {
                out.after_epoch = Some(now_ts - Duration::hours(24).num_seconds());
                out.chips.push(Chip {
                    id,
                    kind: "date",
                    label: "Today".into(),
                    raw: raw.into(),
                    span: [tok.start, tok.end],
                });
            }
            i += 1;
            continue;
        }

        if low == "yesterday" {
            let id = "date:yesterday".to_string();
            if !is_removed(&id) {
                out.after_epoch = Some(now_ts - Duration::hours(48).num_seconds());
                out.before_epoch = Some(now_ts - Duration::hours(24).num_seconds());
                out.chips.push(Chip {
                    id,
                    kind: "date",
                    label: "Yesterday".into(),
                    raw: raw.into(),
                    span: [tok.start, tok.end],
                });
            }
            i += 1;
            continue;
        }

        if low == "last" && i + 1 < tokens.len() {
            let next_tok = &tokens[i + 1];
            let unit = next_tok.raw.to_ascii_lowercase();
            let days = match unit.as_str() {
                "day" => Some(1),
                "week" => Some(7),
                "month" => Some(30),
                "year" => Some(365),
                _ => None,
            };
            if let Some(d) = days {
                let id = format!("date:last-{unit}");
                if !is_removed(&id) {
                    out.after_epoch = Some(now_ts - Duration::days(d).num_seconds());
                    out.chips.push(Chip {
                        id,
                        kind: "date",
                        label: format!("Last {unit}"),
                        raw: input[tok.start..next_tok.end].into(),
                        span: [tok.start, next_tok.end],
                    });
                }
                i += 2;
                continue;
            }
        }

        if (low == "over" || low == "above" || low == ">") && i + 1 < tokens.len() {
            let next_tok = &tokens[i + 1];
            if let Some(bytes) = parse_size_bytes(next_tok.raw) {
                let id = format!("size:min-{bytes}");
                if !is_removed(&id) {
                    out.min_bytes = Some(bytes);
                    out.chips.push(Chip {
                        id,
                        kind: "size",
                        label: format!("> {}", next_tok.raw),
                        raw: input[tok.start..next_tok.end].into(),
                        span: [tok.start, next_tok.end],
                    });
                }
                i += 2;
                continue;
            }
        }

        if (low == "under" || low == "below" || low == "<") && i + 1 < tokens.len() {
            let next_tok = &tokens[i + 1];
            if let Some(bytes) = parse_size_bytes(next_tok.raw) {
                let id = format!("size:max-{bytes}");
                if !is_removed(&id) {
                    out.max_bytes = Some(bytes);
                    out.chips.push(Chip {
                        id,
                        kind: "size",
                        label: format!("< {}", next_tok.raw),
                        raw: input[tok.start..next_tok.end].into(),
                        span: [tok.start, next_tok.end],
                    });
                }
                i += 2;
                continue;
            }
        }

        if let Some(rest) = low.strip_prefix('>')
            && let Some(bytes) = parse_size_bytes(rest)
        {
            let id = format!("size:min-{bytes}");
            if !is_removed(&id) {
                out.min_bytes = Some(bytes);
                out.chips.push(Chip {
                    id,
                    kind: "size",
                    label: format!("> {rest}"),
                    raw: raw.into(),
                    span: [tok.start, tok.end],
                });
            }
            i += 1;
            continue;
        }

        if let Some(rest) = low.strip_prefix('<')
            && let Some(bytes) = parse_size_bytes(rest)
        {
            let id = format!("size:max-{bytes}");
            if !is_removed(&id) {
                out.max_bytes = Some(bytes);
                out.chips.push(Chip {
                    id,
                    kind: "size",
                    label: format!("< {rest}"),
                    raw: raw.into(),
                    span: [tok.start, tok.end],
                });
            }
            i += 1;
            continue;
        }

        if low == "big" || low == "large" || low == "huge" {
            let threshold = if low == "huge" {
                100 * 1024 * 1024
            } else {
                10 * 1024 * 1024
            };
            let id = format!("size:min-{threshold}");
            if !is_removed(&id) {
                out.min_bytes = Some(threshold);
                out.chips.push(Chip {
                    id,
                    kind: "size",
                    label: if low == "huge" {
                        "> 100 MB".into()
                    } else {
                        "> 10 MB".into()
                    },
                    raw: raw.into(),
                    span: [tok.start, tok.end],
                });
            }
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
    fn parses_natural_language_into_chips_with_spans() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        let text = "pdfs from gmail last week >5mb invoice";
        let q = parse_query_at(text, 1_796_668_800, today);
        assert_eq!(q.kinds, vec!["pdf"]);
        assert_eq!(q.origin.as_deref(), Some("gmail"));
        assert_eq!(q.min_bytes, Some(5 * 1024 * 1024));
        assert!(q.after_epoch.is_some());
        assert_eq!(q.terms, vec!["invoice"]);
        assert_eq!(q.chips.len(), 4);
        assert_eq!(q.chips[0].id, "kind:pdf");
        assert_eq!(&text[q.chips[1].span[0]..q.chips[1].span[1]], "from gmail");
    }

    #[test]
    fn supports_typed_aliases_and_removed_chips() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        let q = parse_query_at_filtered(
            "type:pdf from:whatsapp in:downloads receipt",
            1_796_668_800,
            today,
            &["origin:whatsapp".to_string()],
        );
        assert_eq!(q.kinds, vec!["pdf"]);
        assert_eq!(q.origin, None);
        assert_eq!(q.folder.as_deref(), Some("downloads"));
        assert_eq!(q.terms, vec!["receipt"]);
        assert_eq!(q.chips.len(), 2);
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
