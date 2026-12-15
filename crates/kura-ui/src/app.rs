use crate::backend::{Backend, run_quiet, spawn_detached};
use crate::input::{Field, SearchText};
use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{
    AnyElement, App, Application, AssetSource, Bounds, ClickEvent, ClipboardItem, Context,
    CursorStyle, FocusHandle, FontWeight, HighlightStyle, Hsla, KeyDownEvent, MouseButton,
    MouseDownEvent, ObjectFit, ScrollStrategy, SharedString, StyledText, Subscription,
    TitlebarOptions, UnderlineStyle, UniformListScrollHandle, Window, WindowBackgroundAppearance,
    WindowBounds, WindowDecorations, WindowKind, WindowOptions, deferred, div, img, prelude::*, px,
    relative, rgb, size, svg, uniform_list,
};
use kura_ui::fmt;
use kura_ui::keys::{
    Action, FilterMenu, Key, KeyCtx, MenuAction, Mods, map_key, map_menu_key, menu_step,
};
use kura_ui::protocol::{Failure, Hit, Message, Request};
use kura_ui::state::{GRID_COLS, QueryState, Results, View, ViewChoice, auto_view};
use kura_ui::theme::{self, Colors, Mode};
use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::time::Duration;

const LIMIT: usize = 40;
const WIN_W: f32 = 880.;
const WIN_H: f32 = 560.;
const LIST_W: f32 = 372.;
const ROW_H: f32 = 52.;
const TILE_H: f32 = 172.;
const RADIUS: f32 = 16.;
const CAPTION: f32 = 11.;
const BODY: f32 = 13.;
const HEADING: f32 = 15.;
const DISPLAY: f32 = 18.;
const FLASH: Duration = Duration::from_millis(1800);
const SANS: &str = "Geist";
const MONO: &str = "Geist Mono";
const PLACEHOLDER: &str = "Search files, PDFs, screenshots, WhatsApp, Gmail…";

const HINTS: [(&str, &str); 9] = [
    ("↵", "Open"),
    ("⇧↵", "Folder"),
    ("Space", "Preview"),
    ("Tab", "Grid"),
    ("⌥T", "Filter"),
    ("⌃C", "Copy"),
    ("⌃D", "Dups"),
    ("⌃⌫", "Trash"),
    ("Esc", "Close"),
];

const TYPES: [(&str, &str); 6] = [
    ("PDF", "pdf"),
    ("Image", "image"),
    ("Screenshot", "screenshot"),
    ("Document", "document"),
    ("Video", "video"),
    ("Archive", "archive"),
];
const SOURCES: [(&str, &str); 4] = [
    ("WhatsApp", "whatsapp"),
    ("Gmail", "gmail"),
    ("GitHub", "github"),
    ("Telegram", "telegram"),
];
const WHEN: [(&str, &str, &str); 5] = [
    ("Today", "today", "date:today"),
    ("Yesterday", "yesterday", "date:yesterday"),
    ("Last week", "last week", "date:last-week"),
    ("Last month", "last month", "date:last-month"),
    ("Last year", "last year", "date:last-year"),
];

const ICON_SEARCH: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.5" stroke-linecap="round"><circle cx="7" cy="7" r="4.75"/><path d="M10.5 10.5 14 14"/></svg>"##;
const ICON_CLOSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.6" stroke-linecap="round"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7"/></svg>"##;
const ICON_PLUS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.6" stroke-linecap="round"><path d="M8 3.5v9M3.5 8h9"/></svg>"##;
const ICON_ALERT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.5" stroke-linecap="round"><circle cx="8" cy="8" r="6.25"/><path d="M8 4.75v3.75"/><circle cx="8" cy="11.1" r=".4" fill="#fff"/></svg>"##;

struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(match path {
            "search.svg" => Some(Cow::Borrowed(ICON_SEARCH.as_bytes())),
            "close.svg" => Some(Cow::Borrowed(ICON_CLOSE.as_bytes())),
            "plus.svg" => Some(Cow::Borrowed(ICON_PLUS.as_bytes())),
            "alert.svg" => Some(Cow::Borrowed(ICON_ALERT.as_bytes())),
            _ => None,
        })
    }

    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(vec![
            "search.svg".into(),
            "close.svg".into(),
            "plus.svg".into(),
            "alert.svg".into(),
        ])
    }
}

#[derive(Clone, Copy)]
struct Palette {
    surface: Hsla,
    card: Hsla,
    hairline: Hsla,
    raised: Hsla,
    raised_hi: Hsla,
    text: Hsla,
    dim: Hsla,
    faint: Hsla,
    accent: Hsla,
    accent_wash: Hsla,
    accent_ring: Hsla,
    text_selection: Hsla,
    scrim: Hsla,
    well: Hsla,
    skeleton: Hsla,
    danger: Hsla,
    danger_wash: Hsla,
    danger_ring: Hsla,
}

impl Palette {
    fn new(c: Colors) -> Palette {
        let h = |x: u32| -> Hsla { rgb(x).into() };
        let dark = c.mode == Mode::Dark;
        let fg = h(c.fg);
        let black = h(0);
        let accent = h(c.accent);
        let danger = h(c.danger);
        Palette {
            surface: h(c.bg).opacity(0.96),
            card: h(c.surface),
            hairline: h(c.border).opacity(if dark { 0.7 } else { 0.9 }),
            raised: fg.opacity(if dark { 0.05 } else { 0.04 }),
            raised_hi: fg.opacity(if dark { 0.09 } else { 0.07 }),
            text: fg,
            dim: h(c.fg_dim),
            faint: h(c.fg_dim).opacity(0.72),
            accent,
            accent_wash: h(c.selection),
            accent_ring: accent.opacity(0.6),
            text_selection: accent.opacity(0.3),
            scrim: black.opacity(if dark { 0.6 } else { 0.28 }),
            well: if dark {
                black.opacity(0.28)
            } else {
                fg.opacity(0.04)
            },
            skeleton: fg.opacity(if dark { 0.07 } else { 0.06 }),
            danger,
            danger_wash: danger.opacity(if dark { 0.12 } else { 0.08 }),
            danger_ring: danger.opacity(0.45),
        }
    }
}

