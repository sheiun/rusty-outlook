//! New-mail notifications through the system. The person controls banners and
//! lock-screen privacy in the system settings.
use super::*;
use gpui::{SystemNotification, SystemNotificationResponse};
use jiff::Timestamp;
use live::Arrival;
use outlook_core::{
    ItemId,
    calendar::{CalendarEvent, EventResponse},
};

/// More arrivals than this in one check share a summary.
const SINGLE: usize = 3;
const PREFIX: &str = "mail:";
const EVENT: &str = "event:";
const OVERVIEW: &str = "overview";
/// A reminder found this late, after sleep or a slow start, is still shown.
const LATE: i64 = 10 * 60;

/// `tag` replaces an earlier notification with the same tag.
fn notification(tag: String, title: String, body: String) -> SystemNotification {
    SystemNotification {
        tag: tag.into(),
        title: title.into(),
        body: body.into(),
        actions: Vec::new(),
    }
}

fn banners(arrivals: &[Arrival]) -> Vec<SystemNotification> {
    if arrivals.len() > SINGLE {
        let senders: Vec<_> = arrivals
            .iter()
            .rev()
            .take(SINGLE)
            .map(|a| single_line(&a.sender))
            .collect();
        return vec![notification(
            "summary".into(),
            format!("{} new messages", arrivals.len()),
            senders.join(", "),
        )];
    }
    arrivals
        .iter()
        .map(|arrival| {
            let subject = single_line(&arrival.subject);
            notification(
                format!("{PREFIX}{}", arrival.conversation.as_str()),
                single_line(&arrival.sender),
                if subject.is_empty() {
                    "(No subject)".into()
                } else {
                    subject
                },
            )
        })
        .collect()
}

/// The conversation a notification announced. A summary only opens the app.
fn clicked(tag: &str) -> Option<ConversationId> {
    tag.strip_prefix(PREFIX)?.parse().ok()
}

pub(super) fn listen(window: gpui::WindowHandle<Reader>, cx: &App) {
    cx.on_system_notification_response(move |response: SystemNotificationResponse, cx| {
        let _ = window.update(cx, |reader, window, cx| {
            cx.activate(true);
            window.activate_window();
            if let Some(event) = response.tag.strip_prefix(EVENT) {
                reader.open_reminder(event, cx);
            } else if response.tag == OVERVIEW {
                reader.show_overview(cx);
            } else {
                reader.open_arrival(clicked(&response.tag), cx);
            }
        });
    });
}

/// Keeps a hidden app checking on time. The computer still sleeps as usual.
#[cfg(target_os = "macos")]
pub(super) struct Awake {
    _activity:
        objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2::runtime::NSObjectProtocol>>,
}

#[cfg(target_os = "macos")]
impl Awake {
    fn start() -> Self {
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
        Self {
            _activity: NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
                &NSString::from_str("Checking for new mail"),
            ),
        }
    }
}

/// Ask before the first message arrives, because a notification posted while
/// the system still asks is lost. An earlier answer is kept without asking.
#[cfg(target_os = "macos")]
fn authorize() {
    use objc2_user_notifications::{UNAuthorizationOptions, UNUserNotificationCenter};
    // The service aborts a program that is not an installed app bundle.
    if objc2_foundation::NSBundle::mainBundle()
        .bundleIdentifier()
        .is_none()
    {
        return;
    }
    UNUserNotificationCenter::currentNotificationCenter()
        .requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &block2::RcBlock::new(|_, _| ()),
        );
}

#[derive(Default)]
pub(super) struct Notices {
    upcoming: Vec<CalendarEvent>,
    /// Events already announced, with the start they were announced for.
    reminded: HashSet<(ItemId, String)>,
    /// Posted by this session and removed at sign-out.
    tags: HashSet<gpui::SharedString>,
    #[cfg(target_os = "macos")]
    awake: Option<Awake>,
}

/// Whether an event should be announced now. A reminder set for a time that
/// passed long ago is shown at the start instead of never.
fn due(event: &CalendarEvent, now: Timestamp) -> bool {
    let (Some(minutes), Ok(start)) = (event.reminder, event.start.parse::<Timestamp>()) else {
        return false;
    };
    let left = start.as_second() - now.as_second();
    !event.cancelled
        && !event.all_day
        && event.response != EventResponse::Decline
        && left <= i64::from(minutes) * 60
        && left > -LATE
}

