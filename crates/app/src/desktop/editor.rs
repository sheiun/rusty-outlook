//! Text editing for the draft, search and calendar fields. Cursor and selection are UTF-8 byte offsets.
use super::input::Target;
use super::*;
use gpui::{
    ClipboardItem, HighlightStyle, Keystroke, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    StyledText, TextLayout,
};
use outlook_core::look::{self, Looks};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(super) struct Editor {
    pub text: String,
    pub cursor: usize,
    pub anchor: usize,
    looks: Looks,
    /// Formatting chosen for the next typed text.
    typing: Option<u8>,
    /// Longest text in characters.
    limit: Option<usize>,
    layout: RefCell<Option<TextLayout>>,
    scroll: ScrollHandle,
    follow: Cell<bool>,
    drag: Option<Drag>,
    undo: VecDeque<Change>,
    redo: Vec<Change>,
}

#[derive(Clone, Copy)]
pub(super) enum Format {
    Bullets,
    Number,
    Quote,
}

/// Steps kept for Undo.
const HISTORY: usize = 500;

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Typed,
    Erased,
    Whole,
}

/// One undoable replacement at a byte offset.
struct Change {
    step: Step,
    start: usize,
    removed: String,
    inserted: String,
    /// Anchor and cursor before the change.
    before: (usize, usize),
    /// Formatting before and after the change.
    looks: (Looks, Looks),
}

impl Change {
    /// Joins a word being typed or a run of deletions into one step.
    fn join(&mut self, next: &Change) -> bool {
        if self.step != next.step {
            return false;
        }
        match self.step {
            Step::Typed => {
                let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
                let joins = next.removed.is_empty()
                    && next.start == self.start + self.inserted.len()
                    && (word(self.inserted.chars().next_back())
                        || !word(next.inserted.chars().next()));
                if joins {
                    self.inserted.push_str(&next.inserted);
                    self.looks.1 = next.looks.1.clone();
                }
                joins
            }
            Step::Erased if next.start + next.removed.len() == self.start => {
                self.start = next.start;
                self.removed.insert_str(0, &next.removed);
                self.looks.1 = next.looks.1.clone();
                true
            }
            Step::Erased if next.start == self.start => {
                self.removed.push_str(&next.removed);
                self.looks.1 = next.looks.1.clone();
                true
            }
            _ => false,
        }
    }
}

/// What a click selects and a drag extends by.
#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Character,
    Word,
    Line,
}

/// A selection in progress, with the part that was pressed first.
struct Drag {
    unit: Unit,
    origin: Range<usize>,
}

impl Editor {
    pub(super) fn new(text: String) -> Self {
        Self {
            text,
            ..Self::default()
        }
    }

    /// A field with its caret after the text.
    pub(super) fn line(text: String, limit: Option<usize>) -> Self {
        let mut field = Self::new(text);
        field.limit = limit;
        field.move_to(field.text.len(), false);
        field
    }

    pub(super) fn select_all(&mut self) {
        self.select(0..self.text.len());
    }

