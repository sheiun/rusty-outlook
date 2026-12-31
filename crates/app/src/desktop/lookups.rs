//! Answers from the directory and calendars, kept for this session only.
use super::*;
use input::Target;
use jiff::civil::Date;
use outlook_core::{
    ItemId,
    calendar::EventDetails,
    directory::{Person, Schedule},
};
use outlook_web::{Found, Lookup};

/// Suggestions below a recipient field.
const SHOWN: usize = 6;
const PAUSE: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct Lookups {
    people: HashMap<String, Vec<Person>>,
    pub(super) rooms: Option<Vec<Person>>,
    busy: HashMap<(String, Date), Schedule>,
    pub(super) details: HashMap<ItemId, EventDetails>,
    /// Asked and not answered yet, or refused. Neither is asked again.
    asked: Vec<Lookup>,
    refused: Vec<Lookup>,
    /// The highlighted suggestion.
    pub(super) choice: usize,
    timer: Option<gpui::Task<()>>,
}

impl Lookups {
    pub(super) fn schedule(&self, address: &str, day: Date) -> Option<&Schedule> {
        self.busy.get(&(address.to_lowercase(), day))
    }

    pub(super) fn refused(&self, wanted: impl Fn(&Lookup) -> bool) -> bool {
        self.refused.iter().any(wanted)
    }

    pub(super) fn waiting(&self) -> bool {
        self.asked.iter().any(|l| matches!(l, Lookup::Busy { .. }))
    }

    /// A directory name for a typed address.
    pub(super) fn name(&self, address: &str) -> Option<&str> {
        self.people
            .values()
            .flatten()
            .find(|p| p.address.eq_ignore_ascii_case(address))
            .map(|p| p.name.as_str())
            .filter(|name| !name.is_empty())
    }

    fn receive(&mut self, lookup: Lookup, found: Option<Found>) {
        self.asked.retain(|asked| *asked != lookup);
        match (&lookup, found) {
            (_, None) => self.refused.push(lookup),
            (Lookup::People(query), Some(Found::People(people))) => {
                self.people.insert(query.clone(), people);
            }
            (_, Some(Found::Rooms(rooms))) => self.rooms = Some(rooms),
            (Lookup::Busy { start, .. }, Some(Found::Busy(schedules))) => {
                let Some(day) = when::first_day(&format!("{start}Z"), false) else {
                    return;
                };
                for schedule in schedules {
                    self.busy
                        .insert((schedule.address.to_lowercase(), day), schedule);
                }
            }
            (Lookup::Event(id), Some(Found::Event(details))) => {
                self.details.insert(id.clone(), details);
            }
            _ => (),
        }
    }

    /// Availability changes. Ask again the next time it is shown.
    pub(super) fn forget_busy(&mut self) {
        self.busy.clear();
        self.refused.retain(|l| !matches!(l, Lookup::Busy { .. }));
    }
}

/// The recipient being typed at the end of a field.
pub(super) fn typed(text: &str, cursor: usize) -> Option<&str> {
    let last = text.rsplit([';', ',']).next()?.trim();
    (cursor == text.len() && !last.is_empty()).then_some(last)
}

/// Replaces the recipient being typed at the end of a field.
pub(super) fn complete(field: &mut editor::Editor, address: &str) {
    field.anchor = field.text.rfind([';', ',']).map_or(0, |i| i + 1);
    field.cursor = field.text.len();
    let space = if field.anchor > 0 { " " } else { "" };
    field.insert(&format!("{space}{address}; "), false);
}

/// Short Latin queries match too much. One Chinese character is a surname.
fn searchable(query: &str) -> bool {
    query.chars().count() >= 2 || !query.is_ascii()
}

