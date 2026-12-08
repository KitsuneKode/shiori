use crate::protocol::{Chip, Hit};

pub const GRID_COLS: usize = 4;
pub const LIST_PAGE: usize = 8;
pub const GRID_PAGE_ROWS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    List,
    Grid,
}

impl View {
    pub fn flip(self) -> View {
        match self {
            View::List => View::Grid,
            View::Grid => View::List,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub id: u64,
    pub prefix_len: usize,
    pub entry: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fold {
    pub entry: String,
    pub cursor: usize,
    pub folded: Vec<Chip>,
}

#[derive(Debug, Default)]
pub struct QueryState {
    pub folded: Vec<Chip>,
    pub entry: String,
    pub removed: Vec<String>,
    pub live: Vec<Chip>,
    next_id: u64,
    pub last_sent: Option<Sent>,
}

impl QueryState {
    pub fn prefix(&self) -> String {
        let mut p = self
            .folded
            .iter()
            .map(|c| c.raw.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if !p.is_empty() {
            p.push(' ');
        }
        p
    }

    pub fn text(&self) -> String {
        let mut t = self.prefix();
        t.push_str(&self.entry);
        t
    }

    pub fn is_blank(&self) -> bool {
        self.folded.is_empty() && self.entry.trim().is_empty()
    }

    pub fn begin_query(&mut self) -> (u64, String) {
        self.next_id += 1;
        let prefix = self.prefix();
        self.last_sent = Some(Sent {
            id: self.next_id,
            prefix_len: prefix.len(),
            entry: self.entry.clone(),
        });
        (self.next_id, prefix + &self.entry)
    }

    pub fn latest_id(&self) -> u64 {
        self.last_sent.as_ref().map_or(0, |s| s.id)
    }

    pub fn accept_chips(&mut self, id: u64, chips: &[Chip], cursor: usize) -> Option<Fold> {
        let sent = self.last_sent.as_ref().filter(|s| s.id == id)?.clone();
        self.live = chips
            .iter()
            .filter(|c| c.span[0] >= sent.prefix_len)
            .cloned()
            .collect();
        if sent.entry != self.entry {
            return None;
        }
        let fold = fold_chips(&self.entry, cursor, sent.prefix_len, &self.live)?;
        self.entry = fold.entry.clone();
        self.live.clear();
        self.folded.extend(fold.folded.iter().cloned());
        Some(fold)
    }

    pub fn unfold_last(&mut self) -> Option<usize> {
        let chip = self.folded.pop()?;
        let cursor = chip.raw.len();
        let rest = self.entry.trim_start();
        self.entry = if rest.is_empty() {
            chip.raw
        } else {
            format!("{} {rest}", chip.raw)
        };
        self.live.clear();
        Some(cursor)
    }

    pub fn remove_chip(&mut self, id: &str) {
        self.folded.retain(|c| c.id != id);
        self.live.retain(|c| c.id != id);
        if !self.removed.iter().any(|r| r == id) {
            self.removed.push(id.to_string());
        }
    }

    pub fn add_filter(&mut self, raw: &str, id: &str) -> usize {
        self.removed.retain(|r| r != id);
        self.folded.retain(|c| c.id != id);
        let base = self.entry.trim_end();
        self.entry = if base.is_empty() {
            format!("{raw} ")
        } else {
            format!("{base} {raw} ")
        };
        self.entry.len()
    }

    pub fn clear(&mut self) {
        self.folded.clear();
        self.entry.clear();
        self.removed.clear();
        self.live.clear();
    }

    pub fn active_chips(&self) -> impl Iterator<Item = &Chip> {
        self.folded.iter().chain(self.live.iter())
    }
}

pub fn fold_chips(entry: &str, cursor: usize, prefix_len: usize, chips: &[Chip]) -> Option<Fold> {
    let mut spans: Vec<(usize, usize, &Chip)> = chips
        .iter()
        .filter_map(|c| {
            let s = c.span[0].checked_sub(prefix_len)?;
            let e = c.span[1].checked_sub(prefix_len)?;
            let ok = s < e
                && e < entry.len()
                && entry.is_char_boundary(s)
                && entry.is_char_boundary(e)
                && entry[e..].starts_with(char::is_whitespace)
                && cursor > e;
            ok.then_some((s, e, c))
        })
        .collect();
    if spans.is_empty() {
        return None;
    }
    spans.sort_by_key(|(s, _, _)| *s);
    let mut out = entry.to_string();
    let mut cur = cursor.min(entry.len());
    let mut folded = Vec::with_capacity(spans.len());
    for (s, e, chip) in spans.iter().rev() {
        let (s, e) = (*s, *e);
        let tail_ws = out[e..].len() - out[e..].trim_start().len();
        let cut_end = e + tail_ws;
        let mut c = (*chip).clone();
        c.raw = out[s..e].to_string();
        folded.push(c);
        out.replace_range(s..cut_end, "");
        if cur >= cut_end {
            cur -= cut_end - s;
        } else if cur > s {
            cur = s;
        }
    }
    folded.reverse();
    Some(Fold {
        entry: out,
        cursor: cur,
        folded,
    })
}

pub fn auto_view<'a>(chips: impl Iterator<Item = &'a Chip>) -> View {
    let mut any = false;
    for c in chips.filter(|c| c.kind == "kind") {
        let k = c.id.strip_prefix("kind:").unwrap_or("");
        if k != "image" && k != "screenshot" {
            return View::List;
        }
        any = true;
    }
    if any { View::Grid } else { View::List }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ViewChoice {
    toggled: Option<(View, View)>,
}

impl ViewChoice {
    pub fn effective(&self, auto: View) -> View {
        match self.toggled {
            Some((at, chosen)) if at == auto => chosen,
            _ => auto,
        }
    }

    pub fn toggle(&mut self, auto: View) -> View {
        let next = self.effective(auto).flip();
        self.toggled = Some((auto, next));
        next
    }
}

#[derive(Debug, Default)]
pub struct Results {
    pub id: u64,
    pub hits: Vec<Hit>,
    pub selected: usize,
}

impl Results {
    pub fn replace(&mut self, id: u64, hits: Vec<Hit>) {
        let keep = self.hits.get(self.selected).map(|h| h.path.clone());
        self.id = id;
        self.hits = hits;
        self.selected = keep
            .and_then(|p| self.hits.iter().position(|h| h.path == p))
            .unwrap_or(0);
    }

    pub fn current(&self) -> Option<&Hit> {
        self.hits.get(self.selected)
    }

    pub fn set_thumb(&mut self, id: u64, hit_id: i64, file: &str) -> Option<usize> {
        if id != self.id {
            return None;
        }
        let idx = self.hits.iter().position(|h| h.id == hit_id)?;
        self.hits[idx].thumb = Some(file.to_string());
        Some(idx)
    }

    pub fn step(&mut self, delta: i64) -> bool {
        if self.hits.is_empty() {
            return false;
        }
        let max = self.hits.len() as i64 - 1;
        let next = (self.selected as i64 + delta).clamp(0, max) as usize;
        let moved = next != self.selected;
        self.selected = next;
        moved
    }

    pub fn page(&mut self, dir: i64, view: View) -> bool {
        let size = match view {
            View::List => LIST_PAGE,
            View::Grid => GRID_COLS * GRID_PAGE_ROWS,
        } as i64;
        self.step(dir * size)
    }
}

pub fn reveal_scroll(current: f32, caret_x: f32, line_w: f32, view_w: f32, pad: f32) -> f32 {
    if view_w <= 0. || line_w + pad <= view_w {
        return 0.;
    }
    let mut scroll = current;
    if caret_x - scroll > view_w - pad {
        scroll = caret_x - view_w + pad;
    }
    if caret_x - scroll < pad {
        scroll = caret_x - pad;
    }
    scroll.clamp(0., line_w + pad - view_w)
}

pub fn vertical_step(view: View) -> i64 {
    match view {
        View::List => 1,
        View::Grid => GRID_COLS as i64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chip(id: &str, kind: &str, span: [usize; 2]) -> Chip {
        Chip {
            id: id.into(),
            kind: kind.into(),
            label: id.into(),
            raw: String::new(),
            span,
        }
    }

    fn hit(id: i64, path: &str) -> Hit {
        serde_json::from_value(serde_json::json!({"id": id, "path": path, "name": path})).unwrap()
    }

    #[test]
    fn folds_chips_the_cursor_has_passed() {
        let entry = "pdfs from whatsapp invoice";
        let chips = [
            chip("kind:pdf", "kind", [0, 4]),
            chip("origin:whatsapp", "origin", [5, 18]),
        ];
        let f = fold_chips(entry, entry.len(), 0, &chips).unwrap();
        assert_eq!(f.entry, "invoice");
        assert_eq!(f.cursor, 7);
        assert_eq!(
            f.folded.iter().map(|c| c.raw.as_str()).collect::<Vec<_>>(),
            ["pdfs", "from whatsapp"]
        );
    }

    #[test]
    fn does_not_fold_a_chip_still_being_typed() {
        let chips = [chip("kind:pdf", "kind", [0, 3])];
        assert_eq!(fold_chips("pdf", 3, 0, &chips), None);
        assert_eq!(fold_chips("pdf x", 3, 0, &chips), None);
        assert_eq!(fold_chips("pdf x", 2, 0, &chips), None);
        let f = fold_chips("pdf x", 4, 0, &chips).unwrap();
        assert_eq!((f.entry.as_str(), f.cursor), ("x", 0));
    }

    #[test]
    fn folding_respects_the_folded_prefix() {
        let mut q = QueryState::default();
        q.folded.push(Chip {
            raw: "pdf".into(),
            ..chip("kind:pdf", "kind", [0, 3])
        });
        q.entry = "last week ".into();
        let (id, text) = q.begin_query();
        assert_eq!(text, "pdf last week ");
        let chips = [
            chip("kind:pdf", "kind", [0, 3]),
            chip("date:last-week", "date", [4, 13]),
        ];
        let fold = q.accept_chips(id, &chips, q.entry.len()).unwrap();
        assert_eq!(fold.entry, "");
        assert_eq!(q.folded.len(), 2);
        assert_eq!(q.folded[1].raw, "last week");
        assert_eq!(q.text(), "pdf last week ");
        assert!(q.live.is_empty());
    }

    #[test]
    fn stale_or_edited_results_never_fold() {
        let mut q = QueryState {
            entry: "pdf ".into(),
            ..Default::default()
        };
        let (id, _) = q.begin_query();
        let chips = [chip("kind:pdf", "kind", [0, 3])];
        assert_eq!(q.accept_chips(id + 1, &chips, 4), None);
        q.entry = "pdf x".into();
        assert_eq!(q.accept_chips(id, &chips, 5), None);
        assert_eq!(q.live.len(), 1);
        assert!(q.folded.is_empty());
    }

    #[test]
    fn backspace_unfolds_last_chip_into_text() {
        let mut q = QueryState::default();
        q.folded.push(Chip {
            raw: "pdfs".into(),
            ..chip("kind:pdf", "kind", [0, 4])
        });
        q.folded.push(Chip {
            raw: "from gmail".into(),
            ..chip("origin:gmail", "origin", [5, 15])
        });
        q.entry = "invoice".into();
        assert_eq!(q.unfold_last(), Some(10));
        assert_eq!(q.entry, "from gmail invoice");
        assert_eq!(q.folded.len(), 1);
        assert_eq!(
            fold_chips(&q.entry, 10, 5, &[chip("origin:gmail", "origin", [5, 15])]),
            None
        );
        q.entry.clear();
        assert_eq!(q.unfold_last(), Some(4));
        assert_eq!(q.entry, "pdfs");
        assert_eq!(q.unfold_last(), None);
    }

    #[test]
    fn removing_chips_tracks_ids_once_and_clear_resets() {
        let mut q = QueryState::default();
        q.folded.push(Chip {
            raw: "pdf".into(),
            ..chip("kind:pdf", "kind", [0, 3])
        });
        q.live.push(chip("origin:gmail", "origin", [4, 14]));
        q.remove_chip("kind:pdf");
        q.remove_chip("kind:pdf");
        q.remove_chip("origin:gmail");
        assert!(q.folded.is_empty() && q.live.is_empty());
        assert_eq!(q.removed, ["kind:pdf", "origin:gmail"]);
        let cur = q.add_filter("type:pdf", "kind:pdf");
        assert_eq!(q.removed, ["origin:gmail"]);
        assert_eq!(q.entry, "type:pdf ");
        assert_eq!(cur, 9);
        q.entry = "invoice  ".into();
        q.add_filter("last week", "date:last-week");
        assert_eq!(q.entry, "invoice last week ");
        q.clear();
        assert!(q.removed.is_empty() && q.is_blank());
    }

    #[test]
    fn grid_switches_on_for_visual_kinds_only() {
        assert_eq!(auto_view([].iter()), View::List);
        assert_eq!(
            auto_view([chip("kind:image", "kind", [0, 1])].iter()),
            View::Grid
        );
        assert_eq!(
            auto_view(
                [
                    chip("kind:screenshot", "kind", [0, 1]),
                    chip("origin:x", "origin", [2, 3])
                ]
                .iter()
            ),
            View::Grid
        );
        assert_eq!(
            auto_view(
                [
                    chip("kind:image", "kind", [0, 1]),
                    chip("kind:pdf", "kind", [2, 3])
                ]
                .iter()
            ),
            View::List
        );
    }

    #[test]
    fn tab_override_holds_until_the_filter_changes() {
        let mut v = ViewChoice::default();
        assert_eq!(v.effective(View::List), View::List);
        assert_eq!(v.toggle(View::List), View::Grid);
        assert_eq!(v.effective(View::List), View::Grid);
        assert_eq!(v.effective(View::Grid), View::Grid);
        assert_eq!(v.toggle(View::Grid), View::List);
        assert_eq!(v.effective(View::Grid), View::List);
        assert_eq!(v.effective(View::List), View::List);
    }

    #[test]
    fn selection_moves_clamps_and_survives_refresh() {
        let mut r = Results::default();
        assert!(!r.step(1));
        r.replace(1, (0..20).map(|i| hit(i, &format!("/f{i}"))).collect());
        assert!(r.step(1));
        assert_eq!(r.selected, 1);
        r.step(-5);
        assert_eq!(r.selected, 0);
        r.page(1, View::List);
        assert_eq!(r.selected, LIST_PAGE);
        r.page(1, View::Grid);
        assert_eq!(r.selected, 19);
        r.selected = 5;
        r.replace(2, vec![hit(9, "/x"), hit(5, "/f5")]);
        assert_eq!(r.selected, 1);
        r.replace(3, vec![hit(9, "/x")]);
        assert_eq!(r.selected, 0);
        assert_eq!(vertical_step(View::Grid), GRID_COLS as i64);
    }

    #[test]
    fn long_queries_scroll_to_keep_the_caret_visible() {
        assert_eq!(reveal_scroll(0., 50., 100., 300., 8.), 0.);
        assert_eq!(reveal_scroll(0., 600., 600., 300., 8.), 308.);
        assert_eq!(reveal_scroll(308., 590., 600., 300., 8.), 308.);
        assert_eq!(reveal_scroll(308., 200., 600., 300., 8.), 192.);
        assert_eq!(reveal_scroll(308., 0., 600., 300., 8.), 0.);
        assert_eq!(reveal_scroll(500., 600., 600., 300., 8.), 308.);
        assert_eq!(reveal_scroll(120., 40., 250., 300., 8.), 0.);
    }

    #[test]
    fn thumbs_apply_only_to_current_results() {
        let mut r = Results::default();
        r.replace(4, vec![hit(1, "/a"), hit(2, "/b")]);
        assert_eq!(r.set_thumb(3, 2, "/t.png"), None);
        assert_eq!(r.set_thumb(4, 7, "/t.png"), None);
        assert_eq!(r.set_thumb(4, 2, "/t.png"), Some(1));
        assert_eq!(r.hits[1].thumb.as_deref(), Some("/t.png"));
    }
}
