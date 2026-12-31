//! Answers local AI agents while access is on. They read through the same
//! session as the window, and what they write only fills in a form here.
use super::*;
use outlook_core::{
    ItemId,
    calendar::CalendarEvent,
    compose::{Response, suggestion},
    directory::{Person, Schedule, Slot},
};
use outlook_web::{FolderRole, Found, Lookup};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{fs::FileTypeExt, net::UnixListener, net::UnixStream},
    path::{Path, PathBuf},
    sync::mpsc,
};

/// How long the mailbox may take to answer.
const WAIT: Duration = Duration::from_secs(45);
const CONNECTIONS: usize = 8;
const BUSY: &str =
    "Rusty Outlook has an unfinished draft or form. Its user has to finish that first.";
const REVIEW: &str =
    "Written by an AI agent. Check the recipients and the text before you send it.";

type Answer = Result<Value, String>;
type Finish = Box<dyn FnOnce(Found) -> Answer>;

pub(super) struct Call {
    tool: String,
    arguments: Value,
    reply: mpsc::SyncSender<Answer>,
}

pub(super) struct Listener {
    stop: Arc<AtomicBool>,
    path: PathBuf,
}

impl Listener {
    fn start(path: PathBuf) -> io::Result<(Self, async_channel::Receiver<Call>)> {
        // Only the one running app opens this path, so an old socket is stale.
        if path
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_socket())
        {
            std::fs::remove_file(&path)?;
        }
        let socket = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        socket.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let (calls, receiver) = async_channel::bounded(CONNECTIONS);
        let stopped = stop.clone();
        std::thread::spawn(move || {
            let open = Arc::new(());
            while !stopped.load(Ordering::Acquire) {
                match socket.accept() {
                    Ok((stream, _)) if Arc::strong_count(&open) <= CONNECTIONS => {
                        let (calls, open) = (calls.clone(), open.clone());
                        std::thread::spawn(move || {
                            let _open = open;
                            let _ = connection(stream, &calls);
                        });
                    }
                    Ok(_) => (),
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        });
        Ok((Self { stop, path }, receiver))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = std::fs::remove_file(&self.path);
    }
}

fn connection(mut stream: UnixStream, calls: &async_channel::Sender<Call>) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut line = String::new();
    BufReader::new((&stream).take(crate::mcp::LIMIT)).read_line(&mut line)?;
    let mut request: Value = serde_json::from_str(&line)?;
    let (reply, answer) = mpsc::sync_channel(1);
    let call = Call {
        tool: request["tool"].as_str().unwrap_or_default().to_owned(),
        arguments: request["arguments"].take(),
        reply,
    };
    let answer = match calls.send_blocking(call) {
        Ok(()) => answer
            .recv_timeout(WAIT)
            .unwrap_or_else(|_| Err("The mailbox did not answer in time.".into())),
        Err(_) => Err("AI agent access was turned off.".into()),
    };
    let mut line = match answer {
        Ok(result) => json!({ "result": result }),
        Err(error) => json!({ "error": error }),
    }
    .to_string();
    line.push('\n');
    stream.write_all(line.as_bytes())
}

#[derive(Default)]
pub(super) struct Agents {
    listener: Option<Listener>,
    waiting: Vec<(Lookup, Finish, mpsc::SyncSender<Answer>)>,
    /// The latest answered call, shown beside the switch.
    last: Option<(String, SystemTime)>,
    problem: bool,
    /// Text for a reply that opens once its conversation is loaded.
    pub(super) text: Option<(ConversationId, String)>,
}

/// Choices that stay on this computer. Mail is never written here.
#[derive(Default, Clone, PartialEq, Debug)]
pub(super) struct Settings {
    pub(super) access: bool,
    /// The program chosen for help in the window.
    pub(super) program: Option<String>,
    /// Overviews of new mail are made at their planned times.
    pub(super) overview: bool,
    pub(super) overview_language: Option<String>,
    /// Mail up to here is covered, in seconds.
    pub(super) overview_until: Option<i64>,
}

impl Settings {
    fn path() -> Option<PathBuf> {
        let absolute = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        absolute("XDG_STATE_HOME")
            .or_else(|| Some(absolute("HOME")?.join(".local/state")))
            .map(|base| base.join("rusty-outlook/agents.json"))
    }

