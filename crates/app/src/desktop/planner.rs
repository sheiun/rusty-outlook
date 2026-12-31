//! Planning a new event: guests, rooms, their availability and a Teams link.
//! Inviting anybody is always reviewed before it is sent.
use super::*;
use editor::Editor;
use input::Target;
use jiff::civil::{Date, DateTime};
use outlook_core::{
    calendar::NewCalendarEvent,
    directory::{Person, Schedule, Slot},
};
use outlook_web::{CalendarCommand, Lookup};

const TITLE: usize = 0;
const DATE: usize = 1;
const START: usize = 2;
const END: usize = 3;
pub(super) const PEOPLE: usize = 4;
const PLACE: usize = 5;
pub(super) const NOTES: usize = 6;
const LABELS: [&str; 7] = [
    "Title",
    "Date",
    "Start",
    "End",
    "Invite people",
    "Place or room",
    "Notes",
];
/// The hours the availability view covers.
const HOURS: std::ops::Range<usize> = 8..20;
const PER_HOUR: usize = 60 / Schedule::MINUTES as usize;
const GUESTS: usize = 100;

#[derive(Default)]
pub(super) struct Planner {
    pub(super) fields: [Editor; 7],
    pub(super) focus: usize,
    rooms: Vec<Person>,
    online: bool,
    /// Filled in by an AI agent.
    proposed: bool,
    /// The invitation is shown for a last look.
    review: bool,
    timer: Option<gpui::Task<()>>,
}

impl Planner {
    pub(super) fn new(day: Date, now: DateTime) -> Self {
        // The next half hour today, or the morning of another day.
        let hour = if day == now.date() {
            (i32::from(now.hour()) * 60 + i32::from(now.minute())) / 30 * 30 + 30
        } else {
            600
        }
        .min(23 * 60);
        let clock = |minutes: i32| format!("{:02}:{:02}", minutes / 60, minutes % 60);
        Self {
            fields: [
                String::new(),
                day.to_string(),
                clock(hour),
                clock(hour + 30),
                String::new(),
                String::new(),
                String::new(),
            ]
            .map(|text| Editor::line(text, None)),
            ..Self::default()
        }
    }

    /// A form filled in by an agent. It is reviewed like any other.
    pub(super) fn proposed(
        title: &str,
        day: Date,
        (start, end): (jiff::civil::Time, jiff::civil::Time),
        people: &str,
        notes: &str,
    ) -> Self {
        let mut plan = Self::new(day, day.to_datetime(start));
        plan.proposed = true;
        let clock = |time: jiff::civil::Time| time.strftime("%H:%M").to_string();
        for (field, text) in [
            (TITLE, title.to_owned()),
            (START, clock(start)),
            (END, clock(end)),
            (PEOPLE, people.to_owned()),
        ] {
            plan.fields[field] = Editor::line(text, None);
        }
        plan.fields[NOTES].insert(notes, true);
        plan
    }

    pub(super) fn book(&mut self, rooms: Vec<Person>, online: bool) {
        self.rooms = rooms;
        self.online = online;
    }

    pub(super) fn editable(&self) -> bool {
        !self.review
    }

    fn text(&self, field: usize) -> &str {
        self.fields[field].text.trim()
    }

    fn day(&self) -> Option<Date> {
        when::read_date(self.text(DATE), when::today())
    }

    fn times(&self) -> Option<(DateTime, DateTime)> {
        let day = self.day()?;
        let start = day.to_datetime(when::read_time(self.text(START))?);
        let end = day.to_datetime(when::read_time(self.text(END))?);
        (start < end).then_some((start, end))
    }

    fn slots(&self) -> Option<std::ops::Range<usize>> {
        let (start, end) = self.times()?;
        let minutes = |time: DateTime| time.hour() as usize * 60 + time.minute() as usize;
        let size = Schedule::MINUTES as usize;
        Some(minutes(start) / size..minutes(end).div_ceil(size))
    }

