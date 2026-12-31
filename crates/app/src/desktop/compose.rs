//! Native editor with one working copy per verified session.
mod mailbox;
use super::*;
use editor::{Editor, Format};
use outlook_core::{
    ItemId,
    compose::{Draft, Response, suggestion},
    look,
};
use std::ops::Range;
use std::path::PathBuf;

const LABELS: [&str; 5] = ["To", "Cc", "Bcc", "Subject", "Message"];
pub(super) const BODY: usize = 4;

pub(super) struct Composer {
    token: Rc<()>,
    state: mailbox::State,
    pub(super) reference: Option<(Response, ItemId)>,
    vote: Option<String>,
    /// The original stays below the text in its sender's format.
    pub(super) formatted: bool,
    /// The original as text, for a draft that has not been saved yet.
    pub(super) quote: String,
    /// The stored message without the typed text.
    pub(super) original: Option<Arc<str>>,
    /// The signature Outlook uses for this kind of message.
    pub(super) available: Option<Arc<outlook_web::Signature>>,
    /// Signature markup placed below the text of a formatted message.
    pub(super) signature: Option<Arc<str>>,
    fields: [Editor; 5],
    focus: usize,
    contacts: Vec<String>,
    pub(super) files: Vec<PathBuf>,
    /// Copies of the pictures pasted into this draft, by name.
    pub(super) pictures: HashMap<String, PathBuf>,
    /// Why a dropped or pasted file was not taken.
    pub(super) refused: Option<&'static str>,
    label_id: Option<String>,
    picker_failed: bool,
    picking: bool,
    open: bool,
    discard: bool,
}

const LOOKS: [(&str, u8); 4] = [
    ("B", look::BOLD),
    ("I", look::ITALIC),
    ("U", look::UNDERLINE),
    ("S", look::STRIKE),
];

/// The formatting a shortcut stands for.
fn look_key(key: &gpui::Keystroke) -> Option<u8> {
    let look = match (key.key.as_str(), key.modifiers.shift) {
        ("b", false) => look::BOLD,
        ("i", false) => look::ITALIC,
        ("u", false) => look::UNDERLINE,
        ("x", true) => look::STRIKE,
        _ => return None,
    };
    super::command(&key.modifiers).then_some(look)
}

const RESPONSES: [(&str, Response); 3] = [
    ("Reply", Response::Reply),
    ("Reply all", Response::ReplyAll),
    ("Forward", Response::Forward),
];

/// Previews are never quoted, so a response needs the message's own text.
pub(super) fn can_respond(item: &Item) -> bool {
    item.details.is_draft != Some(true)
        && matches!(
            item.reading_text(),
            ReadingText::Unique(_) | ReadingText::Normalized(_)
        )
}

/// The newest message that can be answered, whatever order the thread is in.
/// Without dates, the first one wins.
fn latest<'a>(items: &[&'a Item]) -> Option<&'a Item> {
    items
        .iter()
        .copied()
        .rev()
        .filter(|item| can_respond(item))
        .max_by_key(|item| item.received_at)
}