    fn read(path: &Path) -> Self {
        let value: Value = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            access: value["access"] == true,
            program: value["program"].as_str().map(String::from),
            overview: value["overview"] == true,
            overview_language: value["overview_language"].as_str().map(String::from),
            overview_until: value["overview_until"].as_i64(),
        }
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        use std::os::unix::fs::DirBuilderExt as _;
        if let Some(dir) = path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        std::fs::write(
            path,
            json!({
                "access": self.access,
                "program": self.program,
                "overview": self.overview,
                "overview_language": self.overview_language,
                "overview_until": self.overview_until,
            })
            .to_string(),
        )
    }

    pub(super) fn load() -> Self {
        Self::path()
            .map(|path| Self::read(&path))
            .unwrap_or_default()
    }

    pub(super) fn save(&self) {
        if let Some(path) = Self::path() {
            let _ = self.write(&path);
        }
    }
}

pub(crate) fn socket(demo: bool) -> io::Result<PathBuf> {
    Ok(instance::runtime_dir()?.join(if demo {
        "agents-demo.sock"
    } else {
        "agents.sock"
    }))
}

fn time(time: SystemTime) -> String {
    local_time(time, "%Y-%m-%d %H:%M")
}

fn row(row: &Conversation) -> Value {
    json!({
        "conversation": row.id.as_str(),
        "from": row.sender,
        "subject": row.subject,
        "received": time(row.received_at),
        "unread": row.unread.is_unread_in_folder(),
        "attachments": row.has_attachments,
        "preview": row.preview,
    })
}

/// Messages from old to new. Quoted history is left out when it is known.
pub(super) fn messages(items: &[&Item]) -> Vec<Value> {
    let mut items = items.to_vec();
    items.sort_by_key(|item| item.received_at);
    items
        .into_iter()
        .map(|item| {
            let details = &item.details;
            let people = |list: &Option<Vec<outlook_core::Recipient>>| {
                list.iter()
                    .flatten()
                    .filter_map(|p| p.address.clone())
                    .collect::<Vec<_>>()
            };
            let (text, complete) = match item.reading_text() {
                ReadingText::Unique(text) | ReadingText::Normalized(text) => (text, true),
                ReadingText::Preview(text) => (text, false),
                ReadingText::Unavailable => ("", false),
            };
            json!({
                "from": item.sender,
                "address": details.from,
                "to": people(&details.to),
                "cc": people(&details.cc),
                "sent": item.received_at.map(time),
                "draft": details.is_draft == Some(true),
                "attachments": details.attachments.iter().flatten()
                    .filter(|file| !file.inline)
                    .map(|file| file.name.as_str()).collect::<Vec<_>>(),
                "text": text.replace("\r\n", "\n"),
                "complete": complete,
            })
        })
        .collect()
}

fn event(event: &CalendarEvent) -> Value {
    json!({
        "event": event.id.as_str(),
        "subject": event.subject,
        "when": when::full(&event.start, &event.end, event.all_day),
        "location": event.location,
        "organizer": event.organizer,
    })
}

fn person(person: &Person) -> Value {
    json!({"name": person.name, "address": person.address, "detail": person.detail})
}

/// Joined parts of the day that are not free.
fn busy(schedule: &Schedule) -> Vec<Value> {
    let clock = |slot: usize| {
        let minutes = slot * Schedule::MINUTES as usize;
        format!("{:02}:{:02}", minutes / 60, minutes % 60)
    };
    let mut parts = Vec::new();
    let mut start = 0;
    for part in schedule.slots.chunk_by(|a, b| a == b) {
        let end = start + part.len();
        let state = match part[0] {
            Slot::Free => None,
            Slot::Tentative => Some("tentative"),
            Slot::Unknown => Some("unknown"),
            _ => Some("busy"),
        };
        if let Some(state) = state {
            parts.push(json!({"from": clock(start), "to": clock(end), "state": state}));
        }
        start = end;
    }
    parts
}

fn text<'a>(arguments: &'a Value, name: &str) -> Result<&'a str, String> {
    arguments[name]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("Missing: {name}"))
}

