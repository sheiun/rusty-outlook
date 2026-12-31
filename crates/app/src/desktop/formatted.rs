//! Formatted messages in the reading pane. Plain text stays on screen until
//! a page is ready and whenever one cannot be shown.
use super::*;
use outlook_core::{Body, ItemId};
use outlook_web::{Formatted, PageOptions};
use std::cell::RefCell;

/// Bodies and pictures kept in memory before older messages are dropped.
const BUDGET: usize = 48 * 1024 * 1024;

#[derive(Default)]
pub(super) struct State {
    messages: HashMap<ItemId, Formatted>,
    /// Messages without a usable formatted body in this session.
    failed: HashSet<ItemId>,
    /// Messages whose full body adds earlier mail to their own part.
    quoted: HashSet<ItemId>,
    loading: Option<u64>,
    as_text: HashSet<ItemId>,
    remote: HashSet<ItemId>,
    original: HashSet<ItemId>,
    /// Counts the drafts shown, to name their pages.
    drafts: u64,
    heights: HashMap<ItemId, f32>,
    pages: RefCell<HashMap<ItemId, (Variant, Option<Shown>)>>,
    #[cfg(target_os = "macos")]
    layer: Rc<RefCell<Layer>>,
}

#[derive(Clone, Copy, PartialEq)]
struct Variant {
    full: bool,
    options: (bool, Option<u32>),
    size: usize,
}

#[derive(Clone)]
struct Shown {
    html: Arc<str>,
    remote: usize,
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct Layer {
    host: Option<webmail::Host>,
    clip: webmail::Area,
    placements: Vec<webmail::Placement>,
    /// The field that had the keyboard in the last frame.
    typing: Option<input::Target>,
    /// A field was clicked, so a page has to give the keyboard back.
    wanted: bool,
    events: Option<async_channel::Sender<webmail::Event>>,
}

impl State {
    pub(super) fn receive(&mut self, message: Formatted, thread: Option<&outlook_core::Thread>) {
        if message.has_history() {
            self.quoted.insert(message.id.clone());
        }
        self.messages.insert(message.id.clone(), message);
        if self.messages.values().map(Formatted::bytes).sum::<usize>() > BUDGET {
            let open = |id: &ItemId| thread.is_some_and(|t| t.items().iter().any(|i| i.id == *id));
            self.messages.retain(|id, _| open(id));
            self.pages.borrow_mut().retain(|id, _| open(id));
        }
    }

    pub(super) fn finish(&mut self, serial: u64, requested: Vec<ItemId>) {
        if self.loading == Some(serial) {
            self.loading = None;
        }
        for id in requested {
            if self.messages.get(&id).is_none_or(Formatted::incomplete) {
                self.failed.insert(id);
            }
        }
    }
}

impl Reader {
    /// Ask for the formatted bodies of the open conversation while nothing
    /// else is running. Any later request takes precedence.
    pub(super) fn load_formatted(&mut self) {
        if !cfg!(target_os = "macos")
            || self.config.is_some()
            || self.model.state != Some(super::State::Connected)
            || self.model.pending.is_some()
            || self.writing()
            || self.composing()
            || self.formatted.loading == Some(self.model.serial)
            || self.model.mode.access.lists != Access::Verified
        {
            return;
        }
        let Some(conversation) = self.selected_id() else {
            return;
        };
        let Some(thread) = self.mail().thread(&conversation) else {
            return;
        };
        let state = &self.formatted;
        // Hidden messages come last. A deleted vote still marks its option.
        let shown = self.shown_items(thread);
        let hidden = thread
            .items()
            .iter()
            .filter(|item| shown.iter().all(|other| other.id != item.id));
        let wanted: Vec<_> = shown
            .iter()
            .copied()
            .chain(hidden)
            .filter(|item| {
                item.details.is_draft != Some(true)
                    && !state.failed.contains(&item.id)
                    && state
                        .messages
                        .get(&item.id)
                        .is_none_or(Formatted::incomplete)
            })
            .map(|item| item.id.clone())
            .take(10)
            .collect();
        if wanted.is_empty() {
            return;
        }
        if let Some(worker) = &self.worker {
            self.model.serial = worker.request(
                self.folder().id.clone(),
                Action::Formatted(conversation, wanted),
            );
            self.formatted.loading = Some(self.model.serial);
        }
    }