    fn set_start(&mut self, slot: usize) {
        let length = self.slots().map_or(2, |slots| slots.len());
        let clock = |slot: usize| format!("{:02}:{:02}", slot / PER_HOUR, slot % PER_HOUR * 15);
        let last = 24 * PER_HOUR - 1;
        self.fields[START] = Editor::line(clock(slot), None);
        self.fields[END] = Editor::line(clock((slot + length).min(last)), None);
    }

    /// Typed addresses, or the first text that is not one.
    fn guests(&self) -> Result<Vec<String>, String> {
        let mut found: Vec<String> = Vec::new();
        for part in self.fields[PEOPLE].text.split([';', ',']) {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if !outlook_core::compose::suggestion(part) {
                return Err(part.to_owned());
            }
            if !found.iter().any(|a| a.eq_ignore_ascii_case(part)) {
                found.push(part.to_owned());
            }
        }
        Ok(found)
    }

    /// Moves a date or time with the arrow keys.
    fn step(&mut self, up: bool) -> bool {
        let delta = if up { 1 } else { -1 };
        let text = match self.focus {
            DATE => self
                .day()
                .map(|day| when::plus_days(day, delta).to_string()),
            START | END => when::read_time(self.text(self.focus)).map(|time| {
                let minutes = i64::from(time.hour()) * 60 + i64::from(time.minute());
                let next = (minutes + delta * i64::from(Schedule::MINUTES)).rem_euclid(24 * 60);
                format!("{:02}:{:02}", next / 60, next % 60)
            }),
            _ => return false,
        };
        if let Some(text) = text {
            self.fields[self.focus] = Editor::line(text, None);
        }
        true
    }
}

/// The first start at or after `from` when nobody known to be busy is needed.
/// Calendars that cannot be read do not rule a time out.
fn next_free(
    schedules: &[&Schedule],
    from: usize,
    length: usize,
    hours: std::ops::Range<usize>,
) -> Option<usize> {
    (from.max(hours.start * PER_HOUR)..)
        .take_while(|start| start + length <= hours.end * PER_HOUR)
        .find(|start| {
            schedules
                .iter()
                .all(|s| s.free(*start..start + length) != Some(false))
        })
}

impl Reader {
    pub(super) fn start_plan(&mut self, cx: &mut Context<Self>) {
        let day = self
            .calendar
            .first
            .filter(|day| *day > when::today())
            .unwrap_or_else(when::today);
        self.calendar.plan = Some(Planner::new(day, jiff::Zoned::now().datetime()));
        self.calendar.status = None;
        self.lookups.forget_busy();
        self.look_up(Lookup::Rooms);
        self.plan_edited(cx);
        cx.notify();
    }

    /// Shows a proposed meeting on its day.
    pub(super) fn propose_plan(&mut self, plan: Planner, day: Date, cx: &mut Context<Self>) {
        self.calendar.first = (day != when::today()).then_some(day);
        self.calendar.plan = Some(plan);
        self.show_calendar(cx);
        self.lookups.forget_busy();
        self.look_up(Lookup::Rooms);
        self.plan_edited(cx);
    }

    fn plan_guests(&self) -> Vec<Person> {
        let addresses = self
            .calendar
            .plan
            .as_ref()
            .and_then(|plan| plan.guests().ok())
            .unwrap_or_default();
        addresses
            .into_iter()
            .map(|address| Person {
                name: self.lookups.name(&address).unwrap_or_default().to_owned(),
                address,
                detail: String::new(),
            })
            .collect()
    }

    /// Everybody whose availability is drawn. The organizer comes first.
    fn plan_people(&self) -> Vec<Person> {
        let Some(plan) = &self.calendar.plan else {
            return Vec::new();
        };
        let own = Person {
            name: "You".into(),
            address: self.model.address.clone(),
            detail: String::new(),
        };
        let mut people = vec![own];
        people.extend(self.plan_guests());
        people.extend(plan.rooms.iter().cloned());
        people.retain(|p| p.address.contains('@') || self.config.is_some());
        people
    }

