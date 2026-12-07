use crate::backend::{Backend, spawn_detached};
use gtk4::{self as gtk, gdk, gio, glib, graphene, pango, prelude::*};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use kura_ui::fmt;
use kura_ui::keys::{Action, Key, KeyCtx, Mods, map_key};
use kura_ui::launch::find_on_path;
use kura_ui::protocol::{Hit, Message, Request, parse_line};
use kura_ui::state::{GRID_COLS, QueryState, Results, View, ViewChoice, auto_view};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CSS: &str = include_str!("style.css");
const ACCENT: &str = "#a9bcff";
const LIMIT: usize = 40;
const PANEL_W: i32 = 880;
const BODY_H: i32 = 420;
const LIST_W: i32 = 372;
const TOP_GAP: i32 = 132;
const PLACEHOLDER: &str = "Search files, PDFs, screenshots, WhatsApp, Gmail…";
const FLASH: Duration = Duration::from_millis(1800);

const HINTS: [(&str, &str); 8] = [
    ("↵", "Open"),
    ("⇧↵", "Folder"),
    ("Space", "Preview"),
    ("Tab", "Grid"),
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
const SOURCES: [(&str, &str); 4] = [("WhatsApp", "whatsapp"), ("Gmail", "gmail"), ("GitHub", "github"), ("Telegram", "telegram")];
const WHEN: [(&str, &str, &str); 5] = [
    ("Today", "today", "date:today"),
    ("Yesterday", "yesterday", "date:yesterday"),
    ("Last week", "last week", "date:last-week"),
    ("Last month", "last month", "date:last-month"),
    ("Last year", "last year", "date:last-year"),
];

struct Art {
    root: gtk::Overlay,
    base: gtk::Box,
    icon: gtk::Image,
    pic: gtk::Picture,
}

impl Art {
    fn new(class: &str, w: i32, h: i32, icon_px: i32, fit: gtk::ContentFit) -> Art {
        let base = gtk::Box::new(gtk::Orientation::Vertical, 0);
        base.set_size_request(w, h);
        let icon = gtk::Image::new();
        icon.set_pixel_size(icon_px);
        icon.add_css_class("glyph");
        icon.set_vexpand(true);
        icon.set_valign(gtk::Align::Center);
        base.append(&icon);
        let pic = gtk::Picture::new();
        pic.set_content_fit(fit);
        pic.set_can_shrink(true);
        pic.set_visible(false);
        let root = gtk::Overlay::new();
        root.set_child(Some(&base));
        root.add_overlay(&pic);
        root.add_css_class(class);
        root.set_overflow(gtk::Overflow::Hidden);
        Art { root, base, icon, pic }
    }

    fn show_icon(&self, name: &str) {
        self.icon.set_icon_name(Some(name));
        self.icon.set_visible(true);
        self.pic.set_visible(false);
        self.pic.set_paintable(None::<&gdk::Paintable>);
    }

    fn show(&self, tex: &gdk::Texture) {
        self.pic.set_paintable(Some(tex));
        self.pic.set_visible(true);
        self.icon.set_visible(false);
    }
}

struct Tile {
    root: gtk::Box,
    art: Art,
}

struct Preview {
    pane: gtk::ScrolledWindow,
    content: gtk::Box,
    placeholder: gtk::Label,
    art: Art,
    title: gtk::Label,
    meta: gtk::Label,
    origin: gtk::Button,
    origin_icon: gtk::Image,
    origin_label: gtk::Label,
    folder: gtk::Label,
    snippet: gtk::Label,
    dups: gtk::Box,
}

struct QuickLook {
    scrim: gtk::Box,
    card: gtk::Box,
    art: Art,
    text_scroll: gtk::ScrolledWindow,
    text: gtk::Label,
    title: gtk::Label,
}

struct Widgets {
    window: gtk::ApplicationWindow,
    root: gtk::Overlay,
    panel: gtk::Box,
    text: gtk::Text,
    chips: gtk::Box,
    menus: Vec<gtk::MenuButton>,
    stack: gtk::Stack,
    scroller: gtk::ScrolledWindow,
    list: gtk::Box,
    grid: gtk::Grid,
    empty_title: gtk::Label,
    empty_sub: gtk::Label,
    preview: Preview,
    status: gtk::Label,
    view_hint: gtk::Label,
    ql: QuickLook,
}

pub struct App {
    w: Widgets,
    application: gtk::Application,
    query: RefCell<QueryState>,
    results: RefCell<Results>,
    view: Cell<ViewChoice>,
    navigating: Cell<bool>,
    quicklook: Cell<bool>,
    suppress: Cell<bool>,
    closing: Cell<bool>,
    backend: RefCell<Option<Backend>>,
    textures: RefCell<HashMap<String, gdk::Texture>>,
    tiles: RefCell<Vec<Tile>>,
    trashed: RefCell<HashSet<String>>,
    dups: RefCell<Option<(String, Vec<String>)>>,
    dup_req: Cell<u64>,
    flash_gen: Cell<u64>,
    flashing: Cell<bool>,
    home: String,
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn char_to_byte(s: &str, pos: i32) -> usize {
    let pos = pos.max(0) as usize;
    s.char_indices().nth(pos).map_or(s.len(), |(b, _)| b)
}

fn byte_to_char(s: &str, b: usize) -> i32 {
    let b = b.min(s.len());
    s.char_indices().take_while(|(i, _)| *i < b).count() as i32
}

fn key_of(k: gdk::Key) -> Key {
    match k {
        gdk::Key::Up | gdk::Key::KP_Up => Key::Up,
        gdk::Key::Down | gdk::Key::KP_Down => Key::Down,
        gdk::Key::Left | gdk::Key::KP_Left => Key::Left,
        gdk::Key::Right | gdk::Key::KP_Right => Key::Right,
        gdk::Key::Page_Up | gdk::Key::KP_Page_Up => Key::PageUp,
        gdk::Key::Page_Down | gdk::Key::KP_Page_Down => Key::PageDown,
        gdk::Key::Tab | gdk::Key::ISO_Left_Tab | gdk::Key::KP_Tab => Key::Tab,
        gdk::Key::space | gdk::Key::KP_Space => Key::Space,
        gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter => Key::Enter,
        gdk::Key::Escape => Key::Escape,
        gdk::Key::BackSpace => Key::Backspace,
        other => other.to_lower().to_unicode().map_or(Key::Other, Key::Char),
    }
}

fn label(text: &str, class: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.add_css_class(class);
    l.set_xalign(0.0);
    l
}

fn inside(widget: &impl IsA<gtk::Widget>, root: &impl IsA<gtk::Widget>, p: &graphene::Point) -> bool {
    widget.is_visible() && widget.compute_bounds(root).is_some_and(|b| b.contains_point(p))
}

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

impl App {
    pub fn build(application: &gtk::Application) -> Rc<App> {
        load_css();
        let window = gtk::ApplicationWindow::builder()
            .application(application)
            .title("kura")
            .decorated(false)
            .build();
        window.add_css_class("kura-window");
        let layered = gtk4_layer_shell::is_supported();
        if layered {
            window.init_layer_shell();
            window.set_layer(Layer::Overlay);
            window.set_namespace(Some("kura"));
            window.set_keyboard_mode(KeyboardMode::Exclusive);
            window.set_exclusive_zone(-1);
            for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
                window.set_anchor(edge, true);
            }
        } else {
            window.set_default_size(PANEL_W + 48, BODY_H + 240);
        }

        let root = gtk::Overlay::new();
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
        panel.add_css_class("panel");
        panel.set_halign(gtk::Align::Center);
        panel.set_valign(gtk::Align::Start);
        panel.set_margin_top(if layered { TOP_GAP } else { 24 });
        panel.set_size_request(PANEL_W, -1);
        panel.set_overflow(gtk::Overflow::Hidden);
        root.set_child(Some(&panel));

        let search = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        search.add_css_class("search");
        let glass = gtk::Image::from_icon_name("system-search-symbolic");
        glass.add_css_class("glyph");
        glass.set_pixel_size(18);
        let text = gtk::Text::new();
        text.set_hexpand(true);
        text.set_placeholder_text(Some(PLACEHOLDER));
        text.add_css_class("query");
        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        chips.set_valign(gtk::Align::Center);
        let quick = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let menus: Vec<gtk::MenuButton> = ["Type", "Source", "When"]
            .iter()
            .map(|name| {
                let m = gtk::MenuButton::new();
                m.set_child(Some(&gtk::Label::new(Some(&format!("+ {name}")))));
                m.add_css_class("quick");
                m.set_focusable(false);
                quick.append(&m);
                m
            })
            .collect();
        quick.set_valign(gtk::Align::Center);
        search.append(&glass);
        search.append(&chips);
        search.append(&text);
        search.append(&quick);
        panel.append(&search);
        panel.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        body.set_size_request(-1, BODY_H);
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        scroller.set_size_request(LIST_W, -1);
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_transition_duration(120);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        list.add_css_class("list");
        let grid = gtk::Grid::new();
        grid.add_css_class("grid");
        grid.set_row_spacing(10);
        grid.set_column_spacing(10);
        grid.set_column_homogeneous(true);
        let empty = gtk::Box::new(gtk::Orientation::Vertical, 6);
        empty.set_valign(gtk::Align::Center);
        empty.add_css_class("empty");
        let empty_title = label("Searching…", "empty-title");
        empty_title.set_xalign(0.5);
        let empty_sub = label("", "empty-sub");
        empty_sub.set_xalign(0.5);
        empty_sub.set_wrap(true);
        empty_sub.set_justify(gtk::Justification::Center);
        empty.append(&empty_title);
        empty.append(&empty_sub);
        stack.add_named(&list, Some("list"));
        stack.add_named(&grid, Some("grid"));
        stack.add_named(&empty, Some("empty"));
        stack.set_visible_child_name("empty");
        scroller.set_child(Some(&stack));
        body.append(&scroller);

        let preview = Self::build_preview();
        body.append(&preview.pane);
        panel.append(&body);
        panel.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        footer.add_css_class("footer");
        let status = label("", "status");
        status.set_hexpand(true);
        status.set_ellipsize(pango::EllipsizeMode::End);
        footer.append(&status);
        let mut view_hint = None;
        for (cap, what) in HINTS {
            let pair = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            let k = gtk::Label::new(Some(cap));
            k.add_css_class("kbd");
            let w = gtk::Label::new(Some(what));
            w.add_css_class("hint");
            pair.append(&k);
            pair.append(&w);
            footer.append(&pair);
            if cap == "Tab" {
                view_hint = Some(w);
            }
        }
        panel.append(&footer);

        let ql = Self::build_quicklook();
        root.add_overlay(&ql.scrim);
        window.set_child(Some(&root));

        let w = Widgets {
            window,
            root,
            panel,
            text,
            chips,
            menus,
            stack,
            scroller,
            list,
            grid,
            empty_title,
            empty_sub,
            preview,
            status,
            view_hint: view_hint.unwrap_or_else(|| gtk::Label::new(None)),
            ql,
        };
        let app = Rc::new(App {
            w,
            application: application.clone(),
            query: RefCell::new(QueryState::default()),
            results: RefCell::new(Results::default()),
            view: Cell::new(ViewChoice::default()),
            navigating: Cell::new(false),
            quicklook: Cell::new(false),
            suppress: Cell::new(false),
            closing: Cell::new(false),
            backend: RefCell::new(None),
            textures: RefCell::new(HashMap::new()),
            tiles: RefCell::new(Vec::new()),
            trashed: RefCell::new(HashSet::new()),
            dups: RefCell::new(None),
            dup_req: Cell::new(0),
            flash_gen: Cell::new(0),
            flashing: Cell::new(false),
            home: std::env::var("HOME").unwrap_or_default(),
        });
        app.wire();
        app.start_backend();
        app.update_preview();
        app.w.window.present();
        app.w.text.grab_focus();
        app.send_query();
        app
    }

    fn build_preview() -> Preview {
        let pane = gtk::ScrolledWindow::new();
        pane.set_hscrollbar_policy(gtk::PolicyType::Never);
        pane.set_hexpand(true);
        pane.add_css_class("preview");
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.add_css_class("preview-body");
        let placeholder = label("", "empty-sub");
        placeholder.set_xalign(0.5);
        placeholder.set_vexpand(true);
        placeholder.set_valign(gtk::Align::Center);

        let art = Art::new("art", -1, 190, 44, gtk::ContentFit::Contain);

        let title = label("", "title");
        title.set_wrap(true);
        title.set_wrap_mode(pango::WrapMode::WordChar);
        title.set_lines(2);
        title.set_ellipsize(pango::EllipsizeMode::Middle);
        title.set_selectable(false);
        let meta = label("", "meta");
        let origin = gtk::Button::new();
        origin.add_css_class("origin");
        origin.set_halign(gtk::Align::Start);
        origin.set_focusable(false);
        let ob = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let origin_icon = gtk::Image::new();
        origin_icon.set_pixel_size(13);
        let origin_label = gtk::Label::new(None);
        origin_label.set_ellipsize(pango::EllipsizeMode::End);
        origin_label.set_max_width_chars(36);
        ob.append(&origin_icon);
        ob.append(&origin_label);
        origin.set_child(Some(&ob));
        let folder = label("", "folder");
        folder.set_ellipsize(pango::EllipsizeMode::Start);
        let snippet = label("", "snippet");
        snippet.set_wrap(true);
        snippet.set_wrap_mode(pango::WrapMode::WordChar);
        snippet.set_lines(9);
        snippet.set_ellipsize(pango::EllipsizeMode::End);
        snippet.set_use_markup(true);
        let dups = gtk::Box::new(gtk::Orientation::Vertical, 3);
        dups.add_css_class("dups");

        content.append(&art.root);
        content.append(&title);
        content.append(&meta);
        content.append(&origin);
        content.append(&folder);
        content.append(&snippet);
        content.append(&dups);
        outer.append(&content);
        outer.append(&placeholder);
        pane.set_child(Some(&outer));
        Preview { pane, content, placeholder, art, title, meta, origin, origin_icon, origin_label, folder, snippet, dups }
    }

    fn build_quicklook() -> QuickLook {
        let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
        scrim.add_css_class("scrim");
        scrim.set_visible(false);
        let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        card.add_css_class("quicklook");
        card.set_halign(gtk::Align::Center);
        card.set_valign(gtk::Align::Center);
        card.set_vexpand(true);
        let art = Art::new("ql-art", -1, -1, 96, gtk::ContentFit::Contain);
        let text = label("", "ql-text");
        text.set_wrap(true);
        text.set_wrap_mode(pango::WrapMode::WordChar);
        text.set_valign(gtk::Align::Start);
        text.set_selectable(true);
        let text_scroll = gtk::ScrolledWindow::new();
        text_scroll.set_child(Some(&text));
        text_scroll.set_visible(false);
        art.root.add_overlay(&text_scroll);
        let title = label("", "ql-title");
        title.set_ellipsize(pango::EllipsizeMode::Middle);
        title.set_xalign(0.5);
        card.append(&art.root);
        card.append(&title);
        scrim.append(&card);
        QuickLook { scrim, card, art, text_scroll, text, title }
    }

    fn wire(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.w.text.connect_changed(move |t| {
            let Some(app) = weak.upgrade() else { return };
            if app.suppress.get() {
                return;
            }
            app.navigating.set(false);
            app.query.borrow_mut().entry = t.text().to_string();
            app.send_query();
        });

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| {
            weak.upgrade().map_or(glib::Propagation::Proceed, |app| app.on_key(key, state))
        });
        self.w.window.add_controller(keys);

        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, _, x, y| {
            let Some(app) = weak.upgrade() else { return };
            let p = graphene::Point::new(x as f32, y as f32);
            if app.quicklook.get() {
                if !inside(&app.w.ql.card, &app.w.root, &p) {
                    app.close_quicklook();
                }
            } else if !inside(&app.w.panel, &app.w.root, &p) {
                app.close();
            }
        });
        self.w.root.add_controller(click);

        let weak = Rc::downgrade(self);
        self.w.window.connect_close_request(move |_| {
            if let Some(app) = weak.upgrade() {
                app.close();
            }
            glib::Propagation::Stop
        });

        let weak = Rc::downgrade(self);
        self.w.preview.origin.connect_clicked(move |b| {
            let Some(app) = weak.upgrade() else { return };
            let url = b.tooltip_text().map(|t| t.to_string()).unwrap_or_default();
            if let Some(url) = fmt::safe_web_url(&url) {
                spawn_detached(&[OsStr::new("xdg-open"), OsStr::new(url)]);
                app.close();
            }
        });

        let type_items: Vec<(String, String, String)> =
            TYPES.iter().map(|(l, k)| (l.to_string(), format!("type:{k}"), format!("kind:{k}"))).collect();
        let source_items: Vec<(String, String, String)> =
            SOURCES.iter().map(|(l, k)| (l.to_string(), format!("from:{k}"), format!("origin:{k}"))).collect();
        let when_items: Vec<(String, String, String)> =
            WHEN.iter().map(|(l, r, id)| (l.to_string(), r.to_string(), id.to_string())).collect();
        for (menu, items) in self.w.menus.iter().zip([type_items, source_items, when_items]) {
            let pop = gtk::Popover::new();
            pop.add_css_class("menu");
            pop.set_has_arrow(false);
            let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
            for (text, raw, id) in items {
                let b = gtk::Button::with_label(&text);
                b.add_css_class("flat");
                b.add_css_class("menu-item");
                if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                    l.set_xalign(0.0);
                }
                let weak = Rc::downgrade(self);
                let popw = pop.downgrade();
                b.connect_clicked(move |_| {
                    if let Some(p) = popw.upgrade() {
                        p.popdown();
                    }
                    if let Some(app) = weak.upgrade() {
                        app.add_filter(&raw, &id);
                    }
                });
                col.append(&b);
            }
            pop.set_child(Some(&col));
            let weak = Rc::downgrade(self);
            pop.connect_closed(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.w.text.grab_focus();
                }
            });
            menu.set_popover(Some(&pop));
        }
    }

    fn start_backend(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let weak_exit = Rc::downgrade(self);
        let spawned = Backend::spawn(
            move |line| {
                if let (Some(app), Some(msg)) = (weak.upgrade(), parse_line(line)) {
                    app.on_message(msg);
                }
            },
            move || {
                if let Some(app) = weak_exit.upgrade()
                    && !app.closing.get()
                {
                    app.backend.borrow_mut().take();
                    app.show_empty("Index unavailable", "kura serve stopped. Reopen to try again.");
                }
            },
        );
        match spawned {
            Ok(b) => *self.backend.borrow_mut() = Some(b),
            Err(_) => self.show_empty("kura isn't installed", "Put kura next to kura-ui or in ~/.local/bin."),
        }
    }

    fn send(&self, req: &Request<'_>) {
        if let Some(b) = self.backend.borrow().as_ref() {
            b.send(&req.to_line());
        }
    }

    fn send_query(&self) {
        let (id, text, removed) = {
            let mut q = self.query.borrow_mut();
            let (id, text) = q.begin_query();
            (id, text, q.removed.clone())
        };
        self.send(&Request::Query { id, text: &text, removed: &removed, limit: LIMIT });
    }

    fn current_view(&self) -> View {
        let auto = auto_view(self.query.borrow().active_chips());
        self.view.get().effective(auto)
    }

    fn set_entry(&self, entry: &str, cursor_bytes: usize) {
        self.suppress.set(true);
        self.w.text.set_text(entry);
        self.w.text.set_position(byte_to_char(entry, cursor_bytes));
        self.suppress.set(false);
    }

    fn on_message(self: &Rc<Self>, msg: Message) {
        match msg {
            Message::Result { id, chips, mut hits } => {
                if id != self.query.borrow().latest_id() {
                    return;
                }
                let entry = self.w.text.text().to_string();
                let cursor = char_to_byte(&entry, self.w.text.position());
                let fold = self.query.borrow_mut().accept_chips(id, &chips, cursor);
                {
                    let trashed = self.trashed.borrow();
                    hits.retain(|h| !trashed.contains(&h.path));
                }
                self.results.borrow_mut().replace(id, hits);
                if let Some(fold) = fold {
                    self.set_entry(&fold.entry, fold.cursor);
                    self.send_query();
                }
                self.render_chips();
                self.render_results();
            }
            Message::Thumb { id, hit_id, file } => {
                let idx = self.results.borrow_mut().set_thumb(id, hit_id, &file);
                if let Some(idx) = idx {
                    self.fill_tile(idx, id, file.clone());
                    if self.results.borrow().selected == idx {
                        self.update_preview();
                    }
                }
            }
            Message::Dups { id, path, paths } => {
                if id == self.dup_req.get() {
                    *self.dups.borrow_mut() = Some((path, paths));
                    self.update_preview();
                }
            }
            Message::Error { .. } => self.flash("That search didn't parse"),
            Message::Hello { .. } => {}
        }
    }

    fn on_key(self: &Rc<Self>, key: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
        if self.closing.get() || self.w.menus.iter().any(|m| m.is_active()) {
            return glib::Propagation::Proceed;
        }
        let mods = Mods {
            ctrl: state.contains(gdk::ModifierType::CONTROL_MASK),
            shift: state.contains(gdk::ModifierType::SHIFT_MASK),
            alt: state.contains(gdk::ModifierType::ALT_MASK),
        };
        let entry = self.w.text.text();
        let ctx = KeyCtx {
            entry_empty: entry.is_empty(),
            cursor_at_start: self.w.text.position() == 0,
            entry_has_selection: self.w.text.selection_bounds().is_some(),
            has_folded: !self.query.borrow().folded.is_empty(),
            quicklook: self.quicklook.get(),
            navigating: self.navigating.get(),
            view: self.current_view(),
        };
        let Some(action) = map_key(key_of(key), mods, ctx) else {
            return glib::Propagation::Proceed;
        };
        if action.is_navigation() {
            self.navigating.set(true);
        }
        self.perform(action, ctx.view);
        glib::Propagation::Stop
    }

    fn perform(self: &Rc<Self>, action: Action, view: View) {
        match action {
            Action::Move(d) => self.select_by(|r| r.step(d)),
            Action::Page(d) => self.select_by(|r| r.page(d, view)),
            Action::ToggleView => {
                let auto = auto_view(self.query.borrow().active_chips());
                let mut v = self.view.get();
                v.toggle(auto);
                self.view.set(v);
                self.render_results();
            }
            Action::QuickLook => self.open_quicklook(),
            Action::CloseQuickLook => self.close_quicklook(),
            Action::Open => self.open_selected(),
            Action::Reveal => self.reveal(),
            Action::CopyUri => self.copy(true),
            Action::CopyPath => self.copy(false),
            Action::Trash => self.trash(),
            Action::Dups => self.request_dups(),
            Action::ClearSearch => {
                self.query.borrow_mut().clear();
                self.dups.borrow_mut().take();
                self.set_entry("", 0);
                self.navigating.set(false);
                self.render_chips();
                self.send_query();
            }
            Action::Close => self.close(),
            Action::Unfold => {
                let cursor = self.query.borrow_mut().unfold_last();
                if let Some(cursor) = cursor {
                    let entry = self.query.borrow().entry.clone();
                    self.set_entry(&entry, cursor);
                    self.render_chips();
                    self.send_query();
                }
            }
        }
    }

    fn add_filter(self: &Rc<Self>, raw: &str, id: &str) {
        let cursor = self.query.borrow_mut().add_filter(raw, id);
        let entry = self.query.borrow().entry.clone();
        self.set_entry(&entry, cursor);
        self.render_chips();
        self.send_query();
        self.w.text.grab_focus();
        self.w.text.set_position(byte_to_char(&entry, cursor));
    }

    fn remove_chip(self: &Rc<Self>, id: &str) {
        self.query.borrow_mut().remove_chip(id);
        self.render_chips();
        self.send_query();
        self.w.text.grab_focus();
    }

    fn render_chips(self: &Rc<Self>) {
        while let Some(c) = self.w.chips.first_child() {
            self.w.chips.remove(&c);
        }
        let chips: Vec<(String, String)> =
            self.query.borrow().folded.iter().map(|c| (c.id.clone(), c.label.clone())).collect();
        self.w.text.set_placeholder_text(Some(if chips.is_empty() { PLACEHOLDER } else { "" }));
        for (id, text) in chips {
            let chip = gtk::Box::new(gtk::Orientation::Horizontal, 2);
            chip.add_css_class("chip");
            let l = gtk::Label::new(Some(&text));
            let x = gtk::Button::from_icon_name("window-close-symbolic");
            x.add_css_class("chip-x");
            x.set_focusable(false);
            x.set_tooltip_text(Some("Remove filter"));
            let weak = Rc::downgrade(self);
            x.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.remove_chip(&id);
                }
            });
            chip.append(&l);
            chip.append(&x);
            self.w.chips.append(&chip);
        }
    }

    fn show_empty(&self, title: &str, sub: &str) {
        self.w.empty_title.set_text(title);
        self.w.empty_sub.set_text(sub);
        self.w.empty_sub.set_visible(!sub.is_empty());
        self.w.stack.set_visible_child_name("empty");
        if !self.flashing.get() {
            self.w.status.set_text("");
        }
    }

    fn status_text(&self) -> String {
        match self.results.borrow().hits.len() {
            0 => String::new(),
            1 => "1 file".into(),
            n if n >= LIMIT => format!("Top {n} files"),
            n => format!("{n} files"),
        }
    }

    fn flash(self: &Rc<Self>, msg: &str) {
        let generation = self.flash_gen.get() + 1;
        self.flash_gen.set(generation);
        self.flashing.set(true);
        self.w.status.set_text(msg);
        self.w.status.add_css_class("flash");
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(FLASH, move || {
            if let Some(app) = weak.upgrade()
                && app.flash_gen.get() == generation
            {
                app.flashing.set(false);
                app.w.status.remove_css_class("flash");
                app.w.status.set_text(&app.status_text());
            }
        });
    }

    fn render_results(self: &Rc<Self>) {
        let view = self.current_view();
        while let Some(c) = self.w.list.first_child() {
            self.w.list.remove(&c);
        }
        while let Some(c) = self.w.grid.first_child() {
            self.w.grid.remove(&c);
        }
        self.w.view_hint.set_text(if view == View::Grid { "List" } else { "Grid" });
        self.w.preview.pane.set_visible(view == View::List);
        self.w.scroller.set_hexpand(view == View::Grid);

        let (id, entries): (u64, Vec<(usize, Option<String>)>) = {
            let res = self.results.borrow();
            let now = now();
            let mut tiles = Vec::with_capacity(res.hits.len());
            for (i, hit) in res.hits.iter().enumerate() {
                let tile = match view {
                    View::List => self.list_row(i, hit, now),
                    View::Grid => self.grid_tile(i, hit),
                };
                match view {
                    View::List => self.w.list.append(&tile.root),
                    View::Grid => self.w.grid.attach(&tile.root, (i % GRID_COLS) as i32, (i / GRID_COLS) as i32, 1, 1),
                }
                tiles.push(tile);
            }
            if view == View::Grid {
                for col in res.hits.len()..GRID_COLS {
                    self.w.grid.attach(&gtk::Box::new(gtk::Orientation::Vertical, 0), col as i32, 0, 1, 1);
                }
            }
            *self.tiles.borrow_mut() = tiles;
            (res.id, res.hits.iter().enumerate().map(|(i, h)| (i, h.thumb.clone())).collect())
        };

        if entries.is_empty() {
            let blank = self.query.borrow().is_blank();
            if self.backend.borrow().is_some() {
                if blank {
                    self.show_empty("Nothing indexed yet", "Run kura index, then search by name, type, source or date.");
                } else {
                    self.show_empty("No matches", "Remove a filter or try fewer words.");
                }
            }
            self.update_preview();
            return;
        }
        self.w.stack.set_visible_child_name(if view == View::Grid { "grid" } else { "list" });
        if !self.flashing.get() {
            self.w.status.set_text(&self.status_text());
        }
        for (i, thumb) in entries {
            if let Some(file) = thumb {
                self.fill_tile(i, id, file);
            }
        }
        self.mark_selected(None);
        self.update_preview();
    }

    fn list_row(self: &Rc<Self>, i: usize, hit: &Hit, now: i64) -> Tile {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.add_css_class("row");
        let art = Art::new("mini", 32, 32, 16, gtk::ContentFit::Cover);
        art.root.set_valign(gtk::Align::Center);
        art.show_icon(fmt::kind_icon(&hit.kind));

        let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
        col.set_hexpand(true);
        col.set_valign(gtk::Align::Center);
        let name = label("", "name");
        name.set_ellipsize(pango::EllipsizeMode::Middle);
        let ranges: &[[usize; 2]] = if hit.match_info.field == "name" { &hit.match_info.ranges } else { &[] };
        name.set_markup(&fmt::highlight_markup(&hit.name, ranges, &format!("<span foreground=\"{ACCENT}\" weight=\"600\">"), "</span>"));
        let folder = fmt::tilde(&fmt::parent_dir(&hit.path), &self.home);
        let sub_text = match hit.origin.as_ref().map(|o| o.label.as_str()).filter(|l| !l.is_empty()) {
            Some(o) => format!("{o} · {folder}"),
            None => folder,
        };
        let sub = label(&sub_text, "sub");
        sub.set_ellipsize(pango::EllipsizeMode::Middle);
        col.append(&name);
        col.append(&sub);

        let age = label(&fmt::relative_age(hit.mtime, now), "age");
        age.set_xalign(1.0);
        age.set_valign(gtk::Align::Center);
        row.append(&art.root);
        row.append(&col);
        row.append(&age);
        self.clickable(&row, i);
        Tile { root: row, art }
    }

    fn grid_tile(self: &Rc<Self>, i: usize, hit: &Hit) -> Tile {
        let tile = gtk::Box::new(gtk::Orientation::Vertical, 6);
        tile.add_css_class("tile");
        let art = Art::new("tile-art", -1, 128, 28, gtk::ContentFit::Cover);
        art.show_icon(fmt::kind_icon(&hit.kind));
        let name = label(&hit.name, "tile-name");
        name.set_ellipsize(pango::EllipsizeMode::Middle);
        name.set_xalign(0.5);
        tile.append(&art.root);
        tile.append(&name);
        self.clickable(&tile, i);
        Tile { root: tile, art }
    }

    fn clickable(self: &Rc<Self>, widget: &gtk::Box, i: usize) {
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_released(move |_, n, _, _| {
            let Some(app) = weak.upgrade() else { return };
            app.navigating.set(true);
            app.select_by(|r| {
                let moved = r.selected != i;
                r.selected = i.min(r.hits.len().saturating_sub(1));
                moved
            });
            if n >= 2 {
                app.open_selected();
            }
        });
        widget.add_controller(click);
    }

    fn fill_tile(self: &Rc<Self>, idx: usize, id: u64, file: String) {
        let weak = Rc::downgrade(self);
        self.load_texture(file, move |tex| {
            let Some(app) = weak.upgrade() else { return };
            if app.results.borrow().id != id {
                return;
            }
            if let Some(t) = app.tiles.borrow().get(idx) {
                t.art.show(tex);
            }
        });
    }

    fn load_texture(self: &Rc<Self>, file: String, then: impl FnOnce(&gdk::Texture) + 'static) {
        if let Some(tex) = self.textures.borrow().get(&file) {
            then(tex);
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let path = file.clone();
            let Ok(Ok(tex)) = gio::spawn_blocking(move || gdk::Texture::from_filename(&path)).await else {
                return;
            };
            if let Some(app) = weak.upgrade() {
                app.textures.borrow_mut().insert(file, tex.clone());
                then(&tex);
            }
        });
    }

    fn select_by(self: &Rc<Self>, f: impl FnOnce(&mut Results) -> bool) {
        let (old, moved) = {
            let mut r = self.results.borrow_mut();
            let old = r.selected;
            (old, f(&mut r))
        };
        if moved {
            self.dups.borrow_mut().take();
            self.mark_selected(Some(old));
            self.update_preview();
            if self.quicklook.get() {
                self.open_quicklook();
            }
        }
    }

    fn mark_selected(self: &Rc<Self>, old: Option<usize>) {
        let sel = self.results.borrow().selected;
        let tiles = self.tiles.borrow();
        if let Some(t) = old.and_then(|o| tiles.get(o)) {
            t.root.remove_css_class("selected");
        }
        if let Some(t) = tiles.get(sel) {
            t.root.add_css_class("selected");
        }
        drop(tiles);
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(app) = weak.upgrade() {
                app.scroll_to_selected();
            }
        });
    }

    fn scroll_to_selected(&self) {
        let sel = self.results.borrow().selected;
        let tiles = self.tiles.borrow();
        let Some(tile) = tiles.get(sel) else { return };
        let Some(container) = self.w.stack.visible_child() else { return };
        let Some(b) = tile.root.compute_bounds(&container) else { return };
        let adj = self.w.scroller.vadjustment();
        let (top, bottom) = (b.y() as f64 - 6.0, (b.y() + b.height()) as f64 + 6.0);
        if top < adj.value() {
            adj.set_value(top.max(0.0));
        } else if bottom > adj.value() + adj.page_size() {
            adj.set_value(bottom - adj.page_size());
        }
    }

    fn update_preview(self: &Rc<Self>) {
        let p = &self.w.preview;
        let hit = self.results.borrow().current().cloned();
        let Some(hit) = hit else {
            p.content.set_visible(false);
            p.placeholder.set_visible(true);
            p.placeholder.set_text("");
            return;
        };
        p.content.set_visible(true);
        p.placeholder.set_visible(false);
        let open = format!("<span foreground=\"{ACCENT}\" weight=\"600\">");
        let name_ranges: &[[usize; 2]] = if hit.match_info.field == "name" { &hit.match_info.ranges } else { &[] };
        p.title.set_markup(&fmt::highlight_markup(&hit.name, name_ranges, &open, "</span>"));

        let mut meta = Vec::with_capacity(3);
        if !hit.kind.is_empty() && hit.kind != "other" {
            meta.push(hit.kind.to_uppercase());
        }
        meta.push(fmt::human_size(hit.size));
        let age = fmt::relative_age(hit.mtime, now());
        if !age.is_empty() {
            meta.push(age);
        }
        p.meta.set_text(&meta.join("  ·  "));

        match hit.origin.as_ref().filter(|o| !o.label.is_empty()) {
            Some(o) => {
                p.origin.set_visible(true);
                p.origin_icon.set_icon_name(Some(fmt::origin_icon(&o.kind)));
                p.origin_label.set_text(&o.label);
                let url = o.url.as_deref().and_then(fmt::safe_web_url);
                p.origin.set_tooltip_text(url);
                p.origin.set_sensitive(url.is_some());
                if url.is_some() {
                    p.origin.add_css_class("link");
                } else {
                    p.origin.remove_css_class("link");
                }
            }
            None => p.origin.set_visible(false),
        }
        p.folder.set_text(&fmt::tilde(&fmt::parent_dir(&hit.path), &self.home));

        let snippet = hit.snippet.trim();
        p.snippet.set_visible(!snippet.is_empty());
        if !snippet.is_empty() {
            let ranges: &[[usize; 2]] = if hit.match_info.field == "body" { &hit.match_info.ranges } else { &[] };
            let markup = if snippet.len() == hit.snippet.len() {
                fmt::highlight_markup(&hit.snippet, ranges, &open, "</span>")
            } else {
                fmt::escape_markup(snippet)
            };
            p.snippet.set_markup(&markup);
        }

        while let Some(c) = p.dups.first_child() {
            p.dups.remove(&c);
        }
        let dups = self.dups.borrow().clone();
        match dups.filter(|(path, _)| *path == hit.path) {
            Some((_, paths)) => {
                let others: Vec<&String> = paths.iter().filter(|x| **x != hit.path).collect();
                let head = if others.is_empty() {
                    "No duplicates".to_string()
                } else {
                    format!("{} {}", others.len(), if others.len() == 1 { "copy" } else { "copies" })
                };
                p.dups.append(&label(&head, "dups-head"));
                for other in others {
                    let l = label(&fmt::tilde(other, &self.home), "dup");
                    l.set_ellipsize(pango::EllipsizeMode::Start);
                    p.dups.append(&l);
                }
                p.dups.set_visible(true);
            }
            None => p.dups.set_visible(false),
        }

        p.art.show_icon(fmt::kind_icon(&hit.kind));
        if let Some(thumb) = hit.thumb.clone() {
            let weak = Rc::downgrade(self);
            let path = hit.path.clone();
            self.load_texture(thumb, move |tex| {
                let Some(app) = weak.upgrade() else { return };
                if app.results.borrow().current().is_some_and(|h| h.path == path) {
                    app.w.preview.art.show(tex);
                }
            });
        }
    }

    fn selected_hit(&self) -> Option<Hit> {
        self.results.borrow().current().cloned()
    }

    fn open_quicklook(self: &Rc<Self>) {
        let Some(hit) = self.selected_hit() else { return };
        let ql = &self.w.ql;
        let (w, h) = (self.w.root.width().max(PANEL_W), self.w.root.height().max(BODY_H + 200));
        ql.art.base.set_size_request((w as f32 * 0.72) as i32, (h as f32 * 0.74) as i32);
        ql.title.set_text(&hit.name);
        ql.art.show_icon(fmt::kind_icon(&hit.kind));
        ql.text_scroll.set_visible(false);
        let visual = matches!(hit.kind.as_str(), "image" | "screenshot");
        let source = if visual { Some(hit.path.clone()) } else { hit.thumb.clone() };
        if let Some(tex) = hit.thumb.as_ref().and_then(|t| self.textures.borrow().get(t).cloned()) {
            ql.art.show(&tex);
        } else if source.is_none() && !hit.snippet.trim().is_empty() {
            ql.text.set_text(hit.snippet.trim());
            ql.art.icon.set_visible(false);
            ql.text_scroll.set_visible(true);
        }
        if let Some(file) = source {
            let weak = Rc::downgrade(self);
            let path = hit.path.clone();
            glib::spawn_future_local(async move {
                let f = file.clone();
                let Ok(Ok(tex)) = gio::spawn_blocking(move || gdk::Texture::from_filename(&f)).await else {
                    return;
                };
                let Some(app) = weak.upgrade() else { return };
                let still = app.quicklook.get() && app.results.borrow().current().is_some_and(|h| h.path == path);
                if still {
                    app.w.ql.art.show(&tex);
                }
            });
        }
        self.quicklook.set(true);
        ql.scrim.set_visible(true);
    }

    fn close_quicklook(&self) {
        self.quicklook.set(false);
        self.w.ql.scrim.set_visible(false);
        self.w.ql.art.show_icon("text-x-generic-symbolic");
        self.w.text.grab_focus();
    }

    fn open_selected(self: &Rc<Self>) {
        let Some(hit) = self.selected_hit() else { return };
        self.send(&Request::Opened { path: &hit.path });
        spawn_detached(&[OsStr::new("xdg-open"), OsStr::new(&hit.path)]);
        self.close();
    }

    fn reveal(self: &Rc<Self>) {
        let Some(hit) = self.selected_hit() else { return };
        let uri = gio::File::for_path(&hit.path).uri().to_string();
        let parent = fmt::parent_dir(&hit.path);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let shown = match gio::bus_get_future(gio::BusType::Session).await {
                Ok(conn) => conn
                    .call_future(
                        Some("org.freedesktop.FileManager1"),
                        "/org/freedesktop/FileManager1",
                        "org.freedesktop.FileManager1",
                        "ShowItems",
                        Some(&(vec![uri], String::new()).to_variant()),
                        None,
                        gio::DBusCallFlags::NONE,
                        1500,
                    )
                    .await
                    .is_ok(),
                Err(_) => false,
            };
            if !shown && !parent.is_empty() {
                spawn_detached(&[OsStr::new("xdg-open"), OsStr::new(&parent)]);
            }
            if let Some(app) = weak.upgrade() {
                app.close();
            }
        });
    }

    fn copy(self: &Rc<Self>, as_uri: bool) {
        let Some(hit) = self.selected_hit() else { return };
        let payload = if as_uri { gio::File::for_path(&hit.path).uri().to_string() } else { hit.path.clone() };
        let wl = find_on_path("wl-copy", std::env::var_os("PATH").as_deref(), Path::is_file);
        let sent = wl.is_some_and(|wl| {
            let mut argv: Vec<&OsStr> = vec![wl.as_os_str()];
            if as_uri {
                argv.extend([OsStr::new("--type"), OsStr::new("text/uri-list")]);
            }
            argv.extend([OsStr::new("--"), OsStr::new(&payload)]);
            spawn_detached(&argv)
        });
        if !sent {
            let clipboard = self.w.window.clipboard();
            if as_uri {
                let bytes = glib::Bytes::from(format!("{payload}\r\n").as_bytes());
                clipboard.set_content(Some(&gdk::ContentProvider::for_bytes("text/uri-list", &bytes))).ok();
            } else {
                clipboard.set_text(&payload);
            }
        }
        self.flash(if as_uri { "Copied file" } else { "Copied path" });
    }

    fn trash(self: &Rc<Self>) {
        let Some(hit) = self.selected_hit() else { return };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let done = gio::File::for_path(&hit.path).trash_future(glib::Priority::DEFAULT).await;
            let Some(app) = weak.upgrade() else { return };
            match done {
                Ok(()) => {
                    app.trashed.borrow_mut().insert(hit.path.clone());
                    app.flash(&format!("Moved {} to Trash", hit.name));
                    app.send_query();
                }
                Err(_) => app.flash(&format!("Couldn't move {} to Trash", hit.name)),
            }
        });
    }

    fn request_dups(self: &Rc<Self>) {
        let Some(hit) = self.selected_hit() else { return };
        let id = self.dup_req.get() + 1;
        self.dup_req.set(id);
        self.send(&Request::Dups { id, path: &hit.path });
    }

    pub fn close(self: &Rc<Self>) {
        if self.closing.replace(true) {
            return;
        }
        self.w.window.set_visible(false);
        let backend = self.backend.borrow_mut().take();
        let application = self.application.clone();
        glib::spawn_future_local(async move {
            if let Some(b) = backend {
                b.shutdown().await;
            }
            application.quit();
        });
    }
}
