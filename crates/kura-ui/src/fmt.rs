pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", UNITS[u])
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

pub fn relative_age(mtime: i64, now: i64) -> String {
    if mtime <= 0 {
        return String::new();
    }
    let d = (now - mtime).max(0);
    const MIN: i64 = 60;
    const HOUR: i64 = 60 * MIN;
    const DAY: i64 = 24 * HOUR;
    match d {
        d if d < MIN => "just now".into(),
        d if d < HOUR => format!("{} min ago", d / MIN),
        d if d < DAY => format!("{} h ago", d / HOUR),
        d if d < 2 * DAY => "yesterday".into(),
        d if d < 7 * DAY => format!("{} days ago", d / DAY),
        d if d < 30 * DAY => format!("{} wk ago", d / (7 * DAY)),
        d if d < 365 * DAY => format!("{} mo ago", d / (30 * DAY)),
        d => format!("{} yr ago", d / (365 * DAY)),
    }
}

pub fn tilde(path: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    if home.is_empty() {
        return path.to_string();
    }
    if path == home {
        return "~".into();
    }
    match path.strip_prefix(home) {
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

pub fn parent_dir(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".into(),
        Some(i) => path[..i].to_string(),
        None => String::new(),
    }
}

pub fn clean_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

pub fn highlight_ranges(text: &str, ranges: &[[usize; 2]]) -> Vec<std::ops::Range<usize>> {
    let mut spans: Vec<(usize, usize)> = ranges
        .iter()
        .filter_map(|r| {
            let s = r[0].min(text.len());
            let e = r[1].min(text.len());
            (s < e && text.is_char_boundary(s) && text.is_char_boundary(e)).then_some((s, e))
        })
        .collect();
    spans.sort_unstable();
    let mut out: Vec<std::ops::Range<usize>> = Vec::with_capacity(spans.len());
    for (s, e) in spans {
        match out.last_mut() {
            Some(last) if s <= last.end => last.end = last.end.max(e),
            _ => out.push(s..e),
        }
    }
    out
}

pub fn safe_web_url(url: &str) -> Option<&str> {
    let url = url.trim();
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let (scheme, rest) = url.split_once(':')?;
    let scheme = scheme.to_ascii_lowercase();
    if (scheme == "http" || scheme == "https") && rest.starts_with("//") && rest.len() > 2 {
        Some(url)
    } else {
        None
    }
}

pub fn file_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn kind_badge(kind: &str) -> &'static str {
    match kind {
        "pdf" => "PDF",
        "document" => "DOC",
        "image" => "IMG",
        "screenshot" => "SHOT",
        "video" => "VID",
        "audio" => "AUD",
        "archive" => "ZIP",
        "code" => "CODE",
        "meeting" => "MEET",
        "dictation" => "DICT",
        "note" => "NOTE",
        _ => "FILE",
    }
}

pub fn is_visual(kind: &str) -> bool {
    matches!(kind, "image" | "screenshot")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(human_size(250 * 1024 * 1024), "250 MB");
    }

    #[test]
    fn ages_are_relative() {
        let now = 1_000_000_000;
        assert_eq!(relative_age(now - 5, now), "just now");
        assert_eq!(relative_age(now - 300, now), "5 min ago");
        assert_eq!(relative_age(now - 3 * 3600, now), "3 h ago");
        assert_eq!(relative_age(now - 30 * 3600, now), "yesterday");
        assert_eq!(relative_age(now - 4 * 86400, now), "4 days ago");
        assert_eq!(relative_age(now - 15 * 86400, now), "2 wk ago");
        assert_eq!(relative_age(now - 90 * 86400, now), "3 mo ago");
        assert_eq!(relative_age(now - 800 * 86400, now), "2 yr ago");
        assert_eq!(relative_age(now + 50, now), "just now");
        assert_eq!(relative_age(0, now), "");
    }

    #[test]
    fn paths_fold_home() {
        assert_eq!(
            tilde("/home/k/Downloads/a.pdf", "/home/k"),
            "~/Downloads/a.pdf"
        );
        assert_eq!(tilde("/home/k", "/home/k/"), "~");
        assert_eq!(tilde("/home/kx/a", "/home/k"), "/home/kx/a");
        assert_eq!(tilde("/etc/a", ""), "/etc/a");
        assert_eq!(parent_dir("/home/k/a.pdf"), "/home/k");
        assert_eq!(parent_dir("/a"), "/");
        assert_eq!(parent_dir("a"), "");
    }

    #[test]
    fn highlights_merge_and_skip_bad_ranges() {
        let text = "<b>invoice & receipt";
        assert_eq!(
            highlight_ranges(text, &[[3, 10], [4, 6], [50, 60]]),
            vec![3..10]
        );
        assert_eq!(
            highlight_ranges(text, &[[12, 14], [0, 2], [2, 3]]),
            vec![0..3, 12..14]
        );
        let uni = "naïve café";
        assert_eq!(highlight_ranges(uni, &[[2, 3], [7, 12]]), vec![7..12]);
        assert_eq!(clean_line("a\u{1}b\nc"), "a b c");
        assert_eq!(kind_badge("screenshot"), "SHOT");
        assert!(is_visual("image") && !is_visual("pdf"));
    }

    #[test]
    fn only_http_urls_are_openable() {
        assert_eq!(
            safe_web_url("https://mail.google.com/x"),
            Some("https://mail.google.com/x")
        );
        assert_eq!(safe_web_url("HTTP://a.b"), Some("HTTP://a.b"));
        assert_eq!(safe_web_url("file:///etc/passwd"), None);
        assert_eq!(safe_web_url("javascript:alert(1)"), None);
        assert_eq!(safe_web_url("https:/x"), None);
        assert_eq!(safe_web_url("https://"), None);
        assert_eq!(safe_web_url("https://a b"), None);
        assert_eq!(safe_web_url("-https://a"), None);
        assert_eq!(safe_web_url(""), None);
    }

    #[test]
    fn uris_percent_encode() {
        assert_eq!(
            file_uri("/home/k/My File#1.pdf"),
            "file:///home/k/My%20File%231.pdf"
        );
        assert_eq!(file_uri("/a/é"), "file:///a/%C3%A9");
    }
}