/// Directory matches first, then addresses from loaded mail.
fn suggestions(query: &str, found: &[Person], contacts: &[String]) -> Vec<Person> {
    let lower = query.to_lowercase();
    let mut people = found.to_vec();
    for address in contacts {
        if address.to_lowercase().contains(&lower)
            && !people
                .iter()
                .any(|p| p.address.eq_ignore_ascii_case(address))
        {
            people.push(Person {
                address: address.clone(),
                ..Default::default()
            });
        }
    }
    people.truncate(SHOWN);
    people
}

impl Reader {
    /// Asks even when the same question was refused before.
    pub(super) fn look_up_again(&mut self, lookup: Lookup) {
        self.lookups.refused.retain(|refused| *refused != lookup);
        self.look_up(lookup);
    }

    pub(super) fn look_up(&mut self, lookup: Lookup) {
        if self.lookups.asked.contains(&lookup) || self.lookups.refused.contains(&lookup) {
            return;
        }
        if let Some(worker) = &self.worker {
            worker.look_up(lookup.clone());
            self.lookups.asked.push(lookup);
        }
    }

    pub(super) fn found(&mut self, lookup: Lookup, found: Option<Found>, cx: &mut Context<Self>) {
        self.found_for_agents(&lookup, found.as_ref());
        self.lookups.receive(lookup.clone(), found.clone());
        self.found_for_overview(&lookup, found.as_ref(), cx);
        cx.notify();
    }

    fn recipient(&self, target: Target) -> Option<&str> {
        let field = match target {
            Target::Compose(0..=2) | Target::Calendar(planner::PEOPLE) => self.editor(target)?,
            _ => return None,
        };
        typed(&field.text, field.cursor)
    }

