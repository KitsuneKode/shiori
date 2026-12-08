use std::path::Path;

pub const FALLBACK_ACCENT: u32 = 0xef7d4a;

pub fn parse_hex(s: &str) -> Option<u32> {
    let h = s
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .strip_prefix('#')?;
    let full = match h.len() {
        6 => h.to_string(),
        8 => h[..6].to_string(),
        3 => h.chars().flat_map(|c| [c, c]).collect(),
        _ => return None,
    };
    u32::from_str_radix(&full, 16).ok()
}

pub fn accent_from_palette_json(text: &str) -> Option<u32> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    parse_hex(v.get("role")?.get("accent")?.as_str()?)
}

pub fn accent_from_colors_toml(text: &str) -> Option<u32> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        if key.trim() != "accent" {
            return None;
        }
        let value = value.trim();
        let hex = match value.strip_prefix('"') {
            Some(rest) => rest.split('"').next()?,
            None => value.split_whitespace().next()?,
        };
        parse_hex(hex)
    })
}

pub fn usable(rgb: u32) -> bool {
    let (r, g, b) = ((rgb >> 16) & 0xff, (rgb >> 8) & 0xff, rgb & 0xff);
    let luma = (299 * r + 587 * g + 114 * b) / 1000;
    let spread = r.max(g).max(b) - r.min(g).min(b);
    (60..=235).contains(&luma) || spread > 60
}

pub fn resolve_accent(
    home: Option<&Path>,
    state_home: Option<&Path>,
    read: impl Fn(&Path) -> Option<String>,
) -> u32 {
    let state = state_home
        .map(Path::to_path_buf)
        .or_else(|| home.map(|h| h.join(".local/state")));
    let kuwai = state
        .map(|s| s.join("kuwai/look/current/palette.json"))
        .and_then(|p| read(&p))
        .and_then(|t| accent_from_palette_json(&t));
    let omarchy = || {
        home.map(|h| h.join(".config/omarchy/current/theme/colors.toml"))
            .and_then(|p| read(&p))
            .and_then(|t| accent_from_colors_toml(&t))
    };
    kuwai
        .or_else(omarchy)
        .filter(|c| usable(*c))
        .unwrap_or(FALLBACK_ACCENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn hex_parses_common_forms() {
        assert_eq!(parse_hex("#d46a5e"), Some(0xd46a5e));
        assert_eq!(parse_hex("\"#0A84FF\""), Some(0x0a84ff));
        assert_eq!(parse_hex("#fa0"), Some(0xffaa00));
        assert_eq!(parse_hex("#11223344"), Some(0x112233));
        assert_eq!(parse_hex("d46a5e"), None);
        assert_eq!(parse_hex("#zzzzzz"), None);
    }

    #[test]
    fn reads_kuwai_palette_and_omarchy_colors() {
        let json = r##"{"schema":1,"role":{"bg":"#1e1c1a","accent":"#d46a5e"}}"##;
        assert_eq!(accent_from_palette_json(json), Some(0xd46a5e));
        assert_eq!(accent_from_palette_json("{}"), None);
        let toml = "foreground = \"#ffffff\"\n accent = \"#89b4fa\" # blue\nbackground = \"#000\"";
        assert_eq!(accent_from_colors_toml(toml), Some(0x89b4fa));
        assert_eq!(accent_from_colors_toml("accent_soft = \"#111111\""), None);
    }

    #[test]
    fn kuwai_wins_then_omarchy_then_fallback() {
        let home = PathBuf::from("/h");
        let both = |p: &Path| -> Option<String> {
            if p.ends_with("palette.json") {
                Some(r##"{"role":{"accent":"#d46a5e"}}"##.into())
            } else {
                Some("accent = \"#89b4fa\"".into())
            }
        };
        assert_eq!(resolve_accent(Some(&home), None, both), 0xd46a5e);
        let omarchy_only = |p: &Path| {
            p.ends_with("colors.toml")
                .then(|| "accent = \"#89b4fa\"".to_string())
        };
        assert_eq!(resolve_accent(Some(&home), None, omarchy_only), 0x89b4fa);
        assert_eq!(resolve_accent(Some(&home), None, |_| None), FALLBACK_ACCENT);
        let black = |_: &Path| Some("accent = \"#050505\"".to_string());
        assert_eq!(resolve_accent(Some(&home), None, black), FALLBACK_ACCENT);
        let seen = std::cell::RefCell::new(Vec::new());
        resolve_accent(Some(&home), Some(Path::new("/s")), |p| {
            seen.borrow_mut().push(p.to_path_buf());
            None
        });
        assert_eq!(
            seen.borrow()[0],
            PathBuf::from("/s/kuwai/look/current/palette.json")
        );
    }
}
