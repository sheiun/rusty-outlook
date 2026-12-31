//! Meeting invitations in mail, answers to them, and joining online meetings.
use super::*;
use outlook_core::{
    ItemId, Thread,
    calendar::{EventResponse, Meeting, MeetingKind, Rsvp},
};
use outlook_web::CalendarCommand;

pub(super) fn response_label(response: EventResponse) -> &'static str {
    match response {
        EventResponse::Organizer => "Organizer",
        EventResponse::Accept => "Accepted",
        EventResponse::Tentative => "Tentative",
        EventResponse::Decline => "Declined",
        EventResponse::NoResponseReceived => "Needs response",
        EventResponse::Unknown => "",
    }
}

/// Only the newest message about a meeting can be answered. Earlier ones
/// describe a time or place that has since changed.
fn superseded(thread: Option<&Thread>, item: &Item, meeting: &Meeting) -> bool {
    thread.is_some_and(|thread| {
        thread.items().iter().any(|other| {
            other.id != item.id
                && other.received_at > item.received_at
                && other.details.meeting.as_ref().is_some_and(|m| {
                    !matches!(m.kind, MeetingKind::Answer(_)) && m.event == meeting.event
                })
        })
    })
}

/// Rusty Teams joins at once, so only pass it an actual Teams meeting.
fn teams_meeting(link: &str) -> bool {
    url::Url::parse(link).is_ok_and(|url| {
        url.scheme() == "https"
            && url.port().is_none()
            && url
                .domain()
                .is_some_and(|host| host == "teams.microsoft.com" || host == "teams.live.com")
            && (url.path().starts_with("/l/meetup-join/") || url.path().starts_with("/meet/"))
    })
}

#[cfg(target_os = "macos")]
const TEAMS: &str = "app.rusty-teams.teams";

#[cfg(target_os = "macos")]
pub(super) fn teams_installed() -> bool {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::NSString;
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        NSWorkspace::sharedWorkspace()
            .URLForApplicationWithBundleIdentifier(&NSString::from_str(TEAMS))
            .is_some()
    })
}

#[cfg(not(target_os = "macos"))]
pub(super) fn teams_installed() -> bool {
    false
}

/// A second process passes the link to a running Rusty Teams and exits.
/// Without one, it becomes the app and joins itself.
#[cfg(target_os = "macos")]
fn open_in_teams(link: &str) -> bool {
    std::process::Command::new("/usr/bin/open")
        .args(["-n", "-b", TEAMS, "--args", "--join", link])
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(not(target_os = "macos"))]
fn open_in_teams(_: &str) -> bool {
    false
}

impl Reader {
    pub(super) fn answer_meeting(&mut self, event: ItemId, rsvp: Rsvp, cx: &mut Context<Self>) {
        if self.model.pending.is_some() && self.writing() {
            return;
        }
        self.calendar.status = Some("Sending response…");
        self.request(
            Action::Calendar(Arc::new(CalendarCommand::Respond {
                event,
                rsvp,
                notify: self.config.is_none(),
            })),
            cx,
        );
    }

    /// This session's own answer is newer than the loaded message.
    pub(super) fn answered(&self, event: &ItemId, loaded: EventResponse) -> EventResponse {
        self.calendar.answers.get(event).copied().unwrap_or(loaded)
    }