/// Full addresses only, so that a name never becomes somebody else.
fn addresses(arguments: &Value, name: &str) -> Result<Vec<String>, String> {
    let Some(list) = arguments[name].as_array() else {
        return if arguments[name].is_null() {
            Ok(Vec::new())
        } else {
            Err(format!("{name} must be a list"))
        };
    };
    if list.len() > 100 {
        return Err(format!("Too many entries in {name}"));
    }
    list.iter()
        .map(|value| {
            let address = value.as_str().unwrap_or_default().trim();
            suggestion(address)
                .then(|| address.to_owned())
                .ok_or_else(|| format!("Not a mail address in {name}: {address}"))
        })
        .collect()
}

fn date(arguments: &Value) -> Result<jiff::civil::Date, String> {
    match arguments["date"].as_str() {
        Some(date) => date
            .trim()
            .parse()
            .map_err(|_| "date must be YYYY-MM-DD".into()),
        None => Ok(when::today()),
    }
}

fn range(first: jiff::civil::Date, days: i64) -> Result<(String, String), String> {
    when::midnight(first)
        .zip(when::midnight(when::plus_days(first, days)))
        .ok_or_else(|| "This date cannot be used".into())
}

impl Reader {
    /// Turns access on again after a start, if it was left on.
    pub(super) fn resume_agents(&mut self, cx: &mut Context<Self>) {
        if self.config.is_none() && self.settings.access {
            self.listen_to_agents(cx);
        }
    }