    pub(super) fn selection(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    fn move_to(&mut self, position: usize, extend: bool) {
        let mut position = self.text.floor_char_boundary(position.min(self.text.len()));
        // The caret passes a picture's name in one step.
        if let Some(name) = self.looks.picture(position) {
            position = if position < self.cursor {
                name.start
            } else {
                name.end
            };
        }
        self.typing = None;
        self.cursor = position;
        if !extend {
            self.anchor = self.cursor;
        }
        self.follow.set(true);
    }

    pub(super) fn insert(&mut self, input: &str, multiline: bool) {
        self.change(self.selection(), input, multiline, Step::Whole, false);
    }

    /// Replaces a byte range with platform text and returns its end. Text that
    /// an input method is still composing stays in the same undo step.
    pub(super) fn replace(
        &mut self,
        range: Range<usize>,
        input: &str,
        multiline: bool,
        composing: bool,
    ) -> usize {
        self.change(range, input, multiline, Step::Typed, composing);
        self.cursor
    }

    fn change(
        &mut self,
        range: Range<usize>,
        input: &str,
        multiline: bool,
        step: Step,
        composing: bool,
    ) {
        // A picture's name is replaced as a whole.
        let start = self.looks.picture(range.start);
        let end = self.looks.picture(range.end);
        let range = if range.is_empty() {
            start.map_or(range, |name| name.end..name.end)
        } else {
            start.map_or(range.start, |name| name.start)..end.map_or(range.end, |name| name.end)
        };
        let input = input.replace("\r\n", "\n").replace('\r', "\n");
        // Pasting multiple lines must never concatenate two addresses.
        let input = if multiline {
            input
        } else {
            input.replace(['\n', '\t'], " ")
        };
        let room = self.limit.map_or(usize::MAX, |limit| {
            let kept = self.text.chars().count() - self.text[range.clone()].chars().count();
            limit.saturating_sub(kept)
        });
        let input: String = input
            .chars()
            .filter(|c| !c.is_control() || (multiline && *c == '\n'))
            .take(room)
            .collect();
        let end = range.start + input.len();
        if !range.is_empty() || !input.is_empty() {
            let look = self.typing.unwrap_or_else(|| self.look_near(&range));
            let old = self.looks.clone();
            self.looks.replace(range.clone(), input.len(), look);
            let change = Change {
                looks: (old, self.looks.clone()),
                step,
                start: range.start,
                removed: self.text[range.clone()].to_owned(),
                inserted: input.clone(),
                before: (self.anchor, self.cursor),
            };
            self.text.replace_range(range, &input);
            self.record(change, composing);
        }
        self.move_to(end, false);
    }

    fn record(&mut self, change: Change, composing: bool) {
        self.redo.clear();
        if let Some(last) = self.undo.back_mut() {
            if composing
                && last.step == Step::Typed
                && change.start >= last.start
                && change.start + change.removed.len() == last.start + last.inserted.len()
            {
                last.inserted.truncate(change.start - last.start);
                last.inserted.push_str(&change.inserted);
                last.looks.1 = change.looks.1;
                if last.inserted.is_empty() && last.removed.is_empty() {
                    self.undo.pop_back();
                }
                return;
            }
            if last.join(&change) {
                return;
            }
        }
        if self.undo.len() == HISTORY {
            self.undo.pop_front();
        }
        self.undo.push_back(change);
    }

    pub(super) fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub(super) fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn undo(&mut self) {
        if let Some(change) = self.undo.pop_back() {
            let end = change.start + change.inserted.len();
            self.text.replace_range(change.start..end, &change.removed);
            self.looks = change.looks.0.clone();
            let (anchor, cursor) = change.before;
            self.move_to(anchor, false);
            self.move_to(cursor, true);
            self.redo.push(change);
        }
    }

    fn redo(&mut self) {
        if let Some(change) = self.redo.pop() {
            let end = change.start + change.removed.len();
            self.text.replace_range(change.start..end, &change.inserted);
            self.looks = change.looks.1.clone();
            self.move_to(change.start + change.inserted.len(), false);
            self.undo.push_back(change);
        }
    }

    pub(super) fn with_looks(text: String, looks: Looks) -> Self {
        let mut field = Self::new(text);
        field.looks = looks;
        field
    }

    pub(super) fn looks(&self) -> &Looks {
        &self.looks
    }

    /// The formatting that text at a position continues.
    fn look_near(&self, range: &Range<usize>) -> u8 {
        let position = if range.is_empty() {
            self.text[..range.start]
                .char_indices()
                .next_back()
                .map(|(at, _)| at)
        } else {
            Some(range.start)
        };
        position.map_or(0, |at| self.looks.at(at)) & !look::PICTURE
    }

    /// The formatting shown as chosen for the selection or the next text.
    pub(super) fn look(&self) -> u8 {
        let selection = self.selection();
        if selection.is_empty() {
            return self.typing.unwrap_or_else(|| self.look_near(&selection));
        }
        [look::BOLD, look::ITALIC, look::UNDERLINE, look::STRIKE]
            .into_iter()
            .filter(|look| self.looks.all(selection.clone(), *look))
            .fold(0, |all, look| all | look)
    }

    /// Formats the selection, or the text typed next. Returns whether the
    /// text looks different now.
    pub(super) fn toggle(&mut self, look: u8) -> bool {
        let selection = self.selection();
        let next = self.look() ^ look;
        if selection.is_empty() {
            self.typing = Some(next);
            return false;
        }
        let old = self.looks.clone();
        self.looks.set(selection.clone(), look, next & look != 0);
        let changed = old != self.looks;
        if changed {
            self.record(
                Change {
                    step: Step::Whole,
                    start: selection.start,
                    removed: String::new(),
                    inserted: String::new(),
                    before: (self.anchor, self.cursor),
                    looks: (old, self.looks.clone()),
                },
                false,
            );
        }
        changed
    }

    /// Puts a picture at the caret. Its name stands for it in the text.
    pub(super) fn insert_picture(&mut self, name: &str) {
        self.typing = Some(look::PICTURE);
        self.insert(&format!("[{name}]"), true);
    }

    pub(super) fn select(&mut self, range: Range<usize>) {
        self.move_to(range.start, false);
        self.move_to(range.end, true);
    }

    /// The word, run of spaces or symbol, or the line at a position.
    fn unit_at(&self, position: usize, unit: Unit) -> Range<usize> {
        let position = self.text.floor_char_boundary(position.min(self.text.len()));
        match unit {
            Unit::Character => position..position,
            Unit::Word => self
                .text
                .split_word_bound_indices()
                .map(|(start, word)| start..start + word.len())
                .find(|word| word.contains(&position) && self.text[word.clone()] != *"\n")
                .unwrap_or(position..position),
            Unit::Line => self.line_start(position)..self.line_end(position),
        }
    }

    fn line_start(&self, position: usize) -> usize {
        self.text[..position].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self, position: usize) -> usize {
        self.text[position..]
            .find('\n')
            .map_or(self.text.len(), |i| i + position)
    }

    /// One click places the caret, two select a word and three a line.
    fn press(&mut self, position: usize, clicks: usize, extend: bool) {
        let unit = match clicks {
            0 | 1 => Unit::Character,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        if extend {
            self.move_to(position, true);
        } else {
            self.select(self.unit_at(position, unit));
        }
        let origin = if extend {
            self.anchor..self.anchor
        } else {
            self.selection()
        };
        self.drag = Some(Drag { unit, origin });
    }

    /// Extends the selection to the pointer. The pressed part stays selected.
    fn drag_to(&mut self, position: usize) -> bool {
        let Some(Drag { unit, origin }) = &self.drag else {
            return false;
        };
        let (origin, part) = (origin.clone(), self.unit_at(position, *unit));
        let (anchor, cursor) = if part.start < origin.start {
            (origin.end, part.start)
        } else {
            (origin.start, part.end.max(origin.end))
        };
        if (anchor, cursor) == (self.anchor, self.cursor) {
            return false;
        }
        self.anchor = anchor;
        self.move_to(cursor, true);
        true
    }

    fn previous_word(&self) -> usize {
        self.text[..self.cursor]
            .unicode_word_indices()
            .next_back()
            .map_or(0, |(start, _)| start)
    }

    fn next_word(&self) -> usize {
        self.text[self.cursor..]
            .unicode_word_indices()
            .next()
            .map_or(self.text.len(), |(start, word)| {
                self.cursor + start + word.len()
            })
    }

    pub(super) fn caret(&self, index: usize) -> Option<Bounds<gpui::Pixels>> {
        let point = self.layout.borrow().as_ref()?.position_for_index(index)?;
        Some(Bounds::new(point, size(px(1.5), px(22.))))
    }

    pub(super) fn format_lines(&mut self, style: Format) {
        let range = self.selection();
        let start = self.text[..range.start].rfind('\n').map_or(0, |i| i + 1);
        let end = if !range.is_empty() && self.text[..range.end].ends_with('\n') {
            range.end - 1
        } else {
            self.text[range.end..]
                .find('\n')
                .map_or(self.text.len(), |i| i + range.end)
        };
        let formatted = self.text[start..end]
            .split('\n')
            .enumerate()
            .map(|(i, line)| match style {
                Format::Bullets => format!("• {line}"),
                Format::Number => format!("{}. {line}", i + 1),
                Format::Quote => format!("> {line}"),
            })
            .collect::<Vec<_>>()
            .join("\n");
        // The added marks are plain. The rest keeps its formatting.
        let mut looks = self.looks.clone();
        let mut at = start;
        for (old, new) in self.text[start..end].split('\n').zip(formatted.split('\n')) {
            looks.replace(at..at, new.len() - old.len(), 0);
            at += new.len() + 1;
        }
        self.anchor = start;
        self.cursor = end;
        self.insert(&formatted, true);
        if let Some(last) = self.undo.back_mut() {
            last.looks.1 = looks.clone();
        }
        self.looks = looks;
    }

    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(index, _)| index)
    }