    /// Reads missing calendars once typing pauses.
    pub(super) fn plan_edited(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = &mut self.calendar.plan else {
            return;
        };
        plan.review = false;
        plan.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.load_availability();
                cx.notify();
            });
        }));
    }

    fn load_availability(&mut self) {
        let Some(day) = self.calendar.plan.as_ref().and_then(Planner::day) else {
            return;
        };
        let (Some(start), Some(end)) =
            (when::midnight(day), when::midnight(when::plus_days(day, 1)))
        else {
            return;
        };
        let missing = |people: Vec<Person>, lookups: &lookups::Lookups| -> Vec<String> {
            people
                .into_iter()
                .map(|p| p.address)
                .filter(|a| lookups.schedule(a, day).is_none())
                .collect()
        };
        // People first, because their answer is shorter than the room list's.
        let people = missing(self.plan_people(), &self.lookups);
        let rooms = missing(
            self.lookups.rooms.clone().unwrap_or_default(),
            &self.lookups,
        );
        for addresses in [people, rooms] {
            if !addresses.is_empty() {
                self.look_up(Lookup::Busy {
                    addresses,
                    start: start.clone(),
                    end: end.clone(),
                });
            }
        }
    }

    pub(super) fn rooms_found(&mut self) {
        self.load_availability();
    }

    pub(super) fn plan_key(&mut self, key: &gpui::Keystroke, cx: &mut Context<Self>) {
        let Some(plan) = &mut self.calendar.plan else {
            return;
        };
        if key.key == "escape" {
            if plan.review {
                plan.review = false;
            } else {
                self.calendar.plan = None;
                self.calendar.status = None;
            }
            cx.notify();
            return;
        }
        if plan.review || self.writing() {
            return;
        }
        let plan = self.calendar.plan.as_mut().unwrap();
        let focus = plan.focus;
        if key.key == "enter" && command(&key.modifiers) {
            self.review_plan(cx);
            return;
        }
        if self.suggestion_key(Target::Calendar(focus), key, cx) {
            return;
        }
        let plan = self.calendar.plan.as_mut().unwrap();
        match key.key.as_str() {
            "tab" | "enter" if key.key == "tab" || focus != NOTES => {
                let delta = if key.modifiers.shift { 6 } else { 1 };
                plan.focus = (focus + delta) % LABELS.len();
                if plan.focus != NOTES && plan.focus != PEOPLE {
                    plan.fields[plan.focus].select_all();
                }
            }
            "up" | "down" if key.modifiers == Default::default() && plan.step(key.key == "up") => {
                self.plan_edited(cx);
            }
            _ => {
                let before = plan.fields[focus].text.len();
                plan.fields[focus].edit(key, focus == NOTES, cx);
                if before != plan.fields[focus].text.len() {
                    self.recipient_edited(Target::Calendar(focus), cx);
                    self.plan_edited(cx);
                }
            }
        }
        cx.notify();
    }

    fn planned(&self) -> Result<NewCalendarEvent, &'static str> {
        let plan = self.calendar.plan.as_ref().ok_or("No event to create")?;
        let folder = self
            .calendar
            .folders
            .first()
            .ok_or("Calendar unavailable. Refresh and try again.")?;
        if plan.text(TITLE).is_empty() {
            return Err("Enter a title");
        }
        if plan.day().is_none() {
            return Err("Enter a date such as 2026-12-31");
        }
        let (start, end) = plan
            .times()
            .ok_or("Enter a start such as 9:30 and a later end")?;
        if plan.guests().is_err() {
            return Err("Choose people from the list or enter full addresses");
        }
        let guests = self.plan_guests();
        if guests.len() > GUESTS {
            return Err("Too many people for one invitation");
        }
        let (zone, start, end) = match when::exchange_zone() {
            Some(zone) => {
                let text = |time: DateTime| time.strftime("%Y-%m-%dT%H:%M:%S").to_string();
                (zone, text(start), text(end))
            }
            None => (
                "UTC",
                when::utc(start).ok_or("This time does not exist here")?,
                when::utc(end).ok_or("This time does not exist here")?,
            ),
        };
        let event = NewCalendarEvent {
            folder_id: folder.id.clone(),
            subject: plan.text(TITLE).to_owned(),
            start,
            end,
            zone: zone.to_owned(),
            location: plan.text(PLACE).to_owned(),
            body: plan.text(NOTES).to_owned(),
            guests,
            rooms: plan.rooms.clone(),
            online: plan.online,
        };
        if event.valid() {
            Ok(event)
        } else {
            Err("Check the title and times")
        }
    }

    /// A private event is created at once. Anything that reaches other people
    /// is shown first.
    fn review_plan(&mut self, cx: &mut Context<Self>) {
        match self.planned() {
            Err(problem) => self.calendar.status = Some(problem),
            Ok(event) if event.invites() => {
                self.calendar.status = None;
                self.calendar.plan.as_mut().unwrap().review = true;
            }
            Ok(_) => self.create_planned(cx),
        }
        cx.notify();
    }

    fn create_planned(&mut self, cx: &mut Context<Self>) {
        if self.writing() {
            return;
        }
        match self.planned() {
            Err(problem) => self.calendar.status = Some(problem),
            Ok(event) => {
                self.calendar.status = Some(if event.invites() {
                    "Sending invitations…"
                } else {
                    "Creating event…"
                });
                self.request(
                    Action::Calendar(Arc::new(CalendarCommand::Create(event))),
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn find_time(&mut self, cx: &mut Context<Self>) {
        let people = self.plan_people();
        let Some(plan) = &self.calendar.plan else {
            return;
        };
        let (Some(day), Some(slots)) = (plan.day(), plan.slots()) else {
            self.calendar.status = Some("Enter a date, start and end first");
            cx.notify();
            return;
        };
        let schedules: Vec<_> = people
            .iter()
            .filter_map(|p| self.lookups.schedule(&p.address, day))
            .collect();
        // Pressing again moves on to the following gap.
        let free_now = schedules
            .iter()
            .all(|s| s.free(slots.clone()) != Some(false));
        let from = slots.start + usize::from(free_now);
        match next_free(&schedules, from, slots.len(), HOURS) {
            Some(start) => {
                self.calendar.plan.as_mut().unwrap().set_start(start);
                self.calendar.status = None;
                self.plan_edited(cx);
            }
            None => self.calendar.status = Some("No common time later this day"),
        }
        cx.notify();
    }

    pub(super) fn plan_view(&self, cx: &mut Context<Self>) -> Div {
        let colors = self.colors;
        let pane = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(rgb(colors.surface));
        let Some(plan) = &self.calendar.plan else {
            return pane;
        };
        if plan.review {
            return pane.child(self.plan_review(cx));
        }
        let field = |index: usize, cx: &mut Context<Self>| {
            let focused = plan.focus == index;
            div()
                .flex()
                .flex_col()
                .gap_1()
                .min_w_0()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.muted))
                        .child(LABELS[index]),
                )
                .child(
                    div()
                        .id(("plan-field", index))
                        .flex()
                        .when(index != NOTES, |d| d.h_10())
                        .when(index == NOTES, |d| d.h(px(110.)))
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(if focused { colors.blue } else { colors.border }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(plan) = &mut this.calendar.plan {
                                plan.focus = index;
                            }
                            cx.notify();
                        }))
                        .child(self.field(Target::Calendar(index), &plan.fields[index], cx)),
                )
        };
        let invites = !plan.rooms.is_empty() || !plan.text(PEOPLE).is_empty();
        let online = plan.online;
        pane.child(
            div()
                .id("plan")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_6()
                .gap_3()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if invites { "New meeting" } else { "New event" }),
                )
                .when(plan.proposed, |d| {
                    d.child("Filled in by an AI agent. Check it before you create it.")
                })
                .child(field(TITLE, cx))
                .child(
                    div()
                        .flex()
                        .gap_3()
                        .children([DATE, START, END].map(|index| field(index, cx).flex_1())),
                )
                .child(field(PEOPLE, cx))
                .children(
                    (plan.focus == PEOPLE)
                        .then(|| self.suggestion_list(Target::Calendar(PEOPLE), cx))
                        .flatten(),
                )
                .when(!plan.rooms.is_empty(), |d| {
                    d.child(
                        line()
                            .flex_wrap()
                            .gap_2()
                            .children(plan.rooms.iter().enumerate().map(|(i, room)| {
                                div()
                                    .id(("room-chosen", i))
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .text_sm()
                                    .bg(rgb(colors.wash))
                                    .text_color(rgb(colors.blue))
                                    .child(format!("{}  ×", single_line(&room.name)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(plan) = &mut this.calendar.plan
                                            && i < plan.rooms.len()
                                        {
                                            plan.rooms.remove(i);
                                        }
                                        cx.notify();
                                    }))
                            })),
                    )
                })
                .child(field(PLACE, cx))
                .when(plan.focus == PLACE, |d| d.child(self.room_list(plan, cx)))
                .child(
                    line()
                        .id("plan-online")
                        .cursor_pointer()
                        .gap_2()
                        .text_sm()
                        .child(
                            div()
                                .size_4()
                                .rounded_sm()
                                .border_1()
                                .border_color(rgb(colors.blue))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .text_color(rgb(colors.surface))
                                .when(online, |d| d.bg(rgb(colors.blue)).child("✓")),
                        )
                        .child("Add a Teams meeting link")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(plan) = &mut this.calendar.plan {
                                plan.online = !plan.online;
                            }
                            cx.notify();
                        })),
                )
                .child(self.availability(plan, cx))
                .child(field(NOTES, cx))
                .child(
                    line()
                        .gap_3()
                        .child(self.read_button(
                            "plan-submit",
                            if invites {
                                "Review invitation"
                            } else {
                                "Create event"
                            },
                            Self::review_plan,
                            cx,
                        ))
                        .child(self.read_button(
                            "plan-cancel",
                            "Cancel",
                            |this, cx| {
                                this.calendar.plan = None;
                                this.calendar.status = None;
                                cx.notify();
                            },
                            cx,
                        ))
                        .when_some(self.calendar.status, |d, status| {
                            d.child(div().text_sm().text_color(rgb(colors.muted)).child(status))
                        }),
                ),
        )
    }

    fn room_list(&self, plan: &Planner, cx: &mut Context<Self>) -> Div {
        let colors = self.colors;
        let Some(rooms) = &self.lookups.rooms else {
            return self.detail(
                if self.lookups.refused(|l| *l == Lookup::Rooms) {
                    "The room list is unavailable. The text is used as the place."
                } else {
                    "Loading rooms…"
                }
                .into(),
            );
        };
        let query = plan.text(PLACE).to_lowercase();
        let (day, slots) = (plan.day(), plan.slots());
        let free = |room: &Person| {
            self.lookups
                .schedule(&room.address, day?)?
                .free(slots.clone()?)
        };
        let mut found: Vec<_> = rooms
            .iter()
            .filter(|room| {
                room.name.to_lowercase().contains(&query)
                    && !plan.rooms.iter().any(|r| r.address == room.address)
            })
            .map(|room| (free(room), room))
            .collect();
        found.sort_by_key(|(free, _)| match free {
            Some(true) => 0,
            None => 1,
            Some(false) => 2,
        });
        if found.is_empty() {
            return self.detail("No room has this name. The text is used as the place.".into());
        }
        div().child(
            div()
                .id("rooms")
                .max_h(px(190.))
                .overflow_y_scroll()
                .rounded_md()
                .border_1()
                .border_color(rgb(colors.border))
                .children(found.into_iter().enumerate().map(|(i, (free, room))| {
                    let (label, color) = match free {
                        Some(true) => ("Free", colors.accent),
                        Some(false) => ("Busy", colors.muted),
                        None if self.lookups.waiting() => ("…", colors.muted),
                        None => ("Unknown", colors.muted),
                    };
                    let chosen = room.clone();
                    line()
                        .id(("room", i))
                        .cursor_pointer()
                        .gap_3()
                        .px_3()
                        .py_1()
                        .text_sm()
                        .hover(|s| s.bg(rgb(colors.wash)))
                        .child(div().flex_1().truncate().child(single_line(&room.name)))
                        .when(!room.detail.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_color(rgb(colors.muted))
                                    .child(single_line(&room.detail)),
                            )
                        })
                        .child(div().text_color(rgb(color)).child(label))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(plan) = &mut this.calendar.plan {
                                plan.rooms.push(chosen.clone());
                                plan.fields[PLACE] = Editor::default();
                            }
                            this.plan_edited(cx);
                            cx.notify();
                        }))
                })),
        )
    }

    fn availability(&self, plan: &Planner, cx: &mut Context<Self>) -> Div {
        let colors = self.colors;
        let people = self.plan_people();
        let Some(day) = plan.day().filter(|_| !people.is_empty()) else {
            return div();
        };
        let chosen = plan.slots().unwrap_or(0..0);
        let slots = HOURS.start * PER_HOUR..HOURS.end * PER_HOUR;
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_1()
            .child(
                line()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(colors.muted))
                            .child(when::day_label(day, when::today())),
                    )
                    .child(
                        div()
                            .id("find-time")
                            .cursor_pointer()
                            .text_sm()
                            .text_color(rgb(colors.blue))
                            .child("Next free time")
                            .on_click(cx.listener(|this, _, _, cx| this.find_time(cx))),
                    ),
            )
            .child(
                line()
                    .child(div().w(px(120.)).flex_shrink_0())
                    .children(HOURS.map(|hour| {
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(colors.muted))
                            .child(format!("{hour}"))
                    })),
            )
            .children(people.iter().enumerate().map(|(row, person)| {
                let schedule = self.lookups.schedule(&person.address, day);
                let name = if person.name.is_empty() {
                    &person.address
                } else {
                    &person.name
                };
                line()
                    .child(
                        div()
                            .w(px(120.))
                            .flex_shrink_0()
                            .pr_2()
                            .truncate()
                            .text_sm()
                            .child(single_line(name)),
                    )
                    .children(slots.clone().map(|slot| {
                        let state = schedule
                            .and_then(|s| s.slots.get(slot))
                            .copied()
                            .unwrap_or_default();
                        let color = match state {
                            Slot::Free => colors.wash,
                            Slot::Tentative => colors.selection,
                            Slot::Busy => colors.blue,
                            Slot::Away => colors.muted,
                            Slot::Unknown => colors.border,
                        };
                        div()
                            .id(("slot", row * 1000 + slot))
                            .flex_1()
                            .h_6()
                            .cursor_pointer()
                            .border_y_2()
                            .border_color(rgb(if chosen.contains(&slot) {
                                colors.accent
                            } else {
                                colors.surface
                            }))
                            .when(slot % PER_HOUR == 0, |d| d.ml(px(1.)))
                            .bg(rgb(color))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(plan) = &mut this.calendar.plan {
                                    plan.set_start(slot);
                                }
                                this.plan_edited(cx);
                                cx.notify();
                            }))
                    }))
            }))
            .child(
                line()
                    .gap_4()
                    .text_xs()
                    .text_color(rgb(colors.muted))
                    .children(
                        [
                            ("Free", colors.wash),
                            ("Tentative", colors.selection),
                            ("Busy", colors.blue),
                            ("Away", colors.muted),
                            ("Unknown", colors.border),
                        ]
                        .map(|(label, color)| {
                            line()
                                .gap_1()
                                .child(div().size_3().rounded_sm().bg(rgb(color)))
                                .child(label)
                        }),
                    )
                    .child(if self.lookups.waiting() {
                        "Reading calendars…"
                    } else {
                        "Click a time to use it."
                    }),
            )
    }

    fn plan_review(&self, cx: &mut Context<Self>) -> Div {
        let colors = self.colors;
        let panel = div().flex().flex_col().p_6().gap_3();
        let (Ok(event), Some(plan)) = (self.planned(), &self.calendar.plan) else {
            return panel.child("Check the event before sending it.");
        };
        let names = |people: &[Person]| {
            people
                .iter()
                .map(|p| {
                    if p.name.is_empty() {
                        p.address.clone()
                    } else {
                        format!("{} <{}>", p.name, p.address)
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let conflicts: Vec<_> = plan
            .day()
            .zip(plan.slots())
            .map(|(day, slots)| {
                self.plan_people()
                    .into_iter()
                    .filter(|p| {
                        self.lookups
                            .schedule(&p.address, day)
                            .and_then(|s| s.free(slots.clone()))
                            == Some(false)
                    })
                    .map(|p| if p.name.is_empty() { p.address } else { p.name })
                    .collect()
            })
            .unwrap_or_default();
        let time = plan.times().map(|(start, end)| {
            format!(
                "{} – {}",
                start.strftime("%a %-d %b %Y · %H:%M"),
                end.strftime("%H:%M")
            )
        });
        let busy = self.writing();
        panel
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Send this invitation?"),
            )
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(event.subject.clone()),
            )
            .children(time)
            .when(!event.guests.is_empty(), |d| {
                d.child(self.detail("People".into()))
                    .child(div().text_sm().child(names(&event.guests)))
            })
            .when(!event.rooms.is_empty(), |d| {
                d.child(self.detail("Rooms to book".into()))
                    .child(div().text_sm().child(names(&event.rooms)))
            })
            .when(event.online, |d| {
                d.child(div().text_sm().child("Includes a Teams meeting link"))
            })
            .when(!conflicts.is_empty(), |d| {
                d.child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(rgb(colors.wash))
                        .text_sm()
                        .child(format!("Busy at this time: {}", conflicts.join(", "))),
                )
            })
            .child(
                line()
                    .gap_3()
                    .when(!busy, |d| {
                        d.child(self.read_button(
                            "plan-send",
                            "Send invitation",
                            Self::create_planned,
                            cx,
                        ))
                        .child(self.read_button(
                            "plan-back",
                            "Back",
                            |this, cx| {
                                if let Some(plan) = &mut this.calendar.plan {
                                    plan.review = false;
                                }
                                cx.notify();
                            },
                            cx,
                        ))
                    })
                    .when_some(self.calendar.status, |d, status| d.child(status)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    fn plan() -> Planner {
        Planner::new(date(2026, 12, 29), date(2026, 12, 28).at(16, 10, 0, 0))
    }

    #[test]
    fn a_new_event_starts_at_the_next_half_hour_or_in_the_morning() {
        assert_eq!(plan().text(START), "10:00");
        let day = date(2026, 12, 28);
        assert_eq!(Planner::new(day, day.at(16, 10, 0, 0)).text(START), "16:30");
        let late = Planner::new(day, day.at(23, 50, 0, 0));
        assert_eq!((late.text(START), late.text(END)), ("23:00", "23:30"));
    }

    #[test]
    fn times_must_be_in_order_and_cover_whole_slots() {
        let mut plan = plan();
        assert_eq!(plan.slots(), Some(40..42));
        plan.fields[END] = Editor::line("10:20".into(), None);
        assert_eq!(plan.slots(), Some(40..42));
        plan.fields[END] = Editor::line("9:00".into(), None);
        assert_eq!(plan.times(), None);
        plan.fields[END] = Editor::line("11:00".into(), None);
        plan.set_start(56);
        assert_eq!((plan.text(START), plan.text(END)), ("14:00", "15:00"));
        plan.focus = START;
        assert!(plan.step(true));
        assert_eq!(plan.text(START), "14:15");
    }

    #[test]
    fn guests_need_full_addresses_and_are_listed_once() {
        let mut plan = plan();
        plan.fields[PEOPLE] =
            Editor::line("maya@example.invalid; MAYA@example.invalid; ".into(), None);
        assert_eq!(plan.guests().unwrap(), ["maya@example.invalid"]);
        plan.fields[PEOPLE].insert("Sam", false);
        assert_eq!(plan.guests().unwrap_err(), "Sam");
    }

    #[test]
    fn a_free_time_avoids_known_conflicts_and_stays_in_the_day() {
        let mut slots = vec![Slot::Free; 96];
        slots[40..44].fill(Slot::Busy);
        let busy = Schedule {
            address: "a".into(),
            slots,
        };
        let unknown = Schedule::default();
        let all = [&busy, &unknown];
        assert_eq!(next_free(&all, 39, 2, HOURS), Some(44));
        assert_eq!(next_free(&all, 0, 2, HOURS), Some(32));
        assert_eq!(next_free(&all, 79, 2, HOURS), None);
    }
}