    /// Asks once typing pauses, so a name is not sent letter by letter.
    pub(super) fn recipient_edited(&mut self, target: Target, cx: &mut Context<Self>) {
        self.lookups.choice = 0;
        let Some(query) = self.recipient(target).filter(|q| searchable(q)) else {
            return;
        };
        let query = query.to_lowercase();
        if self.lookups.people.contains_key(&query) {
            return;
        }
        self.lookups.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let _ = this.update(cx, |this, _| this.look_up(Lookup::People(query)));
        }));
    }

    pub(super) fn suggested(&self, target: Target) -> Vec<Person> {
        let Some(query) = self.recipient(target) else {
            return Vec::new();
        };
        // Keep showing matches for a shorter query until the new ones arrive.
        let lower = query.to_lowercase();
        let exact = self.lookups.people.get(&lower);
        let earlier: Vec<Person> = if exact.is_none() {
            lower
                .char_indices()
                .rev()
                .find_map(|(end, _)| self.lookups.people.get(&lower[..end]))
                .into_iter()
                .flatten()
                .filter(|p| {
                    p.name.to_lowercase().contains(&lower)
                        || p.address.to_lowercase().contains(&lower)
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let contacts = self
            .composer
            .as_ref()
            .filter(|_| matches!(target, Target::Compose(_)))
            .map_or(&[][..], |draft| draft.contacts());
        suggestions(query, exact.unwrap_or(&earlier), contacts)
    }

    /// Arrow keys choose a suggestion and Enter or Tab takes it. A complete
    /// typed address is never replaced.
    pub(super) fn suggestion_key(
        &mut self,
        target: Target,
        key: &gpui::Keystroke,
        cx: &mut Context<Self>,
    ) -> bool {
        if key.modifiers != Default::default() {
            return false;
        }
        let people = self.suggested(target);
        if people.is_empty() {
            return false;
        }
        match key.key.as_str() {
            "down" => self.lookups.choice = (self.lookups.choice + 1) % people.len(),
            "up" => self.lookups.choice = (self.lookups.choice + people.len() - 1) % people.len(),
            "enter" | "tab"
                if self.lookups.choice > 0
                    || !self
                        .recipient(target)
                        .is_some_and(outlook_core::compose::suggestion) =>
            {
                let person = &people[self.lookups.choice.min(people.len() - 1)];
                self.take_suggestion(target, &person.address.clone(), cx);
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    fn take_suggestion(&mut self, target: Target, address: &str, cx: &mut Context<Self>) {
        if let Some(field) = self.focus_field(target) {
            complete(field, address);
        }
        self.lookups.choice = 0;
        match target {
            Target::Compose(_) => self.changed(cx),
            _ => self.plan_edited(cx),
        }
        cx.notify();
    }

    pub(super) fn suggestion_list(&self, target: Target, cx: &mut Context<Self>) -> Option<Div> {
        let people = self.suggested(target);
        if people.is_empty() {
            return None;
        }
        let colors = self.colors;
        let choice = self.lookups.choice.min(people.len() - 1);
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .rounded_md()
                .border_1()
                .border_color(rgb(colors.border))
                .bg(rgb(colors.surface))
                .children(people.into_iter().enumerate().map(|(i, person)| {
                    let address = person.address.clone();
                    let named = !person.name.is_empty();
                    line()
                        .id(("suggestion", i))
                        .cursor_pointer()
                        .gap_3()
                        .px_3()
                        .py_1()
                        .text_sm()
                        .when(i == choice, |d| d.bg(rgb(colors.wash)))
                        .when(named, |d| {
                            d.child(
                                div()
                                    .flex_shrink_0()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(single_line(&person.name)),
                            )
                        })
                        .child(
                            div()
                                .truncate()
                                .text_color(rgb(if named { colors.muted } else { colors.ink }))
                                .child(person.address.clone()),
                        )
                        .when(!person.detail.is_empty(), |d| {
                            d.child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .text_right()
                                    .text_color(rgb(colors.muted))
                                    .child(single_line(&person.detail)),
                            )
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.take_suggestion(target, &address, cx);
                        }))
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_prefer_the_directory_and_never_repeat_an_address() {
        let maya = Person {
            name: "Maya".into(),
            address: "maya@example.invalid".into(),
            detail: String::new(),
        };
        let contacts = [
            "MAYA@example.invalid",
            "may@example.invalid",
            "sam@example.invalid",
        ]
        .map(String::from);
        let found = suggestions("May", &[maya], &contacts);
        let addresses: Vec<_> = found.iter().map(|p| p.address.as_str()).collect();
        assert_eq!(addresses, ["maya@example.invalid", "may@example.invalid"]);
    }

    #[test]
    fn only_the_recipient_at_the_end_is_looked_up_and_replaced() {
        let text = "alex@example.invalid; 陳";
        assert_eq!(typed(text, text.len()), Some("陳"));
        assert_eq!(typed(text, 3), None);
        assert_eq!(typed("a; ", 3), None);
        assert!(searchable("陳") && searchable("ma") && !searchable("m"));
        let mut field = editor::Editor::line(text.into(), None);
        complete(&mut field, "chen@example.invalid");
        assert_eq!(field.text, "alex@example.invalid; chen@example.invalid; ");
    }

    #[test]
    fn a_refused_lookup_is_remembered_and_answers_are_kept_by_day() {
        let mut lookups = Lookups::default();
        lookups.asked.push(Lookup::Rooms);
        lookups.receive(Lookup::Rooms, None);
        assert!(lookups.asked.is_empty() && lookups.refused(|l| *l == Lookup::Rooms));
        let day = when::today();
        let ask = Lookup::Busy {
            addresses: vec!["A@example.invalid".into()],
            start: when::midnight(day).unwrap(),
            end: when::midnight(when::plus_days(day, 1)).unwrap(),
        };
        let schedule = Schedule {
            address: "A@example.invalid".into(),
            slots: Vec::new(),
        };
        lookups.receive(ask, Some(Found::Busy(vec![schedule])));
        assert!(lookups.schedule("a@EXAMPLE.invalid", day).is_some());
        assert!(
            lookups
                .schedule("a@example.invalid", when::plus_days(day, 1))
                .is_none()
        );
    }
}
