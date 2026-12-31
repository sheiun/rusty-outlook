//! Native calendar view: a 14-day agenda in local time, event details and
//! answers, backed by `outlook_web::CalendarCommand`.
use super::*;
use jiff::civil::Date;
use meeting::response_label;
use outlook_core::{
    ItemId,
    calendar::{CalendarEvent, CalendarFolder, EventResponse},
};
use outlook_web::{CalendarCommand, CalendarResult, Lookup};

const DAYS: i64 = 14;

#[derive(Default)]
pub(super) struct CalendarState {
    pub(super) open: bool,
    /// The first day shown. Nothing means today.
    pub(super) first: Option<Date>,
    pub(super) folders: Vec<CalendarFolder>,
    pub(super) events: Vec<CalendarEvent>,
    pub(super) selected: Option<usize>,
    /// An event to select once its days are loaded.
    wanted: Option<ItemId>,
    pub(super) plan: Option<planner::Planner>,
    /// Answers given in this session.
    pub(super) answers: HashMap<ItemId, EventResponse>,
    pub(super) status: Option<&'static str>,
    list: ScrollHandle,
}

impl CalendarState {
    fn first(&self) -> Date {
        self.first.unwrap_or_else(when::today)
    }

    fn last(&self) -> Date {
        when::plus_days(self.first(), DAYS - 1)
    }

    /// Whole local days, as the service expects them.
    fn range(&self) -> Option<(String, String)> {
        Some((
            when::midnight(self.first())?,
            when::midnight(when::plus_days(self.last(), 1))?,
        ))
    }

    /// The day an event is listed under. One that began earlier is shown first.
    fn day(&self, event: &CalendarEvent) -> Date {
        when::first_day(&event.start, event.all_day)
            .unwrap_or_else(|| self.first())
            .max(self.first())
    }
}

impl Reader {
    pub(super) fn toggle_calendar(&mut self, cx: &mut Context<Self>) {
        if self.writing() || self.model.mail.is_none() {
            return;
        }
        if self.calendar.open {
            self.calendar.open = false;
            cx.notify();
        } else {
            self.show_calendar(cx);
        }
    }

    pub(super) fn show_calendar(&mut self, cx: &mut Context<Self>) {
        self.calendar.open = true;
        self.overview.open = false;
        self.account_menu = false;
        self.move_menu = None;
        self.review_link = None;
        self.load_calendar(cx);
    }

    /// Opens the calendar on one event. An open draft stays available.
    pub(super) fn open_event(&mut self, id: ItemId, start: &str, cx: &mut Context<Self>) {
        if self.writing() || self.model.mail.is_none() {
            return;
        }
        if self.composing() {
            self.hide_draft(cx);
        }
        let today = when::today();
        let day = when::first_day(start, false).unwrap_or(today);
        let near = day >= today && day < when::plus_days(today, DAYS);
        self.calendar.first = (!near).then_some(day);
        self.calendar.plan = None;
        self.calendar.wanted = Some(id);
        self.show_calendar(cx);
    }

    pub(super) fn load_calendar(&mut self, cx: &mut Context<Self>) {
        let Some((start, end)) = self.calendar.range() else {
            return;
        };
        if self.calendar.plan.is_none() {
            self.calendar.status = Some("Loading calendar…");
        }
        self.request(
            Action::Calendar(Arc::new(CalendarCommand::LoadRange { start, end })),
            cx,
        );
    }

