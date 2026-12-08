use crate::state::{View, vertical_step};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Tab,
    Space,
    Enter,
    Escape,
    Backspace,
    Delete,
    Home,
    End,
    Char(char),
    Other,
}

impl Key {
    pub fn from_name(name: &str) -> Key {
        match name {
            "up" => Key::Up,
            "down" => Key::Down,
            "left" => Key::Left,
            "right" => Key::Right,
            "pageup" => Key::PageUp,
            "pagedown" => Key::PageDown,
            "tab" => Key::Tab,
            "space" => Key::Space,
            "enter" => Key::Enter,
            "escape" => Key::Escape,
            "backspace" => Key::Backspace,
            "delete" => Key::Delete,
            "home" => Key::Home,
            "end" => Key::End,
            _ => {
                let mut chars = name.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => Key::Char(c.to_ascii_lowercase()),
                    _ => Key::Other,
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyCtx {
    pub entry_empty: bool,
    pub cursor_at_start: bool,
    pub entry_has_selection: bool,
    pub has_folded: bool,
    pub quicklook: bool,
    pub navigating: bool,
    pub view: View,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterMenu {
    Type,
    Source,
    When,
}

impl FilterMenu {
    pub const ALL: [FilterMenu; 3] = [FilterMenu::Type, FilterMenu::Source, FilterMenu::When];

    pub fn label(self) -> &'static str {
        match self {
            FilterMenu::Type => "Type",
            FilterMenu::Source => "Source",
            FilterMenu::When => "When",
        }
    }

    pub fn mnemonic(self) -> char {
        match self {
            FilterMenu::Type => 't',
            FilterMenu::Source => 's',
            FilterMenu::When => 'w',
        }
    }

    pub fn from_mnemonic(c: char) -> Option<FilterMenu> {
        FilterMenu::ALL.into_iter().find(|m| m.mnemonic() == c)
    }

    pub fn shift(self, delta: i64) -> FilterMenu {
        let n = FilterMenu::ALL.len() as i64;
        let at = FilterMenu::ALL.iter().position(|m| *m == self).unwrap_or(0) as i64;
        FilterMenu::ALL[(at + delta).rem_euclid(n) as usize]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    Step(i64),
    First,
    Last,
    Choose,
    Close,
    Switch(i64),
}

pub fn map_menu_key(key: Key, mods: Mods) -> Option<MenuAction> {
    if mods.ctrl || mods.alt {
        return None;
    }
    match key {
        Key::Up => Some(MenuAction::Step(-1)),
        Key::Down => Some(MenuAction::Step(1)),
        Key::Home | Key::PageUp => Some(MenuAction::First),
        Key::End | Key::PageDown => Some(MenuAction::Last),
        Key::Enter | Key::Space => Some(MenuAction::Choose),
        Key::Escape => Some(MenuAction::Close),
        Key::Left => Some(MenuAction::Switch(-1)),
        Key::Right => Some(MenuAction::Switch(1)),
        Key::Tab => Some(MenuAction::Switch(if mods.shift { -1 } else { 1 })),
        _ => None,
    }
}

pub fn menu_step(current: usize, len: usize, action: MenuAction) -> usize {
    if len == 0 {
        return 0;
    }
    match action {
        MenuAction::Step(d) => (current as i64 + d).rem_euclid(len as i64) as usize,
        MenuAction::First => 0,
        MenuAction::Last => len - 1,
        _ => current.min(len - 1),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Move(i64),
    Page(i64),
    ToggleView,
    QuickLook,
    CloseQuickLook,
    Open,
    Reveal,
    CopyUri,
    CopyPath,
    Trash,
    Dups,
    ClearSearch,
    Close,
    Unfold,
    Filter(FilterMenu),
}

impl Action {
    pub fn is_navigation(self) -> bool {
        matches!(self, Action::Move(_) | Action::Page(_) | Action::ToggleView)
    }
}

pub fn map_key(key: Key, mods: Mods, ctx: KeyCtx) -> Option<Action> {
    let vstep = vertical_step(ctx.view);
    let grid = ctx.view == View::Grid;
    let browsing = ctx.entry_empty || ctx.navigating;

    if ctx.quicklook {
        return match key {
            Key::Space | Key::Escape => Some(Action::CloseQuickLook),
            Key::Up => Some(Action::Move(-vstep)),
            Key::Down => Some(Action::Move(vstep)),
            Key::Left => Some(Action::Move(-1)),
            Key::Right => Some(Action::Move(1)),
            Key::Enter if mods.shift => Some(Action::Reveal),
            Key::Enter => Some(Action::Open),
            _ => None,
        };
    }

    match key {
        Key::Char(c) if mods.alt && !mods.ctrl => FilterMenu::from_mnemonic(c).map(Action::Filter),
        Key::Escape if ctx.entry_empty && !ctx.has_folded => Some(Action::Close),
        Key::Escape => Some(Action::ClearSearch),
        Key::Enter if mods.shift => Some(Action::Reveal),
        Key::Enter => Some(Action::Open),
        Key::Up => Some(Action::Move(-vstep)),
        Key::Down => Some(Action::Move(vstep)),
        Key::Left if grid && !mods.ctrl && !mods.shift => Some(Action::Move(-1)),
        Key::Right if grid && !mods.ctrl && !mods.shift => Some(Action::Move(1)),
        Key::PageUp => Some(Action::Page(-1)),
        Key::PageDown => Some(Action::Page(1)),
        Key::Tab if !mods.ctrl && !mods.alt => Some(Action::ToggleView),
        Key::Space if !mods.ctrl && !mods.alt && browsing => Some(Action::QuickLook),
        Key::Backspace if mods.ctrl && ctx.navigating && !ctx.entry_has_selection => {
            Some(Action::Trash)
        }
        Key::Backspace
            if !mods.ctrl && ctx.cursor_at_start && ctx.has_folded && !ctx.entry_has_selection =>
        {
            Some(Action::Unfold)
        }
        Key::Char('c') if mods.ctrl && !ctx.entry_has_selection => Some(if mods.shift {
            Action::CopyPath
        } else {
            Action::CopyUri
        }),
        Key::Char('d') if mods.ctrl && !mods.shift => Some(Action::Dups),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
    };
    const SHIFT: Mods = Mods {
        ctrl: false,
        shift: true,
        alt: false,
    };
    const CTRL_SHIFT: Mods = Mods {
        ctrl: true,
        shift: true,
        alt: false,
    };
    const NONE: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
    };

    fn ctx() -> KeyCtx {
        KeyCtx {
            entry_empty: false,
            cursor_at_start: false,
            entry_has_selection: false,
            has_folded: false,
            quicklook: false,
            navigating: false,
            view: View::List,
        }
    }

    #[test]
    fn toolkit_key_names_map_to_keys() {
        assert_eq!(Key::from_name("enter"), Key::Enter);
        assert_eq!(Key::from_name("pagedown"), Key::PageDown);
        assert_eq!(Key::from_name("backspace"), Key::Backspace);
        assert_eq!(Key::from_name("space"), Key::Space);
        assert_eq!(Key::from_name("C"), Key::Char('c'));
        assert_eq!(Key::from_name("é"), Key::Char('é'));
        assert_eq!(Key::from_name("f12"), Key::Other);
        assert_eq!(Key::from_name(""), Key::Other);
    }

    #[test]
    fn escape_peels_quicklook_then_search_then_window() {
        let ql = KeyCtx {
            quicklook: true,
            ..ctx()
        };
        assert_eq!(map_key(Key::Escape, NONE, ql), Some(Action::CloseQuickLook));
        assert_eq!(map_key(Key::Escape, NONE, ctx()), Some(Action::ClearSearch));
        let chips_only = KeyCtx {
            entry_empty: true,
            has_folded: true,
            ..ctx()
        };
        assert_eq!(
            map_key(Key::Escape, NONE, chips_only),
            Some(Action::ClearSearch)
        );
        let empty = KeyCtx {
            entry_empty: true,
            ..ctx()
        };
        assert_eq!(map_key(Key::Escape, NONE, empty), Some(Action::Close));
    }

    #[test]
    fn space_types_while_typing_and_previews_while_browsing() {
        assert_eq!(map_key(Key::Space, NONE, ctx()), None);
        assert_eq!(
            map_key(
                Key::Space,
                NONE,
                KeyCtx {
                    entry_empty: true,
                    ..ctx()
                }
            ),
            Some(Action::QuickLook)
        );
        assert_eq!(
            map_key(
                Key::Space,
                NONE,
                KeyCtx {
                    navigating: true,
                    ..ctx()
                }
            ),
            Some(Action::QuickLook)
        );
        let ql = KeyCtx {
            quicklook: true,
            ..ctx()
        };
        assert_eq!(map_key(Key::Space, NONE, ql), Some(Action::CloseQuickLook));
    }

    #[test]
    fn arrows_follow_the_view() {
        assert_eq!(map_key(Key::Down, NONE, ctx()), Some(Action::Move(1)));
        assert_eq!(map_key(Key::Left, NONE, ctx()), None);
        let grid = KeyCtx {
            view: View::Grid,
            ..ctx()
        };
        assert_eq!(map_key(Key::Down, NONE, grid), Some(Action::Move(4)));
        assert_eq!(map_key(Key::Up, NONE, grid), Some(Action::Move(-4)));
        assert_eq!(map_key(Key::Right, NONE, grid), Some(Action::Move(1)));
        assert_eq!(map_key(Key::Left, CTRL, grid), None);
        assert_eq!(map_key(Key::PageDown, NONE, ctx()), Some(Action::Page(1)));
        assert_eq!(map_key(Key::Tab, NONE, ctx()), Some(Action::ToggleView));
        assert!(Action::Move(1).is_navigation() && !Action::Open.is_navigation());
    }

    #[test]
    fn enter_opens_and_shift_enter_reveals() {
        assert_eq!(map_key(Key::Enter, NONE, ctx()), Some(Action::Open));
        assert_eq!(map_key(Key::Enter, SHIFT, ctx()), Some(Action::Reveal));
    }

    #[test]
    fn backspace_unfolds_only_at_start_with_chips() {
        let at_start = KeyCtx {
            cursor_at_start: true,
            has_folded: true,
            ..ctx()
        };
        assert_eq!(
            map_key(Key::Backspace, NONE, at_start),
            Some(Action::Unfold)
        );
        assert_eq!(
            map_key(
                Key::Backspace,
                NONE,
                KeyCtx {
                    has_folded: false,
                    ..at_start
                }
            ),
            None
        );
        assert_eq!(
            map_key(
                Key::Backspace,
                NONE,
                KeyCtx {
                    cursor_at_start: false,
                    ..at_start
                }
            ),
            None
        );
        assert_eq!(
            map_key(
                Key::Backspace,
                NONE,
                KeyCtx {
                    entry_has_selection: true,
                    ..at_start
                }
            ),
            None
        );
    }

    #[test]
    fn ctrl_backspace_trashes_only_after_an_explicit_selection() {
        assert_eq!(map_key(Key::Backspace, CTRL, ctx()), None);
        assert_eq!(
            map_key(
                Key::Backspace,
                CTRL,
                KeyCtx {
                    entry_empty: true,
                    ..ctx()
                }
            ),
            None
        );
        assert_eq!(
            map_key(
                Key::Backspace,
                CTRL,
                KeyCtx {
                    navigating: true,
                    ..ctx()
                }
            ),
            Some(Action::Trash)
        );
        let selecting = KeyCtx {
            navigating: true,
            entry_has_selection: true,
            ..ctx()
        };
        assert_eq!(map_key(Key::Backspace, CTRL, selecting), None);
    }

    #[test]
    fn alt_mnemonics_open_filter_menus() {
        const ALT: Mods = Mods {
            ctrl: false,
            shift: false,
            alt: true,
        };
        assert_eq!(
            map_key(Key::Char('t'), ALT, ctx()),
            Some(Action::Filter(FilterMenu::Type))
        );
        assert_eq!(
            map_key(Key::Char('s'), ALT, ctx()),
            Some(Action::Filter(FilterMenu::Source))
        );
        assert_eq!(
            map_key(Key::Char('w'), ALT, ctx()),
            Some(Action::Filter(FilterMenu::When))
        );
        assert_eq!(map_key(Key::Char('q'), ALT, ctx()), None);
        assert_eq!(map_key(Key::Char('t'), NONE, ctx()), None);
        assert!(!Action::Filter(FilterMenu::Type).is_navigation());
    }

    #[test]
    fn open_menus_take_arrows_enter_tab_and_escape() {
        assert_eq!(map_menu_key(Key::Down, NONE), Some(MenuAction::Step(1)));
        assert_eq!(map_menu_key(Key::Up, NONE), Some(MenuAction::Step(-1)));
        assert_eq!(map_menu_key(Key::Enter, NONE), Some(MenuAction::Choose));
        assert_eq!(map_menu_key(Key::Space, NONE), Some(MenuAction::Choose));
        assert_eq!(map_menu_key(Key::Escape, NONE), Some(MenuAction::Close));
        assert_eq!(map_menu_key(Key::Tab, NONE), Some(MenuAction::Switch(1)));
        assert_eq!(map_menu_key(Key::Tab, SHIFT), Some(MenuAction::Switch(-1)));
        assert_eq!(map_menu_key(Key::Right, NONE), Some(MenuAction::Switch(1)));
        assert_eq!(map_menu_key(Key::Char('p'), NONE), None);
        assert_eq!(map_menu_key(Key::Down, CTRL), None);
    }

    #[test]
    fn menu_highlight_wraps_and_menus_cycle() {
        assert_eq!(menu_step(0, 6, MenuAction::Step(-1)), 5);
        assert_eq!(menu_step(5, 6, MenuAction::Step(1)), 0);
        assert_eq!(menu_step(2, 6, MenuAction::Last), 5);
        assert_eq!(menu_step(4, 6, MenuAction::First), 0);
        assert_eq!(menu_step(9, 4, MenuAction::Choose), 3);
        assert_eq!(menu_step(0, 0, MenuAction::Step(1)), 0);
        assert_eq!(FilterMenu::When.shift(1), FilterMenu::Type);
        assert_eq!(FilterMenu::Type.shift(-1), FilterMenu::When);
        assert_eq!(FilterMenu::Source.label(), "Source");
    }

    #[test]
    fn copy_defers_to_text_selection() {
        assert_eq!(map_key(Key::Char('c'), CTRL, ctx()), Some(Action::CopyUri));
        assert_eq!(
            map_key(Key::Char('c'), CTRL_SHIFT, ctx()),
            Some(Action::CopyPath)
        );
        assert_eq!(
            map_key(
                Key::Char('c'),
                CTRL,
                KeyCtx {
                    entry_has_selection: true,
                    ..ctx()
                }
            ),
            None
        );
        assert_eq!(map_key(Key::Char('c'), NONE, ctx()), None);
        assert_eq!(map_key(Key::Char('d'), CTRL, ctx()), Some(Action::Dups));
        assert_eq!(map_key(Key::Char('x'), NONE, ctx()), None);
    }
}