    /// A click in a field takes the keyboard back from a page.
    pub(super) fn want_keyboard(&self) {
        #[cfg(target_os = "macos")]
        {
            self.formatted.layer.borrow_mut().wanted = true;
        }
    }

    /// A click in a page gives it Copy and Select All.
    pub(super) fn page_focused(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self
            .formatted
            .layer
            .borrow()
            .host
            .as_ref()
            .is_some_and(webmail::Host::focused);
        #[cfg(not(target_os = "macos"))]
        false
    }

    /// The full body differs from the message's own part.
    pub(super) fn formatted_history(&self, item: &Item) -> bool {
        self.formatted.quoted.contains(&item.id)
    }

    /// Voting buttons, with the vote already sent from this conversation.
    pub(super) fn voting(
        &self,
        thread: Option<&outlook_core::Thread>,
        item: &Item,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let message = self.formatted.messages.get(&item.id)?;
        let own = |item: &Item| {
            item.details
                .from
                .as_deref()
                .is_some_and(|from| from.eq_ignore_ascii_case(&self.model.address))
        };
        if message.options.is_empty() || own(item) {
            return None;
        }
        let voted = thread?
            .items()
            .iter()
            .filter(|vote| own(vote) && vote.received_at >= item.received_at)
            .filter_map(|vote| {
                let option = self.formatted.messages.get(&vote.id)?.vote.as_deref()?;
                Some((vote.received_at?, option))
            })
            .max_by_key(|(time, _)| *time);
        let ready = self.composer.is_none() && !self.writing() && compose::can_respond(item);
        let mut row = line()
            .flex_wrap()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(rgb(self.colors.sidebar))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Vote"));
        for (position, option) in message.options.iter().enumerate() {
            let chosen = voted.is_some_and(|(_, vote)| vote == option);
            let (key, vote) = (item.id.clone(), option.clone());
            row = row.child(
                div()
                    .id(format!("vote-{index}-{position}"))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if chosen {
                        self.colors.accent
                    } else {
                        self.colors.border
                    }))
                    .text_color(rgb(if ready {
                        self.colors.blue
                    } else {
                        self.colors.muted
                    }))
                    .child(if chosen {
                        format!("✓ {}", single_line(option))
                    } else {
                        single_line(option)
                    })
                    .when(ready, |d| {
                        d.cursor_pointer()
                            .bg(rgb(self.colors.wash))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.start_vote(&key, &vote, cx);
                            }))
                    }),
            );
        }
        Some(row.child(self.detail(match voted {
            Some((time, option)) => format!(
                "You voted {} · {}",
                single_line(option),
                local_time(time, "%Y-%m-%d %H:%M")
            ),
            None => "Opens a reply to review before sending".into(),
        })))
    }

    fn shown(&self, item: &Item) -> Option<Shown> {
        if !cfg!(target_os = "macos") || self.formatted.failed.contains(&item.id) {
            return None;
        }
        let state = &self.formatted;
        let none = HashMap::new();
        let (source, images) = match state.messages.get(&item.id) {
            Some(message) => {
                let (first, second) = if self.expanded {
                    (&message.full, &message.unique)
                } else {
                    (&message.unique, &message.full)
                };
                (first.as_ref().or(second.as_ref())?, &message.images)
            }
            None => match item.unique_body() {
                Some(Body::Html(html)) if self.config.is_some() => (html, &none),
                _ => return None,
            },
        };
        self.prepared(&item.id, source, images, self.expanded)
    }

    fn prepared(
        &self,
        id: &ItemId,
        source: &str,
        images: &HashMap<String, String>,
        full: bool,
    ) -> Option<Shown> {
        let state = &self.formatted;
        let options = PageOptions {
            remote_images: state.remote.contains(id),
            dark: (self.dark() && !state.original.contains(id)).then_some(self.colors.surface),
        };
        let variant = Variant {
            full,
            options: (options.remote_images, options.dark),
            size: source.len() + images.values().map(String::len).sum::<usize>(),
        };
        let mut pages = state.pages.borrow_mut();
        if let Some((saved, page)) = pages.get(id)
            && *saved == variant
        {
            return page.clone();
        }
        let page = outlook_web::page(source, images, options).map(|page| Shown {
            html: page.html.into(),
            remote: page.remote,
        });
        pages.insert(id.clone(), (variant, page.clone()));
        page
    }

    /// Whether a response can leave the original to the server. Unknown
    /// sizes are checked again before anything is written.
    pub(super) fn keeps_format(&self, id: &ItemId) -> bool {
        cfg!(target_os = "macos")
            && self.cloud_drafts()
            && !self.formatted.failed.contains(id)
            && self
                .formatted
                .messages
                .get(id)
                .is_none_or(|message| message.full.is_some())
    }

    /// Forget how the previous draft's original was shown.
    pub(super) fn reset_original(&mut self) {
        for id in [self.original_key(), self.signature_key()] {
            self.formatted.failed.remove(&id);
            self.formatted.heights.remove(&id);
            self.formatted.pages.borrow_mut().remove(&id);
        }
        self.formatted.drafts += 1;
    }

    // An open page reports its height once, so each draft gets its own pages.
    fn original_key(&self) -> ItemId {
        self.draft_key("original")
    }

    fn signature_key(&self) -> ItemId {
        self.draft_key("signature")
    }

    fn draft_key(&self, part: &str) -> ItemId {
        format!("open-draft-{part}-{}", self.formatted.drafts)
            .parse()
            .expect("valid identifier")
    }

    /// The signature and the original below the editor, as recipients will
    /// get them. Both share one scroll area, since pages have one clip.
    pub(super) fn below_text(&self, cx: &mut Context<Self>) -> Option<Div> {
        let draft = self.composer.as_ref()?;
        let original = draft.formatted && (draft.reference.is_some() || draft.original.is_some());
        let signed = draft.signed();
        let action = (signed || draft.can_sign()) && !self.frozen();
        if !original && !signed && !action {
            return None;
        }
        let editable =
            original && draft.original.is_none() && !draft.quote.is_empty() && !self.writing();
        let link = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .cursor_pointer()
                .text_color(rgb(self.colors.blue))
                .child(label)
        };
        let heading = line()
            .gap_4()
            .text_sm()
            .text_color(rgb(self.colors.muted))
            .child(match (original, draft.signature.is_some()) {
                (true, true) => "Signature and original message · Sent below your text",
                (true, false) => "Original message · Sent below your text in its own format",
                (false, true) => "Signature · Sent below your text",
                (false, false) => "Signature",
            })
            .when(action, |d| {
                let label = if signed {
                    "Remove signature"
                } else {
                    "Add signature"
                };
                d.child(link("toggle-signature", label).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(draft) = this.composer.as_mut() {
                            draft.sign(!signed);
                        }
                        this.changed(cx);
                        cx.notify();
                    },
                )))
            })
            .when(editable, |d| {
                d.child(link("quote-as-text", "Edit as text").on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(draft) = this.composer.as_mut() {
                            draft.use_text();
                        }
                        this.changed(cx);
                        cx.notify();
                    },
                )))
            });
        let (signature, room) = self.signature_page().unzip();
        let result = div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_shrink_0()
            .child(heading);
        if !original && signature.is_none() {
            return Some(result);
        }
        let result = if original {
            // The text being written keeps its room in a low window.
            result
                .h(gpui::relative(0.45))
                .flex_shrink(1.)
                .min_h(px(60.))
        } else {
            result.h(px(room.unwrap_or_default().clamp(24., 170.) + 28.))
        };
        Some(
            result.child(
                div()
                    .id("reply-original")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(signature)
                    .when(original, |d| d.child(self.original_page())),
            ),
        )
    }

    fn muted_text(&self, text: String) -> Div {
        div()
            .text_sm()
            .text_color(rgb(self.colors.muted))
            .child(text)
    }

    /// The signature in its own format, and the height it needs.
    fn signature_page(&self) -> Option<(Div, f32)> {
        let draft = self.composer.as_ref()?;
        let html = draft.signature.as_deref()?;
        let id = self.signature_key();
        let height = self.formatted.heights.get(&id).copied();
        let shown = (!self.formatted.failed.contains(&id))
            .then(|| self.prepared(&id, html, &HashMap::new(), true))
            .flatten();
        let ready = shown.is_some() && height.is_some();
        let text = draft
            .available
            .as_ref()
            .map(|s| s.text.clone())
            .unwrap_or_default();
        let page = div()
            .children(shown.map(|shown| self.page_area(id, shown, height, Vec::new())))
            .when(!ready, |d| d.child(self.muted_text(text)));
        Some((page, height.filter(|_| ready).unwrap_or(120.)))
    }

    fn original_page(&self) -> Div {
        let Some(draft) = self.composer.as_ref() else {
            return div();
        };
        let source = draft
            .reference
            .as_ref()
            .and_then(|(_, id)| self.formatted.messages.get(id));
        let id = self.original_key();
        let none = HashMap::new();
        let images = source.map_or(&none, |message| &message.images);
        let shown = draft
            .original
            .as_deref()
            .or_else(|| source?.full.as_deref())
            .filter(|_| !self.formatted.failed.contains(&id))
            .and_then(|html| self.prepared(&id, html, images, draft.original.is_some()));
        let height = self.formatted.heights.get(&id).copied();
        let text = match (&shown, height) {
            (Some(_), Some(_)) => None,
            _ if !draft.quote.is_empty() => Some(draft.quote.clone()),
            _ => Some("The original message stays below your text.".into()),
        };
        div()
            .children(shown.map(|shown| self.page_area(id, shown, height, Vec::new())))
            .children(text.map(|text| self.muted_text(text)))
    }

    fn dark(&self) -> bool {
        self.colors.surface == DARK.surface
    }

    fn format_link(
        &self,
        id: (&'static str, usize),
        label: String,
        cx: &mut Context<Self>,
        change: impl Fn(&mut State) + 'static,
    ) -> gpui::Stateful<Div> {
        div()
            .id(id)
            .cursor_pointer()
            .text_sm()
            .text_color(rgb(self.colors.blue))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                change(&mut this.formatted);
                cx.notify();
            }))
    }

    /// The display commands beside a formatted message, for its menu.
    pub(super) fn format_entries(&self, item: &Item) -> Vec<menus::Entry> {
        let Some(shown) = self.shown(item) else {
            return Vec::new();
        };
        let toggle = |label: &str, change: fn(&mut State, ItemId)| {
            let id = item.id.clone();
            menus::entry(label, true, move |this, _| {
                change(&mut this.formatted, id.clone())
            })
        };
        if self.formatted.as_text.contains(&item.id) {
            return vec![toggle("Show Original Format", |s, id| {
                s.as_text.remove(&id);
            })];
        }
        let mut entries = vec![toggle("Show as Text", |s, id| {
            s.as_text.insert(id);
        })];
        if shown.remote > 0 && !self.formatted.remote.contains(&item.id) && self.config.is_none() {
            entries.push(toggle("Load Remote Pictures", |s, id| {
                s.remote.insert(id);
            }));
        }
        if self.dark() {
            let original = self.formatted.original.contains(&item.id);
            let label = if original {
                "Dark Colors"
            } else {
                "Original Colors"
            };
            entries.push(toggle(label, |s, id| {
                if !s.original.remove(&id) {
                    s.original.insert(id);
                }
            }));
        }
        entries
    }

    /// The formatted message, or its text with a way to change the display.
    pub(super) fn formatted_message(
        &self,
        item: &Item,
        index: usize,
        text: impl FnOnce(&mut Context<Self>) -> Div,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(shown) = self.shown(item) else {
            return text(cx);
        };
        let id = item.id.clone();
        if self.formatted.as_text.contains(&item.id) {
            let back = self.format_link(
                ("format-html", index),
                "Show original format".into(),
                cx,
                move |s| {
                    s.as_text.remove(&id);
                },
            );
            return div()
                .flex()
                .flex_col()
                .gap_3()
                .child(line().child(back))
                .child(text(cx));
        }
        let height = self.formatted.heights.get(&item.id).copied();
        let remote = self.formatted.remote.contains(&item.id);
        let original = self.formatted.original.contains(&item.id);
        let (key, pictures, tone) = (id.clone(), id.clone(), id.clone());
        let controls = line()
            .gap_4()
            .child(self.format_link(
                ("format-text", index),
                "Show as text".into(),
                cx,
                move |s| {
                    s.as_text.insert(id.clone());
                },
            ))
            .when(shown.remote > 0 && !remote && self.config.is_none(), |d| {
                d.child(self.format_link(
                    ("format-pictures", index),
                    format!("Load remote pictures ({})", shown.remote),
                    cx,
                    move |s| {
                        s.remote.insert(pictures.clone());
                    },
                ))
            })
            .when(self.dark(), |d| {
                d.child(
                    self.format_link(
                        ("format-colors", index),
                        if original {
                            "Dark colors"
                        } else {
                            "Original colors"
                        }
                        .into(),
                        cx,
                        move |s| {
                            if !s.original.remove(&tone) {
                                s.original.insert(tone.clone());
                            }
                        },
                    ),
                )
            });
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap_2()
            .when(height.is_some(), |d| d.child(controls))
            .child(self.page_area(key, shown, height, self.page_menu(item)))
            .when(height.is_none(), |d| d.child(text(cx)))
    }

    fn page_menu(&self, item: &Item) -> Vec<(String, bool)> {
        self.message_entries(item)
            .into_iter()
            .map(|entry| (entry.label.clone(), entry.enabled()))
            .collect()
    }

    #[cfg(not(target_os = "macos"))]
    fn page_area(&self, _: ItemId, _: Shown, _: Option<f32>, _: Vec<(String, bool)>) -> Div {
        div()
    }

    #[cfg(target_os = "macos")]
    fn page_area(
        &self,
        id: ItemId,
        shown: Shown,
        height: Option<f32>,
        menu: Vec<(String, bool)>,
    ) -> Div {
        let layer = self.formatted.layer.clone();
        let place = gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let mask = window.content_mask().bounds;
                // One screen of margin keeps neighbors ready while scrolling.
                if bounds.bottom() < mask.top() - mask.size.height
                    || bounds.top() > mask.bottom() + mask.size.height
                {
                    return;
                }
                let mut layer = layer.borrow_mut();
                layer.clip = area(mask);
                let mut area = area(bounds);
                if height.is_none() {
                    area[3] = 400.;
                }
                layer.placements.push(webmail::Placement {
                    key: id.as_str().to_owned(),
                    html: shown.html.clone(),
                    area,
                    hidden: height.is_none(),
                    menu: menu.clone(),
                });
            },
        );
        div()
            .w_full()
            .flex_shrink_0()
            .h(px(height.unwrap_or(0.)))
            .child(place.size_full())
    }

    /// Runs after the whole window has been drawn, so that pages follow the
    /// frame and disappear with the pane that showed them.
    #[cfg(target_os = "macos")]
    pub(super) fn page_layer(&self) -> impl IntoElement + use<> {
        let layer = self.formatted.layer.clone();
        let begin = layer.clone();
        let target = self.text_target();
        gpui::canvas(
            move |_, _, _| begin.borrow_mut().placements.clear(),
            move |_, _, window, cx| {
                let mut state = layer.borrow_mut();
                let Layer {
                    host,
                    clip,
                    placements,
                    events,
                    typing,
                    wanted,
                } = &mut *state;
                // Text needs the keyboard, also when a shortcut opened the field.
                let release = std::mem::take(wanted) || (target.is_some() && *typing != target);
                *typing = target;
                if host.is_none()
                    && !placements.is_empty()
                    && let Some(events) = events
                    && let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(window)
                    && let raw_window_handle::RawWindowHandle::AppKit(view) = handle.as_raw()
                {
                    // SAFETY: GPUI returns its live view for this window.
                    *host = unsafe { webmail::Host::new(view.ns_view, events.clone()) };
                }
                let Some(host) = host else { return };
                host.arrange(*clip, placements);
                let release = release && host.focused();
                if release || host.stale(placements) {
                    let layer = layer.clone();
                    cx.spawn(async move |_| {
                        let mut state = layer.borrow_mut();
                        let Layer {
                            host,
                            clip,
                            placements,
                            ..
                        } = &mut *state;
                        if let Some(host) = host {
                            host.sync(*clip, placements);
                            if release {
                                host.release();
                            }
                        }
                    })
                    .detach();
                }
            },
        )
        .absolute()
        .size_0()
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn page_layer(&self) -> impl IntoElement + use<> {
        div()
    }

    /// Forget every message, for a new connection or a sign-out.
    pub(super) fn reset_formatted(&mut self, cx: &mut Context<Self>) {
        self.formatted = State::default();
        #[cfg(target_os = "macos")]
        {
            let (events, incoming) = async_channel::unbounded();
            self.formatted.layer.borrow_mut().events = Some(events);
            cx.spawn(async move |this, cx| {
                while let Ok(event) = incoming.recv().await {
                    if this
                        .update(cx, |this, cx| this.page_event(event, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        let _ = cx;
    }

    #[cfg(target_os = "macos")]
    fn page_event(&mut self, event: webmail::Event, cx: &mut Context<Self>) {
        match event {
            webmail::Event::Link(_) if self.composing() => {
                self.model.status = "Open links from the message itself.";
                cx.notify();
            }
            webmail::Event::Height(key, height) => {
                let Ok(id) = key.parse::<ItemId>() else {
                    return;
                };
                if self.formatted.heights.insert(id, height) != Some(height) {
                    cx.notify();
                }
            }
            webmail::Event::Command(key, label) => {
                if let Ok(id) = key.parse() {
                    self.run_message_command(&id, &label, cx);
                    cx.notify();
                }
            }
            webmail::Event::Lost(key) => {
                if let Ok(id) = key.parse() {
                    self.formatted.failed.insert(id);
                    cx.notify();
                }
            }
            webmail::Event::Picture(_) if self.composing() => {
                self.model.status = "Open pictures from the message itself.";
                cx.notify();
            }
            webmail::Event::Picture(source) => self.open_picture(source, cx),
            webmail::Event::Link(address) => {
                match address
                    .strip_prefix(outlook_web::LINK)
                    .and_then(links::clicked_destination)
                {
                    Some(url) => self.review_link = Some(url),
                    None => self.model.status = "This link can’t be opened from here.",
                }
                cx.notify();
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn area(bounds: Bounds<gpui::Pixels>) -> webmail::Area {
    [
        bounds.origin.x.into(),
        bounds.origin.y.into(),
        bounds.size.width.into(),
        bounds.size.height.into(),
    ]
}
