use std::collections::HashMap;
use std::path::Path;

pub const FALLBACK_ACCENT: u32 = 0xef7d4a;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colors {
    pub mode: Mode,
    pub bg: u32,
    pub surface: u32,
    pub fg: u32,
    pub fg_dim: u32,
    pub border: u32,
    pub selection: u32,
    pub accent: u32,
    pub danger: u32,
}

pub const DARK: Colors = Colors {
    mode: Mode::Dark,
    bg: 0x101114,
    surface: 0x1b1c20,
    fg: 0xededf0,
    fg_dim: 0x9d9ea4,
    border: 0x2b2c31,
    selection: 0x3d2a22,
    accent: FALLBACK_ACCENT,
    danger: 0xf2788a,
};

pub const LIGHT: Colors = Colors {
    mode: Mode::Light,
    bg: 0xf6f6f7,
    surface: 0xffffff,
    fg: 0x1c1d21,
    fg_dim: 0x5d5f66,
    border: 0xd8d9de,
    selection: 0xf8dccd,
    accent: 0xd65f2b,
    danger: 0xc4314b,
};

pub fn parse_hex(s: &str) -> Option<u32> {
    let h = s
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .strip_prefix('#')?;
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let full = match h.len() {
        6 => h.to_string(),
        8 => h[..6].to_string(),
        3 => h.chars().flat_map(|c| [c, c]).collect(),
        _ => return None,
    };
    u32::from_str_radix(&full, 16).ok()
}

fn channels(c: u32) -> [u32; 3] {
    [(c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff]
}

pub fn luma(c: u32) -> u32 {
    let [r, g, b] = channels(c);
    (299 * r + 587 * g + 114 * b) / 1000
}

pub fn mix(from: u32, to: u32, t: f32) -> u32 {
    let t = t.clamp(0., 1.);
    let [a, b] = [channels(from), channels(to)];
    (0..3).fold(0, |acc, i| {
        let v = (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u32;
        (acc << 8) | v.min(255)
    })
}

pub fn usable(rgb: u32) -> bool {
    let [r, g, b] = channels(rgb);
    let spread = r.max(g).max(b) - r.min(g).min(b);
    (60..=235).contains(&luma(rgb)) || spread > 60
}

fn mode_of(word: Option<&str>, bg: u32) -> Mode {
    match word.map(str::trim) {
        Some("light") => Mode::Light,
        Some("dark") => Mode::Dark,
        _ if luma(bg) >= 140 => Mode::Light,
        _ => Mode::Dark,
    }
}

struct Roles<'a> {
    mode: Option<&'a str>,
    bg: u32,
    fg: u32,
    surface: Option<u32>,
    fg_dim: Option<u32>,
    border: Option<u32>,
    selection: Option<u32>,
    accent: Option<u32>,
    danger: Option<u32>,
}

impl Roles<'_> {
    fn finish(self) -> Colors {
        let mode = mode_of(self.mode, self.bg);
        let base = if mode == Mode::Dark { DARK } else { LIGHT };
        let accent = self.accent.filter(|c| usable(*c)).unwrap_or(base.accent);
        Colors {
            mode,
            bg: self.bg,
            fg: self.fg,
            surface: self.surface.unwrap_or_else(|| mix(self.bg, self.fg, 0.06)),
            fg_dim: self.fg_dim.unwrap_or_else(|| mix(self.fg, self.bg, 0.38)),
            border: self.border.unwrap_or_else(|| mix(self.bg, self.fg, 0.16)),
            selection: self.selection.unwrap_or_else(|| mix(self.bg, accent, 0.28)),
            accent,
            danger: self.danger.filter(|c| usable(*c)).unwrap_or(base.danger),
        }
    }
}

fn colors_from_palette_v1(text: &str) -> Option<Colors> {
    let palette: serde_json::Value = serde_json::from_str(text).ok()?;
    let mode = palette.get("mode")?.as_str()?;
    if palette.get("v")? != 1 || !matches!(mode, "light" | "dark") {
        return None;
    }
    let colors = palette.get("colors")?;
    let get = |key: &str| parse_hex(colors.get(key)?.as_str()?);
    Some(
        Roles {
            mode: Some(mode),
            bg: get("bg")?,
            fg: get("fg")?,
            surface: get("surface_solid").or_else(|| get("surface")),
            fg_dim: None,
            border: None,
            selection: None,
            accent: get("accent"),
            danger: get("red"),
        }
        .finish(),
    )
}

pub fn colors_from_palette_json(text: &str) -> Option<Colors> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let role = v.get("role")?;
    let get = |k: &str| role.get(k).and_then(|s| s.as_str()).and_then(parse_hex);
    let danger = v
        .get("ansi")
        .and_then(|a| a.get(1))
        .and_then(|s| s.as_str())
        .and_then(parse_hex);
    Some(
        Roles {
            mode: v.get("mode").and_then(|m| m.as_str()),
            bg: get("bg")?,
            fg: get("fg")?,
            surface: get("surface"),
            fg_dim: get("fgDim"),
            border: get("border"),
            selection: get("selection"),
            accent: get("accent"),
            danger,
        }
        .finish(),
    )
}

