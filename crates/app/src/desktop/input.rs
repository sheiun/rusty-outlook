//! Text from the platform, including input methods that compose text such as
//! Zhuyin or Pinyin. Key handlers keep editing keys and shortcuts only.
use super::editor::Editor;
use super::*;
use gpui::{Bounds, EntityInputHandler, Keystroke, Pixels, Point, UTF16Selection};
use std::ops::Range;

/// The text field that receives typed characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Compose(usize),
    Calendar(usize),
    Search,
    /// A question to the AI program.
    Ask,
}

impl Target {
    pub(super) fn multiline(self) -> bool {
        matches!(
            self,
            Target::Compose(compose::BODY) | Target::Calendar(planner::NOTES)
        )
    }

    pub(super) fn id(self) -> (&'static str, usize) {
        match self {
            Target::Compose(index) => ("edit", index),
            Target::Calendar(index) => ("calendar-text", index),
            Target::Search => ("search-text", 0),
            Target::Ask => ("ask-text", 0),
        }
    }
}

/// Unfinished input method text, as a byte range in one field.
pub(super) struct Marked {
    target: Target,
    range: Range<usize>,
}

/// Byte offset of a UTF-16 offset. Past the end or inside a pair rounds down.
fn from_utf16(text: &str, offset: usize) -> usize {
    let mut units = 0;
    for (index, c) in text.char_indices() {
        units += c.len_utf16();
        if units > offset {
            return index;
        }
    }
    text.len()
}

fn range_from_utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    let start = from_utf16(text, range.start);
    start..from_utf16(text, range.end).max(start)
}

fn range_to_utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    let units = |end: usize| text[..text.floor_char_boundary(end)].encode_utf16().count();
    units(range.start)..units(range.end)
}

/// Whether the platform will deliver this key as text after the key handler.
pub(super) fn types_text(key: &Keystroke) -> bool {
    !key.modifiers.control
        && !key.modifiers.platform
        && !key.modifiers.function
        && key
            .key_char
            .as_ref()
            .is_some_and(|text| !text.is_empty() && !text.chars().any(char::is_control))
}

/// Shortcuts this window answers, besides the application menu's own.
pub(super) fn shortcut(key: &str, editing: bool) -> bool {
    matches!(key, "a" | "f" | "m" | "n" | "r" | "w")
        || editing
            && matches!(
                key,
                "b" | "c"
                    | "i"
                    | "s"
                    | "u"
                    | "v"
                    | "x"
                    | "z"
                    | "enter"
                    | "backspace"
                    | "home"
                    | "end"
                    | "left"
                    | "right"
                    | "up"
                    | "down"
            )
}

/// Whether a held shortcut continues. Commands run once for each press.
pub(super) fn repeats(key: &str) -> bool {
    matches!(key, "left" | "right" | "up" | "down" | "backspace" | "z")
}

impl Reader {
    /// The field that accepts text now. Follows the order in `key_down`.
    pub(super) fn text_target(&self) -> Option<Target> {
        if self.review_link.is_some() {
            return None;
        }
        if self.composing() {
            return (!self.frozen())
                .then(|| self.composer.as_ref()?.text_field().map(Target::Compose))
                .flatten();
        }
        if self.calendar.open {
            let plan = self.calendar.plan.as_ref().filter(|p| p.editable())?;
            return Some(Target::Calendar(plan.focus));
        }
        if self.search.is_some() {
            return Some(Target::Search);
        }
        (self.assist.open && self.assist.asking).then_some(Target::Ask)
    }

    pub(super) fn editor(&self, target: Target) -> Option<&Editor> {
        match target {
            Target::Compose(index) => self.composer.as_ref()?.field(index),
            Target::Calendar(index) => self.calendar.plan.as_ref()?.fields.get(index),
            Target::Search => Some(&self.search.as_ref()?.query),
            Target::Ask => Some(&self.assist.question),
        }
    }

    pub(super) fn editor_mut(&mut self, target: Target) -> Option<&mut Editor> {
        match target {
            Target::Compose(index) => self.composer.as_mut()?.field_mut(index),
            Target::Calendar(index) => self.calendar.plan.as_mut()?.fields.get_mut(index),
            Target::Search => Some(&mut self.search.as_mut()?.query),
            Target::Ask => Some(&mut self.assist.question),
        }
    }

    /// The field, after making it the one that receives keys.
    pub(super) fn focus_field(&mut self, target: Target) -> Option<&mut Editor> {
        self.want_keyboard();
        match target {
            Target::Compose(index) => self.composer.as_mut()?.focus(index),
            Target::Calendar(index) => self.calendar.plan.as_mut()?.focus = index,
            Target::Search => (),
            Target::Ask => self.assist.asking = true,
        }
        self.editor_mut(target)
    }

