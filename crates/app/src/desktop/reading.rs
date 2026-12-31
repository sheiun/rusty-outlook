//! Render only inert text. Expanding an item switches between local bodies.
use super::*;
use outlook_core::{Body, Thread};
use outlook_web::{FolderRole, RichBlock, RichDocument, rich_document};

/// A conversation covers every folder. Deleted messages are left out, unless
/// nothing else remains.
pub(super) fn without_deleted<'a>(
    thread: &'a Thread,
    roles: &HashMap<FolderId, FolderRole>,
) -> Vec<&'a Item> {
    let kept: Vec<_> = thread
        .items()
        .iter()
        .filter(|item| {
            item.folder.as_ref().and_then(|id| roles.get(id)) != Some(&FolderRole::Deleted)
        })
        .collect();
    if kept.is_empty() {
        thread.items().iter().collect()
    } else {
        kept
    }
}

impl Reader {
    /// The messages on screen, which are also the ones replies and AI help use.
    pub(super) fn shown_items<'a>(&self, thread: &'a Thread) -> Vec<&'a Item> {
        let roles = &self.model.mode.roles;
        if roles.get(&self.folder().id) == Some(&FolderRole::Deleted)
            || (self.show_deleted.is_some() && self.show_deleted == self.selected_id())
        {
            return thread.items().iter().collect();
        }
        without_deleted(thread, roles)
    }

    fn toggle_deleted(&mut self, cx: &mut Context<Self>) {
        let id = self.selected_id();
        self.show_deleted = if self.show_deleted == id { None } else { id };
        cx.notify();
    }

    /// Says that messages are hidden, or how to hide them again.
    fn deleted_line(&self, thread: &Thread, cx: &mut Context<Self>) -> Option<Div> {
        let hidden = thread.items().len() - self.shown_items(thread).len();
        let (note, label) = if hidden > 0 {
            let note = match hidden {
                1 => "1 deleted message hidden".into(),
                n => format!("{n} deleted messages hidden"),
            };
            (note, "Show")
        } else if self.show_deleted.is_some()
            && self.show_deleted == self.selected_id()
            && without_deleted(thread, &self.model.mode.roles).len() < thread.items().len()
        {
            ("Deleted messages shown".into(), "Hide")
        } else {
            return None;
        };
        Some(
            line()
                .px_6()
                .h_9()
                .gap_2()
                .flex_shrink_0()
                .bg(rgb(self.colors.sidebar))
                .child(self.detail(note))
                .child(
                    div()
                        .id("deleted-messages")
                        .cursor_pointer()
                        .text_sm()
                        .text_color(rgb(self.colors.blue))
                        .child(label)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_deleted(cx))),
                ),
        )
    }

    pub(super) fn toggle_text(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_id()
            && let Some(thread) = self.mail().thread(&id)
            && self.has_history(thread)
        {
            self.expanded = !self.expanded;
            cx.notify();
        }
    }

    fn has_history(&self, thread: &Thread) -> bool {
        self.shown_items(thread)
            .iter()
            .any(|item| item.alternate_text().is_some() || self.formatted_history(item))
    }

    fn received(&self, time: SystemTime) -> String {
        if self.config.is_some() {
            return format!("{} UTC", clock(time));
        }
        local_time(time, "%Y-%m-%d · %H:%M")
    }

    fn message(
        &self,
        thread: Option<&Thread>,
        item: &Item,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let sender = item.sender.as_deref().unwrap_or("Unknown sender");
        let folder = item.folder.as_ref().and_then(|id| self.mail().folder(id));
        let parent = thread
            .and_then(|t| t.parent_item(&item.id))
            .and_then(|i| i.sender.as_deref());
        let (text, note) = match item.reading_text() {
            ReadingText::Unique(text) if self.expanded || thread.is_none() => {
                (item.alternate_text().unwrap_or(text), None)
            }
            ReadingText::Unique(text) | ReadingText::Normalized(text) => (text, None),
            ReadingText::Preview(text) => (text, Some("Preview only")),
            ReadingText::Unavailable => ("No plain text available.", None),
        };
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let document = match item.unique_body() {
            Some(Body::Html(html))
                if self
                    .config
                    .is_some_and(|c| c.scenario == Scenario::Showcase) =>
            {
                rich_document(html)
            }
            _ => None,
        };
        let files = item.details.attachments.as_deref().unwrap_or_default();
        let inline = files
            .iter()
            .filter(|file| file.inline)
            .count()
            .max(document.as_ref().map_or(0, |doc| doc.inline_images));
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_3()
            .when(thread.is_some(), |d| {
                d.my_2()
                    .p_4()
                    .rounded_lg()
                    .border_1()
                    .bg(rgb(self.colors.surface))
            })
            .border_color(rgb(self.colors.border))
            .on_mouse_down(MouseButton::Right, {
                let key = item.id.clone();
                cx.listener(move |this, _, _, cx| this.message_menu(&key, cx))
            })
            .child(
                line()
                    .gap_3()
                    .child(avatar(sender))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(sender.to_owned()),
                            )
                            .when_some(parent, |d, name| {
                                let reply = if self.config.is_some() && name == "You" {
                                    "In reply to you".to_owned()
                                } else {
                                    format!("In reply to {name}")
                                };
                                d.child(self.detail(reply).truncate())
                            }),
                    )
                    .child(
                        div()
                            .max_w(gpui::relative(0.5))
                            .text_right()
                            .when_some(folder, |d, f| {
                                d.child(self.detail(folder_name(f)).truncate())
                            })
                            .when_some(item.received_at, |d, time| {
                                d.child(self.detail(self.received(time)).truncate())
                            }),
                    ),
            )
            .when_some(
                item.details.from.as_ref().filter(|a| a.as_str() != sender),
                |d, a| d.child(self.detail(single_line(a)).truncate()),
            )
            .children(
                [("To", &item.details.to), ("Cc", &item.details.cc)]
                    .into_iter()
                    .filter_map(|(label, people)| {
                        let people = people.as_ref().filter(|v| !v.is_empty())?;
                        Some(
                            self.detail(format!(
                                "{label}  {}",
                                single_line(
                                    &people
                                        .iter()
                                        .map(ToString::to_string)
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            ))
                            .truncate(),
                        )
                    }),
            )
            .when(thread.is_some() && item.details.is_read.is_some(), |d| {
                d.child(self.message_action(index, item, cx))
            })
            .when(self.can_open_draft(item), |d| {
                d.child(self.edit_draft_button(item, index, cx))
            })
            .when(
                thread.is_some()
                    && self.composer.is_none()
                    && !self.writing()
                    && compose::can_respond(item),
                |d| d.child(self.responses(item, index, cx)),
            )
            .children(self.voting(thread, item, index, cx))
            .when_some(note.filter(|_| document.is_none()), |d, label| {
                d.child(self.detail(label.into()))
            })
            .children(self.meeting_card(thread, item, index, cx))
            .child(self.formatted_message(
                item,
                index,
                |cx| {
                    if let Some(document) = document {
                        return self.rich_message(item, index, document, cx);
                    }
                    div().line_height(px(23.)).max_w(px(760.)).children(
                        text.splitn(256, "\n\n")
                            .enumerate()
                            .map(|(i, paragraph)| self.paragraph(paragraph, index * 256 + i, cx)),
                    )
                },
                cx,
            ))
            .when(inline > 0, |d| {
                let key = (item.id.clone(), "Inline attachments");
                let open = self.expanded_sections.contains(&key);
                let status = if open {
                    "Hide files of pictures in this message"
                } else {
                    "List files of pictures in this message"
                };
                if self.config.is_some() {
                    return d
                        .child(self.detail(format!("{inline} inline images · images not loaded")));
                }
                d.child(
                    div()
                        .id(("inline-attachments", index))
                        .cursor_pointer()
                        .text_color(rgb(self.colors.blue))
                        .text_sm()
                        .child(format!("{status} ({inline})"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded_sections.remove(&key) {
                                this.expanded_sections.insert(key.clone());
                            }
                            cx.notify();
                        })),
                )
                .when(open, |d| {
                    d.children(
                        files
                            .iter()
                            .enumerate()
                            .filter(|(_, file)| file.inline)
                            .map(|(i, a)| self.attachment(item, a, (index, i), cx)),
                    )
                })
            })
            .children(
                files
                    .iter()
                    .enumerate()
                    .filter(|(_, file)| !file.inline)
                    .map(|(i, a)| self.attachment(item, a, (index, i), cx)),
            )
    }

    fn rich_message(
        &self,
        item: &Item,
        index: usize,
        doc: RichDocument,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut content = div().flex().flex_col().gap_3().max_w(px(760.)).children(
            doc.blocks
                .into_iter()
                .enumerate()
                .map(|(offset, block)| self.rich_block(block, (index, "body", offset), cx)),
        );
        if doc.blocked_images > 0 {
            content = content
                .child(self.detail(format!("Remote images blocked: {}", doc.blocked_images)));
        }
        for (label, blocks) in [("Signature", doc.signature), ("Quoted history", doc.quoted)] {
            if blocks.is_empty() {
                continue;
            }
            let key = (item.id.clone(), label);
            let open = self.expanded_sections.contains(&key);
            content = content.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(self.colors.sidebar))
                    .child(
                        div()
                            .id((label, index))
                            .cursor_pointer()
                            .text_color(rgb(self.colors.blue))
                            .child(if open {
                                format!("Hide {label}")
                            } else {
                                format!("Show {label}")
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.expanded_sections.remove(&key) {
                                    this.expanded_sections.insert(key.clone());
                                }
                                cx.notify();
                            })),
                    )
                    .when(open, |d| {
                        d.children(blocks.into_iter().enumerate().map(|(offset, block)| {
                            self.rich_block(block, (index, label, offset), cx)
                        }))
                    }),
            );
        }
        content
    }

    fn rich_block(
        &self,
        block: RichBlock,
        id: (usize, &'static str, usize),
        cx: &mut Context<Self>,
    ) -> Div {
        match block {
            RichBlock::Heading(text) => div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .when(rtl(&text), |d| d.text_right())
                .child(text),
            RichBlock::Paragraph(text) => div()
                .line_height(px(23.))
                .when(rtl(&text), |d| d.text_right())
                .child(text),
            RichBlock::Link { text, href } => self.document_link(text, &href, id, cx),
            RichBlock::Table(rows) => {
                let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
                div()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(self.colors.border))
                    .children(rows.into_iter().enumerate().map(|(index, mut cells)| {
                        cells.resize(columns, String::new());
                        div()
                            .flex()
                            .when(index % 2 == 0, |d| d.bg(rgb(self.colors.sidebar)))
                            .children(cells.into_iter().map(|cell| {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .p_2()
                                    .text_sm()
                                    .when(rtl(&cell), |d| d.text_right())
                                    .child(cell)
                            }))
                    }))
            }
        }
    }

    fn reading_header(&self, row: &Conversation, label: String) -> Div {
        self.header()
            .h_auto()
            .min_h_16()
            .px_6()
            .py_2()
            .child(
                div()
                    .id("subject")
                    .flex_1()
                    .min_w_0()
                    .max_h(px(104.))
                    .overflow_y_scroll()
                    .line_height(px(26.))
                    .when(rtl(&row.subject), |d| d.text_right())
                    .child(single_line(&row.subject)),
            )
            .child(self.detail(label))
    }

    fn preview(&self, row: &Conversation, cx: &mut Context<Self>) -> Div {
        let mode = &self.model.mode;
        let single = mode.messages.get(&row.id);
        let opened = matches!(single, Some(InboxMessage::Open(_)));
        let denied = mode.access.threads == Access::Unavailable;
        let label = if opened { "Message" } else { "Preview" };
        let note = match &self.model.pending {
            Some(Action::Message(..) | Action::Thread(_) | Action::OpenInbox) => {
                "Loading conversation…"
            }
            _ if opened => "Other replies may be missing.",
            _ if denied || matches!(single, Some(InboxMessage::NoText)) => {
                "Only the preview is available."
            }
            _ => "Couldn’t load this conversation.",
        };
        let when = self.received(row.received_at);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(self.reading_header(row, label.into()))
            .child(
                div()
                    .id("preview")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.body_scroll)
                    .px_6()
                    .bg(rgb(self.colors.canvas))
                    .py_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .map(|d| {
                        if let Some(InboxMessage::Open(item)) = single {
                            return d.child(self.message(None, item, 0, cx));
                        }
                        d.child(
                            line()
                                .flex_shrink_0()
                                .gap_3()
                                .child(avatar(&row.sender))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(row.sender.clone()),
                                        )
                                        .child(self.detail(when)),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .line_height(px(23.))
                                .when(rtl(&row.preview), |d| d.text_right())
                                .child(if row.preview.trim().is_empty() {
                                    "No preview available.".to_owned()
                                } else {
                                    row.preview.replace("\r\n", "\n").replace('\r', "\n")
                                }),
                        )
                    })
                    .when(row.has_attachments, |d| {
                        d.child(self.detail("Attachments unavailable".into()))
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .border_t_1()
                            .border_color(rgb(self.colors.border))
                            .pt_4()
                            .child(self.detail(note.into())),
                    )
                    .when(self.model.pending.is_none() && !opened && !denied, |d| {
                        d.child(self.read_button("open-thread", "Try again", Self::retry, cx))
                    }),
            )
    }

    pub(super) fn reading_pane(&self, cx: &mut Context<Self>) -> Div {
        if let Some(link) = &self.review_link {
            return self.link_prompt(link, cx);
        }
        if self.search.is_some() {
            return self.empty("Select a search result");
        }
        if !self.batch.is_empty() {
            return self.batch_panel(cx);
        }
        let Some(row) = self.selected.and_then(|i| self.folder().rows().get(i)) else {
            return self.empty("Select a conversation");
        };
        if let Some(preview) = self.visible_preview() {
            return self.preview_pane(preview, 0., cx);
        }
        let Some(thread) = self.mail().thread(&row.id) else {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(self.response_bar(cx))
                .children(self.assist_panel(cx))
                .child(self.preview(row, cx).min_h_0());
        };
        let items = self.shown_items(thread);
        let n = items.len();
        let label = if n == 1 {
            "1 message".into()
        } else {
            format!("{n} messages")
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(self.reading_header(row, label))
            .child(self.response_bar(cx))
            .children(self.assist_panel(cx))
            .when(self.show_toolbar(), |d| d.child(self.toolbar(cx)))
            .when_some(self.move_menu.as_ref(), |d, menu| {
                d.child(self.move_picker(menu, cx))
            })
            .when(self.has_history(thread), |d| {
                d.child(
                    line()
                        .px_6()
                        .h_9()
                        .flex_shrink_0()
                        .bg(rgb(self.colors.sidebar))
                        .child(
                            div()
                                .id("body-format")
                                .cursor_pointer()
                                .text_sm()
                                .text_color(rgb(self.colors.blue))
                                .child(if self.expanded {
                                    "Hide quoted history · H"
                                } else {
                                    "Show quoted history · H"
                                })
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_text(cx))),
                        ),
                )
            })
            .children(self.deleted_line(thread, cx))
            .when(thread.truncated || thread.unsupported > 0, |d| {
                let note = match (thread.truncated, thread.unsupported) {
                    (true, 0) => "Some messages or text were truncated.".into(),
                    (true, n) => format!("Truncated · {n} protected or unsupported"),
                    (false, n) => format!("{n} protected or unsupported"),
                };
                d.child(div().px_6().py_2().child(self.detail(note)))
            })
            .child(
                div()
                    .id("thread")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.body_scroll)
                    .px_6()
                    .when(n == 0, |d| {
                        d.child(
                            div()
                                .pt_5()
                                .child(self.detail("No readable messages returned.".into())),
                        )
                    })
                    .children(
                        items
                            .iter()
                            .enumerate()
                            .map(|(index, item)| self.message(Some(thread), item, index, cx)),
                    )
                    .when(!thread.failed().is_empty(), |d| {
                        if self.model.mode.access.items == Access::Unavailable {
                            return d.child(div().py_4().child(
                                self.detail("Additional message bodies are unavailable.".into()),
                            ));
                        }
                        let hidden = |id: &outlook_core::ItemId| {
                            thread.items().iter().any(|item| &item.id == id)
                                && items.iter().all(|item| &item.id != id)
                        };
                        let failed = thread.failed().iter().filter(|id| !hidden(id));
                        d.children(failed.enumerate().map(|(index, id)| {
                            let action = Action::Retry(row.id.clone(), id.clone());
                            let label = items
                                .iter()
                                .position(|i| &i.id == id)
                                .map(|i| format!("Message {} needs text.", i + 1))
                                .unwrap_or_else(|| "A message couldn’t load.".into());
                            line().justify_between().py_4().gap_2().child(label).child(
                                div()
                                    .id(("repair", index))
                                    .cursor_pointer()
                                    .rounded_md()
                                    .px_3()
                                    .py_2()
                                    .bg(rgb(self.colors.blue))
                                    .text_color(rgb(self.colors.surface))
                                    .child(if self.model.pending.as_ref() == Some(&action) {
                                        "Retrying…"
                                    } else {
                                        "Retry"
                                    })
                                    .hover(|s| s.opacity(0.85))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.request(action.clone(), cx)
                                    })),
                            )
                        }))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleted_messages_stay_out_of_a_conversation_unless_nothing_else_is_left() {
        let roles = HashMap::from([
            ("trash".parse().unwrap(), FolderRole::Deleted),
            ("inbox".parse().unwrap(), FolderRole::Inbox),
        ]);
        let shown = |messages: &[(&str, Option<&str>)]| {
            let mut thread = Thread::default();
            thread.merge(messages.iter().map(|(id, folder)| {
                Ok(outlook_core::ItemUpdate {
                    id: id.parse().unwrap(),
                    folder: folder.map(|folder| folder.parse().unwrap()),
                    ..crate::demo::message("any", "inbox", "Ari Patel", "Hello")
                })
            }));
            without_deleted(&thread, &roles)
                .iter()
                .map(|item| item.id.as_str().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            shown(&[
                ("draft", Some("trash")),
                ("received", Some("inbox")),
                ("filed", Some("custom")),
                ("unknown", None),
            ]),
            ["received", "filed", "unknown"]
        );
        assert_eq!(shown(&[("only", Some("trash"))]), ["only"]);
    }
}