    pub(super) fn finish_calendar(&mut self, result: CalendarResult, cx: &mut Context<Self>) {
        let done = self.model.pending.take();
        match result {
            CalendarResult::Loaded { folders, events } => {
                let kept = self.calendar.wanted.take().or_else(|| {
                    let selected = self.calendar.events.get(self.calendar.selected?)?;
                    Some(selected.id.clone())
                });
                self.calendar.folders = folders;
                self.calendar.events = events;
                self.calendar
                    .events
                    .sort_by_key(|event| (!event.all_day, event.start.clone()));
                let days: Vec<_> = self
                    .calendar
                    .events
                    .iter()
                    .map(|event| self.calendar.day(event))
                    .collect();
                let mut order: Vec<_> = (0..days.len()).collect();
                order.sort_by_key(|i| days[*i]);
                self.calendar.events = order
                    .into_iter()
                    .map(|i| self.calendar.events[i].clone())
                    .collect();
                let index = kept
                    .and_then(|id| self.calendar.events.iter().position(|e| e.id == id))
                    .or((!self.calendar.events.is_empty()).then_some(0));
                self.calendar.selected = None;
                if let Some(index) = index {
                    self.select_event(index, cx);
                }
                if self.calendar.plan.is_none() {
                    self.calendar.status = None;
                }
            }
            CalendarResult::Responded => {
                if let Some(Action::Calendar(command)) = done
                    && let CalendarCommand::Respond { event, rsvp, .. } = &*command
                {
                    self.calendar.answers.insert(event.clone(), (*rsvp).into());
                    self.lookups.details.remove(event);
                }
                self.model.status = if self.config.is_some() {
                    "Demo response recorded"
                } else {
                    "Response sent"
                };
                self.calendar.status = None;
                if self.calendar.open {
                    self.load_calendar(cx);
                }
            }
            CalendarResult::Created(id) => {
                self.calendar.plan = None;
                self.calendar.wanted = Some(id);
                self.model.status = "Event created";
                self.lookups.forget_busy();
                self.load_calendar(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn select_event(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(event) = self.calendar.events.get(index) else {
            return;
        };
        let id = event.id.clone();
        self.calendar.selected = Some(index);
        if !self.lookups.details.contains_key(&id) {
            self.look_up(Lookup::Event(id));
        }
        cx.notify();
    }

    fn move_calendar(&mut self, days: i64, cx: &mut Context<Self>) {
        self.calendar.first = (days != 0).then(|| when::plus_days(self.calendar.first(), days));
        self.calendar.list = ScrollHandle::new();
        self.load_calendar(cx);
    }

    pub(super) fn calendar_key(&mut self, key: &gpui::Keystroke, cx: &mut Context<Self>) -> bool {
        if !self.calendar.open {
            return false;
        }
        if self.calendar.plan.is_some() {
            self.plan_key(key, cx);
            return true;
        }
        if command(&key.modifiers) && key.key == "n" {
            self.start_plan(cx);
            return true;
        }
        if key.modifiers != Default::default() {
            return false;
        }
        match key.key.as_str() {
            "escape" => {
                self.calendar.open = false;
                cx.notify();
            }
            "f5" => self.load_calendar(cx),
            "up" => {
                if let Some(i) = self.calendar.selected.and_then(|i| i.checked_sub(1)) {
                    self.select_event(i, cx);
                }
            }
            "down" => self.select_event(self.calendar.selected.map_or(0, |i| i + 1), cx),
            "left" => self.move_calendar(-7, cx),
            "right" => self.move_calendar(7, cx),
            _ => return false,
        }
        true
    }

    pub(super) fn calendar_view(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(self.agenda(cx))
            .child(if self.calendar.plan.is_some() {
                self.plan_view(cx)
            } else {
                self.event_view(cx)
            })
    }

    fn agenda(&self, cx: &mut Context<Self>) -> Div {
        let colors = self.colors;
        let today = when::today();
        let range = format!(
            "{} – {}",
            self.calendar.first().strftime("%-d %b"),
            self.calendar.last().strftime("%-d %b %Y")
        );
        let mut shown = None;
        let mut rows = Vec::new();
        for (index, event) in self.calendar.events.iter().enumerate() {
            let day = self.calendar.day(event);
            if shown != Some(day) {
                shown = Some(day);
                rows.push(
                    div()
                        .px_4()
                        .pt_3()
                        .pb_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if day == today {
                            colors.blue
                        } else {
                            colors.muted
                        }))
                        .bg(rgb(colors.sidebar))
                        .child(when::day_label(day, today))
                        .into_any_element(),
                );
            }
            rows.push(self.agenda_row(index, event, cx).into_any_element());
        }
        div()
            .flex()
            .flex_col()
            .w(px(if self.compact { 260. } else { 360. }))
            .flex_shrink_0()
            .border_r_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.surface))
            .child(
                line()
                    .px_4()
                    .h_12()
                    .gap_2()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(rgb(colors.border))
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(range),
                    )
                    .child(self.read_button("cal-prev", "←", |r, cx| r.move_calendar(-7, cx), cx))
                    .child(self.read_button(
                        "cal-today",
                        "Today",
                        |r, cx| r.move_calendar(0, cx),
                        cx,
                    ))
                    .child(self.read_button("cal-next", "→", |r, cx| r.move_calendar(7, cx), cx)),
            )
            .child(
                line()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(rgb(colors.border))
                    .text_sm()
                    .child(self.read_button("cal-new", "+ New", Self::start_plan, cx))
                    .child(self.read_button("cal-refresh", "Refresh", Self::load_calendar, cx))
                    .when_some(
                        self.calendar
                            .status
                            .filter(|_| self.calendar.plan.is_none()),
                        |d, status| {
                            d.child(div().text_color(rgb(colors.muted)).truncate().child(status))
                        },
                    ),
            )
            .child(
                div()
                    .id("calendar-events")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.calendar.list)
                    .when(rows.is_empty() && self.calendar.status.is_none(), |d| {
                        d.child(self.detail("No events in these two weeks.".into()).p_5())
                    })
                    .children(rows),
            )
    }

    fn agenda_row(
        &self,
        index: usize,
        event: &CalendarEvent,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = self.colors;
        let selected = self.calendar.selected == Some(index) && self.calendar.plan.is_none();
        let badge = if event.cancelled {
            "Cancelled"
        } else {
            response_label(self.answered(&event.id, event.response))
        };
        div()
            .id(("cal-ev", index))
            .cursor_pointer()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(rgb(colors.border))
            .when(selected, |d| d.bg(rgb(colors.wash)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, _, cx| this.event_menu(index, cx)),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.calendar.plan = None;
                this.calendar.status = None;
                this.select_event(index, cx);
            }))
            .child(
                line()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(colors.muted))
                    .child(div().flex_1().truncate().child(when::hours(
                        &event.start,
                        &event.end,
                        event.all_day,
                    )))
                    .when(!badge.is_empty(), |d| {
                        d.child(div().text_color(rgb(colors.blue)).child(badge))
                    }),
            )
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .when(event.cancelled, |d| d.line_through())
                    .child(single_line(&event.subject)),
            )
            .when_some(event.location.as_ref(), |d, place| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.muted))
                        .truncate()
                        .child(single_line(place)),
                )
            })
    }

    fn event_view(&self, cx: &mut Context<Self>) -> Div {
        let colors = self.colors;
        let pane = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(rgb(colors.surface));
        let Some(event) = self
            .calendar
            .selected
            .and_then(|i| self.calendar.events.get(i))
        else {
            return pane.child(self.empty("Select an event"));
        };
        let details = self.lookups.details.get(&event.id);
        let missing = details.is_none();
        let refused = self
            .lookups
            .refused(|l| matches!(l, Lookup::Event(id) if *id == event.id));
        let response = self.answered(&event.id, event.response);
        let answers = event.is_meeting && !event.is_organizer && !event.cancelled;
        let body = details
            .map(|d| d.body.clone())
            .filter(|body| !body.is_empty())
            .unwrap_or_else(|| event.preview.clone());
        let label = if event.cancelled {
            "Cancelled"
        } else {
            response_label(response)
        };
        pane.child(
            div()
                .id("event")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_6()
                .gap_3()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(single_line(&event.subject)),
                )
                .child(when::full(&event.start, &event.end, event.all_day))
                .when_some(event.location.as_ref(), |d, place| {
                    d.child(div().text_sm().child(single_line(place)))
                })
                .when_some(event.organizer.as_ref(), |d, organizer| {
                    d.child(self.detail(format!("Organizer  {}", single_line(organizer))))
                })
                .when(!label.is_empty(), |d| {
                    d.child(div().text_sm().text_color(rgb(colors.accent)).child(label))
                })
                .when(answers, |d| {
                    d.child(
                        line()
                            .gap_3()
                            .child(self.answer_buttons(&event.id, response, 0, cx))
                            .child(
                                self.detail(
                                    if self.config.is_some() {
                                        "Demo · nothing is sent"
                                    } else {
                                        "Answering notifies the organizer."
                                    }
                                    .into(),
                                ),
                            ),
                    )
                })
                .when_some(
                    details
                        .and_then(|d| d.join.as_ref())
                        .filter(|_| !event.cancelled),
                    |d, link| d.child(self.join_buttons(link, cx)),
                )
                .when_some(details.filter(|d| !d.attendees.is_empty()), |d, details| {
                    d.child(self.attendees(&details.attendees))
                })
                .when(missing, |d| {
                    d.child(
                        self.detail(
                            if refused {
                                "Details are unavailable."
                            } else {
                                "Loading details…"
                            }
                            .into(),
                        ),
                    )
                })
                .when(!body.trim().is_empty(), |d| {
                    let body = body.replace("\r\n", "\n");
                    d.child(
                        div()
                            .pt_3()
                            .border_t_1()
                            .border_color(rgb(colors.border))
                            .text_sm()
                            .line_height(px(21.))
                            .children(
                                body.splitn(256, "\n\n")
                                    .enumerate()
                                    .map(|(i, text)| self.paragraph(text, i, cx)),
                            ),
                    )
                }),
        )
    }

    fn attendees(&self, attendees: &[outlook_core::calendar::Attendee]) -> Div {
        let count = |wanted| attendees.iter().filter(|a| a.response == wanted).count();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(self.detail(format!(
                "{} invited · {} accepted · {} tentative · {} declined",
                attendees.len(),
                count(EventResponse::Accept),
                count(EventResponse::Tentative),
                count(EventResponse::Decline)
            )))
            .children(attendees.iter().take(60).map(|person| {
                let state = match person.response {
                    EventResponse::NoResponseReceived | EventResponse::Unknown => "No answer",
                    response => response_label(response),
                };
                let optional = if person.optional { " · optional" } else { "" };
                line()
                    .gap_3()
                    .text_sm()
                    .child(
                        div()
                            .w(px(240.))
                            .truncate()
                            .child(single_line(&person.name)),
                    )
                    .child(self.detail(format!("{state}{optional}")))
            }))
    }
}
