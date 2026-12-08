use crate::app::Finder;
use gpui::{
    App, Bounds, ContentMask, Context, ElementId, ElementInputHandler, Entity, EntityInputHandler,
    GlobalElementId, Hsla, IntoElement, LayoutId, PaintQuad, Pixels, Point, ShapedLine,
    SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, fill, point, px,
    relative, size,
};
use kura_ui::state::reveal_scroll;

const CARET_PAD: f32 = 12.;
use std::ops::Range;

#[derive(Default)]
pub struct Field {
    pub text: String,
    pub sel: Range<usize>,
    pub reversed: bool,
    pub marked: Option<Range<usize>>,
    pub layout: Option<ShapedLine>,
    pub bounds: Option<Bounds<Pixels>>,
    pub scroll_x: Pixels,
}

impl Field {
    pub fn cursor(&self) -> usize {
        if self.reversed {
            self.sel.start
        } else {
            self.sel.end
        }
    }

    pub fn has_selection(&self) -> bool {
        !self.sel.is_empty()
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.has_selection().then(|| &self.text[self.sel.clone()])
    }

    pub fn set(&mut self, text: String, cursor: usize) {
        let mut c = cursor.min(text.len());
        while !text.is_char_boundary(c) {
            c -= 1;
        }
        self.text = text;
        self.sel = c..c;
        self.reversed = false;
        self.marked = None;
    }

    pub fn move_to(&mut self, offset: usize) {
        self.sel = offset..offset;
        self.reversed = false;
    }

    pub fn select_to(&mut self, offset: usize) {
        if self.reversed {
            self.sel.start = offset;
        } else {
            self.sel.end = offset;
        }
        if self.sel.end < self.sel.start {
            self.reversed = !self.reversed;
            self.sel = self.sel.end..self.sel.start;
        }
    }

    pub fn prev_boundary(&self, offset: usize) -> usize {
        self.text[..offset]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    pub fn next_boundary(&self, offset: usize) -> usize {
        self.text[offset..]
            .chars()
            .next()
            .map_or(self.text.len(), |c| offset + c.len_utf8())
    }

    pub fn prev_word(&self, offset: usize) -> usize {
        let head = self.text[..offset].trim_end();
        head.rfind(char::is_whitespace).map_or(0, |i| i + 1)
    }

    pub fn left(&mut self, extend: bool) {
        if extend {
            self.select_to(self.prev_boundary(self.cursor()));
        } else if self.has_selection() {
            self.move_to(self.sel.start);
        } else {
            self.move_to(self.prev_boundary(self.cursor()));
        }
    }

    pub fn right(&mut self, extend: bool) {
        if extend {
            self.select_to(self.next_boundary(self.cursor()));
        } else if self.has_selection() {
            self.move_to(self.sel.end);
        } else {
            self.move_to(self.next_boundary(self.cursor()));
        }
    }

    pub fn home(&mut self, extend: bool) {
        if extend {
            self.select_to(0)
        } else {
            self.move_to(0)
        }
    }

    pub fn end(&mut self, extend: bool) {
        let end = self.text.len();
        if extend {
            self.select_to(end)
        } else {
            self.move_to(end)
        }
    }

    pub fn select_all(&mut self) {
        self.sel = 0..self.text.len();
        self.reversed = false;
    }

    pub fn replace(&mut self, range: Option<Range<usize>>, new: &str) {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.sel.clone());
        let new: String = new
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        self.text.replace_range(range.clone(), &new);
        let at = range.start + new.len();
        self.sel = at..at;
        self.reversed = false;
        self.marked = None;
    }

    pub fn backspace(&mut self, word: bool) -> bool {
        if !self.has_selection() {
            let c = self.cursor();
            if c == 0 {
                return false;
            }
            let from = if word {
                self.prev_word(c)
            } else {
                self.prev_boundary(c)
            };
            self.sel = from..c;
        }
        self.replace(None, "");
        true
    }

