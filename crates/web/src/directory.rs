//! Reads that support writing mail and planning meetings: people, rooms,
//! availability and one event's details. None of them changes anything.
use super::*;
use calendar::cal_request;
use outlook_core::{
    calendar::{Attendee, EventDetails},
    directory::{Person, Schedule, Slot},
};
use serde_json::json;

pub(crate) const SUGGESTIONS: &str = "/search/api/v1/suggestions";
const PEOPLE: usize = 8;
const ROOMS: usize = 500;
/// The provider answers for at most this many calendars at once.
const CALENDARS: usize = 20;
const BODY: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    People(String),
    Rooms,
    /// UTC times without an offset, as calendar ranges use.
    Busy {
        addresses: Vec<String>,
        start: String,
        end: String,
    },
    Event(ItemId),
    /// Mail and events for a local agent. The window does not change.
    Page(FolderId, u32),
    Conversation(ConversationId),
    Events {
        start: String,
        end: String,
    },
}

impl Lookup {
    /// Whether the answer is mailbox content, which needs the same account.
    pub fn reads_mailbox(&self) -> bool {
        matches!(
            self,
            Self::Page(..) | Self::Conversation(_) | Self::Events { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    People(Vec<Person>),
    Rooms(Vec<Person>),
    Busy(Vec<Schedule>),
    Event(EventDetails),
    Page(Vec<outlook_core::Conversation>),
    Conversation(Box<Thread>),
    Events(Vec<outlook_core::calendar::CalendarEvent>),
}

fn people_request(query: &str) -> Value {
    json!({
        "action": "Suggestions",
        "path": SUGGESTIONS,
        "body": {
            "Cvid": uuid::Uuid::new_v4().to_string(),
            "Scenario": {"Name": "owa.react.compose"},
            "EntityRequests": [{
                "EntityType": "People",
                "Query": {"QueryString": query},
                "Size": PEOPLE,
                "Provenances": ["Mailbox", "Directory"]
            }]
        }
    })
}

fn usable(address: &str) -> bool {
    outlook_core::compose::suggestion(address)
}

fn text(value: &Value) -> String {
    value.as_str().map(str::trim).unwrap_or_default().to_owned()
}

fn people(data: &Value) -> Vec<Person> {
    let mut found: Vec<Person> = Vec::new();
    for entry in data["Groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|group| group["Suggestions"].as_array())
        .flatten()
    {
        let address = text(&entry["EmailAddresses"][0]);
        if !usable(&address)
            || found
                .iter()
                .any(|p| p.address.eq_ignore_ascii_case(&address))
        {
            continue;
        }
        let detail = [&entry["JobTitle"], &entry["OfficeLocation"]]
            .map(text)
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        found.push(Person {
            name: text(&entry["DisplayName"]),
            address,
            detail,
        });
        if found.len() == PEOPLE {
            break;
        }
    }
    found
}

/// The organization's own address list of rooms.
fn room_list(data: &Value) -> Option<&str> {
    let lists = data["value"].as_array()?;
    lists
        .iter()
        .filter(|list| list["FolderId"]["__type"] == "AddressListId:#Exchange")
        .find(|list| {
            let name = text(&list["DisplayName"]).to_lowercase();
            ["all rooms", "所有會議室", "所有会议室"].contains(&name.as_str())
        })?["FolderId"]["Id"]
        .as_str()
}

fn rooms_request(list: &str) -> Value {
    cal_request(
        "FindPeople",
        json!({
            "__type": "FindPeopleRequest:#Exchange",
            "IndexedPageItemView": {
                "__type": "IndexedPageView:#Exchange",
                "BasePoint": "Beginning",
                "Offset": 0,
                "MaxEntriesReturned": ROOMS
            },
            "ParentFolderId": {
                "__type": "TargetFolderId:#Exchange",
                "BaseFolderId": {"__type": "AddressListId:#Exchange", "Id": list}
            },
            "PersonaShape": {
                "__type": "PersonaResponseShape:#Exchange",
                "BaseShape": "Default"
            }
        }),
    )
}

fn rooms(data: &Value) -> Result<Vec<Person>> {
    let body = &data["Body"];
    if body["ResponseClass"] != "Success" {
        return Err(Error::Protocol);
    }
    let mut rooms: Vec<Person> = body["ResultSet"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|room| Person {
            name: text(&room["DisplayName"]),
            address: text(&room["EmailAddress"]["EmailAddress"]),
            detail: text(&room["OfficeLocations"][0]["Value"]),
        })
        .filter(|room| usable(&room.address) && !room.name.is_empty())
        .collect();
    rooms.sort_by_cached_key(|room| room.name.to_lowercase());
    rooms.dedup_by(|a, b| a.address.eq_ignore_ascii_case(&b.address));
    Ok(rooms)
}

fn busy_request(addresses: &[String], start: &str, end: &str) -> Value {
    let mut request = cal_request(
        "GetUserAvailabilityInternal",
        json!({
            "__type": "GetUserAvailabilityRequest:#Exchange",
            "MailboxDataArray": addresses.iter().map(|address| json!({
                "__type": "MailboxData:#Exchange",
                "Email": {"__type": "EmailAddress:#Exchange", "Address": address,
                    "RoutingType": "SMTP"},
                "AttendeeType": "Required",
                "ExcludeConflicts": false
            })).collect::<Vec<_>>(),
            "FreeBusyViewOptions": {
                "__type": "FreeBusyViewOptions:#Exchange",
                "TimeWindow": {"__type": "Duration:#Exchange",
                    "StartTime": start, "EndTime": end},
                "MergedFreeBusyIntervalInMinutes": Schedule::MINUTES,
                "RequestedView": "FreeBusyMerged"
            }
        }),
    );
    // Unlike the other calendar actions, this one wraps its request.
    let inner = request["body"].take();
    request["body"] = json!({ "request": inner });
    request
}

fn schedules(data: &Value, addresses: &[String]) -> Result<Vec<Schedule>> {
    let replies = data["Body"]["Responses"]
        .as_array()
        .filter(|replies| replies.len() == addresses.len())
        .ok_or(Error::Protocol)?;
    Ok(addresses
        .iter()
        .zip(replies)
        .map(|(address, reply)| Schedule {
            address: address.clone(),
            slots: reply["CalendarView"]["MergedFreeBusy"]
                .as_str()
                .filter(|_| reply["ResponseMessage"]["ResponseClass"] == "Success")
                .unwrap_or_default()
                .chars()
                .map(|slot| match slot {
                    // Working elsewhere is not a conflict.
                    '0' | '4' => Slot::Free,
                    '1' => Slot::Tentative,
                    '2' => Slot::Busy,
                    '3' => Slot::Away,
                    _ => Slot::Unknown,
                })
                .collect(),
        })
        .collect())
}

fn event_request(event: &ItemId) -> Value {
    cal_request(
        "GetCalendarEvent",
        json!({
            "__type": "GetCalendarEventRequest:#Exchange",
            "EventIds": [{"__type": "ItemId:#Exchange", "Id": event.as_str()}],
            "ItemShape": {
                "__type": "ItemResponseShape:#Exchange",
                "BaseShape": "IdOnly",
                "BodyType": "Text",
                "FilterHtmlContent": true,
                "MaximumBodySize": BODY
            },
            "ShapeName": "FullCalendarItem"
        }),
    )
}

fn event(data: &Value, requested: &ItemId) -> Result<EventDetails> {
    let reply = &data["Body"]["ResponseMessages"]["Items"][0];
    let item = &reply["Items"][0];
    if reply["ResponseClass"] != "Success" || item["ItemId"]["Id"] != requested.as_str() {
        return Err(Error::Protocol);
    }
    let attendees = [("RequiredAttendees", false), ("OptionalAttendees", true)]
        .into_iter()
        .flat_map(|(key, optional)| {
            item[key]
                .as_array()
                .into_iter()
                .flatten()
                .take(200)
                .filter_map(move |entry| {
                    let mailbox = &entry["Mailbox"];
                    let name = [&mailbox["Name"], &mailbox["EmailAddress"]]
                        .map(text)
                        .into_iter()
                        .find(|s| !s.is_empty())?;
                    Some(Attendee {
                        name,
                        response: wire::answer(&entry["ResponseType"]),
                        optional,
                    })
                })
        })
        .collect();
    let body = item["Body"]["Value"].as_str().unwrap_or_default();
    Ok(EventDetails {
        attendees,
        join: item["OnlineMeetingJoinUrl"]
            .as_str()
            .filter(|url| url.starts_with("https://") && url.len() <= 2048)
            .map(String::from),
        body: if item["Body"]["BodyType"] == "HTML" {
            html::plain(body).unwrap_or_default()
        } else {
            body.trim().to_owned()
        },
    })
}

impl<T: Transport> Service<T> {
    /// Directory answers never enter the mailbox, so they skip the identity
    /// check that mail needs. A refused lookup does not end the session.
    pub(crate) fn look_up(&mut self, lookup: &Lookup) -> Result<Found> {
        let mut read = |request| self.transport.calendar(request, false);
        Ok(match lookup {
            Lookup::People(query) => Found::People(people(&read(people_request(query))?)),
            Lookup::Rooms => {
                let lists = read(json!({
                    "action": "GetPeopleFilters",
                    "path": "/owa/service.svc?action=GetPeopleFilters&app=Mail",
                    "body": {}
                }))?;
                let list = room_list(&lists).ok_or(Error::ReadUnavailable)?;
                Found::Rooms(rooms(&read(rooms_request(list))?)?)
            }
            Lookup::Busy {
                addresses,
                start,
                end,
            } => {
                let mut found = Vec::new();
                for part in addresses.chunks(CALENDARS) {
                    found.extend(schedules(&read(busy_request(part, start, end))?, part)?);
                }
                Found::Busy(found)
            }
            Lookup::Event(id) => Found::Event(event(&read(event_request(id))?, id)?),
            Lookup::Page(folder, offset) => {
                Found::Page(self.page(folder, &Position::Offset(*offset))?.rows)
            }
            Lookup::Conversation(id) => {
                let mut thread = Thread::default();
                thread.apply(self.thread(id, &Thread::default(), || true)?);
                Found::Conversation(Box::new(thread))
            }
            Lookup::Events { start, end } => {
                let command = CalendarCommand::LoadRange {
                    start: start.clone(),
                    end: end.clone(),
                };
                match self.calendar(&command)? {
                    CalendarResult::Loaded { events, .. } => Found::Events(events),
                    _ => return Err(Error::Protocol),
                }
            }
        })
    }
}

impl Session {
    pub fn look_up(&mut self, lookup: &Lookup) -> Result<Found> {
        self.service.look_up(lookup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use outlook_core::calendar::EventResponse;

    #[test]
    fn people_are_named_once_and_need_an_address() {
        let data = json!({"Groups":[{"Suggestions":[
            {"DisplayName":"Maya Chen","EmailAddresses":["maya@example.invalid"],"JobTitle":"Designer"},
            {"DisplayName":"Maya","EmailAddresses":["MAYA@example.invalid"]},
            {"DisplayName":"No address"},
            {"DisplayName":"Studio","EmailAddresses":["studio@example.invalid"],"OfficeLocation":"North"}
        ]}]});
        let found = people(&data);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].detail, "Designer");
        assert_eq!(found[1].detail, "North");
        assert!(people(&json!({})).is_empty());
        let request = people_request("may");
        assert_eq!(
            request["body"]["EntityRequests"][0]["Provenances"][1],
            "Directory"
        );
    }

    #[test]
    fn rooms_come_from_the_room_address_list() {
        let lists = json!({"value":[
            {"DisplayName":"All Rooms","FolderId":{"__type":"FolderId:#Exchange","Id":"mine"}},
            {"DisplayName":"All Users","FolderId":{"__type":"AddressListId:#Exchange","Id":"users"}},
            {"DisplayName":"All Rooms","FolderId":{"__type":"AddressListId:#Exchange","Id":"rooms"}}
        ]});
        assert_eq!(room_list(&lists), Some("rooms"));
        let data = json!({"Body":{"ResponseClass":"Success","ResultSet":[
            {"DisplayName":"Studio B","EmailAddress":{"EmailAddress":"b@example.invalid"}},
            {"DisplayName":"Atlas","EmailAddress":{"EmailAddress":"atlas@example.invalid"}},
            {"DisplayName":"No mailbox"}
        ]}});
        let names: Vec<_> = rooms(&data).unwrap().into_iter().map(|r| r.name).collect();
        assert_eq!(names, ["Atlas", "Studio B"]);
    }

    #[test]
    fn availability_is_matched_by_position_and_an_unreadable_calendar_is_unknown() {
        let who = ["a@example.invalid", "b@example.invalid"].map(String::from);
        let request = busy_request(&who, "2026-12-21T02:00:00", "2026-12-21T03:00:00");
        assert_eq!(
            request["body"]["request"]["Body"]["MailboxDataArray"][1]["Email"]["Address"],
            who[1]
        );
        let data = json!({"Body":{"Responses":[
            {"ResponseMessage":{"ResponseClass":"Success"},"CalendarView":{"MergedFreeBusy":"0214"}},
            {"ResponseMessage":{"ResponseClass":"Error"}}
        ]}});
        let found = schedules(&data, &who).unwrap();
        assert_eq!(
            found[0].slots,
            [Slot::Free, Slot::Busy, Slot::Tentative, Slot::Free]
        );
        assert_eq!(found[1].free(0..1), None);
        assert!(schedules(&data, &who[..1]).is_err());
    }

    #[test]
    fn event_details_carry_answers_and_only_a_secure_join_link() {
        let id: ItemId = "Ev1".parse().unwrap();
        let mut data = json!({"Body":{"ResponseMessages":{"Items":[{"ResponseClass":"Success","Items":[{
            "ItemId":{"Id":"Ev1"},
            "RequiredAttendees":[{"Mailbox":{"Name":"Maya"},"ResponseType":"Accept"}],
            "OptionalAttendees":[{"Mailbox":{"EmailAddress":"sam@example.invalid"}}],
            "OnlineMeetingJoinUrl":"https://teams.microsoft.com/l/meetup-join/x",
            "Body":{"BodyType":"Text","Value":" Agenda "}
        }]}]}}});
        let found = event(&data, &id).unwrap();
        assert_eq!(found.attendees[0].response, EventResponse::Accept);
        assert!(found.attendees[1].optional);
        assert_eq!(found.body, "Agenda");
        assert!(found.join.is_some());
        let item = &mut data["Body"]["ResponseMessages"]["Items"][0]["Items"][0];
        item["OnlineMeetingJoinUrl"] = json!("file:///etc/passwd");
        assert!(event(&data, &id).unwrap().join.is_none());
        assert!(event(&data, &"other".parse().unwrap()).is_err());
    }
}
