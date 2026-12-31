//! Pure calendar domain types shared across adapters and desktop views.

use crate::{FolderId, ItemId, directory::Person};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarFolder {
    pub id: FolderId,
    pub name: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EventResponse {
    #[default]
    Unknown,
    Organizer,
    Tentative,
    Accept,
    Decline,
    NoResponseReceived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rsvp {
    Accept,
    Tentative,
    Decline,
}

impl From<Rsvp> for EventResponse {
    fn from(rsvp: Rsvp) -> Self {
        match rsvp {
            Rsvp::Accept => Self::Accept,
            Rsvp::Tentative => Self::Tentative,
            Rsvp::Decline => Self::Decline,
        }
    }
}

impl Rsvp {
    pub const ALL: [Self; 3] = [Self::Accept, Self::Tentative, Self::Decline];

    pub fn label(self) -> &'static str {
        match self {
            Self::Accept => "Accept",
            Self::Tentative => "Tentative",
            Self::Decline => "Decline",
        }
    }
}

/// What a meeting message asks for or reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingKind {
    Request,
    Cancelled,
    /// Another person's answer to this mailbox.
    Answer(EventResponse),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meeting {
    pub kind: MeetingKind,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub recurring: bool,
    pub location: Option<String>,
    pub organizer: Option<String>,
    pub is_organizer: bool,
    /// This mailbox's own answer.
    pub response: EventResponse,
    /// The matching calendar entry. Without it there is nothing to answer.
    pub event: Option<ItemId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attendee {
    pub name: String,
    pub response: EventResponse,
    pub optional: bool,
}

/// Parts of an event that the list does not carry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventDetails {
    pub attendees: Vec<Attendee>,
    pub join: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarEvent {
    pub id: ItemId,
    pub folder_id: FolderId,
    pub subject: String,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub cancelled: bool,
    pub is_meeting: bool,
    pub is_organizer: bool,
    pub response: EventResponse,
    pub location: Option<String>,
    pub organizer: Option<String>,
    pub preview: String,
    /// Minutes before the start, when a reminder is set.
    pub reminder: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCalendarEvent {
    pub folder_id: FolderId,
    pub subject: String,
    /// Wall-clock times in `zone`, without an offset.
    pub start: String,
    pub end: String,
    /// The provider's name for the time zone.
    pub zone: String,
    pub location: String,
    pub body: String,
    pub guests: Vec<Person>,
    /// Booked by inviting their mailboxes.
    pub rooms: Vec<Person>,
    /// Asks the service to add a Teams link.
    pub online: bool,
}

impl NewCalendarEvent {
    /// Whether creating it sends mail to other people or books a room.
    pub fn invites(&self) -> bool {
        !self.guests.is_empty() || !self.rooms.is_empty()
    }

    pub fn valid(&self) -> bool {
        !self.subject.trim().is_empty()
            && self.start.len() >= 19
            && self.end.len() >= 19
            && !self.zone.is_empty()
            && self.end > self.start
    }
}