    /// Sends an editing key to a field, as if it was pressed there.
    pub(super) fn field_key(&mut self, target: Target, key: &Keystroke, cx: &mut Context<Self>) {
        match target {
            Target::Compose(_) => self.compose_key(key, cx),
            Target::Calendar(_) => {
                self.calendar_key(key, cx);
            }
            Target::Search => self.search_key(key, cx),
            Target::Ask => self.assist_key(key, cx),
        }
    }

    pub(super) fn marked_range(&self, target: Target) -> Option<Range<usize>> {
        let marked = self.marked.as_ref().filter(|m| m.target == target)?;
        self.editor(target)?
            .text
            .get(marked.range.clone())
            .is_some()
            .then(|| marked.range.clone())
    }

    fn replace_input(
        &mut self,
        range: Option<Range<usize>>,
        input: &str,
        mark: bool,
        selected: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.text_target() else {
            return;
        };
        let Some(field) = self.editor(target) else {
            return;
        };
        let (text, selection) = (field.text.as_str(), field.selection());
        let marked = self.marked_range(target);
        let range = range
            .map(|range| range_from_utf16(text, &range))
            .or_else(|| marked.clone())
            .unwrap_or(selection);
        let start = range.start;
        let composing = marked.as_ref() == Some(&range);
        let Some(field) = self.editor_mut(target) else {
            return;
        };
        let end = field.replace(range, input, target.multiline(), composing);
        self.marked = (mark && end > start).then_some(Marked {
            target,
            range: start..end,
        });
        if self.marked.is_some()
            && let (Some(selected), Some(field)) = (selected, self.editor_mut(target))
        {
            let inner = range_from_utf16(&field.text[start..end], &selected);
            field.select(start + inner.start..start + inner.end);
        }
        match target {
            Target::Compose(_) => self.changed(cx),
            Target::Search => self.search_edited(),
            Target::Ask => (),
            Target::Calendar(_) => self.plan_edited(cx),
        }
        self.recipient_edited(target, cx);
        cx.notify();
    }

    /// Draws a field outside the composer.
    pub(super) fn field(
        &self,
        target: Target,
        field: &Editor,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active = self.text_target() == Some(target);
        let marked = self.marked_range(target).filter(|_| active);
        let input = active.then(|| self.input_area(cx).into_any_element());
        field.render(target, active, marked, input, self.colors, cx)
    }

    /// Registers the active field with the platform while it is painted.
    /// The parent must be positioned so that candidates appear beside it.
    pub(super) fn input_area(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let focus = self.focus.clone();
        let reader = cx.entity();
        gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                window.handle_input(&focus, gpui::ElementInputHandler::new(bounds, reader), cx);
            },
        )
        .absolute()
        .inset_0()
    }
}

impl EntityInputHandler for Reader {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text = &self.editor(self.text_target()?)?.text;
        let range = range_from_utf16(text, &range);
        *adjusted = Some(range_to_utf16(text, &range));
        Some(text[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let field = self.editor(self.text_target()?)?;
        Some(UTF16Selection {
            range: range_to_utf16(&field.text, &field.selection()),
            reversed: field.cursor < field.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let target = self.text_target()?;
        let range = self.marked_range(target)?;
        Some(range_to_utf16(&self.editor(target)?.text, &range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_input(range, text, false, None, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_input(range, text, true, selected, cx);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let field = self.editor(self.text_target()?)?;
        field
            .caret(from_utf16(&field.text, range.start))
            .or(Some(element))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        self.text_target().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_offsets_follow_chinese_and_emoji() {
        let text = "a中👋b";
        assert_eq!(range_from_utf16(text, &(1..2)), 1..4);
        assert_eq!(range_from_utf16(text, &(2..4)), 4..8);
        assert_eq!(range_from_utf16(text, &(3..99)), 4..9);
        assert_eq!(range_to_utf16(text, &(4..8)), 2..4);
    }

    #[test]
    fn a_held_paste_runs_once_while_movement_continues() {
        assert!(!repeats("v") && !repeats("x") && !repeats("f"));
        assert!(repeats("left") && repeats("backspace"));
        assert!(shortcut("v", true) && !shortcut("v", false));
        // Left to macOS: quit, hide and switching windows.
        assert!(["q", "h", "`"].iter().all(|key| !shortcut(key, true)));
    }

    #[test]
    fn only_plain_characters_are_left_to_the_platform() {
        let key = |text: Option<&str>| Keystroke {
            key_char: text.map(String::from),
            ..Default::default()
        };
        assert!(types_text(&key(Some("中"))) && types_text(&key(Some(" "))));
        assert!(!types_text(&key(None)) && !types_text(&key(Some("\n"))));
        let mut shortcut = key(Some("v"));
        shortcut.modifiers.platform = true;
        assert!(!types_text(&shortcut));
    }
}