fn reminder(event: &CalendarEvent, now: Timestamp) -> SystemNotification {
    let left = event
        .start
        .parse::<Timestamp>()
        .map_or(0, |start| (start.as_second() - now.as_second() + 59) / 60);
    let soon = match left {
        ..=0 => "Now".to_owned(),
        1 => "In 1 minute".into(),
        2..=90 => format!("In {left} minutes"),
        _ => String::new(),
    };
    let parts = [
        soon,
        when::hours(&event.start, &event.end, false),
        event
            .location
            .as_deref()
            .map(single_line)
            .unwrap_or_default(),
    ];
    notification(
        format!("{EVENT}{}", event.id.as_str()),
        single_line(&event.subject),
        parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · "),
    )
}

impl Notices {
    pub(super) fn upcoming(&mut self, events: Vec<CalendarEvent>) {
        // Forget announcements of events that are over, but keep moved ones apart.
        self.reminded
            .retain(|(id, _)| events.iter().any(|event| event.id == *id));
        self.upcoming = events;
    }

    fn take_due(&mut self, now: Timestamp) -> Vec<CalendarEvent> {
        let found: Vec<_> = self
            .upcoming
            .iter()
            .filter(|event| {
                due(event, now)
                    && !self
                        .reminded
                        .contains(&(event.id.clone(), event.start.clone()))
            })
            .cloned()
            .collect();
        self.reminded
            .extend(found.iter().map(|e| (e.id.clone(), e.start.clone())));
        found
    }
}

impl Reader {
    pub(super) fn remind(&mut self, cx: &mut Context<Self>) {
        let now = Timestamp::now();
        for event in self.notices.take_due(now) {
            if self.calendar.answers.get(&event.id) != Some(&EventResponse::Decline) {
                self.post(reminder(&event, now), cx);
            }
        }
    }

    fn open_reminder(&mut self, id: &str, cx: &mut Context<Self>) {
        let event = self
            .notices
            .upcoming
            .iter()
            .find(|event| event.id.as_str() == id)
            .map(|event| (event.id.clone(), event.start.clone()));
        if let Some((id, start)) = event {
            self.open_event(id, &start, cx);
        }
    }

    /// Closing the window of a connected app hides it, so new mail and
    /// meetings are still announced. Quit ends it.
    pub(super) fn stays_open(&self) -> bool {
        cfg!(target_os = "macos")
            && self.config.is_none()
            && self.model.mail.is_some()
            && !self.signing_out
    }

    /// The mailbox is open, so new mail will be checked from now on.
    pub(super) fn watching(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if self.notices.awake.is_none() {
            self.notices.awake = Some(Awake::start());
            // The service can keep its caller waiting.
            cx.background_spawn(async { authorize() }).detach();
        }
        #[cfg(not(target_os = "macos"))]
        let _ = cx;
    }

    /// The session ended without being asked to.
    pub(super) fn stopped_watching(&mut self, cx: &mut Context<Self>) {
        self.post(
            notification(
                "connection".into(),
                "New mail is no longer checked".into(),
                "Open Rusty Outlook to reconnect.".into(),
            ),
            cx,
        );
    }

    pub(super) fn post_overview(&mut self, body: String, cx: &mut Context<Self>) {
        self.post(
            notification(OVERVIEW.into(), "Mail overview".into(), body),
            cx,
        );
    }

    fn post(&mut self, banner: SystemNotification, cx: &mut Context<Self>) {
        self.notices.tags.insert(banner.tag.clone());
        cx.show_system_notification(banner);
    }

    pub(super) fn clear_notices(&mut self, cx: &mut Context<Self>) {
        self.arrival = None;
        for tag in std::mem::take(&mut self.notices).tags {
            cx.dismiss_system_notification(&tag).detach();
        }
    }

    pub(super) fn announce(&mut self, arrivals: &[Arrival], cx: &mut Context<Self>) {
        for banner in banners(arrivals) {
            self.post(banner, cx);
        }
        // Show the new rows now instead of at the next timed refresh.
        if self.model.pending.is_none() && !self.signing_out {
            self.refresh(cx);
        }
    }