    fn listen_to_agents(&mut self, cx: &mut Context<Self>) {
        let started = socket(self.config.is_some()).and_then(Listener::start);
        self.agents.problem = started.is_err();
        let Ok((listener, calls)) = started else {
            return;
        };
        self.agents.listener = Some(listener);
        cx.spawn(async move |this, cx| {
            while let Ok(call) = calls.recv().await {
                if this
                    .update(cx, |this, cx| this.agent_call(call, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn agents_on(&self) -> bool {
        self.agents.listener.is_some()
    }

    pub(super) fn set_agents(&mut self, on: bool, cx: &mut Context<Self>) {
        if on {
            self.listen_to_agents(cx);
        } else {
            self.agents = Agents::default();
        }
        if self.config.is_none() {
            self.settings.access = self.agents_on();
            self.settings.save();
        }
        cx.notify();
    }

    fn agent_call(&mut self, call: Call, cx: &mut Context<Self>) {
        // A call that was already queued when access was turned off.
        if !self.agents_on() {
            let _ = call
                .reply
                .send(Err("AI agent access was turned off.".into()));
            return;
        }
        self.agents.last = Some((call.tool.clone(), SystemTime::now()));
        let answer = if self.model.mail.is_none() || self.model.mode.startup_page {
            Err("Rusty Outlook is not connected to a mailbox.".into())
        } else {
            self.agent_tool(&call.tool, &call.arguments, cx)
        };
        match answer {
            Ok(Step::Done(value)) => {
                let _ = call.reply.send(Ok(value));
            }
            Ok(Step::Ask(lookup, finish)) => {
                self.look_up_again(lookup.clone());
                self.agents.waiting.push((lookup, finish, call.reply));
            }
            Err(error) => {
                let _ = call.reply.send(Err(error));
            }
        }
        cx.notify();
    }

    /// Passes an answer on to the agents that asked for it.
    pub(super) fn found_for_agents(&mut self, lookup: &Lookup, found: Option<&Found>) {
        let mut index = 0;
        while index < self.agents.waiting.len() {
            if self.agents.waiting[index].0 != *lookup {
                index += 1;
                continue;
            }
            let (_, finish, reply) = self.agents.waiting.remove(index);
            let _ = reply.send(match found {
                Some(found) => finish(found.clone()),
                None => Err("Outlook did not provide this.".into()),
            });
        }
    }

    fn agent_folder(&self, wanted: Option<&str>) -> Result<outlook_core::FolderId, String> {
        let folders = self.mail().folders();
        let found = match wanted {
            None => folders
                .iter()
                .find(|folder| self.model.mode.roles.get(&folder.id) == Some(&FolderRole::Inbox)),
            Some(name) => folders.iter().find(|f| f.id.as_str() == name).or_else(|| {
                folders
                    .iter()
                    .find(|f| folder_name(f).eq_ignore_ascii_case(name.trim()))
            }),
        };
        found
            .or_else(|| folders.first().filter(|_| wanted.is_none()))
            .map(|folder| folder.id.clone())
            .ok_or_else(|| "No folder with this name. Use list_folders.".into())
    }

    fn agent_tool(
        &mut self,
        tool: &str,
        arguments: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Step, String> {
        let unexpected = || Err("Unexpected answer".to_owned());
        Ok(match tool {
            "list_folders" => Step::Done(
                self.mail()
                    .folders()
                    .iter()
                    .map(|folder| {
                        json!({"id": folder.id.as_str(), "name": folder_name(folder),
                            "unread": folder.unread})
                    })
                    .collect(),
            ),
            "list_mail" => {
                let folder = self.agent_folder(arguments["folder"].as_str())?;
                let offset = u32::try_from(arguments["offset"].as_u64().unwrap_or(0))
                    .map_err(|_| "offset is too large")?;
                let unread = arguments["unread_only"] == true;
                let needle = arguments["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase();
                Step::Ask(
                    Lookup::Page(folder, offset),
                    Box::new(move |found| {
                        let Found::Page(rows) = found else {
                            return unexpected();
                        };
                        let shown = rows.iter().filter(|r| {
                            (!unread || r.unread.is_unread_in_folder())
                                && [&r.sender, &r.subject, &r.preview]
                                    .iter()
                                    .any(|value| value.to_lowercase().contains(&needle))
                        });
                        Ok(json!({
                            "mail": shown.map(row).collect::<Vec<_>>(),
                            "next_offset": (!rows.is_empty()).then(|| offset as usize + rows.len()),
                        }))
                    }),
                )
            }
            "read_mail" => {
                let id: ConversationId = text(arguments, "conversation")?
                    .parse()
                    .map_err(|_| "Unknown conversation")?;
                let roles = self.model.mode.roles.clone();
                Step::Ask(
                    Lookup::Conversation(id),
                    Box::new(move |found| {
                        let Found::Conversation(thread) = found else {
                            return unexpected();
                        };
                        let items = reading::without_deleted(&thread, &roles);
                        Ok(json!({
                            "messages": messages(&items),
                            "deleted_left_out": thread.items().len() - items.len(),
                            "incomplete": thread.truncated
                                || thread.unsupported > 0
                                || !thread.failed().is_empty(),
                        }))
                    }),
                )
            }
            "list_events" => {
                let days = arguments["days"].as_i64().unwrap_or(7).clamp(1, 31);
                let (start, end) = range(date(arguments)?, days)?;
                Step::Ask(
                    Lookup::Events { start, end },
                    Box::new(move |found| {
                        let Found::Events(mut events) = found else {
                            return unexpected();
                        };
                        events.sort_by(|a, b| a.start.cmp(&b.start));
                        Ok(events.iter().map(event).collect())
                    }),
                )
            }
            "read_event" => {
                let id: ItemId = text(arguments, "event")?
                    .parse()
                    .map_err(|_| "Unknown event")?;
                Step::Ask(
                    Lookup::Event(id),
                    Box::new(move |found| {
                        let Found::Event(details) = found else {
                            return unexpected();
                        };
                        Ok(json!({
                            "attendees": details.attendees.iter().map(|guest| json!({
                                "name": guest.name,
                                "response": format!("{:?}", guest.response),
                                "optional": guest.optional,
                            })).collect::<Vec<_>>(),
                            "join_link": details.join,
                            "notes": details.body,
                        }))
                    }),
                )
            }
            "find_people" => Step::Ask(
                Lookup::People(text(arguments, "query")?.to_owned()),
                Box::new(move |found| match found {
                    Found::People(people) => Ok(people.iter().map(person).collect()),
                    _ => unexpected(),
                }),
            ),
            "find_rooms" => Step::Ask(
                Lookup::Rooms,
                Box::new(move |found| match found {
                    Found::Rooms(rooms) => Ok(rooms.iter().map(person).collect()),
                    _ => unexpected(),
                }),
            ),
            "check_availability" => {
                let addresses = addresses(arguments, "addresses")?;
                if addresses.is_empty() {
                    return Err("Missing: addresses".into());
                }
                let (start, end) = range(date(arguments)?, 1)?;
                Step::Ask(
                    Lookup::Busy {
                        addresses,
                        start,
                        end,
                    },
                    Box::new(move |found| match found {
                        Found::Busy(schedules) => Ok(schedules
                            .iter()
                            .map(|s| json!({"address": s.address, "not_free": busy(s)}))
                            .collect()),
                        _ => unexpected(),
                    }),
                )
            }
            "draft_mail" => Step::Done(self.agent_draft(arguments, cx)?),
            "propose_meeting" => Step::Done(self.agent_meeting(arguments, cx)?),
            _ => return Err("Unknown tool".into()),
        })
    }

    fn agent_draft(&mut self, arguments: &Value, cx: &mut Context<Self>) -> Answer {
        let body = text(arguments, "body")?.replace("\r\n", "\n");
        if self.composer.is_some() || self.writing() {
            return Err(BUSY.into());
        }
        if let Some(id) = arguments["reply_to"].as_str() {
            for name in ["to", "cc", "subject"] {
                if !arguments[name].is_null() {
                    return Err(format!("Leave out {name} for a reply"));
                }
            }
            let id: ConversationId = id.parse().map_err(|_| "Unknown conversation")?;
            let kind = if arguments["reply_all"] == true {
                Response::ReplyAll
            } else {
                Response::Reply
            };
            if !self.reply_with(&id, kind, body, cx) {
                return Err("This conversation is not in the folder that is open in \
                     Rusty Outlook. Its user has to open that folder first."
                    .into());
            }
        } else {
            let to = addresses(arguments, "to")?;
            let cc = addresses(arguments, "cc")?;
            let subject = single_line(arguments["subject"].as_str().unwrap_or_default());
            self.start_mail(cx);
            let Some(draft) = self.composer.as_mut() else {
                return Err(BUSY.into());
            };
            draft.prepare([to.join("; "), cc.join("; "), subject], &body, REVIEW);
        }
        cx.notify();
        Ok(json!(
            "Opened in Rusty Outlook. Its user checks it and decides whether to send it."
        ))
    }

    /// Opens a reply with text in it, as soon as the conversation is loaded.
    pub(super) fn reply_with(
        &mut self,
        id: &ConversationId,
        kind: Response,
        body: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.composer.is_some() || self.folder().index_of(id).is_none() {
            return false;
        }
        self.calendar.open = false;
        self.overview.open = false;
        self.agents.text = Some((id.clone(), body));
        self.open_and_respond(id, kind, cx);
        true
    }

    /// Fills in a reply that was opened for prepared text.
    pub(super) fn prepared_reply(&mut self) {
        let Some((id, body)) = self.agents.text.take() else {
            return;
        };
        if self.selected_id().as_ref() == Some(&id)
            && let Some(draft) = self.composer.as_mut()
        {
            draft.prepare(Default::default(), &body, REVIEW);
        }
    }

    fn agent_meeting(&mut self, arguments: &Value, cx: &mut Context<Self>) -> Answer {
        let subject = single_line(text(arguments, "subject")?);
        let day = date(arguments)?;
        let clock = |name: &str| {
            when::read_time(text(arguments, name)?).ok_or_else(|| format!("{name} must be HH:MM"))
        };
        let (start, end) = (clock("start")?, clock("end")?);
        if start >= end {
            return Err("end must be later than start on the same day".into());
        }
        let guests = addresses(arguments, "attendees")?;
        let known = self.lookups.rooms.clone().unwrap_or_default();
        let rooms = addresses(arguments, "rooms")?
            .into_iter()
            .map(|address| {
                known
                    .iter()
                    .find(|room| room.address.eq_ignore_ascii_case(&address))
                    .cloned()
                    .ok_or_else(|| format!("Not a room from find_rooms: {address}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if self.composing() || self.writing() || self.calendar.plan.is_some() {
            return Err(BUSY.into());
        }
        let mut plan = planner::Planner::proposed(
            &subject,
            day,
            (start, end),
            &guests.join("; "),
            arguments["notes"].as_str().unwrap_or_default(),
        );
        plan.book(rooms, arguments["teams"] == true);
        self.propose_plan(plan, day, cx);
        Ok(json!(
            "Filled in Rusty Outlook. Its user checks it and decides whether to send invitations."
        ))
    }

    /// The switch in the account bar, with what agents did last.
    pub(super) fn agent_bar(&self, cx: &mut Context<Self>) -> Div {
        let on = self.agents_on();
        let note = if self.agents.problem {
            "Could not open the connection for agents.".to_owned()
        } else if !on {
            "Lets AI agents on this Mac read mail and calendar and prepare drafts. They can \
             never send, delete or answer."
                .to_owned()
        } else if let Some((tool, at)) = &self.agents.last {
            format!(
                "Last used {}: {}",
                local_time(*at, "%H:%M"),
                tool.replace('_', " ")
            )
        } else {
            "No agent has used it yet.".to_owned()
        };
        let link = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .flex_shrink_0()
                .cursor_pointer()
                .text_color(rgb(self.colors.blue))
                .child(label)
        };
        line()
            .min_h_10()
            .px_5()
            .py_2()
            .gap_4()
            .text_sm()
            .bg(rgb(self.colors.sidebar))
            .child(
                link(
                    "agent-access",
                    if on {
                        "AI agent access · On"
                    } else {
                        "AI agent access · Off"
                    },
                )
                .on_click(cx.listener(move |this, _, _, cx| this.set_agents(!on, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(rgb(self.colors.muted))
                    .child(note),
            )
            .when(on, |d| {
                d.child(
                    link("agent-setup", "Copy setup command").on_click(cx.listener(
                        |this, _, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(setup(
                                this.config.is_some(),
                            )));
                            this.model.status = "Setup command copied. Run it in a terminal.";
                            cx.notify();
                        },
                    )),
                )
            })
    }
}

enum Step {
    Done(Value),
    Ask(Lookup, Finish),
}

/// Registers this program with Claude Code. Other agents take the same command.
fn setup(demo: bool) -> String {
    let program = std::env::current_exe().unwrap_or_else(|_| "rusty-outlook".into());
    let quoted = program.to_string_lossy().replace('\'', "'\\''");
    let option = if demo { "--mcp-demo" } else { "--mcp" };
    format!("claude mcp add --scope user rusty-outlook -- '{quoted}' {option}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_gets_one_answer_and_the_socket_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sock");
        let (listener, calls) = Listener::start(path.clone()).unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let app = std::thread::spawn(move || {
            let call = calls.recv_blocking().unwrap();
            assert_eq!((call.tool.as_str(), &call.arguments["x"]), ("t", &json!(1)));
            call.reply.send(Ok(json!("會議"))).unwrap();
        });
        let mut stream = UnixStream::connect(&path).unwrap();
        stream
            .write_all(b"{\"tool\":\"t\",\"arguments\":{\"x\":1}}\n")
            .unwrap();
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer).unwrap();
        assert_eq!(answer, "{\"result\":\"會議\"}\n");
        app.join().unwrap();
        drop(listener);
        assert!(!path.exists() && UnixStream::connect(&path).is_err());
    }

    #[test]
    fn names_are_never_taken_for_addresses() {
        let given = json!({"to": ["maya@example.invalid"], "cc": ["Maya"], "bad": "x"});
        assert_eq!(addresses(&given, "to").unwrap(), ["maya@example.invalid"]);
        assert!(addresses(&given, "cc").is_err() && addresses(&given, "bad").is_err());
        assert!(addresses(&given, "none").unwrap().is_empty());
    }

    #[test]
    fn busy_times_are_joined() {
        let mut slots = vec![Slot::Free; 96];
        slots[36..42].fill(Slot::Busy);
        slots[42..44].fill(Slot::Tentative);
        let schedule = Schedule {
            address: "a@example.invalid".into(),
            slots,
        };
        assert_eq!(
            busy(&schedule),
            [
                json!({"from": "09:00", "to": "10:30", "state": "busy"}),
                json!({"from": "10:30", "to": "11:00", "state": "tentative"}),
            ]
        );
    }

    #[test]
    fn access_is_off_until_it_was_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state/agents.json");
        assert_eq!(Settings::read(&path), Settings::default());
        let chosen = Settings {
            access: true,
            program: Some("claude".into()),
            overview: true,
            overview_language: Some("zh-Hant-TW".into()),
            overview_until: Some(5),
        };
        chosen.write(&path).unwrap();
        assert_eq!(Settings::read(&path), chosen);
        std::fs::write(&path, b"{").unwrap();
        assert!(!Settings::read(&path).access);
    }
}