fn menu_items(menu: FilterMenu) -> Vec<(&'static str, String, String)> {
    match menu {
        FilterMenu::Type => TYPES
            .iter()
            .map(|(l, k)| (*l, format!("type:{k}"), format!("kind:{k}")))
            .collect(),
        FilterMenu::Source => SOURCES
            .iter()
            .map(|(l, k)| (*l, format!("from:{k}"), format!("origin:{k}")))
            .collect(),
        FilterMenu::When => WHEN
            .iter()
            .map(|(l, r, id)| (*l, r.to_string(), id.to_string()))
            .collect(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Query,
    Action,
    Backend,
}

struct Banner {
    failure: Failure,
    source: Source,
}

fn meta_line(hit: &Hit, now: i64) -> String {
    let mut meta = Vec::with_capacity(3);
    if !hit.kind.is_empty() && hit.kind != "file" {
        meta.push(hit.kind.to_uppercase());
    }
    meta.push(fmt::human_size(hit.size));
    let age = fmt::relative_age(hit.mtime, now);
    if !age.is_empty() {
        meta.push(age);
    }
    meta.join("  ·  ")
}

fn badge_text(side: f32) -> f32 {
    if side >= 90. {
        DISPLAY
    } else if side >= 60. {
        HEADING
    } else {
        CAPTION
    }
}

pub struct Finder {
    pub focus: FocusHandle,
    pub field: Field,
    query: QueryState,
    results: Results,
    view_choice: ViewChoice,
    navigating: bool,
    quicklook: bool,
    menu: Option<(FilterMenu, usize)>,
    dups: Option<(String, Vec<String>)>,
    dup_req: u64,
    trashed: HashSet<String>,
    flash: Option<SharedString>,
    flash_gen: u64,
    banner: Option<Banner>,
    backend: Option<Backend>,
    ready: bool,
    answered: bool,
    scroll: UniformListScrollHandle,
    pal: Palette,
    home: String,
    closing: bool,
    was_active: bool,
    _activation: Option<Subscription>,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn colors() -> Colors {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    theme::resolve_colors(home.as_deref(), state.as_deref(), runtime.as_deref(), |p| {
        std::fs::read_to_string(p).ok()
    })
}

impl Finder {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Finder {
        let focus = cx.focus_handle();
        window.focus(&focus);
        let activation = cx.observe_window_activation(window, |this: &mut Finder, window, cx| {
            if window.is_window_active() {
                this.was_active = true;
            } else if this.was_active {
                this.close(window, cx);
            }
        });
        window.set_window_title("kura");
        let mut finder = Finder {
            focus,
            field: Field::default(),
            query: QueryState::default(),
            results: Results::default(),
            view_choice: ViewChoice::default(),
            navigating: false,
            quicklook: false,
            menu: None,
            dups: None,
            dup_req: 0,
            trashed: HashSet::new(),
            flash: None,
            flash_gen: 0,
            banner: None,
            backend: None,
            ready: false,
            answered: false,
            scroll: UniformListScrollHandle::new(),
            pal: Palette::new(colors()),
            home: std::env::var("HOME").unwrap_or_default(),
            closing: false,
            was_active: false,
            _activation: Some(activation),
        };
        finder.start_backend(cx);
        finder
    }

    fn start_backend(&mut self, cx: &mut Context<Self>) {
        match Backend::spawn() {
            Ok((backend, mut rx)) => {
                self.backend = Some(backend);
                cx.spawn(async move |this, cx| {
                    while let Some(msg) = rx.next().await {
                        if this
                            .update(cx, |this, cx| this.on_message(msg, cx))
                            .is_err()
                        {
                            return;
                        }
                    }
                    let _ = this.update(cx, |this, cx| {
                        this.backend = None;
                        let reported = this
                            .banner
                            .as_ref()
                            .is_some_and(|b| b.source == Source::Backend);
                        if !this.closing && !reported {
                            let failure = Failure::new(
                                "Kura stopped answering",
                                "Close and reopen to search again",
                            );
                            this.set_banner(failure, Source::Backend, cx);
                        }
                    });
                })
                .detach();
                self.send_query();
            }
            Err(e) => {
                let failure = Failure::new("Kura isn't installed", e.to_string());
                self.banner = Some(Banner {
                    failure,
                    source: Source::Backend,
                });
            }
        }
    }

    pub fn accepts_text(&self) -> bool {
        !self.quicklook && !self.closing
    }

    pub fn text_changed(&mut self, cx: &mut Context<Self>) {
        self.navigating = false;
        self.menu = None;
        self.send_query();
        cx.notify();
    }

    fn send(&mut self, req: &Request<'_>) {
        if let Some(b) = self.backend.as_mut() {
            b.send(&req.to_line());
        }
    }

    fn send_query(&mut self) {
        self.query.entry = self.field.text.clone();
        let (id, text) = self.query.begin_query();
        let removed = self.query.removed.clone();
        self.send(&Request::Query {
            id,
            text: &text,
            removed: &removed,
            limit: LIMIT,
        });
    }

    fn load_entry(&mut self, cursor: usize) {
        self.field.set(self.query.entry.clone(), cursor);
    }

    fn current_view(&self) -> View {
        self.view_choice
            .effective(auto_view(self.query.active_chips()))
    }

    fn on_message(&mut self, msg: Message, cx: &mut Context<Self>) {
        match msg {
            Message::Result {
                id,
                chips,
                mut hits,
                error,
            } => {
                if id != self.query.latest_id() {
                    return;
                }
                self.answered = true;
                match error {
                    Some(failure) => {
                        self.banner = Some(Banner {
                            failure,
                            source: Source::Query,
                        })
                    }
                    None => self.clear_banner(Source::Query),
                }
                let cursor = if self.field.marked.is_some() {
                    0
                } else {
                    self.field.cursor()
                };
                let fold = self.query.accept_chips(id, &chips, cursor);
                hits.retain(|h| !self.trashed.contains(&h.path));
                self.results.replace(id, hits);
                if let Some(fold) = fold {
                    self.field.set(fold.entry, fold.cursor);
                    self.send_query();
                }
                self.scroll_to_selected();
                cx.notify();
            }
            Message::Thumb { id, hit_id, file } => {
                if self.results.set_thumb(id, hit_id, &file).is_some() {
                    cx.notify();
                }
            }
            Message::Dups {
                id,
                path,
                paths,
                error,
            } => {
                if id == self.dup_req {
                    self.flash = None;
                    match error {
                        Some(failure) => self.set_banner(failure, Source::Action, cx),
                        None => self.dups = Some((path, paths)),
                    }
                    cx.notify();
                }
            }
            Message::Error { failure, fatal } => {
                let source = if fatal {
                    Source::Backend
                } else {
                    Source::Action
                };
                self.set_banner(failure, source, cx);
            }
            Message::Hello { .. } => {
                self.ready = true;
                cx.notify();
            }
            Message::Trashed { .. } => {}
        }
    }

    fn set_banner(&mut self, failure: Failure, source: Source, cx: &mut Context<Self>) {
        if self
            .banner
            .as_ref()
            .is_some_and(|b| b.source == Source::Backend)
            && source != Source::Backend
        {
            return;
        }
        self.banner = Some(Banner { failure, source });
        cx.notify();
    }

    fn clear_banner(&mut self, source: Source) {
        if self.banner.as_ref().is_some_and(|b| b.source == source) {
            self.banner = None;
        }
    }

    fn set_flash(&mut self, msg: &str, cx: &mut Context<Self>) {
        self.flash_gen += 1;
        let generation = self.flash_gen;
        self.flash = Some(SharedString::from(msg.to_string()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FLASH).await;
            let _ = this.update(cx, |this, cx| {
                if this.flash_gen == generation {
                    this.flash = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn scroll_to_selected(&self) {
        let row = match self.current_view() {
            View::List => self.results.selected,
            View::Grid => self.results.selected / GRID_COLS,
        };
        self.scroll.scroll_to_item(row, ScrollStrategy::Center);
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let ks = &ev.keystroke;
        let m = ks.modifiers;
        if m.platform || m.function {
            return;
        }
        let key = Key::from_name(&ks.key);
        let mods = Mods {
            ctrl: m.control,
            shift: m.shift,
            alt: m.alt,
        };
        if let Some((open, hi)) = self.menu
            && let Some(act) = map_menu_key(key, mods)
        {
            cx.stop_propagation();
            self.menu_key(open, hi, act, window, cx);
            return;
        }
        let ctx = KeyCtx {
            entry_empty: self.field.text.is_empty(),
            cursor_at_start: self.field.cursor() == 0,
            entry_has_selection: self.field.has_selection(),
            has_folded: !self.query.folded.is_empty(),
            quicklook: self.quicklook,
            navigating: self.navigating,
            view: self.current_view(),
        };
        if self.field.marked.is_none()
            && let Some(action) = map_key(key, mods, ctx)
        {
            if action.is_navigation() {
                self.navigating = true;
            }
            let was_open = self.menu.take().map(|(m, _)| m);
            cx.stop_propagation();
            if let Action::Filter(menu) = action {
                self.toggle_menu(menu, was_open, cx);
                return;
            }
            self.perform(action, ctx.view, window, cx);
            return;
        }
        if self.quicklook {
            cx.stop_propagation();
            return;
        }
        if self.edit(key, mods, cx) {
            cx.stop_propagation();
        }
    }

    fn toggle_menu(
        &mut self,
        menu: FilterMenu,
        was_open: Option<FilterMenu>,
        cx: &mut Context<Self>,
    ) {
        self.menu = (was_open != Some(menu) && !self.quicklook).then_some((menu, 0));
        cx.notify();
    }

    fn menu_key(
        &mut self,
        open: FilterMenu,
        hi: usize,
        act: MenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = menu_items(open);
        match act {
            MenuAction::Close => self.menu = None,
            MenuAction::Choose => {
                if let Some((_, raw, id)) = items.get(hi.min(items.len().saturating_sub(1))) {
                    let (raw, id) = (raw.clone(), id.clone());
                    self.add_filter(&raw, &id, window, cx);
                    return;
                }
            }
            MenuAction::Switch(d) => self.menu = Some((open.shift(d), 0)),
            step => self.menu = Some((open, menu_step(hi, items.len(), step))),
        }
        cx.notify();
    }

    fn edit(&mut self, key: Key, mods: Mods, cx: &mut Context<Self>) -> bool {
        if self.field.marked.is_some() {
            return false;
        }
        let f = &mut self.field;
        let changed = match (key, mods.ctrl) {
            (Key::Backspace, word) => f.backspace(word),
            (Key::Delete, _) => f.delete(),
            (Key::Left, _) => {
                f.left(mods.shift);
                false
            }
            (Key::Right, _) => {
                f.right(mods.shift);
                false
            }
            (Key::Home, _) => {
                f.home(mods.shift);
                false
            }
            (Key::End, _) => {
                f.end(mods.shift);
                false
            }
            (Key::Char('a'), true) => {
                f.select_all();
                false
            }
            (Key::Char('c'), true) => {
                if let Some(t) = f.selected_text() {
                    cx.write_to_clipboard(ClipboardItem::new_string(t.to_string()));
                }
                false
            }
            (Key::Char('x'), true) => match f.selected_text().map(str::to_string) {
                Some(t) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(t));
                    f.replace(None, "");
                    true
                }
                None => false,
            },
            (Key::Char('v'), true) => match cx.read_from_clipboard().and_then(|c| c.text()) {
                Some(t) => {
                    f.replace(None, &t);
                    true
                }
                None => false,
            },
            (Key::Char('u'), true) => {
                let c = f.cursor();
                f.sel = 0..c;
                f.replace(None, "");
                true
            }
            _ => return false,
        };
        if changed {
            self.text_changed(cx);
        } else {
            cx.notify();
        }
        true
    }

    fn perform(&mut self, action: Action, view: View, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            Action::Move(d) => self.select_with(|r| r.step(d), cx),
            Action::Page(d) => self.select_with(|r| r.page(d, view), cx),
            Action::ToggleView => {
                let auto = auto_view(self.query.active_chips());
                self.view_choice.toggle(auto);
                self.scroll_to_selected();
                cx.notify();
            }
            Action::QuickLook => {
                if self.results.current().is_some() {
                    self.quicklook = true;
                    self.menu = None;
                    cx.notify();
                }
            }
            Action::CloseQuickLook => {
                self.quicklook = false;
                cx.notify();
            }
            Action::Open => self.open_selected(window, cx),
            Action::Reveal => self.reveal(window, cx),
            Action::CopyUri => self.copy(true, cx),
            Action::CopyPath => self.copy(false, cx),
            Action::Trash => self.trash(cx),
            Action::Dups => self.request_dups(cx),
            Action::ClearSearch => {
                self.clear_banner(Source::Action);
                self.query.clear();
                self.field.set(String::new(), 0);
                self.dups = None;
                self.navigating = false;
                self.send_query();
                cx.notify();
            }
            Action::Close => self.close(window, cx),
            Action::Unfold => {
                if let Some(cursor) = self.query.unfold_last() {
                    self.load_entry(cursor);
                    self.send_query();
                    cx.notify();
                }
            }
            Action::Filter(menu) => self.toggle_menu(menu, None, cx),
        }
    }

    fn select_with(&mut self, f: impl FnOnce(&mut Results) -> bool, cx: &mut Context<Self>) {
        if f(&mut self.results) {
            self.scroll_to_selected();
            cx.notify();
        }
    }

    fn select_index(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.results.hits.len() {
            self.results.selected = i;
            self.navigating = true;
            cx.notify();
        }
    }

    fn add_filter(&mut self, raw: &str, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.query.entry = self.field.text.clone();
        let cursor = self.query.add_filter(raw, id);
        self.load_entry(cursor);
        self.menu = None;
        self.navigating = false;
        self.send_query();
        window.focus(&self.focus);
        cx.notify();
    }

    fn remove_chip(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.query.remove_chip(id);
        self.send_query();
        window.focus(&self.focus);
        cx.notify();
    }

    fn selected_hit(&self) -> Option<Hit> {
        self.results.current().cloned()
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.selected_hit() else {
            return;
        };
        self.send(&Request::Opened { path: &hit.path });
        spawn_detached(OsStr::new("xdg-open"), &[OsStr::new(&hit.path)]);
        self.close(window, cx);
    }

    fn reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.selected_hit() else {
            return;
        };
        let uri = fmt::file_uri(&hit.path);
        let parent = fmt::parent_dir(&hit.path);
        const SCRIPT: &str = "dbus-send --session --print-reply --dest=org.freedesktop.FileManager1 \
            /org/freedesktop/FileManager1 org.freedesktop.FileManager1.ShowItems \"array:string:$1\" string: \
            >/dev/null 2>&1 || exec xdg-open \"$2\"";
        spawn_detached(
            OsStr::new("sh"),
            &[
                OsStr::new("-c"),
                OsStr::new(SCRIPT),
                OsStr::new("sh"),
                OsStr::new(&uri),
                OsStr::new(&parent),
            ],
        );
        self.close(window, cx);
    }

    fn copy(&mut self, as_uri: bool, cx: &mut Context<Self>) {
        let Some(hit) = self.selected_hit() else {
            return;
        };
        let payload = if as_uri {
            fmt::file_uri(&hit.path)
        } else {
            hit.path.clone()
        };
        let mut args: Vec<&OsStr> = Vec::with_capacity(4);
        if as_uri {
            args.extend([OsStr::new("--type"), OsStr::new("text/uri-list")]);
        }
        args.extend([OsStr::new("--"), OsStr::new(&payload)]);
        if !spawn_detached(OsStr::new("wl-copy"), &args) {
            cx.write_to_clipboard(ClipboardItem::new_string(payload));
        }
        self.set_flash(if as_uri { "Copied file" } else { "Copied path" }, cx);
    }

    fn trash(&mut self, cx: &mut Context<Self>) {
        let Some(hit) = self.selected_hit() else {
            return;
        };
        let path = hit.path.clone();
        let task = cx.background_executor().spawn(async move {
            run_quiet(
                "gio",
                &[OsStr::new("trash"), OsStr::new("--"), OsStr::new(&path)],
            )
        });
        cx.spawn(async move |this, cx| {
            let ok = task.await;
            let _ = this.update(cx, |this, cx| {
                if ok {
                    this.clear_banner(Source::Action);
                    this.trashed.insert(hit.path.clone());
                    this.send(&Request::Trash { path: &hit.path });
                    this.results.hits.retain(|h| h.path != hit.path);
                    this.results.selected = this
                        .results
                        .selected
                        .min(this.results.hits.len().saturating_sub(1));
                    this.set_flash(
                        &format!("Moved {} to Trash", fmt::clean_line(&hit.name)),
                        cx,
                    );
                    this.send_query();
                } else {
                    let failure = Failure::new(
                        format!("Couldn't move {} to Trash", fmt::clean_line(&hit.name)),
                        "The file may be read-only or on a drive without a Trash folder",
                    );
                    this.set_banner(failure, Source::Action, cx);
                }
            });
        })
        .detach();
    }

    fn request_dups(&mut self, cx: &mut Context<Self>) {
        let Some(hit) = self.selected_hit() else {
            return;
        };
        self.dup_req += 1;
        let id = self.dup_req;
        self.send(&Request::Dups {
            id,
            path: &hit.path,
        });
        self.set_flash("Looking for copies…", cx);
    }

    fn open_origin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self
            .results
            .current()
            .and_then(|h| h.origin.as_ref())
            .and_then(|o| o.url.as_deref())
            .and_then(fmt::safe_web_url)
            .map(str::to_string);
        if let Some(url) = url {
            spawn_detached(OsStr::new("xdg-open"), &[OsStr::new(&url)]);
            self.close(window, cx);
        }
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        crate::release_socket();
        window.remove_window();
        let backend = self.backend.take();
        cx.spawn(async move |_, cx| {
            if let Some(b) = backend {
                cx.background_executor()
                    .spawn(async move { b.shutdown() })
                    .await;
            }
            let _ = cx.update(|cx| cx.quit());
        })
        .detach();
    }

    fn highlighted(&self, text: &str, ranges: &[[usize; 2]]) -> StyledText {
        let style = HighlightStyle {
            color: Some(self.pal.accent),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let text = fmt::clean_line(text);
        let spans = fmt::highlight_ranges(&text, ranges);
        StyledText::new(text).with_highlights(spans.into_iter().map(|r| (r, style)))
    }

    fn name_ranges(hit: &Hit) -> &[[usize; 2]] {
        if hit.match_info.field == "name" {
            &hit.match_info.ranges
        } else {
            &[]
        }
    }

    fn badge(&self, kind: &str, side: f32) -> AnyElement {
        div()
            .flex_none()
            .size(px(side))
            .rounded(px(side * 0.24))
            .bg(self.pal.raised)
            .border_1()
            .border_color(self.pal.hairline)
            .flex()
            .items_center()
            .justify_center()
            .font_family(MONO)
            .text_size(px(badge_text(side)))
            .font_weight(FontWeight::MEDIUM)
            .text_color(self.pal.dim)
            .child(fmt::kind_badge(kind))
            .into_any_element()
    }

    fn art(&self, hit: &Hit, side: f32, full: bool) -> AnyElement {
        let source: Option<PathBuf> = if full && fmt::is_visual(&hit.kind) {
            Some(PathBuf::from(&hit.path))
        } else {
            hit.thumb.as_ref().map(PathBuf::from)
        };
        let Some(source) = source else {
            return self.badge(&hit.kind, side);
        };
        let kind = hit.kind.clone();
        let pal = self.pal;
        img(source)
            .size_full()
            .object_fit(if full {
                ObjectFit::Contain
            } else {
                ObjectFit::Cover
            })
            .with_fallback(move || fallback_badge(pal, &kind, side))
            .into_any_element()
    }

    fn render_search(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal;
        let chips: Vec<(String, String)> = self
            .query
            .folded
            .iter()
            .map(|c| (c.id.clone(), fmt::clean_line(&c.label)))
            .collect();
        let placeholder = if chips.is_empty() { PLACEHOLDER } else { "" };
        let count = match self.results.hits.len() {
            0 => String::new(),
            1 => "1 file".into(),
            n if n >= LIMIT => format!("top {n}"),
            n => format!("{n} files"),
        };
        div()
            .flex_none()
            .h(px(58.))
            .px(px(18.))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                svg()
                    .path("search.svg")
                    .size(px(17.))
                    .flex_none()
                    .text_color(pal.dim),
            )
            .children(chips.into_iter().map(|(id, label)| {
                let remove = id.clone();
                div()
                    .id(SharedString::from(format!("chip-{id}")))
                    .flex_none()
                    .max_w(px(200.))
                    .h(px(26.))
                    .pl(px(10.))
                    .pr(px(4.))
                    .rounded(px(8.))
                    .bg(pal.raised_hi)
                    .border_1()
                    .border_color(pal.hairline)
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(BODY))
                    .font_weight(FontWeight::MEDIUM)
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(label),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("chip-x-{id}")))
                            .flex_none()
                            .size(px(18.))
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(pal.raised_hi))
                            .child(svg().path("close.svg").size(px(11.)).text_color(pal.dim))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.remove_chip(&remove, window, cx);
                            })),
                    )
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(40.))
                    .cursor(CursorStyle::IBeam)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            let at = this.field.index_for_point(ev.position);
                            if ev.modifiers.shift {
                                this.field.select_to(at);
                            } else {
                                this.field.move_to(at);
                            }
                            this.navigating = false;
                            window.focus(&this.focus);
                            cx.notify();
                        }),
                    )
                    .text_size(px(DISPLAY))
                    .line_height(px(24.))
                    .overflow_hidden()
                    .child(SearchText {
                        view: cx.entity(),
                        placeholder: placeholder.into(),
                        text_color: pal.text,
                        placeholder_color: pal.faint,
                        caret: pal.accent,
                        selection: pal.text_selection,
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(MONO)
                    .text_size(px(CAPTION))
                    .text_color(pal.faint)
                    .child(count),
            )
    }

    fn filter_label(&self, menu: FilterMenu) -> StyledText {
        let underline = HighlightStyle {
            underline: Some(UnderlineStyle {
                color: None,
                thickness: px(1.),
                wavy: false,
            }),
            ..Default::default()
        };
        StyledText::new(menu.label()).with_highlights([(0..1, underline)])
    }

    fn render_filters(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal;
        let live: Vec<String> = self
            .query
            .live
            .iter()
            .map(|c| fmt::clean_line(&c.label))
            .collect();
        let open = self.menu;
        div()
            .flex_none()
            .h(px(36.))
            .px(px(16.))
            .flex()
            .items_center()
            .gap(px(6.))
            .children(FilterMenu::ALL.into_iter().map(|menu| {
                let highlight = open.filter(|(m, _)| *m == menu).map(|(_, hi)| hi);
                let active = highlight.is_some();
                div()
                    .relative()
                    .flex_none()
                    .child(
                        div()
                            .id(SharedString::from(format!("add-{}", menu.label())))
                            .h(px(24.))
                            .px(px(9.))
                            .rounded(px(12.))
                            .border_1()
                            .border_color(if active {
                                pal.accent_ring
                            } else {
                                pal.hairline
                            })
                            .when(active, |d| d.bg(pal.accent_wash))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .text_size(px(CAPTION))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if active { pal.text } else { pal.dim })
                            .cursor_pointer()
                            .hover(|s| s.bg(pal.raised).text_color(pal.text))
                            .child(svg().path("plus.svg").size(px(10.)).text_color(pal.dim))
                            .child(self.filter_label(menu))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                let was_open = this.menu.take().map(|(m, _)| m);
                                this.toggle_menu(menu, was_open, cx);
                                window.focus(&this.focus);
                                cx.stop_propagation();
                            })),
                    )
                    .when_some(highlight, |d, hi| {
                        d.child(
                            div()
                                .absolute()
                                .top(px(28.))
                                .left_0()
                                .child(deferred(self.render_menu(menu, hi, cx)).with_priority(1)),
                        )
                    })
            }))
            .when(!live.is_empty(), |d| {
                d.child(div().w(px(1.)).h(px(14.)).mx(px(4.)).bg(pal.hairline))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .gap(px(6.))
                    .overflow_hidden()
                    .children(live.into_iter().map(|label| {
                        div()
                            .flex_none()
                            .h(px(24.))
                            .px(px(9.))
                            .rounded(px(12.))
                            .border_1()
                            .border_color(pal.hairline)
                            .border_dashed()
                            .flex()
                            .items_center()
                            .text_size(px(CAPTION))
                            .text_color(pal.dim)
                            .child(label)
                    })),
            )
    }

    fn render_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pal = self.pal;
        let banner = self.banner.as_ref()?;
        let message = fmt::clean_line(&banner.failure.message);
        let detail = fmt::clean_line(&banner.failure.detail);
        Some(
            div()
                .id("banner")
                .flex_none()
                .mx(px(12.))
                .mb(px(8.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(10.))
                .bg(pal.danger_wash)
                .border_1()
                .border_color(pal.danger_ring)
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    svg()
                        .path("alert.svg")
                        .size(px(15.))
                        .flex_none()
                        .text_color(pal.danger),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(
                            div()
                                .text_size(px(BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text)
                                .child(message),
                        )
                        .when(!detail.is_empty(), |d| {
                            d.child(
                                div()
                                    .font_family(MONO)
                                    .text_size(px(CAPTION))
                                    .text_color(pal.dim)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(detail),
                            )
                        }),
                )
                .child(
                    div()
                        .id("banner-dismiss")
                        .flex_none()
                        .size(px(22.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(pal.raised_hi))
                        .child(svg().path("close.svg").size(px(11.)).text_color(pal.dim))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.banner = None;
                            window.focus(&this.focus);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.results.hits.len();
        uniform_list(
            "results",
            count,
            cx.processor(
                |this: &mut Finder, range: std::ops::Range<usize>, _window, cx| {
                    let now = now();
                    range
                        .map(|i| this.render_row(i, now, cx))
                        .collect::<Vec<_>>()
                },
            ),
        )
        .track_scroll(self.scroll.clone())
        .size_full()
        .py(px(6.))
        .into_any_element()
    }

    fn render_row(&self, i: usize, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.pal;
        let hit = &self.results.hits[i];
        let selected = i == self.results.selected;
        let folder = fmt::clean_line(&fmt::tilde(&fmt::parent_dir(&hit.path), &self.home));
        let age = fmt::relative_age(hit.mtime, now);
        div()
            .id(("row", i))
            .h(px(ROW_H))
            .px(px(8.))
            .child(
                div()
                    .size_full()
                    .px(px(8.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(if selected {
                        pal.accent_ring
                    } else {
                        gpui::transparent_black()
                    })
                    .when(selected, |d| d.bg(pal.accent_wash))
                    .when(!selected, |d| d.hover(|s| s.bg(pal.raised)))
                    .flex()
                    .items_center()
                    .gap(px(11.))
                    .child(
                        div()
                            .flex_none()
                            .size(px(34.))
                            .rounded(px(8.))
                            .overflow_hidden()
                            .child(self.art(hit, 34., false)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(self.highlighted(&hit.name, Self::name_ranges(hit))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .font_family(MONO)
                                    .text_size(px(CAPTION))
                                    .text_color(pal.faint)
                                    .whitespace_nowrap()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .child(folder),
                                    )
                                    .when(!age.is_empty(), |d| {
                                        d.child(div().flex_none().child(age))
                                    }),
                            ),
                    ),
            )
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                this.select_index(i, cx);
                if ev.click_count() >= 2 {
                    this.open_selected(window, cx);
                }
            }))
            .into_any_element()
    }

    fn render_grid(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.results.hits.len().div_ceil(GRID_COLS);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().flex_1().min_h_0().child(
                    uniform_list(
                        "grid",
                        rows,
                        cx.processor(
                            |this: &mut Finder, range: std::ops::Range<usize>, _window, cx| {
                                range
                                    .map(|r| this.render_grid_row(r, cx))
                                    .collect::<Vec<_>>()
                            },
                        ),
                    )
                    .track_scroll(self.scroll.clone())
                    .size_full()
                    .px(px(13.))
                    .py(px(8.)),
                ),
            )
            .children(self.render_grid_detail(cx))
            .into_any_element()
    }

    fn render_grid_detail(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pal = self.pal;
        let hit = self.results.current()?;
        let folder = fmt::clean_line(&fmt::tilde(&fmt::parent_dir(&hit.path), &self.home));
        Some(
            div()
                .flex_none()
                .h(px(40.))
                .px(px(18.))
                .border_t_1()
                .border_color(pal.hairline)
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_baseline()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_none()
                                .max_w(relative(0.5))
                                .text_size(px(BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(self.highlighted(&hit.name, Self::name_ranges(hit))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(MONO)
                                .text_size(px(CAPTION))
                                .text_color(pal.faint)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(format!("{}  ·  {folder}", meta_line(hit, now()))),
                        ),
                )
                .child(
                    div()
                        .id("grid-preview")
                        .flex_none()
                        .h(px(24.))
                        .px(px(9.))
                        .rounded(px(12.))
                        .border_1()
                        .border_color(pal.hairline)
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(CAPTION))
                        .text_color(pal.dim)
                        .cursor_pointer()
                        .hover(|s| s.bg(pal.raised).text_color(pal.text))
                        .child(div().font_family(MONO).child("Space"))
                        .child("Preview")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.quicklook = true;
                            this.menu = None;
                            window.focus(&this.focus);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_grid_row(&self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.pal;
        let start = row * GRID_COLS;
        let end = (start + GRID_COLS).min(self.results.hits.len());
        div()
            .h(px(TILE_H))
            .w_full()
            .flex()
            .children((start..end).map(|i| {
                let hit = &self.results.hits[i];
                let selected = i == self.results.selected;
                div()
                    .flex_none()
                    .w(relative(1. / GRID_COLS as f32))
                    .h_full()
                    .p(px(5.))
                    .child(
                        div()
                            .id(("tile", i))
                            .size_full()
                            .p(px(5.))
                            .rounded(px(12.))
                            .border_1()
                            .border_color(if selected {
                                pal.accent_ring
                            } else {
                                pal.hairline
                            })
                            .bg(if selected {
                                pal.accent_wash
                            } else {
                                pal.raised
                            })
                            .when(!selected, |d| d.hover(|s| s.bg(pal.raised_hi)))
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .rounded(px(8.))
                                    .overflow_hidden()
                                    .bg(pal.well)
                                    .child(
                                        div()
                                            .absolute()
                                            .inset_0()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(self.art(hit, 44., false)),
                                    ),
                            )
                            .child(
                                div()
                                    .px(px(3.))
                                    .text_size(px(CAPTION))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if selected { pal.text } else { pal.dim })
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(self.highlighted(&hit.name, Self::name_ranges(hit))),
                            )
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                this.select_index(i, cx);
                                if ev.click_count() >= 2 {
                                    this.open_selected(window, cx);
                                }
                            })),
                    )
            }))
            .into_any_element()
    }

    fn render_preview(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.pal;
        let Some(hit) = self.results.current() else {
            return div().flex_1().into_any_element();
        };
        let meta = meta_line(hit, now());
        let origin = hit.origin.as_ref().filter(|o| !o.label.is_empty());
        let linked = origin
            .and_then(|o| o.url.as_deref())
            .and_then(fmt::safe_web_url)
            .is_some();
        let snippet = hit.snippet.trim();
        let body_ranges: &[[usize; 2]] =
            if hit.match_info.field == "body" && snippet.len() == hit.snippet.len() {
                &hit.match_info.ranges
            } else {
                &[]
            };
        let dups = self
            .dups
            .as_ref()
            .filter(|(p, _)| *p == hit.path)
            .map(|(_, paths)| {
                paths
                    .iter()
                    .filter(|p| **p != hit.path)
                    .map(|p| fmt::tilde(p, &self.home))
                    .collect::<Vec<_>>()
            });

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .p(px(18.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex_none()
                    .h(px(210.))
                    .rounded(px(12.))
                    .overflow_hidden()
                    .bg(pal.well)
                    .border_1()
                    .border_color(pal.hairline)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(self.art(hit, 64., hit.thumb.is_some() || fmt::is_visual(&hit.kind))),
            )
            .child(
                div()
                    .text_size(px(HEADING))
                    .line_height(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text)
                    .line_clamp(2)
                    .child(self.highlighted(&hit.name, Self::name_ranges(hit))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(
                        div()
                            .font_family(MONO)
                            .text_size(px(CAPTION))
                            .text_color(pal.dim)
                            .child(meta),
                    )
                    .when_some(origin, |d, o| {
                        d.child(
                            div()
                                .id("origin")
                                .h(px(20.))
                                .px(px(8.))
                                .rounded(px(10.))
                                .border_1()
                                .border_color(pal.hairline)
                                .bg(pal.raised)
                                .flex()
                                .items_center()
                                .text_size(px(CAPTION))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.dim)
                                .child(format!("from {}", fmt::clean_line(&o.label)))
                                .when(linked, |d| {
                                    d.cursor_pointer()
                                        .hover(|s| {
                                            s.text_color(pal.text).border_color(pal.accent_ring)
                                        })
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, window, cx| {
                                                this.open_origin(window, cx);
                                            },
                                        ))
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .font_family(MONO)
                    .text_size(px(CAPTION))
                    .text_color(pal.faint)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(fmt::clean_line(&fmt::tilde(
                        &fmt::parent_dir(&hit.path),
                        &self.home,
                    ))),
            )
            .when(!snippet.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(BODY))
                        .line_height(px(19.))
                        .text_color(pal.dim)
                        .line_clamp(4)
                        .child(self.highlighted(snippet, body_ranges)),
                )
            })
            .when_some(dups, |d, others| {
                let head = match others.len() {
                    0 => "No duplicates".to_string(),
                    1 => "1 copy".to_string(),
                    n => format!("{n} copies"),
                };
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .pt(px(4.))
                        .child(
                            div()
                                .text_size(px(CAPTION))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text)
                                .child(head),
                        )
                        .children(others.into_iter().take(5).map(|p| {
                            div()
                                .font_family(MONO)
                                .text_size(px(CAPTION))
                                .text_color(pal.faint)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(fmt::clean_line(&p))
                        })),
                )
            })
            .into_any_element()
    }

    fn render_skeleton(&self) -> AnyElement {
        let pal = self.pal;
        let bar = move |w: f32, h: f32| {
            div()
                .w(relative(w))
                .h(px(h))
                .rounded(px(h / 2.))
                .bg(pal.skeleton)
        };
        const WIDTHS: [f32; 7] = [0.72, 0.55, 0.64, 0.48, 0.7, 0.58, 0.5];
        div()
            .size_full()
            .flex()
            .child(
                div()
                    .flex_none()
                    .w(px(LIST_W))
                    .h_full()
                    .py(px(6.))
                    .border_r_1()
                    .border_color(pal.hairline)
                    .children(WIDTHS.iter().map(move |w| {
                        div()
                            .h(px(ROW_H))
                            .px(px(17.))
                            .flex()
                            .items_center()
                            .gap(px(11.))
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(34.))
                                    .rounded(px(8.))
                                    .bg(pal.skeleton),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(7.))
                                    .child(bar(*w, 10.))
                                    .child(bar(w * 0.6, 8.)),
                            )
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .p(px(18.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_none()
                            .h(px(210.))
                            .rounded(px(12.))
                            .bg(pal.skeleton),
                    )
                    .child(bar(0.62, 14.))
                    .child(bar(0.38, 10.))
                    .child(bar(0.5, 10.)),
            )
            .into_any_element()
    }

    fn render_empty(&self) -> AnyElement {
        let pal = self.pal;
        let (title, sub) = if self.banner.is_some() {
            (
                "Results unavailable",
                "The message above says what went wrong",
            )
        } else if self.query.is_blank() {
            (
                "Nothing indexed yet",
                "Run kura index, then search by name, type, source or date",
            )
        } else {
            ("No files match", "Try fewer words, or remove a filter")
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(HEADING))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.dim)
                    .child(title),
            )
            .child(div().text_size(px(BODY)).text_color(pal.faint).child(sub))
            .into_any_element()
    }

    fn render_footer(&self) -> impl IntoElement {
        let pal = self.pal;
        let view = self.current_view();
        div()
            .flex_none()
            .h(px(34.))
            .px(px(16.))
            .border_t_1()
            .border_color(pal.hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .text_size(px(CAPTION))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .children(HINTS.iter().map(|(k, label)| {
                        let label = if *k == "Tab" && view == View::Grid {
                            "List"
                        } else {
                            label
                        };
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                div()
                                    .px(px(5.))
                                    .h(px(17.))
                                    .rounded(px(4.))
                                    .bg(pal.raised)
                                    .flex()
                                    .items_center()
                                    .font_family(MONO)
                                    .text_size(px(CAPTION))
                                    .text_color(pal.dim)
                                    .child(*k),
                            )
                            .child(div().text_color(pal.faint).child(label))
                    })),
            )
            .when_some(self.flash.clone(), |d, msg| {
                d.child(div().flex_none().text_color(pal.text).child(msg))
            })
    }

    fn render_menu(
        &self,
        menu: FilterMenu,
        highlight: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = self.pal;
        div()
            .id("menu")
            .occlude()
            .min_w(px(176.))
            .p(px(5.))
            .rounded(px(12.))
            .bg(pal.card)
            .border_1()
            .border_color(pal.hairline)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(1.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(
                menu_items(menu)
                    .into_iter()
                    .enumerate()
                    .map(|(i, (label, raw, id))| {
                        let lit = i == highlight;
                        div()
                            .id(SharedString::from(format!("menu-{id}")))
                            .h(px(28.))
                            .px(px(10.))
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .text_size(px(BODY))
                            .text_color(pal.text)
                            .cursor_pointer()
                            .when(lit, |d| d.bg(pal.accent_wash))
                            .child(label)
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered
                                    && let Some((m, hi)) = this.menu.as_mut()
                                    && *m == menu
                                    && *hi != i
                                {
                                    *hi = i;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.add_filter(&raw, &id, window, cx);
                            }))
                    }),
            )
            .into_any_element()
    }

    fn render_quicklook(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.pal;
        let Some(hit) = self.results.current() else {
            return div().into_any_element();
        };
        let has_art = hit.thumb.is_some() || fmt::is_visual(&hit.kind);
        let snippet = hit.snippet.trim();
        div()
            .id("quicklook")
            .absolute()
            .inset_0()
            .bg(pal.scrim)
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.quicklook = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(WIN_W * 0.78))
                    .h(px(WIN_H * 0.82))
                    .p(px(14.))
                    .rounded(px(14.))
                    .bg(pal.card)
                    .border_1()
                    .border_color(pal.hairline)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .rounded(px(10.))
                            .overflow_hidden()
                            .bg(pal.well)
                            .flex()
                            .items_center()
                            .justify_center()
                            .map(|d| {
                                if has_art {
                                    d.child(self.art(hit, 96., true))
                                } else if !snippet.is_empty() {
                                    d.items_start().justify_start().p(px(16.)).child(
                                        div()
                                            .font_family(MONO)
                                            .text_size(px(BODY))
                                            .line_height(px(19.))
                                            .text_color(pal.dim)
                                            .child(
                                                snippet
                                                    .chars()
                                                    .filter(|c| !c.is_control() || *c == '\n')
                                                    .collect::<String>(),
                                            ),
                                    )
                                } else {
                                    d.child(self.badge(&hit.kind, 96.))
                                }
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(fmt::clean_line(&hit.name)),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .font_family(MONO)
                                    .text_size(px(CAPTION))
                                    .text_color(pal.faint)
                                    .child(format!("{}  ·  Space to close", meta_line(hit, now()))),
                            ),
                    ),
            )
            .into_any_element()
    }
}