impl Composer {
    fn new(draft: Draft, mail: &Mailbox, default_label: Option<String>) -> Self {
        let mut contacts = Vec::new();
        for (_, thread) in mail.threads() {
            for item in thread.items() {
                let details = &item.details;
                let targets = [&details.to, &details.cc, &details.reply_to]
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|p| p.address.as_ref());
                contacts.extend(
                    details
                        .from
                        .iter()
                        .chain(targets)
                        .filter(|a| suggestion(a))
                        .cloned(),
                );
            }
        }
        contacts.sort_by_cached_key(|a| a.to_ascii_lowercase());
        contacts.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        Self {
            token: Rc::new(()),
            state: Default::default(),
            reference: draft.reference,
            vote: draft.vote,
            formatted: draft.formatted,
            quote: String::new(),
            original: None,
            available: None,
            signature: draft.signature,
            focus: if draft.to.is_empty() { 0 } else { BODY },
            fields: [
                Editor::new(draft.to),
                Editor::new(draft.cc),
                Editor::new(draft.bcc),
                Editor::new(draft.subject),
                Editor::with_looks(draft.body, draft.looks),
            ],
            contacts,
            files: Vec::new(),
            pictures: HashMap::new(),
            refused: None,
            label_id: default_label,
            picker_failed: false,
            picking: false,
            open: true,
            discard: false,
        }
    }

    /// Leaves the original to the server, which copies it with its format.
    fn keep_format(&mut self) {
        let body = &self.fields[BODY].text;
        if let Some(start) = outlook_core::compose::quoted_history(body) {
            self.quote = body[start..].to_owned();
            self.fields[BODY] = Editor::new(body[..start].trim_end().to_owned());
            self.formatted = true;
        }
    }

    /// Quotes the original as editable text again.
    pub(super) fn use_text(&mut self) {
        if self.formatted {
            let signature = self
                .signature
                .take()
                .and(self.available.as_ref())
                .filter(|s| !s.text.is_empty())
                .map(|s| format!("\n\n{}", s.text))
                .unwrap_or_default();
            let body = &mut self.fields[BODY];
            // Plain text shows no pictures, so they become attachments.
            for name in body.looks().pictures(&body.text) {
                self.files.extend(self.pictures.remove(name));
            }
            let cursor = body.cursor;
            let text = format!(
                "{}{signature}\n\n{}",
                body.text,
                std::mem::take(&mut self.quote)
            );
            *body = Editor::new(text);
            body.select(cursor..cursor);
            self.formatted = false;
        }
    }

    /// Where the signature is, when it is part of the text.
    fn signature_text(&self) -> Option<Range<usize>> {
        let text = &self.available.as_ref().filter(|s| !s.text.is_empty())?.text;
        let body = &self.fields[BODY].text;
        let end = outlook_core::compose::quoted_history(body).unwrap_or(body.len());
        let needle = format!("\n\n{text}");
        let start = body[..end].rfind(&needle)?;
        Some(start..start + needle.len())
    }

    pub(super) fn signed(&self) -> bool {
        self.signature.is_some() || self.signature_text().is_some()
    }

    pub(super) fn can_sign(&self) -> bool {
        self.available
            .as_ref()
            .is_some_and(|s| !s.text.is_empty() || self.formatted && s.html.is_some())
    }

    /// Adds or removes the signature. Typed text and the quote stay.
    pub(super) fn sign(&mut self, on: bool) {
        if on == self.signed() {
            return;
        }
        if on {
            let Some(available) = self.available.clone() else {
                return;
            };
            if self.formatted && available.html.is_some() {
                self.signature = available.html.clone();
            } else if !available.text.is_empty() {
                let body = &mut self.fields[BODY];
                let cursor = body.cursor;
                let end = outlook_core::compose::quoted_history(&body.text)
                    .map_or(body.text.len(), |start| body.text[..start].trim_end().len());
                body.select(end..end);
                body.insert(&format!("\n\n{}", available.text), true);
                body.select(cursor.min(end)..cursor.min(end));
            }
        } else {
            self.signature = None;
            if let Some(range) = self.signature_text() {
                let body = &mut self.fields[BODY];
                let cursor = body.cursor.min(range.start);
                body.select(range);
                body.insert("", true);
                body.select(cursor..cursor);
            }
        }
    }

    /// Signs a message that was just started, before anything was typed.
    fn start_signed(&mut self, signature: Option<Arc<outlook_web::Signature>>) {
        self.available = signature;
        self.sign(true);
        let body = &mut self.fields[BODY];
        *body = Editor::new(std::mem::take(&mut body.text));
    }

    /// Addresses in loaded mail.
    pub(super) fn contacts(&self) -> &[String] {
        &self.contacts
    }

    /// The focused field, unless a prompt covers the editor.
    pub(super) fn text_field(&self) -> Option<usize> {
        (!self.discard).then_some(self.focus)
    }

    pub(super) fn field(&self, index: usize) -> Option<&Editor> {
        self.fields.get(index)
    }

    pub(super) fn field_mut(&mut self, index: usize) -> Option<&mut Editor> {
        self.fields.get_mut(index)
    }

    /// Fills in text that somebody else wrote. It is not saved until it is
    /// edited or saved here.
    pub(super) fn prepare(&mut self, head: [String; 3], body: &str, note: &'static str) {
        for (index, text) in [0, 1, 3].into_iter().zip(head) {
            if !text.is_empty() {
                self.fields[index] = Editor::line(text, None);
            }
        }
        self.fields[BODY].insert(body, true);
        self.focus = BODY;
        self.refused = Some(note);
    }

    /// Where the typed text ends and a plain signature or quote begins.
    fn own_end(&self) -> usize {
        let body = &self.fields[BODY].text;
        let end = outlook_core::compose::quoted_history(body).unwrap_or(body.len());
        let end = self
            .signature_text()
            .map_or(end, |signature| end.min(signature.start));
        body[..end].trim_end().len()
    }

    pub(super) fn own_text(&self) -> String {
        self.fields[BODY].text[..self.own_end()].to_owned()
    }

    /// One undoable step.
    pub(super) fn replace_own_text(&mut self, text: &str) {
        let end = self.own_end();
        self.fields[BODY].select(0..end);
        self.fields[BODY].insert(text, true);
    }

    pub(super) fn token(&self) -> Rc<()> {
        self.token.clone()
    }

    pub(super) fn takes_files(&self) -> bool {
        !self.discard
    }

    /// Names of the pictures placed in the text.
    pub(super) fn placed(&self) -> Vec<&str> {
        let body = &self.fields[BODY];
        let looks = self.formatted.then(|| body.looks());
        looks
            .into_iter()
            .flat_map(|looks| looks.pictures(&body.text))
            .collect()
    }

    pub(super) fn focus(&mut self, index: usize) {
        self.focus = index;
    }

    fn heading(&self) -> String {
        self.vote
            .as_ref()
            .map_or_else(|| self.title().into(), |option| format!("Vote · {option}"))
    }

    fn title(&self) -> &'static str {
        match self.reference {
            Some((Response::Reply, _)) => "Reply",
            Some((Response::ReplyAll, _)) => "Reply all",
            Some((Response::Forward, _)) => "Forward",
            None => "New mail",
        }
    }
}