    pub fn delete(&mut self) -> bool {
        if !self.has_selection() {
            let c = self.cursor();
            if c >= self.text.len() {
                return false;
            }
            self.sel = c..self.next_boundary(c);
        }
        self.replace(None, "");
        true
    }

    pub fn utf8_at_utf16(&self, offset: usize) -> usize {
        let mut utf8 = 0;
        let mut utf16 = 0;
        for ch in self.text.chars() {
            if utf16 >= offset {
                break;
            }
            utf16 += ch.len_utf16();
            utf8 += ch.len_utf8();
        }
        utf8
    }

    pub fn utf16_at_utf8(&self, offset: usize) -> usize {
        let mut utf16 = 0;
        let mut utf8 = 0;
        for ch in self.text.chars() {
            if utf8 >= offset {
                break;
            }
            utf8 += ch.len_utf8();
            utf16 += ch.len_utf16();
        }
        utf16
    }

    fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.utf16_at_utf8(r.start)..self.utf16_at_utf8(r.end)
    }

    fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.utf8_at_utf16(r.start)..self.utf8_at_utf16(r.end)
    }

    pub fn index_for_point(&self, p: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (self.bounds.as_ref(), self.layout.as_ref()) else {
            return self.text.len();
        };
        if self.text.is_empty() {
            return 0;
        }
        line.closest_index_for_x(p.x - bounds.left() + self.scroll_x)
            .min(self.text.len())
    }
}