    /// Shows a clicked conversation. An open draft stays available.
    pub(super) fn open_arrival(&mut self, id: Option<ConversationId>, cx: &mut Context<Self>) {
        match id {
            Some(id) => self.open_listed(None, id, cx),
            None => self.arrival = None,
        }
    }

    /// Shows a conversation in the given folder, or in the Inbox.
    pub(super) fn open_listed(
        &mut self,
        folder: Option<FolderId>,
        id: ConversationId,
        cx: &mut Context<Self>,
    ) {
        self.arrival = Some((folder, id));
        self.show_arrival(cx);
        if self.arrival.is_some() && self.model.pending.is_none() && self.model.mail.is_some() {
            self.refresh(cx);
        }
    }

    /// Selects the wanted conversation once its folder lists it.
    pub(super) fn show_arrival(&mut self, cx: &mut Context<Self>) {
        let Some((wanted, id)) = self.arrival.clone() else {
            return;
        };
        if self.model.mail.is_none() || self.writing() {
            return;
        }
        let place = self
            .mail()
            .folders()
            .iter()
            .position(|folder| match &wanted {
                Some(id) => folder.id == *id,
                None => {
                    self.model.mode.roles.get(&folder.id) == Some(&outlook_web::FolderRole::Inbox)
                }
            });
        let Some(place) = place else { return };
        if self.composing() {
            self.hide_draft(cx);
        }
        self.calendar.open = false;
        self.overview.open = false;
        self.select_folder(place, cx);
        if let Some(row) = self.folder().index_of(&id) {
            self.arrival = None;
            self.search = None;
            self.select_row(row, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banners_name_sender_and_subject_and_many_arrivals_share_one() {
        let arrival = |id: &str, subject: &str| Arrival {
            conversation: id.parse().unwrap(),
            sender: format!("Mia\n{id}"),
            subject: subject.into(),
        };
        let mut arrivals = vec![arrival("a=", "參加"), arrival("b", " ")];
        let shown = banners(&arrivals);
        assert_eq!(shown[0].title, "Mia a=");
        assert_eq!(shown[0].body, "參加");
        assert_eq!(shown[1].body, "(No subject)");
        let id = clicked(&shown[0].tag);
        assert_eq!(id.unwrap().as_str(), "a=");
        arrivals.extend([arrival("c", "x"), arrival("d", "y")]);
        let shown = banners(&arrivals);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].title, "4 new messages");
        assert_eq!(shown[0].body, "Mia d, Mia c, Mia b");
        assert!(clicked(&shown[0].tag).is_none());
    }

    #[test]
    fn reminders_appear_once_when_due_and_again_after_a_move() {
        let at = |seconds: i64| Timestamp::from_second(1_800_000_000 + seconds).unwrap();
        let event = |start: i64| CalendarEvent {
            id: "Ev".parse().unwrap(),
            folder_id: "Cal".parse().unwrap(),
            subject: "Review".into(),
            start: at(start).to_string(),
            end: at(start + 1800).to_string(),
            all_day: false,
            cancelled: false,
            is_meeting: true,
            is_organizer: false,
            response: EventResponse::Accept,
            location: Some("Atlas".into()),
            organizer: None,
            preview: String::new(),
            reminder: Some(15),
        };
        let mut notices = Notices::default();
        notices.upcoming(vec![event(3600)]);
        assert!(notices.take_due(at(0)).is_empty());
        let found = notices.take_due(at(2700));
        assert_eq!(found.len(), 1);
        let banner = reminder(&found[0], at(2700));
        assert_eq!(banner.title.as_ref(), "Review");
        assert!(banner.body.starts_with("In 15 minutes · ") && banner.body.ends_with("Atlas"));
        notices.upcoming(vec![event(3600)]);
        assert!(notices.take_due(at(2760)).is_empty());
        notices.upcoming(vec![event(7200)]);
        assert_eq!(notices.take_due(at(6400)).len(), 1);

        let mut gone = event(60);
        gone.cancelled = true;
        assert!(!due(&gone, at(0)));
        gone = event(60);
        gone.response = EventResponse::Decline;
        assert!(!due(&gone, at(0)));
        assert!(due(&event(0), at(500)) && !due(&event(0), at(700)));
    }
}