    fn next(&self) -> usize {
        self.cursor
            + self.text[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }

    /// Deletes the selection, or the text up to a position without one.
    fn erase(&mut self, to: usize) {
        let range = if self.selection().is_empty() {
            self.cursor.min(to)..self.cursor.max(to)
        } else {
            self.selection()
        };
        self.change(range, "", true, Step::Erased, false);
    }

    pub(super) fn edit(&mut self, key: &Keystroke, body: bool, cx: &mut Context<Reader>) {
        let extend = key.modifiers.shift;
        let selection = self.selection();
        if super::command(&key.modifiers) {
            match key.key.as_str() {
                "a" => {
                    self.anchor = 0;
                    self.move_to(self.text.len(), true);
                }
                "c" | "x" if !selection.is_empty() => {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        self.text[selection].to_owned(),
                    ));
                    if key.key == "x" {
                        self.insert("", body);
                    }
                }
                "v" => {
                    if let Some(input) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        self.insert(&input, body);
                    }
                }
                "home" | "up" => self.move_to(0, extend),
                "end" | "down" => self.move_to(self.text.len(), extend),
                "left" => self.move_to(self.line_start(self.cursor), extend),
                "right" => self.move_to(self.line_end(self.cursor), extend),
                "backspace" => {
                    self.erase(self.line_start(self.cursor));
                }
                "z" if extend => self.redo(),
                "z" => self.undo(),
                "y" if !cfg!(target_os = "macos") => self.redo(),
                _ => {}
            }
            return;
        }
        if key.modifiers.platform {
            return;
        }
        if key.modifiers.alt {
            match key.key.as_str() {
                "left" => self.move_to(self.previous_word(), extend),
                "right" => self.move_to(self.next_word(), extend),
                "backspace" => self.erase(self.previous_word()),
                _ => {}
            }
            return;
        }
        match key.key.as_str() {
            "home" => self.move_to(self.line_start(self.cursor), extend),
            "end" => self.move_to(self.line_end(self.cursor), extend),
            "left" => self.move_to(
                if extend || selection.is_empty() {
                    self.previous()
                } else {
                    selection.start
                },
                extend,
            ),
            "right" => self.move_to(
                if extend || selection.is_empty() {
                    self.next()
                } else {
                    selection.end
                },
                extend,
            ),
            "up" | "down" => {
                let layout = self.layout.borrow().clone();
                if let Some(layout) = layout
                    && let Some(mut point) = layout.position_for_index(self.cursor)
                {
                    point.y += px(if key.key == "up" { -11. } else { 33. });
                    self.move_to(
                        layout.index_for_position(point).unwrap_or_else(|i| i),
                        extend,
                    );
                }
            }
            "backspace" => self.erase(self.previous()),
            "delete" => self.erase(self.next()),
            "enter" if body => self.insert("\n", body),
            _ => (),
        }
    }

    pub(super) fn render(
        &self,
        target: Target,
        active: bool,
        marked: Option<Range<usize>>,
        input: Option<gpui::AnyElement>,
        colors: Palette,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement + use<> {
        let cursor = self.cursor;
        let highlights = (active && !self.selection().is_empty()).then(|| {
            (
                self.selection(),
                HighlightStyle {
                    background_color: Some(rgb(colors.selection).into()),
                    ..Default::default()
                },
            )
        });
        let highlights = marked
            .map(|range| {
                (
                    range,
                    HighlightStyle {
                        underline: Some(gpui::UnderlineStyle {
                            thickness: px(1.),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )
            })
            .or(highlights);
        let quoted = target
            .multiline()
            .then(|| outlook_core::compose::quoted_history(&self.text))
            .flatten()
            .map(|start| {
                (
                    start..self.text.len(),
                    HighlightStyle {
                        color: Some(rgb(colors.muted).into()),
                        ..Default::default()
                    },
                )
            });
        let looks = self
            .looks
            .runs()
            .iter()
            .map(|run| (run.range.clone(), shown(run.look, colors)))
            .collect::<Vec<_>>();
        let highlights = gpui::combine_highlights(
            gpui::combine_highlights(quoted, looks).collect::<Vec<_>>(),
            highlights,
        );
        // A final space gives the caret a position even on an empty last line.
        let text = StyledText::new(format!("{} ", self.text)).with_highlights(highlights);
        let layout = text.layout().clone();
        let click = layout.clone();
        let menu = layout.clone();
        *self.layout.borrow_mut() = Some(layout.clone());
        let scroll = self.scroll.clone();
        let follow = self.follow.take();
        let reader = cx.entity().downgrade();
        div()
            .id(target.id())
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .line_height(px(22.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.marked = None;
                    let position = click
                        .index_for_position(event.position)
                        .unwrap_or_else(|i| i);
                    if let Some(field) = this.focus_field(target) {
                        field.press(position, event.click_count, event.modifiers.shift);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.marked = None;
                    let position = menu
                        .index_for_position(event.position)
                        .unwrap_or_else(|i| i);
                    let Some(field) = this.focus_field(target) else {
                        return;
                    };
                    let selection = field.selection();
                    // A click on selected text keeps the selection.
                    if selection.is_empty()
                        || !(selection.start..=selection.end).contains(&position)
                    {
                        field.move_to(position, false);
                    }
                    this.editor_menu(target, cx);
                }),
            )
            .child(text)
            .children(input)
            .when(active, |d| {
                d.child(
                    gpui::canvas(
                        |_, _, _| (),
                        move |_, _, window, _| {
                            // Follow the pointer past the edge of the field.
                            let pointer = layout.clone();
                            let dragging = reader.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if !phase.bubble() {
                                    return;
                                }
                                let _ = dragging.update(cx, |this, cx| {
                                    let Some(field) = this.editor_mut(target) else {
                                        return;
                                    };
                                    if event.pressed_button != Some(MouseButton::Left) {
                                        field.drag = None;
                                    } else if field.drag.is_some() {
                                        let position = pointer
                                            .index_for_position(event.position)
                                            .unwrap_or_else(|i| i);
                                        if field.drag_to(position) {
                                            cx.notify();
                                        }
                                    }
                                });
                            });
                            window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                                let _ = reader.update(cx, |this, _| {
                                    if let Some(field) = this.editor_mut(target) {
                                        field.drag = None;
                                    }
                                });
                            });
                            if let Some(point) = layout.position_for_index(cursor) {
                                window.paint_quad(gpui::fill(
                                    Bounds::new(point, size(px(1.5), px(21.))),
                                    rgb(colors.blue),
                                ));
                                if follow {
                                    let bounds = scroll.bounds();
                                    let dy = (bounds.top() - point.y).max(px(0.))
                                        + (bounds.bottom() - point.y - px(22.)).min(px(0.));
                                    if dy != px(0.) {
                                        let mut offset = scroll.offset();
                                        offset.y += dy;
                                        scroll.set_offset(offset);
                                        window.on_next_frame(|window, _| window.refresh());
                                    }
                                }
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
    }
}

fn shown(look: u8, colors: Palette) -> HighlightStyle {
    let has = |bit| look & bit != 0;
    HighlightStyle {
        color: has(look::PICTURE).then(|| rgb(colors.accent).into()),
        font_weight: has(look::BOLD).then_some(FontWeight::BOLD),
        font_style: has(look::ITALIC).then_some(gpui::FontStyle::Italic),
        underline: has(look::UNDERLINE).then(|| gpui::UnderlineStyle {
            thickness: px(1.),
            ..Default::default()
        }),
        strikethrough: has(look::STRIKE).then(|| gpui::StrikethroughStyle {
            thickness: px(1.),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_continues_the_chosen_formatting_and_undo_restores_it() {
        let mut edit = Editor::new("會議 now".into());
        edit.select(0..6);
        assert!(edit.toggle(look::BOLD));
        assert_eq!(edit.look(), look::BOLD);
        edit.move_to(6, false);
        // Input methods replace their unfinished text in place.
        let end = edit.replace(6..6, "ㄕ", true, false);
        edit.replace(6..end, "室", true, true);
        assert_eq!(edit.looks.runs()[0].range, 0..9);
        assert!(!edit.toggle(look::BOLD) && edit.look() == 0);
        edit.replace(9..9, "x", true, false);
        assert_eq!(edit.looks.runs()[0].range, 0..9);
        edit.format_lines(Format::Bullets);
        assert_eq!(edit.text, "• 會議室x now");
        assert_eq!(edit.looks.runs()[0].range, 4..13);
        while edit.can_undo() {
            edit.undo();
        }
        assert!(edit.text == "會議 now" && edit.looks.is_empty());
        while edit.can_redo() {
            edit.redo();
        }
        assert_eq!(edit.looks.runs()[0].range, 4..13);
    }

    #[test]
    fn a_picture_is_passed_and_deleted_as_one() {
        let mut edit = Editor::new("ab".into());
        edit.move_to(1, false);
        edit.insert_picture("picture-00ff.png");
        let end = edit.cursor;
        assert_eq!(end, 19);
        edit.insert("c", true);
        assert_eq!(edit.looks.runs()[0].range, 1..19);
        edit.move_to(end, false);
        edit.move_to(edit.previous(), false);
        assert_eq!(edit.cursor, 1);
        edit.move_to(edit.next(), false);
        assert_eq!(edit.cursor, end);
        edit.erase(edit.previous());
        assert_eq!(edit.text, "acb");
        assert!(edit.looks.is_empty());
        edit.undo();
        assert_eq!(edit.looks.pictures(&edit.text).count(), 1);
    }
    #[test]
    fn list_formatting_stops_before_the_next_line_and_handles_an_empty_last_line() {
        let mut edit = Editor::new("one\ntwo\nthree\n".into());
        edit.move_to(8, true);
        edit.format_lines(Format::Number);
        assert_eq!(edit.text, "1. one\n2. two\nthree\n");
        edit.move_to(edit.text.len(), false);
        edit.format_lines(Format::Bullets);
        assert!(edit.text.ends_with("three\n• "));
    }

    #[test]
    fn clicks_and_drags_select_characters_words_and_lines() {
        let mut edit = Editor::new("one two\n會議 three".into());
        let selected = |edit: &Editor| edit.text[edit.selection()].to_owned();
        edit.press(1, 1, false);
        assert!(edit.selection().is_empty() && !edit.drag_to(1));
        assert!(edit.drag_to(6));
        assert_eq!(selected(&edit), "ne tw");
        assert!(edit.drag_to(0));
        assert_eq!(selected(&edit), "o");
        edit.press(5, 2, false);
        assert_eq!(selected(&edit), "two");
        edit.drag_to(1);
        assert_eq!(selected(&edit), "one two");
        edit.drag_to(17);
        assert_eq!(selected(&edit), "two\n會議 three");
        edit.press(9, 3, false);
        assert_eq!(selected(&edit), "會議 three");
        edit.press(4, 1, false);
        edit.press(7, 1, true);
        assert_eq!(selected(&edit), "two");
        edit.drag = None;
        assert!(!edit.drag_to(0));
        edit.press(usize::MAX, 2, false);
        assert_eq!(edit.cursor, edit.text.len());
    }

    #[test]
    fn undo_steps_back_by_word_deletion_and_paste() {
        let mut edit = Editor::default();
        for c in "hi there".chars() {
            let at = edit.cursor;
            edit.replace(at..at, &c.to_string(), true, false);
        }
        edit.insert(" PASTED", true);
        edit.undo();
        assert_eq!(edit.text, "hi there");
        edit.undo();
        assert_eq!(edit.text, "hi ");
        edit.redo();
        edit.redo();
        assert_eq!((edit.text.as_str(), edit.cursor), ("hi there PASTED", 15));
        assert!(!edit.can_redo());
        for _ in 0..3 {
            edit.erase(edit.previous());
        }
        edit.undo();
        assert_eq!((edit.text.as_str(), edit.cursor), ("hi there PASTED", 15));
        edit.select(0..8);
        edit.insert("x", true);
        assert!(!edit.can_redo());
        edit.undo();
        assert_eq!((edit.selection(), edit.text.len()), (0..8, 15));
        while edit.can_undo() {
            edit.undo();
        }
        assert!(edit.text.is_empty());
    }

    #[test]
    fn undo_never_restores_unfinished_input_method_text() {
        let mut edit = Editor::new("會議".into());
        let end = edit.replace(6..6, "ㄕ", false, false);
        let end = edit.replace(6..end, "ㄕˊ", false, true);
        edit.replace(6..end, "時", false, true);
        assert_eq!(edit.text, "會議時");
        edit.undo();
        assert_eq!(edit.text, "會議");
        edit.redo();
        assert_eq!(edit.text, "會議時");
        // A cancelled composition leaves nothing to undo.
        let mut edit = Editor::default();
        let end = edit.replace(0..0, "ㄕ", false, false);
        edit.replace(0..end, "", false, true);
        assert!(!edit.can_undo());
    }

    #[test]
    fn a_line_keeps_its_limit_and_has_no_breaks() {
        let mut edit = Editor::line("會議時".into(), Some(4));
        edit.insert("間表", false);
        assert_eq!((edit.text.as_str(), edit.cursor), ("會議時間", 12));
        edit.select_all();
        edit.insert("a\nb", false);
        assert_eq!(edit.text, "a b");
    }

    #[test]
    fn edits_preserve_graphemes_and_line_boundaries() {
        let mut edit = Editor::default();
        edit.insert("A\r\nمَرْحَبًا👋🏽", true);
        edit.erase(edit.previous());
        assert_eq!(edit.text, "A\nمَرْحَبًا");
        edit.move_to(2, false);
        edit.erase(edit.next());
        assert_eq!(edit.text, "A\nرْحَبًا");
        edit.move_to(0, true);
        edit.insert("Hi\n", false);
        assert_eq!(edit.text, "Hi رْحَبًا");
        assert_eq!(edit.cursor, 3);
    }
}