fn toml_pairs(text: &str) -> HashMap<&str, &str> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let value = value.trim();
            let value = match value.strip_prefix('"') {
                Some(rest) => rest.split('"').next()?,
                None => value.split_whitespace().next()?,
            };
            Some((key.trim(), value))
        })
        .collect()
}

pub fn colors_from_colors_toml(text: &str) -> Option<Colors> {
    let kv = toml_pairs(text);
    let hex = |k: &str| kv.get(k).and_then(|v| parse_hex(v));
    Some(
        Roles {
            mode: kv.get("mode").copied(),
            bg: hex("background")?,
            fg: hex("foreground")?,
            surface: hex("lighter_background"),
            fg_dim: None,
            border: hex("muted"),
            selection: hex("selection").or_else(|| hex("selection_background")),
            accent: hex("accent"),
            danger: hex("red"),
        }
        .finish(),
    )
}

pub fn resolve_colors(
    home: Option<&Path>,
    state_home: Option<&Path>,
    runtime_dir: Option<&Path>,
    read: impl Fn(&Path) -> Option<String>,
) -> Colors {
    let current = state_home
        .filter(|p| p.is_absolute())
        .map(Path::to_path_buf)
        .or_else(|| home.map(|h| h.join(".local/state")))
        .map(|s| s.join("kuwai/look/current"));
    let kuwai = [
        runtime_dir
            .filter(|p| p.is_absolute())
            .map(|p| p.join("kuwai/palette.v1.json")),
        current.as_ref().map(|p| p.join("palette.v1.json")),
    ]
    .into_iter()
    .flatten()
    .find_map(|p| colors_from_palette_v1(&read(&p)?))
    .or_else(|| colors_from_palette_json(&read(&current?.join("palette.json"))?));
    let omarchy = || {
        home.map(|h| h.join(".config/omarchy/current/theme/colors.toml"))
            .and_then(|p| read(&p))
            .and_then(|t| colors_from_colors_toml(&t))
    };
    kuwai.or_else(omarchy).unwrap_or(DARK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const KUWAI: &str = r##"{"schema":1,"mode":"dark","role":{"bg":"#1e1c1a","surface":"#2c2a28","fg":"#f4f4f6","fgDim":"#b0afb0","accent":"#d46a5e","border":"#4d4c4a","selection":"#55332e"},"ansi":["#2f2d2c","#f38ba8"]}"##;
    const OMARCHY: &str = "mode = \"light\"\naccent = \"#3b6ea8\" # blue\nselection = \"#c9d8ea\"\nmuted = \"#b8bcc4\"\nbackground = \"#f2f2ef\"\nlighter_background = \"#ffffff\"\nforeground = \"#22262e\"\nred = \"#b3373f\"";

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
    fn mixing_and_luma() {
        assert_eq!(mix(0x000000, 0xffffff, 0.5), 0x808080);
        assert_eq!(mix(0x102030, 0x102030, 0.7), 0x102030);
        assert_eq!(mix(0x000000, 0xffffff, 2.0), 0xffffff);
        assert!(luma(0xffffff) > luma(0x808080) && luma(0x000000) == 0);
    }

    #[test]
    fn reads_every_kuwai_role() {
        let c = colors_from_palette_json(KUWAI).unwrap();
        assert_eq!(
            c,
            Colors {
                mode: Mode::Dark,
                bg: 0x1e1c1a,
                surface: 0x2c2a28,
                fg: 0xf4f4f6,
                fg_dim: 0xb0afb0,
                border: 0x4d4c4a,
                selection: 0x55332e,
                accent: 0xd46a5e,
                danger: 0xf38ba8,
            }
        );
        assert_eq!(colors_from_palette_json("{}"), None);
        assert_eq!(
            colors_from_palette_json(r##"{"role":{"accent":"#d46a5e"}}"##),
            None
        );
    }

    #[test]
    fn partial_palettes_fill_in_from_bg_and_fg() {
        let c = colors_from_palette_json(
            r##"{"role":{"bg":"#fafafa","fg":"#111111","accent":"#050505"}}"##,
        )
        .unwrap();
        assert_eq!(c.mode, Mode::Light);
        assert_eq!(c.accent, LIGHT.accent);
        assert_eq!(c.danger, LIGHT.danger);
        assert!(luma(c.fg_dim) > luma(c.fg) && luma(c.fg_dim) < luma(c.bg));
        assert_ne!(c.surface, c.bg);
    }

    #[test]
    fn reads_omarchy_colors_in_light_mode() {
        let c = colors_from_colors_toml(OMARCHY).unwrap();
        assert_eq!(c.mode, Mode::Light);
        assert_eq!((c.bg, c.fg, c.surface), (0xf2f2ef, 0x22262e, 0xffffff));
        assert_eq!(
            (c.accent, c.selection, c.border, c.danger),
            (0x3b6ea8, 0xc9d8ea, 0xb8bcc4, 0xb3373f)
        );
        assert_eq!(colors_from_colors_toml("accent = \"#89b4fa\""), None);
        let dark =
            colors_from_colors_toml("background = \"#16242d\"\nforeground = \"#d6e2ee\"").unwrap();
        assert_eq!(dark.mode, Mode::Dark);
        assert_eq!(dark.accent, DARK.accent);
    }

    #[test]
    fn reads_kuwai_palette_v1_contract_fixture() {
        let c = colors_from_palette_v1(include_str!("../tests/fixtures/palette.v1.json")).unwrap();
        assert_eq!(c.mode, Mode::Dark);
        assert_eq!((c.bg, c.fg, c.surface), (0x16161d, 0xffffff, 0x1c1c1f));
        assert_eq!((c.accent, c.danger), (0x7aa2f7, 0xff453a));
    }

    const V1: &str = r##"{
        "v":1, "theme":"paper", "mode":"light",
        "colors":{"bg":"#eeeeee","fg":"#212121","surface":"#12121280","surface_solid":"#ffffff",
                  "accent":"#346abc","accent_text":"#456789","on_accent":"#fff","red":"#bc1234",
                  "orange":"#fa0","green":"#0f0","blue":"#00f","pink":"#fab"},
        "radii":{"r1":1,"r2":2,"r3":3,"r4":4}, "spacing":{"s1":1,"s2":2,"s3":3,"s4":4,"s5":5},
        "fonts":{"sans":"Sans","mono":"Mono"}
    }"##;

    #[test]
    fn runtime_v1_precedes_state_and_maps_opaque_colors() {
        let c = resolve_colors(
            Some(Path::new("/h")),
            None,
            Some(Path::new("/run/user/1")),
            |p| {
                assert_eq!(p, Path::new("/run/user/1/kuwai/palette.v1.json"));
                Some(V1.into())
            },
        );
        assert_eq!(c.mode, Mode::Light);
        assert_eq!((c.bg, c.fg, c.surface), (0xeeeeee, 0x212121, 0xffffff));
        assert_eq!((c.accent, c.danger), (0x346abc, 0xbc1234));
        assert_eq!(c.selection, mix(c.bg, c.accent, 0.28));
        assert_eq!(c.border, mix(c.bg, c.fg, 0.16));
        assert_eq!(c.fg_dim, mix(c.fg, c.bg, 0.38));
    }

    #[test]
    fn invalid_or_unsupported_v1_falls_through_to_state_legacy_and_default() {
        let resolve = |state: &str, legacy: &str| {
            resolve_colors(
                Some(Path::new("/h")),
                None,
                Some(Path::new("/runtime")),
                |p| match p.to_str()? {
                    "/runtime/kuwai/palette.v1.json" => Some("{".into()),
                    "/h/.local/state/kuwai/look/current/palette.v1.json" => Some(state.into()),
                    "/h/.local/state/kuwai/look/current/palette.json" => Some(legacy.into()),
                    _ => None,
                },
            )
        };
        assert_eq!(resolve(V1, KUWAI).accent, 0x346abc);
        for invalid in [
            "bad json",
            "{}",
            &V1.replace(r#""v":1"#, r#""v":2"#),
            &V1.replace("#eeeeee", "#12345é0"),
        ] {
            assert_eq!(resolve(invalid, KUWAI).accent, 0xd46a5e);
            assert_eq!(resolve(invalid, "["), DARK);
        }
    }

    #[test]
    fn kuwai_wins_then_omarchy_then_default() {
        let home = PathBuf::from("/h");
        let both = |p: &Path| -> Option<String> {
            Some(
                if p.ends_with("palette.json") {
                    KUWAI
                } else {
                    OMARCHY
                }
                .to_string(),
            )
        };
        assert_eq!(
            resolve_colors(Some(&home), None, None, both).accent,
            0xd46a5e
        );
        let omarchy_only = |p: &Path| p.ends_with("colors.toml").then(|| OMARCHY.to_string());
        assert_eq!(
            resolve_colors(Some(&home), None, None, omarchy_only).mode,
            Mode::Light
        );
        let broken_kuwai = |p: &Path| -> Option<String> {
            Some(
                if p.ends_with("palette.json") {
                    "{not json"
                } else {
                    OMARCHY
                }
                .to_string(),
            )
        };
        assert_eq!(
            resolve_colors(Some(&home), None, None, broken_kuwai).accent,
            0x3b6ea8
        );
        assert_eq!(resolve_colors(Some(&home), None, None, |_| None), DARK);
        let seen = std::cell::RefCell::new(Vec::new());
        resolve_colors(Some(&home), Some(Path::new("/s")), None, |p| {
            seen.borrow_mut().push(p.to_path_buf());
            None
        });
        assert_eq!(
            &seen.borrow()[..2],
            &[
                PathBuf::from("/s/kuwai/look/current/palette.v1.json"),
                PathBuf::from("/s/kuwai/look/current/palette.json")
            ]
        );
    }
}