impl Reader {
    pub(super) fn composing(&self) -> bool {
        self.composer.as_ref().is_some_and(|d| d.open)
    }

    pub(super) fn allow_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.writing() {
            return false;
        }
        if let Some(draft) = self.composer.as_mut() {
            if draft.may_close() {
                return true;
            }
            draft.open = true;
            draft.discard = true;
            self.account_menu = false;
            cx.notify();
            return false;
        }
        true
    }

    pub(super) fn start_mail(&mut self, cx: &mut Context<Self>) {
        if self.writing() || self.model.mail.is_none() {
            return;
        }
        if let Some(draft) = &mut self.composer {
            draft.open = true;
        } else {
            let default_label = self
                .model
                .mode
                .label_policy
                .as_ref()
                .and_then(|p| p.default_label_id.clone());
            let signature = self.model.mode.signatures.new.clone();
            let mut composer = Composer::new(Draft::default(), self.mail(), default_label);
            // Only a formatted message keeps bold text, pictures and the
            // signature's own look.
            composer.formatted = cfg!(target_os = "macos") && self.cloud_drafts();
            composer.start_signed(signature);
            self.composer = Some(Box::new(composer));
            self.reset_original();
        }
        self.account_menu = false;
        self.search = None;
        self.review_link = None;
        self.move_menu = None;
        self.batch.clear();
        cx.notify();
    }

    pub(super) fn respond(&mut self, key: &ItemId, kind: Response, cx: &mut Context<Self>) {
        self.answer(key, kind, None, cx);
    }

    /// Opens the vote as an unsent reply. Only Send in the editor submits it.
    pub(super) fn start_vote(&mut self, key: &ItemId, option: &str, cx: &mut Context<Self>) {
        self.answer(key, Response::Reply, Some(option), cx);
    }

    fn answer(&mut self, key: &ItemId, kind: Response, vote: Option<&str>, cx: &mut Context<Self>) {
        if self.composer.is_some() || self.writing() {
            return;
        }
        let Some(row) = self.selected.and_then(|i| self.folder().rows().get(i)) else {
            return;
        };
        let Some(item) = self
            .mail()
            .thread(&row.id)
            .and_then(|t| t.items().iter().find(|item| &item.id == key))
        else {
            return;
        };
        if item.details.is_draft == Some(true) {
            return;
        }
        let sent = item
            .received_at
            .map(|time| local_time(time, "%Y-%m-%d %H:%M"));
        let own = &self.model.address;
        let draft = match vote {
            Some(option) => Draft::vote(option, item, &row.subject, sent.as_deref(), own),
            None => Draft::respond(kind, item, &row.subject, sent.as_deref(), own),
        };
        if let Some(draft) = draft {
            let default_label = self
                .model
                .mode
                .label_policy
                .as_ref()
                .and_then(|p| p.default_label_id.clone());
            let mut composer = Composer::new(draft, self.mail(), default_label);
            if self.keeps_format(key) {
                composer.keep_format();
            }
            if vote.is_none() {
                composer.start_signed(self.model.mode.signatures.reply.clone());
            }
            self.composer = Some(Box::new(composer));
            self.reset_original();
            self.account_menu = false;
            self.review_link = None;
            self.move_menu = None;
            cx.notify();
        }
    }

    pub(super) fn respond_to_latest(&mut self, kind: Response, cx: &mut Context<Self>) {
        if let Ok(key) = self.response_target() {
            self.respond(&key, kind, cx);
        }
    }

    /// The message a reply from the toolbar answers, or why there is none.
    fn response_target(&self) -> Result<ItemId, &'static str> {
        if self.composer.is_some() {
            return Err("Finish or discard the open draft to reply");
        }
        if self.writing() {
            return Err("Updating…");
        }
        let Some(thread) = self.selected_id().and_then(|id| self.mail().thread(&id)) else {
            return Err(if self.model.pending.is_some() {
                "Loading message…"
            } else {
                "Replies need the full message, which has not loaded"
            });
        };
        latest(&self.shown_items(thread))
            .map(|item| item.id.clone())
            .ok_or("No complete message text to reply to")
    }

    /// Reply actions stay in place. When they cannot work, the reason is shown.
    pub(super) fn response_bar(&self, cx: &mut Context<Self>) -> Div {
        let target = self.response_target();
        let ready = target.is_ok();
        let color = if ready {
            self.colors.blue
        } else {
            self.colors.muted
        };
        line()
            .px_5()
            .min_h_10()
            .gap_2()
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(self.colors.border))
            .bg(rgb(self.colors.sidebar))
            .text_sm()
            .children(RESPONSES.map(|(label, kind)| {
                div()
                    .id(("respond", kind as usize))
                    .flex_shrink_0()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .text_color(rgb(color))
                    .child(label)
                    .when(ready, |d| {
                        d.cursor_pointer()
                            .bg(rgb(self.colors.wash))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.respond_to_latest(kind, cx);
                            }))
                    })
            }))
            .child(
                div()
                    .id("assist")
                    .flex_shrink_0()
                    .px_3()
                    .cursor_pointer()
                    .text_color(rgb(self.colors.blue))
                    .child(if self.assist.open { "Hide AI" } else { "AI" })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_assist(cx))),
            )
            .children(target.err().map(|reason| {
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(self.colors.muted))
                    .child(reason)
            }))
    }

    pub(super) fn responses(&self, item: &Item, index: usize, cx: &mut Context<Self>) -> Div {
        line()
            .gap_4()
            .text_sm()
            .text_color(rgb(self.colors.blue))
            .children(RESPONSES.into_iter().map(|(label, kind)| {
                let key = item.id.clone();
                div()
                    .id((label, index))
                    .cursor_pointer()
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.respond(&key, kind, cx)))
            }))
    }

    fn attach(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.composer.as_mut() else {
            return;
        };
        if draft.picking {
            return;
        }
        draft.picking = true;
        cx.notify();
        let token = draft.token.clone();
        let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |this, cx| {
                let Some(draft) = this
                    .composer
                    .as_mut()
                    .filter(|d| Rc::ptr_eq(&d.token, &token))
                else {
                    return;
                };
                draft.picking = false;
                draft.picker_failed = false;
                match result {
                    Ok(Ok(Some(paths))) => {
                        for path in paths {
                            if !draft.files.contains(&path) {
                                draft.files.push(path);
                            }
                        }
                        this.upload_next(cx);
                    }
                    Ok(Ok(None)) => (),
                    _ => draft.picker_failed = true,
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn compose_key(&mut self, key: &gpui::Keystroke, cx: &mut Context<Self>) {
        if key.key == "s" && super::command(&key.modifiers) {
            self.save_draft(cx);
            return;
        }
        if key.key == "escape" && !self.composer.as_ref().is_some_and(|d| d.discard) {
            self.hide_draft(cx);
            return;
        }
        if self.frozen() && key.key != "escape" {
            return;
        }
        let focus = self.composer.as_ref().map_or(BODY, |d| d.focus);
        if self.composer.as_ref().is_some_and(|d| !d.discard)
            && self.suggestion_key(input::Target::Compose(focus), key, cx)
        {
            return;
        }
        let Some(draft) = self.composer.as_mut() else {
            return;
        };
        match key.key.as_str() {
            "escape" if draft.discard => draft.discard = false,
            "escape" => draft.open = false,
            _ if draft.discard => return,
            "tab" | "enter" if key.key == "tab" || draft.focus != BODY => {
                draft.focus =
                    (draft.focus + if key.modifiers.shift { BODY } else { 1 }) % LABELS.len();
            }
            "v" if super::command(&key.modifiers) && self.paste_files(cx) => return,
            _ => {
                let Some(draft) = self.composer.as_mut() else {
                    return;
                };
                if draft.focus == BODY
                    && let Some(look) = look_key(key)
                {
                    if draft.formatted {
                        self.toggle_look(look, cx);
                    }
                    return;
                }
                let field = &mut draft.fields[draft.focus];
                let before = (field.text.clone(), field.looks().clone());
                field.edit(key, draft.focus == BODY, cx);
                if (&before.0, &before.1) != (&field.text, field.looks()) {
                    self.changed(cx);
                    self.recipient_edited(input::Target::Compose(focus), cx);
                }
            }
        }
        cx.notify();
    }

    fn toggle_look(&mut self, look: u8, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.composer {
            draft.focus = BODY;
            if draft.fields[BODY].toggle(look) {
                self.changed(cx);
            }
            cx.notify();
        }
    }

    /// Bold and similar, with the ones in use marked.
    fn look_buttons(
        chosen: u8,
        colors: Palette,
        cx: &mut Context<Self>,
    ) -> [gpui::Stateful<Div>; 4] {
        LOOKS.map(move |(label, look)| {
            div()
                .id(("look", look as usize))
                .w_6()
                .flex()
                .justify_center()
                .rounded_sm()
                .cursor_pointer()
                .text_sm()
                .text_color(rgb(colors.blue))
                .when(chosen & look != 0, |d| d.bg(rgb(colors.wash)))
                .when(look == look::BOLD, |d| d.font_weight(FontWeight::BOLD))
                .when(look == look::ITALIC, |d| d.italic())
                .when(look == look::UNDERLINE, |d| d.underline())
                .when(look == look::STRIKE, |d| d.line_through())
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_look(look, cx)))
        })
    }

    fn format_buttons(colors: Palette, cx: &mut Context<Self>) -> [gpui::Stateful<Div>; 3] {
        [
            ("Bullets", Format::Bullets),
            ("Number", Format::Number),
            ("Quote", Format::Quote),
        ]
        .map(move |(label, format)| {
            div()
                .id(label)
                .cursor_pointer()
                .text_sm()
                .text_color(rgb(colors.blue))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(draft) = &mut this.composer {
                        draft.focus = BODY;
                        draft.fields[BODY].format_lines(format);
                        this.changed(cx);
                        cx.notify();
                    }
                }))
        })
    }

    pub(super) fn composition(&mut self, cx: &mut Context<Self>) -> Div {
        let colors = self.colors;
        let bar = self.draft_bar(cx);
        let label_bar = self.label_bar(cx);
        let saved_files = self.saved_files(cx);
        let busy = self.writing();
        let frozen = self.frozen();
        let target = self.text_target();
        let marked = target.and_then(|target| self.marked_range(target));
        let mut input = target.map(|_| self.input_area(cx).into_any_element());
        let original = self.below_text(cx);
        let mut suggestions = target
            .filter(|_| !frozen)
            .and_then(|target| self.suggestion_list(target, cx));
        let assist = self.draft_assist(cx);
        let improve = !frozen && !self.composer.as_ref().unwrap().own_text().is_empty();
        let panel = self.drop_target(div(), cx);
        let draft = self.composer.as_mut().unwrap();
        let chosen = draft.formatted.then(|| draft.fields[BODY].look());
        let close = if draft.may_close() {
            "Close"
        } else {
            "Minimize"
        };
        let heading = draft.heading();
        let panel = panel
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .px_6()
            .py_3()
            .gap_2();
        if draft.discard {
            return panel
                .items_center()
                .justify_center()
                .gap_4()
                .child(self.discard_prompt())
                .child(
                    line()
                        .gap_4()
                        .child(self.read_button(
                            "keep",
                            "Keep editing",
                            |this, cx| {
                                this.composer.as_mut().unwrap().discard = false;
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(self.read_button(
                            "discard",
                            self.discard_label(),
                            Self::discard_draft,
                            cx,
                        )),
                );
        }
        let panel = panel
            .child(
                line()
                    .gap_4()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .flex_1()
                            .child(heading),
                    )
                    .when(!self.compact && !frozen, |d| {
                        d.children(
                            chosen
                                .into_iter()
                                .flat_map(|look| Self::look_buttons(look, colors, cx))
                                .collect::<Vec<_>>(),
                        )
                        .children(Self::format_buttons(colors, cx))
                    })
                    .when(improve, |d| {
                        d.child(
                            div()
                                .id("improve")
                                .cursor_pointer()
                                .text_sm()
                                .text_color(rgb(colors.blue))
                                .child("Improve with AI")
                                .on_click(cx.listener(|this, _, _, cx| this.improve_wording(cx))),
                        )
                    })
                    .when(!frozen && !busy && !draft.picking, |d| {
                        d.child(
                            div()
                                .id("attach")
                                .cursor_pointer()
                                .text_color(rgb(colors.blue))
                                .child("Attach file")
                                .on_click(cx.listener(|this, _, _, cx| this.attach(cx))),
                        )
                    })
                    .when(!busy, |d| {
                        d.child(div().id("hide").cursor_pointer().child(close).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.hide_draft(cx);
                            }),
                        ))
                        .child(
                            div()
                                .id("discard")
                                .cursor_pointer()
                                .child("Discard…")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.composer.as_mut().unwrap().discard = true;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(bar)
            .when_some(label_bar, |d, row| d.child(row))
            .child(saved_files)
            .when(self.compact && !frozen, |d| {
                d.child(
                    line()
                        .gap_4()
                        .children(
                            chosen
                                .into_iter()
                                .flat_map(|look| Self::look_buttons(look, colors, cx))
                                .collect::<Vec<_>>(),
                        )
                        .children(Self::format_buttons(colors, cx)),
                )
            })
            .when(draft.picker_failed, |d| {
                d.child("Couldn’t open the file picker.")
            })
            .children(draft.refused)
            .children(assist)
            .when(!draft.files.is_empty(), |d| {
                d.child(
                    div()
                        .id("attachments")
                        .max_h(px(68.))
                        .overflow_y_scroll()
                        .children(draft.files.iter().enumerate().map(|(i, p)| {
                            let name = p.file_name().unwrap_or_default().to_string_lossy();
                            line()
                                .text_sm()
                                .gap_3()
                                .child(div().flex_1().truncate().child(single_line(&name)))
                                .when(!busy, |r| {
                                    r.child(
                                        div()
                                            .id(("remove-file", i))
                                            .cursor_pointer()
                                            .child("Remove")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.composer.as_mut().unwrap().files.remove(i);
                                                cx.notify();
                                            })),
                                    )
                                })
                        })),
                )
            });
        let thumbnails = draft
            .placed()
            .into_iter()
            .filter_map(|name| draft.pictures.get(name).map(PathBuf::as_path));
        let mut result = panel.children(pictures::strip(thumbnails, colors));
        for (index, field) in draft.fields.iter().enumerate() {
            let active = draft.focus == index;
            result = result.child(
                line()
                    .gap_3()
                    .py_1()
                    .when(index == BODY, |d| d.flex_1().min_h(px(110.)).items_start())
                    .when(index != BODY, |d| d.h_9().flex_shrink_0())
                    .border_b_1()
                    .border_color(rgb(if active { colors.blue } else { colors.border }))
                    .child(
                        div()
                            .w_20()
                            .text_sm()
                            .text_color(rgb(colors.muted))
                            .child(LABELS[index]),
                    )
                    .child(field.render(
                        super::input::Target::Compose(index),
                        active,
                        marked.clone().filter(|_| active),
                        input.take_if(|_| active),
                        colors,
                        cx,
                    )),
            );
            if active && let Some(list) = suggestions.take() {
                result = result.child(div().flex_shrink_0().pl(px(92.)).child(list));
            }
        }
        result.children(original)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_toolbar_answers_the_newest_complete_message() {
        let mail = crate::demo::mailbox(false);
        let id = &mail.active_folder().unwrap().rows()[0].id;
        let mut base = mail.thread(id).unwrap().items()[0].clone();
        base.details.is_draft = None;
        assert!(can_respond(&base));
        let at = |id: &str, seconds: u64, draft: bool| {
            let mut item = base.clone();
            item.id = id.parse().unwrap();
            item.received_at =
                Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds));
            item.details.is_draft = Some(draft);
            item
        };
        let items = [
            at("old", 1, false),
            at("new", 2, false),
            at("draft", 3, true),
        ];
        let mut items: Vec<_> = items.iter().collect();
        assert_eq!(latest(&items).unwrap().id.as_str(), "new");
        items.reverse();
        assert_eq!(latest(&items).unwrap().id.as_str(), "new");
        assert!(latest(&items[..1]).is_none());
    }

    #[test]
    fn a_kept_original_can_become_text_without_losing_typed_words() {
        let mail = crate::demo::mailbox(false);
        let id = &mail.active_folder().unwrap().rows()[0].id;
        let item = &mail.thread(id).unwrap().items()[0];
        let draft = Draft::respond(Response::Reply, item, "Design", None, "").unwrap();
        let quoted = draft.body.clone();
        let mut local = Composer::new(draft, &mail, None);
        local.keep_format();
        assert!(local.formatted && local.fields[BODY].text.is_empty());
        local.use_text();
        assert_eq!(local.fields[BODY].text, quoted);
        assert!(!local.formatted);
        local.keep_format();
        local.fields[BODY].insert("早安", true);
        local.use_text();
        assert_eq!(local.fields[BODY].text, format!("早安{quoted}"));
        assert_eq!(local.fields[BODY].cursor, "早安".len());
    }

    #[test]
    fn a_signature_goes_between_the_text_and_the_quote() {
        let mail = crate::demo::mailbox(false);
        let sign = crate::demo::signatures().reply;
        let id = &mail.active_folder().unwrap().rows()[0].id;
        let item = &mail.thread(id).unwrap().items()[0];
        let draft = Draft::respond(Response::Reply, item, "Design", None, "").unwrap();
        let quoted = draft.body.clone();
        let signed = format!("\n\nAlex Rivera\nField Studio{quoted}");
        let mut text = Composer::new(draft.clone(), &mail, None);
        text.start_signed(sign.clone());
        assert_eq!(text.fields[BODY].text, signed);
        assert_eq!(text.fields[BODY].cursor, 0);
        assert!(text.signed() && !text.fields[BODY].can_undo());
        text.sign(false);
        assert_eq!(text.fields[BODY].text, quoted);
        text.sign(true);
        assert_eq!(text.fields[BODY].text, signed);

        // A formatted reply keeps the markup out of the text.
        let mut local = Composer::new(draft, &mail, None);
        local.keep_format();
        local.start_signed(sign.clone());
        assert!(local.signature.is_some() && local.fields[BODY].text.is_empty());
        local.sign(false);
        assert!(!local.signed() && local.can_sign());
        local.sign(true);
        local.fields[BODY].insert("早安", true);
        local.use_text();
        assert_eq!(local.fields[BODY].text, format!("早安{signed}"));

        let mut new = Composer::new(Draft::default(), &mail, None);
        new.start_signed(sign);
        assert_eq!(new.fields[BODY].text, "\n\nAlex Rivera\nField Studio");
        let mut none = Composer::new(Draft::default(), &mail, None);
        none.start_signed(None);
        assert!(!none.signed() && !none.can_sign());
    }

    #[test]
    fn responses_keep_the_item_reference() {
        let mail = crate::demo::mailbox(false);
        let id = &mail.active_folder().unwrap().rows()[0].id;
        let mut item = mail.thread(id).unwrap().items()[0].clone();
        item.details.from = Some("maya@example.invalid".into());
        let reply = Draft::respond(
            Response::Reply,
            &item,
            "RE: Design\nreview",
            Some("2026-12-23 18:00"),
            "alex@example.invalid",
        )
        .unwrap();
        assert_eq!(reply.subject, "RE: Design review");
        assert_eq!(reply.to, "maya@example.invalid");
        assert!(reply.bcc.is_empty() && reply.cc.is_empty());
        assert_eq!(reply.reference, Some((Response::Reply, item.id.clone())));
        assert!(reply.body.contains("\nSent: 2026-12-23 18:00\n"));
        assert!(reply.body.contains("\nHi Alex,"));
        let fwd = Draft::respond(
            Response::Forward,
            &item,
            "Design review",
            None,
            "alex@example.invalid",
        )
        .unwrap();
        assert!(fwd.to.is_empty());
        assert_eq!(fwd.subject, "Fw: Design review");
        let local = Composer::new(fwd, &mail, None);
        assert!(local.contacts().is_empty());
    }
}