    pub(super) fn answer_buttons(
        &self,
        event: &ItemId,
        current: EventResponse,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = self.colors;
        let idle = !self.writing();
        line()
            .gap_2()
            .text_sm()
            .children(Rsvp::ALL.into_iter().enumerate().map(|(offset, rsvp)| {
                let event = event.clone();
                let chosen = EventResponse::from(rsvp) == current;
                div()
                    .id(("rsvp", index * 3 + offset))
                    .rounded_md()
                    .px_3()
                    .py_1()
                    .bg(rgb(if chosen { colors.blue } else { colors.wash }))
                    .text_color(rgb(if chosen { colors.surface } else { colors.blue }))
                    .child(rsvp.label())
                    .when(idle, |d| {
                        d.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.answer_meeting(event.clone(), rsvp, cx);
                            }))
                    })
                    .when(!idle, |d| d.opacity(0.6))
            }))
    }

    /// The card above the text of a meeting message.
    pub(super) fn meeting_card(
        &self,
        thread: Option<&Thread>,
        item: &Item,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let meeting = item.details.meeting.as_ref()?;
        let colors = self.colors;
        let old = superseded(thread, item, meeting);
        let mine = meeting.event.as_ref().map_or(meeting.response, |event| {
            self.answered(event, meeting.response)
        });
        let title = match meeting.kind {
            MeetingKind::Request if meeting.is_organizer => "Your meeting",
            MeetingKind::Request => "Meeting invitation",
            MeetingKind::Cancelled => "Meeting cancelled",
            MeetingKind::Answer(EventResponse::Accept) => "Accepted your meeting",
            MeetingKind::Answer(EventResponse::Decline) => "Declined your meeting",
            MeetingKind::Answer(EventResponse::Tentative) => "Might attend your meeting",
            MeetingKind::Answer(_) => "Answered your meeting",
        };
        let asks = meeting.kind == MeetingKind::Request && !meeting.is_organizer && !old;
        let event = meeting.event.clone();
        let show = event.clone().map(|id| (id, meeting.start.clone()));
        let status = response_label(mine);
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(rgb(colors.border))
                .bg(rgb(colors.sidebar))
                .child(
                    line()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .text_color(rgb(colors.muted))
                                .child(title),
                        )
                        .when(asks && !status.is_empty(), |d| {
                            d.child(div().text_sm().text_color(rgb(colors.accent)).child(status))
                        }),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .when(meeting.kind == MeetingKind::Cancelled || old, |d| {
                            d.line_through()
                        })
                        .child(when::full(&meeting.start, &meeting.end, meeting.all_day)),
                )
                .when_some(meeting.location.as_ref(), |d, place| {
                    d.child(div().text_sm().child(single_line(place)))
                })
                .when_some(
                    meeting.organizer.as_ref().filter(|_| asks),
                    |d, organizer| {
                        d.child(self.detail(format!("Organizer  {}", single_line(organizer))))
                    },
                )
                .when(meeting.recurring, |d| {
                    d.child(self.detail("Repeats. An answer applies to the whole series.".into()))
                })
                .when(old, |d| {
                    d.child(self.detail("A newer message replaces this one.".into()))
                })
                .child(
                    line()
                        .gap_4()
                        .when_some(event.filter(|_| asks), |d, event| {
                            d.child(self.answer_buttons(&event, mine, index, cx))
                        })
                        .when_some(
                            show.filter(|_| meeting.kind != MeetingKind::Cancelled),
                            |d, (id, start)| {
                                d.child(
                                    div()
                                        .id(("show-event", index))
                                        .cursor_pointer()
                                        .text_sm()
                                        .text_color(rgb(colors.blue))
                                        .child("Show in calendar")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_event(id.clone(), &start, cx);
                                        })),
                                )
                            },
                        ),
                )
                .when(asks, |d| {
                    d.child(self.detail(
                        match (self.config.is_some(), meeting.event.is_some()) {
                            (true, _) => "Demo · nothing is sent",
                            (_, true) => "Answering notifies the organizer.",
                            _ => "This invitation is not in your calendar, so it cannot be answered here.",
                        }
                        .into(),
                    ))
                }),
        )
    }

    pub(super) fn join_meeting(&mut self, link: &str, teams: bool, cx: &mut Context<Self>) {
        if self.config.is_some() {
            self.calendar.status = Some("Demo · meetings are not opened");
        } else if teams {
            let link = link.to_owned();
            self.calendar.status = Some("Opening Rusty Teams…");
            let opened = cx.background_spawn(async move { open_in_teams(&link) });
            cx.spawn(async move |this, cx| {
                let opened = opened.await;
                let _ = this.update(cx, |this, cx| {
                    this.calendar.status = (!opened).then_some("Could not open Rusty Teams");
                    cx.notify();
                });
            })
            .detach();
        } else {
            cx.open_url(link);
        }
        cx.notify();
    }

    pub(super) fn join_buttons(&self, link: &str, cx: &mut Context<Self>) -> Div {
        let colors = self.colors;
        let teams = teams_meeting(link) && teams_installed();
        let button = |label: &'static str, teams: bool, cx: &mut Context<Self>| {
            let link = link.to_owned();
            div()
                .id(label)
                .cursor_pointer()
                .rounded_md()
                .px_3()
                .py_1()
                .text_sm()
                .bg(rgb(colors.blue))
                .text_color(rgb(colors.surface))
                .child(label)
                .hover(|s| s.opacity(0.85))
                .on_click(cx.listener(move |this, _, _, cx| this.join_meeting(&link, teams, cx)))
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                line()
                    .gap_3()
                    .when(teams, |d| d.child(button("Join in Rusty Teams", true, cx)))
                    .child(button("Join in browser", false, cx)),
            )
            .when(teams, |d| {
                d.child(
                    self.detail(
                        "Rusty Teams joins at once with its last microphone and camera settings."
                            .into(),
                    ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_teams_meeting_links_are_handed_to_rusty_teams() {
        assert!(teams_meeting(
            "https://teams.microsoft.com/l/meetup-join/19%3ax/0?context=y"
        ));
        assert!(teams_meeting("https://teams.microsoft.com/meet/123?p=abc"));
        for bad in [
            "http://teams.microsoft.com/l/meetup-join/x",
            "https://teams.microsoft.com.example.invalid/l/meetup-join/x",
            "https://teams.microsoft.com/l/chat/x",
            "https://zoom.example.invalid/l/meetup-join/x",
            "--hang-up",
        ] {
            assert!(!teams_meeting(bad), "{bad}");
        }
    }

    #[test]
    fn a_newer_request_or_cancellation_replaces_an_invitation() {
        let mail = crate::demo::mailbox(false);
        let id = &mail.active_folder().unwrap().rows()[0].id;
        let base = mail.thread(id).unwrap().items()[0].clone();
        let meeting = |kind| Meeting {
            kind,
            start: "2026-12-29T02:00:00Z".into(),
            end: "2026-12-29T03:00:00Z".into(),
            all_day: false,
            recurring: false,
            location: None,
            organizer: None,
            is_organizer: false,
            response: EventResponse::NoResponseReceived,
            event: Some("Ev".parse().unwrap()),
        };
        let update = |id: &str, seconds: u64, kind| {
            Ok(outlook_core::ItemUpdate {
                id: id.parse().unwrap(),
                folder: None,
                details: outlook_core::MessageDetails {
                    meeting: Some(meeting(kind)),
                    ..Default::default()
                },
                sender: base.sender.clone(),
                received_at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)),
                preview: None,
                unique_body: Default::default(),
                normalized_body: Default::default(),
            })
        };
        let mut thread = Thread::default();
        let answer = MeetingKind::Answer(EventResponse::Accept);
        thread.merge([
            update("old", 1, MeetingKind::Request),
            update("new", 2, MeetingKind::Request),
            update("answer", 3, answer),
        ]);
        let old = |thread: &Thread, id: &str| {
            let item = thread.items().iter().find(|i| i.id.as_str() == id).unwrap();
            superseded(Some(thread), item, item.details.meeting.as_ref().unwrap())
        };
        assert!(old(&thread, "old") && !old(&thread, "new"));
        thread.merge([update("gone", 4, MeetingKind::Cancelled)]);
        assert!(old(&thread, "new"));
    }
}