impl EntityInputHandler for Finder {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let f = &self.field;
        let r = f.range_from_utf16(&range);
        actual.replace(f.range_to_utf16(&r));
        Some(f.text[r].to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.field.range_to_utf16(&self.field.sel),
            reversed: self.field.reversed,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.field
            .marked
            .as_ref()
            .map(|r| self.field.range_to_utf16(r))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.field.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_text() {
            return;
        }
        let r = range.map(|r| self.field.range_from_utf16(&r));
        self.field.replace(r, text);
        self.text_changed(cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        new_sel: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_text() {
            return;
        }
        let f = &mut self.field;
        let range = range
            .map(|r| f.range_from_utf16(&r))
            .or_else(|| f.marked.clone())
            .unwrap_or_else(|| f.sel.clone());
        f.text.replace_range(range.clone(), text);
        f.marked = (!text.is_empty()).then(|| range.start..range.start + text.len());
        f.sel = new_sel
            .map(|r| {
                let local = Field {
                    text: text.to_string(),
                    ..Default::default()
                };
                let r = local.range_from_utf16(&r);
                range.start + r.start..range.start + r.end
            })
            .unwrap_or_else(|| range.start + text.len()..range.start + text.len());
        f.reversed = false;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.field.layout.as_ref()?;
        let r = self.field.range_from_utf16(&range);
        let left = bounds.left() - self.field.scroll_x;
        Some(Bounds::from_corners(
            point(left + line.x_for_index(r.start), bounds.top()),
            point(left + line.x_for_index(r.end), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        p: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let local = self.field.bounds?.localize(&p)?;
        let line = self.field.layout.as_ref()?;
        let idx = line.index_for_x(p.x - local.x + self.field.scroll_x)?;
        Some(self.field.utf16_at_utf8(idx))
    }
}

pub struct SearchText {
    pub view: Entity<Finder>,
    pub placeholder: SharedString,
    pub text_color: Hsla,
    pub placeholder_color: Hsla,
    pub caret: Hsla,
    pub selection: Hsla,
}

pub struct Prepaint {
    line: Option<ShapedLine>,
    caret: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    scroll_x: Pixels,
}

impl IntoElement for SearchText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl gpui::Element for SearchText {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let f = &self.view.read(cx).field;
        let style = window.text_style();
        let empty = f.text.is_empty();
        let shown: SharedString = if empty {
            self.placeholder.clone()
        } else {
            f.text.clone().into()
        };
        let base = TextRun {
            len: shown.len(),
            font: style.font(),
            color: if empty {
                self.placeholder_color
            } else {
                self.text_color
            },
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match f.marked.as_ref().filter(|_| !empty) {
            Some(m) => [
                TextRun {
                    len: m.start,
                    ..base.clone()
                },
                TextRun {
                    len: m.end - m.start,
                    underline: Some(UnderlineStyle {
                        color: Some(self.text_color),
                        thickness: px(1.),
                        wavy: false,
                    }),
                    ..base.clone()
                },
                TextRun {
                    len: shown.len() - m.end,
                    ..base
                },
            ]
            .into_iter()
            .filter(|r| r.len > 0)
            .collect(),
            None => vec![base],
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(shown, font_size, &runs, None);
        let caret_x = if empty {
            px(0.)
        } else {
            line.x_for_index(f.cursor())
        };
        let scroll_x = if empty {
            px(0.)
        } else {
            px(reveal_scroll(
                f.scroll_x.into(),
                caret_x.into(),
                line.width.into(),
                bounds.size.width.into(),
                CARET_PAD,
            ))
        };
        let left = bounds.left() - scroll_x;
        let (selection, caret) = if f.sel.is_empty() {
            let at = point(left + caret_x, bounds.top() + px(1.));
            (
                None,
                Some(fill(
                    Bounds::new(at, size(px(1.5), bounds.size.height - px(2.))),
                    self.caret,
                )),
            )
        } else {
            let a = point(left + line.x_for_index(f.sel.start), bounds.top());
            let b = point(left + line.x_for_index(f.sel.end), bounds.bottom());
            (Some(fill(Bounds::from_corners(a, b), self.selection)), None)
        };
        Prepaint {
            line: Some(line),
            caret,
            selection,
            scroll_x,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.view.read(cx).focus.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );
        let Some(line) = prepaint.line.take() else {
            return;
        };
        let scroll_x = prepaint.scroll_x;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if let Some(sel) = prepaint.selection.take() {
                window.paint_quad(sel);
            }
            let origin = point(bounds.left() - scroll_x, bounds.top());
            let _ = line.paint(origin, window.line_height(), window, cx);
            if focus.is_focused(window)
                && let Some(caret) = prepaint.caret.take()
            {
                window.paint_quad(caret);
            }
        });
        let text_shown = !self.view.read(cx).field.text.is_empty();
        self.view.update(cx, |v, _| {
            v.field.layout = text_shown.then_some(line);
            v.field.bounds = Some(bounds);
            v.field.scroll_x = scroll_x;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::Field;

    fn field(text: &str, cursor: usize) -> Field {
        let mut f = Field::default();
        f.set(text.into(), cursor);
        f
    }

    #[test]
    fn edits_respect_char_boundaries() {
        let mut f = field("café", 5);
        assert!(f.backspace(false));
        assert_eq!(f.text, "caf");
        f.set("naïve".into(), 3);
        assert_eq!(f.cursor(), 2);
        f.right(false);
        assert_eq!(f.cursor(), 4);
        assert!(f.delete());
        assert_eq!(f.text, "naïe");
        assert!(!field("", 0).backspace(false));
        assert!(!field("ab", 2).delete());
    }

    #[test]
    fn word_backspace_and_selection() {
        let mut f = field("pdfs from gmail  ", 17);
        f.backspace(true);
        assert_eq!(f.text, "pdfs from ");
        f.select_all();
        assert_eq!(f.selected_text(), Some("pdfs from "));
        f.replace(None, "x\ny");
        assert_eq!((f.text.as_str(), f.cursor()), ("x y", 3));
        f.home(true);
        assert_eq!((f.sel.clone(), f.reversed), (0..3, true));
        f.left(false);
        assert_eq!(f.cursor(), 0);
    }

    #[test]
    fn utf16_offsets_round_trip() {
        let f = field("a😀b", 0);
        assert_eq!(f.utf16_at_utf8(5), 3);
        assert_eq!(f.utf8_at_utf16(3), 5);
        assert_eq!(f.utf8_at_utf16(99), f.text.len());
    }
}