fn fallback_badge(pal: Palette, kind: &str, side: f32) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .size(px(side))
                .rounded(px(side * 0.24))
                .bg(pal.raised)
                .flex()
                .items_center()
                .justify_center()
                .font_family(MONO)
                .text_size(px(badge_text(side)))
                .text_color(pal.dim)
                .child(fmt::kind_badge(kind)),
        )
        .into_any_element()
}

impl gpui::Focusable for Finder {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl gpui::Render for Finder {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal;
        let view = self.current_view();
        let has_hits = !self.results.hits.is_empty();
        let loading = self.backend.is_some() && !self.answered && self.banner.is_none();
        let body = if loading {
            self.render_skeleton()
        } else if !has_hits {
            self.render_empty()
        } else if view == View::Grid {
            self.render_grid(cx)
        } else {
            div()
                .size_full()
                .flex()
                .child(
                    div()
                        .flex_none()
                        .w(px(LIST_W))
                        .h_full()
                        .border_r_1()
                        .border_color(pal.hairline)
                        .child(self.render_list(cx)),
                )
                .child(self.render_preview(cx))
                .into_any_element()
        };
        let banner = self.render_banner(cx);
        let quicklook = self.quicklook.then(|| self.render_quicklook(cx));

        div()
            .id("kura")
            .key_context("Kura")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::on_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus);
                    if this.menu.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .relative()
            .size_full()
            .font_family(SANS)
            .text_size(px(BODY))
            .text_color(pal.text)
            .bg(pal.surface)
            .rounded(px(RADIUS))
            .border_1()
            .border_color(pal.hairline)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(self.render_search(cx))
            .child(self.render_filters(cx))
            .children(banner)
            .child(div().flex_none().h(px(1.)).bg(pal.hairline))
            .child(div().flex_1().min_h_0().child(body))
            .child(self.render_footer())
            .children(quicklook)
    }
}

pub fn run(mut toggles: UnboundedReceiver<()>) {
    Application::new()
        .with_assets(Icons)
        .run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(WIN_W), px(WIN_H)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("kura".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                focus: true,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                app_id: Some("kura".into()),
                window_min_size: Some(size(px(WIN_W), px(WIN_H))),
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            };
            let Ok(handle) =
                cx.open_window(options, |window, cx| cx.new(|cx| Finder::new(window, cx)))
            else {
                cx.quit();
                return;
            };
            cx.activate(true);
            cx.spawn(async move |cx| {
                if toggles.next().await.is_some() {
                    let _ = handle.update(cx, |finder, window, cx| finder.close(window, cx));
                }
            })
            .detach();
        });
}
