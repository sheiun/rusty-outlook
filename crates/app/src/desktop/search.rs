//! A local filter over the active folder. No query leaves this process.
use super::editor::Editor;
use super::input::Target;
use super::*;

pub(super) struct Search {
    pub(super) query: Editor,
    hits: Vec<usize>,
    cursor: usize,
    scroll: UniformListScrollHandle,
}

fn matches(mail: &Mailbox, query: &str) -> Vec<usize> {
    let Some(folder) = mail.active_folder() else {
        return Vec::new();
    };
    let needle = query.trim().to_lowercase();
    let contains = |value: &str| value.to_lowercase().contains(&needle);
    folder
        .rows()
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            (needle.is_empty()
                || contains(&row.sender)
                || contains(&row.subject)
                || contains(&row.preview)
                || mail.thread(&row.id).is_some_and(|thread| {
                    thread.items().iter().any(|item| {
                        item.sender.as_deref().is_some_and(contains)
                            || item.details.from.as_deref().is_some_and(contains)
                            || item
                                .details
                                .attachments
                                .iter()
                                .flatten()
                                .any(|file| contains(&file.name))
                            || match item.reading_text() {
                                ReadingText::Unique(s)
                                | ReadingText::Normalized(s)
                                | ReadingText::Preview(s) => contains(s),
                                ReadingText::Unavailable => false,
                            }
                    })
                }))
            .then_some(index)
        })
        .collect()
}

impl Search {
    fn new() -> Self {
        Self {
            query: Editor::line(String::new(), Some(128)),
            hits: Vec::new(),
            cursor: 0,
            scroll: UniformListScrollHandle::new(),
        }
    }

    fn reset(&mut self) {
        self.cursor = 0;
        self.scroll = UniformListScrollHandle::new();
    }
}

impl Reader {
    pub(super) fn search_edited(&mut self) {
        if let Some(search) = &mut self.search {
            search.reset();
        }
        self.update_search();
    }

    pub(super) fn update_search(&mut self) {
        if let Some(search) = &mut self.search
            && let Some(mail) = &self.model.mail
        {
            search.hits = matches(mail, &search.query.text);
            search.cursor = search.cursor.min(search.hits.len().saturating_sub(1));
        }
    }

    pub(super) fn toggle_search(&mut self, cx: &mut Context<Self>) {
        if self.writing() || self.model.mail.is_none() {
            return;
        }
        self.drawer = false;
        self.review_link = None;
        self.move_menu = None;
        self.batch.clear();
        self.search = self.search.is_none().then(Search::new);
        self.update_search();
        cx.notify();
    }

    pub(super) fn search_key(&mut self, key: &gpui::Keystroke, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else {
            return;
        };
        match key.key.as_str() {
            "escape" => return self.toggle_search(cx),
            "enter" => {
                if let Some(index) = search.hits.get(search.cursor).copied() {
                    self.search = None;
                    self.select_row(index, cx);
                }
                return;
            }
            "up" | "down" => {
                search.cursor = if key.key == "up" {
                    search.cursor.saturating_sub(1)
                } else {
                    (search.cursor + 1).min(search.hits.len().saturating_sub(1))
                };
                search
                    .scroll
                    .scroll_to_item(search.cursor, ScrollStrategy::Nearest);
                cx.notify();
                return;
            }
            "u" if super::command(&key.modifiers) => {
                search.query.select_all();
                search.query.insert("", false);
            }
            _ => {
                let before = search.query.text.clone();
                search.query.edit(key, false, cx);
                if before == search.query.text {
                    cx.notify();
                    return;
                }
            }
        }
        self.search_edited();
        cx.notify();
    }

    pub(super) fn search_field(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let field = line()
            .id("search")
            .gap_2()
            .px_3()
            .h_8()
            .w(px(if self.compact { 160. } else { 290. }))
            .rounded_md()
            .bg(rgb(self.colors.sidebar))
            .border_1()
            .border_color(rgb(if self.search.is_some() {
                self.colors.blue
            } else {
                self.colors.border
            }))
            .text_sm()
            .child(Icon::Search.draw(self.colors.muted));
        let hint = |text: &'static str| {
            div()
                .truncate()
                .text_color(rgb(self.colors.muted))
                .child(text)
        };
        let Some(search) = &self.search else {
            return field
                .cursor_pointer()
                .child(hint(if self.compact {
                    "Search"
                } else if cfg!(target_os = "macos") {
                    "Search loaded mail · ⌘F"
                } else {
                    "Search loaded mail · Ctrl+F"
                }))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_search(cx)));
        };
        field
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h(px(22.))
                    .when(search.query.text.is_empty(), |d| {
                        d.child(hint("Type to filter…").absolute().inset_0())
                    })
                    .child(self.field(Target::Search, &search.query, cx)),
            )
            .child(
                div()
                    .id("search-close")
                    .cursor_pointer()
                    .child("×")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_search(cx))),
            )
    }

    pub(super) fn search_results(&self, search: &Search, cx: &mut Context<Self>) -> Div {
        let list = uniform_list(
            "results",
            search.hits.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let Some(search) = &this.search else {
                    return vec![];
                };
                range
                    .filter_map(|i| {
                        Some(this.conversation_row(*search.hits.get(i)?, i == search.cursor, cx))
                    })
                    .collect()
            }),
        )
        .track_scroll(&search.scroll)
        .flex_1();
        self.list_pane()
            .child(
                self.header()
                    .px_4()
                    .child(div().truncate().child(folder_name(self.folder())))
                    .child(self.detail(match search.hits.len() {
                        1 => "1 match".into(),
                        n => format!("{n} matches"),
                    })),
            )
            .when(search.hits.is_empty(), |d| {
                d.child(self.empty("No matches in loaded mail"))
            })
            .when(!search.hits.is_empty(), |d| d.child(list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn search_is_limited_to_the_active_folder_and_includes_cached_text() {
        let mail = crate::demo::mailbox(false);
        assert_eq!(matches(&mail, " DESIGN review "), vec![0]);
        assert!(matches(&mail, "Unlisted").is_empty());
        assert_eq!(matches(&mail, "Scans").len(), 0);
        assert_eq!(matches(&mail, "walkthrough"), vec![0]);
    }
}
