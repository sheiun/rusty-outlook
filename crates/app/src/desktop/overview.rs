//! An overview of new mail, made by the chosen AI program twice a day while
//! this is turned on. The program gets no tools. Which mail counts as new, and
//! what every line refers to, is decided here and not by the model.
use super::*;
use jiff::{
    Timestamp, Zoned,
    civil::{Date, time},
    tz::TimeZone,
};
use outlook_core::Thread;
use outlook_web::{FolderRole, Found, Lookup};
use serde_json::{Value, json};
use std::collections::VecDeque;

/// Local times at which a new overview is made.
const TIMES: [(i8, i8); 2] = [(8, 30), (17, 30)];
const DAY: i64 = 24 * 60 * 60;
/// How far back the first overview after a long break goes.
const OLDEST: i64 = 14 * DAY;
const KEPT: usize = 10;
/// Limits for one overview. What they leave out is said below it.
const PAGES: u32 = 5;
const READ: usize = 40;
const LISTED: usize = 200;
const ONE: usize = 4_000;
const ALL: usize = 80_000;
const RETRY: Duration = Duration::from_secs(15 * 60);
/// Sources listed below one line.
const SOURCES: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Do,
    Know,
    Rest,
}

impl Kind {
    const ALL: [(Self, &'static str, &'static str); 3] = [
        (Self::Do, "DO", "To do"),
        (Self::Know, "KNOW", "Good to know"),
        (Self::Rest, "REST", "Other folders and notices"),
    ];

    fn word(self) -> &'static str {
        Self::ALL.iter().find(|k| k.0 == self).map_or("", |k| k.1)
    }

    fn parse(word: &str) -> Option<Self> {
        Self::ALL.iter().find(|k| k.1 == word).map(|k| k.0)
    }
}

/// A conversation that an overview covers.
#[derive(Clone, Debug, PartialEq)]
struct Source {
    folder: FolderId,
    conversation: ConversationId,
    sender: String,
    subject: String,
    inbox: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Line {
    kind: Kind,
    text: String,
    /// Places in the list of sources.
    about: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq)]
struct Overview {
    from: i64,
    to: i64,
    lines: Vec<Line>,
    sources: Vec<Source>,
    /// Some mail could not be read or was too much.
    partial: bool,
}

impl Overview {
    fn to_json(&self) -> Value {
        json!({
            "from": self.from,
            "to": self.to,
            "partial": self.partial,
            "lines": self.lines.iter().map(|line| json!({
                "kind": line.kind.word(), "text": line.text, "about": line.about,
            })).collect::<Vec<_>>(),
            "sources": self.sources.iter().map(|source| json!({
                "folder": source.folder.as_str(),
                "conversation": source.conversation.as_str(),
                "sender": source.sender,
                "subject": source.subject,
                "inbox": source.inbox,
            })).collect::<Vec<_>>(),
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        let text = |value: &Value| value.as_str().map(String::from);
        let sources: Vec<_> = value["sources"]
            .as_array()?
            .iter()
            .map(|source| {
                Some(Source {
                    folder: source["folder"].as_str()?.parse().ok()?,
                    conversation: source["conversation"].as_str()?.parse().ok()?,
                    sender: text(&source["sender"])?,
                    subject: text(&source["subject"])?,
                    inbox: source["inbox"].as_bool()?,
                })
            })
            .collect::<Option<_>>()?;
        let lines = value["lines"]
            .as_array()?
            .iter()
            .map(|line| {
                Some(Line {
                    kind: Kind::parse(line["kind"].as_str()?)?,
                    text: text(&line["text"])?,
                    about: line["about"]
                        .as_array()?
                        .iter()
                        .map(|n| usize::try_from(n.as_u64()?).ok())
                        .collect::<Option<Vec<_>>>()?
                        .into_iter()
                        .filter(|n| *n < sources.len())
                        .collect(),
                })
            })
            .collect::<Option<_>>()?;
        Some(Self {
            from: value["from"].as_i64()?,
            to: value["to"].as_i64()?,
            partial: value["partial"].as_bool()?,
            lines,
            sources,
        })
    }

    /// Mail that no line refers to, so that nothing is missed silently.
    fn unmentioned(&self) -> Vec<usize> {
        (0..self.sources.len())
            .filter(|n| self.lines.iter().all(|line| !line.about.contains(n)))
            .collect()
    }

    fn count(&self, kind: Kind) -> usize {
        self.lines.iter().filter(|line| line.kind == kind).count()
    }
}

fn save_text(address: &str, list: &VecDeque<Overview>) -> Vec<u8> {
    json!({
        "address": address,
        "overviews": list.iter().map(Overview::to_json).collect::<Vec<_>>(),
    })
    .to_string()
    .into_bytes()
}

/// Overviews of another account are never shown.
fn saved(bytes: &[u8], address: &str) -> VecDeque<Overview> {
    let value: Value = serde_json::from_slice(bytes).unwrap_or_default();
    if value["address"] != address {
        return VecDeque::new();
    }
    value["overviews"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Overview::from_json)
        .take(KEPT)
        .collect()
}

/// The latest planned time that has passed.
fn planned(now: &Zoned) -> Option<i64> {
    let at = |date: Date| {
        TIMES.iter().filter_map(move |(hour, minute)| {
            let time = date.to_datetime(time(*hour, *minute, 0, 0));
            Some(time.to_zoned(now.time_zone().clone()).ok()?.timestamp())
        })
    };
    at(when::plus_days(now.date(), -1))
        .chain(at(now.date()))
        .filter(|time| *time <= now.timestamp())
        .max()
        .map(Timestamp::as_second)
}

fn due(until: Option<i64>, now: &Zoned) -> bool {
    planned(now).is_some_and(|time| until.is_none_or(|until| until < time))
}

/// Where the next overview begins.
fn beginning(until: Option<i64>, now: i64) -> i64 {
    until.unwrap_or(now - DAY).clamp(now - OLDEST, now)
}

fn seconds(time: SystemTime) -> i64 {
    Timestamp::try_from(time).map_or(0, Timestamp::as_second)
}

fn label(seconds: i64) -> String {
    let Ok(time) = Timestamp::from_second(seconds) else {
        return String::new();
    };
    time.to_zoned(TimeZone::system())
        .strftime("%a %-d %b %H:%M")
        .to_string()
}

fn cut(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(end, _)| &text[..end])
}

struct Mail {
    source: Source,
    row: Conversation,
    folder_name: String,
    text: Option<String>,
}

/// The new messages of a conversation. The owner's own are kept, because they
/// show what is already answered.
fn new_text(
    thread: &Thread,
    roles: &HashMap<FolderId, FolderRole>,
    from: i64,
    own: &str,
) -> String {
    let items: Vec<_> = reading::without_deleted(thread, roles)
        .into_iter()
        .filter(|item| {
            item.details.is_draft != Some(true)
                && item.received_at.is_none_or(|time| seconds(time) > from)
        })
        .collect();
    let mut parts = Vec::new();
    let mut left = ONE;
    // The newest message matters most when there is too much.
    for message in agents::messages(&items).iter().rev() {
        let value = |name: &str| message[name].as_str().unwrap_or_default();
        let who = if value("address").eq_ignore_ascii_case(own) {
            "the owner"
        } else {
            value("from")
        };
        let text = cut(value("text").trim(), left);
        left -= text.chars().count();
        parts.push(format!("{who}, {}:\n{text}", value("sent")));
        if left == 0 {
            parts.push("[Older text left out]".into());
            break;
        }
    }
    parts.reverse();
    parts.join("\n\n")
}

/// The numbered mail for the program, and whether text had to be left out.
fn listing(mail: &[Mail]) -> (String, bool) {
    let mut left = ALL;
    let mut short = false;
    let mut parts = Vec::new();
    for (index, mail) in mail.iter().enumerate() {
        let row = &mail.row;
        let preview = cut(row.preview.trim(), 200);
        let text = match mail.text.as_deref().filter(|text| !text.is_empty()) {
            Some(text) if text.chars().count() <= left => text,
            Some(_) => {
                short = true;
                preview
            }
            None => preview,
        };
        left = left.saturating_sub(text.chars().count());
        parts.push(format!(
            "[{}] Folder: {}\nFrom: {}\nSubject: {}\nReceived: {}{}\n{text}\n",
            index + 1,
            mail.folder_name,
            single_line(&row.sender),
            single_line(&row.subject),
            local_time(row.received_at, "%Y-%m-%d %H:%M"),
            if row.unread.is_unread_in_folder() {
                ""
            } else {
                "\nAlready read"
            },
        ));
    }
    (parts.join("\n"), short)
}

fn prompt(mail: &str, own: &str, language: &str, today: &str) -> String {
    format!(
        "{}\n\nThis is the new mail of the owner of {own}. Today is {today}. Write an overview so \
         that they know what matters without opening every message.\n\
         Write one line for each point, in exactly this form:\n\
         KIND|NUMBERS|TEXT\n\
         KIND is DO for something the owner personally has to do, answer or decide. It is KNOW \
         for other mail in the Inbox that is worth knowing. It is REST for the other folders, \
         routine notices, newsletters and automatic messages.\n\
         NUMBERS are the numbers in square brackets of the mail it is about, separated by \
         commas. Use every number once. Put similar REST mail together in one line.\n\
         TEXT is one or two short sentences. Name the person or system, and the deadline if \
         there is one. If the owner already answered, it is not DO unless something is still \
         open.\n\
         Put the most urgent first. Do not guess, also not anyone's gender. \
         Write TEXT in {language}. Write nothing but \
         these lines.",
        assist::marked(mail)
    )
}

/// Lines in the agreed form. Numbers that do not exist are dropped, and so is
/// a line that refers to nothing.
fn lines(answer: &str, count: usize) -> Vec<Line> {
    let mut used = HashSet::new();
    answer
        .lines()
        .filter_map(|line| {
            let mut parts = line.trim().splitn(3, '|');
            let kind = Kind::parse(parts.next()?.trim())?;
            let about: Vec<_> = parts
                .next()?
                .split(',')
                .filter_map(|n| {
                    n.trim()
                        .trim_matches(['[', ']'])
                        .parse::<usize>()
                        .ok()?
                        .checked_sub(1)
                })
                .filter(|n| *n < count && used.insert(*n))
                .collect();
            let text = single_line(parts.next()?.trim());
            (!text.is_empty() && !about.is_empty()).then_some(Line { kind, text, about })
        })
        .collect()
}

/// One overview being made. Mail is read one request at a time, so that the
/// window never waits for more than one of them.
struct Work {
    from: i64,
    to: i64,
    folders: VecDeque<(FolderId, String, bool)>,
    page: u32,
    offset: u32,
    mail: Vec<Mail>,
    /// The next conversation to read.
    next: usize,
    waiting: Option<Lookup>,
    partial: bool,
    asking: bool,
    automatic: bool,
    /// Stops the program when this is dropped.
    stop: Arc<AtomicBool>,
}

impl Drop for Work {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Work {
    /// What to read next, or nothing when everything is there.
    fn next(&mut self) -> Option<Lookup> {
        let lookup = if let Some((folder, ..)) = self.folders.front() {
            Lookup::Page(folder.clone(), self.offset)
        } else {
            let mail = self.mail.get(self.next).filter(|m| m.source.inbox)?;
            if self.next >= READ {
                self.partial = true;
                return None;
            }
            Lookup::Conversation(mail.source.conversation.clone())
        };
        self.waiting = Some(lookup.clone());
        Some(lookup)
    }

    fn receive(&mut self, found: Option<&Found>, roles: &HashMap<FolderId, FolderRole>, own: &str) {
        self.waiting = None;
        let Some((folder, name, inbox)) = self.folders.front().cloned() else {
            match found {
                Some(Found::Conversation(thread)) => {
                    self.mail[self.next].text = Some(new_text(thread, roles, self.from, own));
                }
                _ => self.partial = true,
            }
            self.next += 1;
            return;
        };
        let mut more = false;
        if let Some(Found::Page(rows)) = found {
            let new = |row: &&Conversation| seconds(row.received_at) > self.from;
            more = !rows.is_empty() && rows.iter().all(|row| new(&row));
            for row in rows.iter().filter(new) {
                if self.mail.iter().any(|m| m.source.conversation == row.id) {
                    continue;
                }
                if self.mail.len() == LISTED {
                    self.partial = true;
                    more = false;
                    break;
                }
                self.mail.push(Mail {
                    source: Source {
                        folder: folder.clone(),
                        conversation: row.id.clone(),
                        sender: single_line(&row.sender),
                        subject: single_line(&row.subject),
                        inbox,
                    },
                    row: row.clone(),
                    folder_name: name.clone(),
                    text: None,
                });
            }
            self.offset += u32::try_from(rows.len()).unwrap_or(0);
        } else {
            self.partial = true;
        }
        self.page += 1;
        if more && self.page == PAGES {
            self.partial = true;
            more = false;
        }
        if !more {
            self.folders.pop_front();
            self.page = 0;
            self.offset = 0;
        }
    }
}

#[derive(Default)]
pub(super) struct Overviews {
    pub(super) open: bool,
    /// Newest first.
    list: VecDeque<Overview>,
    shown: usize,
    unseen: bool,
    work: Option<Work>,
    note: Option<String>,
    failures: u32,
    failed_at: Option<std::time::Instant>,
    scroll: ScrollHandle,
}

impl Reader {
    /// Overviews made earlier, from the encrypted store.
    pub(super) fn load_overviews(&mut self) {
        if self.config.is_some() {
            return;
        }
        if let Ok(Some(bytes)) =
            outlook_store::ProtectedCache::open().and_then(|mut cache| cache.load_note())
        {
            self.overview.list = saved(&bytes, &self.model.address);
        }
    }

    fn overview_ready(&self) -> bool {
        self.model.mail.is_some()
            && !self.model.mode.startup_page
            && self.model.mode.access.lists == Access::Verified
            && !self.signing_out
            && self.program().is_some()
    }

    /// Starts the planned overview. Runs every few seconds.
    pub(super) fn plan_overview(&mut self, cx: &mut Context<Self>) {
        if !self.settings.overview || self.overview.work.is_some() || !self.overview_ready() {
            return;
        }
        let pause = RETRY * self.overview.failures.pow(2).min(16);
        if self
            .overview
            .failed_at
            .is_some_and(|at| at.elapsed() < pause)
            || !due(self.settings.overview_until, &Zoned::now())
        {
            return;
        }
        self.start_overview(true, cx);
    }

    fn start_overview(&mut self, automatic: bool, cx: &mut Context<Self>) {
        if self.overview.work.is_some() || !self.overview_ready() {
            return;
        }
        let now = Timestamp::now().as_second();
        let demo = self.config.is_some();
        let folders = self.mail().folders().iter().filter_map(|folder| {
            let role = self.model.mode.roles.get(&folder.id).copied().or_else(|| {
                demo.then(|| match folder.id.as_str() {
                    "inbox" => FolderRole::Inbox,
                    "studio" => FolderRole::Custom,
                    _ => FolderRole::Other,
                })
            })?;
            // Sent, deleted, junk and system folders hold no news.
            matches!(
                role,
                FolderRole::Inbox | FolderRole::Archive | FolderRole::Custom
            )
            .then(|| {
                (
                    folder.id.clone(),
                    folder_name(folder),
                    role == FolderRole::Inbox,
                )
            })
        });
        // The Inbox comes first and decides where a conversation is listed.
        let (inbox, others): (Vec<_>, Vec<_>) = folders.partition(|folder| folder.2);
        self.overview.note = None;
        self.overview.work = Some(Work {
            from: if demo {
                0
            } else {
                beginning(self.settings.overview_until, now)
            },
            to: now,
            folders: inbox.into_iter().chain(others).collect(),
            page: 0,
            offset: 0,
            mail: Vec::new(),
            next: 0,
            waiting: None,
            partial: false,
            asking: false,
            automatic,
            stop: Arc::default(),
        });
        self.continue_overview(cx);
    }

    pub(super) fn found_for_overview(
        &mut self,
        lookup: &Lookup,
        found: Option<&Found>,
        cx: &mut Context<Self>,
    ) {
        if let Some(work) = &mut self.overview.work
            && work.waiting.as_ref() == Some(lookup)
        {
            work.receive(found, &self.model.mode.roles, &self.model.address);
            self.continue_overview(cx);
        }
    }

    fn continue_overview(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(work) = &mut self.overview.work else {
            return;
        };
        if let Some(lookup) = work.next() {
            self.look_up_again(lookup);
            return;
        }
        if work.mail.is_empty() {
            let (to, partial) = (work.to, work.partial);
            if partial {
                self.overview_failed("Outlook did not provide the new mail.".into(), cx);
                return;
            }
            let since = label(work.from);
            self.overview.work = None;
            self.overview.note = Some(format!("No new mail since {since}."));
            self.overview_done(to);
            return;
        }
        let (mail, short) = listing(&work.mail);
        work.partial |= short;
        work.asking = true;
        let stop = work.stop.clone();
        let current = stop.clone();
        let Some(program) = self.program() else {
            self.overview.work = None;
            return;
        };
        let language = self
            .overview_language()
            .unwrap_or_else(|| "the language of most of the mail".into());
        let input = prompt(
            &mail,
            &self.model.address,
            &language,
            &Zoned::now().strftime("%A %Y-%m-%d").to_string(),
        );
        let (sender, receiver) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = sender.send_blocking(assist::run(&program, input, &stop));
        });
        cx.spawn(async move |this, cx| {
            let Ok(answer) = receiver.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this
                    .overview
                    .work
                    .as_ref()
                    .is_some_and(|work| Arc::ptr_eq(&work.stop, &current))
                {
                    this.finish_overview(answer, cx);
                }
            });
        })
        .detach();
    }

    /// Remembers only up to when mail is covered.
    fn overview_done(&mut self, until: i64) {
        self.overview.failures = 0;
        self.overview.failed_at = None;
        self.settings.overview_until = Some(until);
        if self.config.is_none() {
            self.settings.save();
        }
    }

    fn overview_failed(&mut self, problem: String, cx: &mut Context<Self>) {
        let automatic = self.overview.work.take().is_some_and(|w| w.automatic);
        self.overview.note = Some(problem);
        if automatic {
            self.overview.failures += 1;
            self.overview.failed_at = Some(std::time::Instant::now());
            if self.overview.failures == 2 {
                self.post_overview("It could not be made. Open it to see why.".into(), cx);
            }
        }
        cx.notify();
    }

    fn finish_overview(&mut self, answer: Result<String, String>, cx: &mut Context<Self>) {
        // The session may have ended and its store may be gone.
        if self.model.mail.is_none() {
            self.overview.work = None;
            return;
        }
        let answer = match answer {
            Ok(answer) => answer,
            Err(problem) => return self.overview_failed(problem, cx),
        };
        let Some(work) = &mut self.overview.work else {
            return;
        };
        let lines = lines(&answer, work.mail.len());
        if lines.is_empty() {
            return self.overview_failed("The answer was not an overview.".into(), cx);
        }
        let overview = Overview {
            from: work.from,
            to: work.to,
            lines,
            sources: work.mail.drain(..).map(|mail| mail.source).collect(),
            partial: work.partial,
        };
        self.overview.work = None;
        let mut parts = vec![match overview.sources.len() {
            1 => "1 new conversation".to_owned(),
            n => format!("{n} new conversations"),
        }];
        match overview.count(Kind::Do) {
            0 => (),
            n => parts.insert(0, format!("{n} to do")),
        }
        let until = overview.to;
        self.overview.list.push_front(overview);
        self.overview.list.truncate(KEPT);
        self.overview.shown = 0;
        self.overview.scroll = ScrollHandle::new();
        self.overview.unseen = !self.overview.open;
        if self.config.is_none() {
            let bytes = save_text(&self.model.address, &self.overview.list);
            if outlook_store::ProtectedCache::open()
                .and_then(|mut cache| cache.save_note(&bytes))
                .is_err()
            {
                self.overview.note =
                    Some("Could not be saved. It is gone after the app quits.".into());
            }
        }
        self.overview_done(until);
        self.post_overview(parts.join(" · "), cx);
        cx.notify();
    }

    pub(super) fn toggle_overview(&mut self, cx: &mut Context<Self>) {
        if self.overview.open {
            self.overview.open = false;
            cx.notify();
        } else {
            self.show_overview(cx);
        }
    }

    pub(super) fn show_overview(&mut self, cx: &mut Context<Self>) {
        if self.writing() || self.model.mail.is_none() {
            return;
        }
        if self.composing() {
            self.hide_draft(cx);
        }
        self.calendar.open = false;
        self.account_menu = false;
        self.move_menu = None;
        self.review_link = None;
        self.search = None;
        self.assist.asking = false;
        self.overview.open = true;
        self.overview.unseen = false;
        cx.notify();
    }

    pub(super) fn overview_button(&self) -> &'static str {
        match (self.overview.open, self.overview.unseen) {
            (true, _) => "Mail",
            (_, true) => "Overview · New",
            _ => "Overview",
        }
    }

    pub(super) fn overview_key(&mut self, key: &gpui::Keystroke, cx: &mut Context<Self>) -> bool {
        if !self.overview.open {
            return false;
        }
        if command(&key.modifiers) && key.key == "n" {
            self.start_mail(cx);
        } else if key.modifiers == Default::default() {
            match key.key.as_str() {
                "escape" => self.overview.open = false,
                "d" => self.theme(cx),
                "up" | "down" | "pageup" | "pagedown" => {
                    let page = self.overview.scroll.bounds().size.height * 0.9;
                    let step = if key.key.starts_with("page") {
                        page
                    } else {
                        px(60.)
                    };
                    let mut offset = self.overview.scroll.offset();
                    offset.y += if key.key.ends_with("up") { step } else { -step };
                    offset.y = offset.y.clamp(-self.overview.scroll.max_offset().y, px(0.));
                    self.overview.scroll.set_offset(offset);
                }
                _ => (),
            }
            cx.notify();
        }
        // Mail commands must not act on a conversation that is not visible.
        true
    }

    fn set_overview(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.overview = on;
        if self.config.is_none() {
            self.settings.save();
            self.plan_overview(cx);
        }
        cx.notify();
    }

    /// The chosen language, or the first one of this computer.
    fn overview_language(&self) -> Option<String> {
        self.settings
            .overview_language
            .clone()
            .or_else(|| assist::languages().into_iter().next())
    }

    /// Goes through the languages of this computer.
    fn next_language(&mut self, _: &mut Context<Self>) {
        let languages = assist::languages();
        let now = self.overview_language();
        let place = languages
            .iter()
            .position(|language| Some(language) == now.as_ref())
            .map_or(0, |place| place + 1);
        self.settings.overview_language = languages.get(place).or(languages.first()).cloned();
        if self.config.is_none() {
            self.settings.save();
        }
    }

    fn heading(&self, text: &'static str) -> Div {
        div()
            .pt_5()
            .pb_2()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(self.colors.muted))
            .child(text)
    }

    /// The real sender and subject, which open the conversation.
    fn source_line(
        &self,
        index: usize,
        source: &Source,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (folder, id) = (source.folder.clone(), source.conversation.clone());
        div()
            .id(("overview-source", index))
            .cursor_pointer()
            .truncate()
            .text_sm()
            .text_color(rgb(self.colors.blue))
            .child(format!("{} · {}", source.sender, source.subject))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_listed(Some(folder.clone()), id.clone(), cx);
            }))
    }

    fn overview_body(&self, overview: &Overview, cx: &mut Context<Self>) -> Div {
        let mut body = div().flex().flex_col();
        for (kind, _, title) in Kind::ALL {
            let mut lines = overview.lines.iter().filter(|l| l.kind == kind).peekable();
            if lines.peek().is_none() {
                continue;
            }
            body = body.child(self.heading(title));
            for line in lines {
                let more = line.about.len().saturating_sub(SOURCES);
                let sources: Vec<_> = line
                    .about
                    .iter()
                    .take(SOURCES)
                    .map(|n| {
                        self.source_line(*n, &overview.sources[*n], cx)
                            .into_any_element()
                    })
                    .collect();
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .gap_1()
                        .py_2()
                        .pl_3()
                        .mb_2()
                        .border_l_2()
                        .border_color(rgb(if kind == Kind::Do {
                            self.colors.accent
                        } else {
                            self.colors.border
                        }))
                        .child(div().line_height(px(22.)).child(line.text.clone()))
                        .children(sources)
                        .when(more > 0, |d| {
                            d.child(self.detail(format!("and {more} more like these")))
                        }),
                );
            }
        }
        let left = overview.unmentioned();
        if !left.is_empty() {
            body =
                body.child(self.heading("Not covered by the AI"))
                    .children(left.into_iter().map(|n| {
                        self.source_line(n, &overview.sources[n], cx)
                            .into_any_element()
                    }));
        }
        body.when(overview.partial, |d| {
            d.child(div().pt_4().child(self.detail(
                "Some mail could not be read in full. Check the folders for the rest.".into(),
            )))
        })
        .child(
            div()
                .py_4()
                .child(self.detail("Written by AI. It can be wrong.".into())),
        )
    }

    pub(super) fn overview_view(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.overview;
        let on = self.settings.overview;
        let times = TIMES
            .map(|(hour, minute)| format!("{hour:02}:{minute:02}"))
            .join(" and ");
        let program = self.program();
        let shown = state.list.get(state.shown);
        let title = shown.map_or("Overview of new mail".to_owned(), |overview| {
            if overview.from == 0 {
                "All mail".into()
            } else {
                format!("{} – {}", label(overview.from), label(overview.to))
            }
        });
        let progress = state.work.as_ref().map(|work| {
            if work.asking {
                "Writing the overview…".to_owned()
            } else if work.folders.is_empty() {
                format!("Reading new mail… {}", work.next)
            } else {
                "Looking for new mail…".into()
            }
        });
        let link = |id, label, run: fn(&mut Self, &mut Context<Self>), cx: &mut Context<Self>| {
            self.assist_link(id, label, run, cx)
        };
        let move_to = |this: &mut Self, shown: usize| {
            this.overview.shown = shown;
            this.overview.scroll = ScrollHandle::new();
        };
        let bar = line()
            .flex_shrink_0()
            .flex_wrap()
            .gap_4()
            .px_6()
            .py_3()
            .text_sm()
            .border_b_1()
            .border_color(rgb(self.colors.border))
            .bg(rgb(self.colors.sidebar))
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .when(state.shown + 1 < state.list.len(), |d| {
                d.child(self.assist_link(
                    "overview-earlier",
                    "Earlier",
                    move |this, _| move_to(this, this.overview.shown + 1),
                    cx,
                ))
            })
            .when(state.shown > 0, |d| {
                d.child(self.assist_link(
                    "overview-later",
                    "Later",
                    move |this, _| move_to(this, this.overview.shown - 1),
                    cx,
                ))
            })
            .child(div().flex_1())
            .when(program.is_some(), |d| {
                if state.work.is_some() {
                    d.child(link(
                        "overview-stop",
                        "Stop",
                        |this, _| {
                            this.overview.work = None;
                            this.overview.failures += 1;
                            this.overview.failed_at = Some(std::time::Instant::now());
                        },
                        cx,
                    ))
                } else {
                    d.child(link(
                        "overview-now",
                        "Make one now",
                        |this, cx| this.start_overview(false, cx),
                        cx,
                    ))
                }
            });
        let plan = program.as_ref().map(|program| {
            let note = if on {
                format!(
                    "Every day at {times}, or at the next start. New mail goes to {} and the AI \
                     service set up in it.",
                    program.label()
                )
            } else {
                format!(
                    "Can be made every day at {times}. New mail would then go to {} and the AI \
                     service set up in it, without asking each time.",
                    program.label()
                )
            };
            line()
                .flex_shrink_0()
                .gap_4()
                .px_6()
                .py_2()
                .text_sm()
                .child(
                    div()
                        .min_w_0()
                        .text_color(rgb(self.colors.muted))
                        .child(note),
                )
                .child(link(
                    "overview-daily",
                    if on { "Turn off" } else { "Turn on" },
                    |this, cx| this.set_overview(!this.settings.overview, cx),
                    cx,
                ))
                .children(self.overview_language().map(|language| {
                    self.assist_link("overview-language", "Language: ", Self::next_language, cx)
                        .flex()
                        .gap_1()
                        .whitespace_nowrap()
                        .child(language)
                }))
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(bar)
            .children(plan)
            .when(program.is_none(), |d| {
                d.child(div().px_6().py_4().text_sm().child(self.program_choice(cx)))
            })
            .children(
                progress
                    .or_else(|| state.note.clone())
                    .map(|note| div().px_6().py_2().child(note)),
            )
            .child(
                div()
                    .id("overview")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&state.scroll)
                    .px_6()
                    .child(
                        div()
                            .max_w(px(820.))
                            .children(shown.map(|overview| self.overview_body(overview, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Zoned {
        text.parse().unwrap()
    }

    fn row(id: &str, seconds: u64) -> Conversation {
        let mut row = crate::demo::mailbox(false).active_folder().unwrap().rows()[0].clone();
        row.id = id.parse().unwrap();
        row.received_at = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        row
    }

    fn work(from: i64) -> Work {
        Work {
            from,
            to: 1_000,
            folders: [("in", "Inbox", true), ("news", "News", false)]
                .map(|(id, name, inbox)| (id.parse().unwrap(), name.to_owned(), inbox))
                .into(),
            page: 0,
            offset: 0,
            mail: Vec::new(),
            next: 0,
            waiting: None,
            partial: false,
            asking: false,
            automatic: true,
            stop: Arc::default(),
        }
    }

    #[test]
    fn a_missed_time_is_made_up_once() {
        let morning = at("2026-12-29T08:30:00+08:00[Asia/Taipei]");
        let time = morning.timestamp().as_second();
        let early = at("2026-12-29T08:29:59+08:00[Asia/Taipei]");
        let evening_before = at("2026-12-28T17:30:00+08:00[Asia/Taipei]");
        let evening = evening_before.timestamp().as_second();
        let covered = Some(evening);
        assert_eq!(planned(&early), covered);
        assert!(!due(covered, &early) && due(covered, &morning));
        assert!(!due(
            Some(time),
            &at("2026-12-29T17:29:00+08:00[Asia/Taipei]")
        ));
        // Not opened for two days.
        assert!(due(
            Some(time),
            &at("2026-12-31T10:00:00+08:00[Asia/Taipei]")
        ));
        assert!(due(None, &early));
        assert_eq!(beginning(None, time), time - DAY);
        assert_eq!(beginning(covered, time), evening);
        assert_eq!(beginning(Some(0), time), time - OLDEST);
        assert_eq!(beginning(Some(time + 60), time), time);
    }

    #[test]
    fn only_new_mail_is_read_and_a_conversation_is_listed_once() {
        let mut work = work(100);
        let roles = HashMap::new();
        let page = |id: &str, offset| Some(Lookup::Page(id.parse().unwrap(), offset));
        assert_eq!(work.next(), page("in", 0));
        // A page with only new mail may continue.
        work.receive(Some(&Found::Page(vec![row("a", 300)])), &roles, "me");
        assert_eq!(work.next(), page("in", 1));
        let rest = vec![row("b", 200), row("old", 100)];
        work.receive(Some(&Found::Page(rest)), &roles, "me");
        assert_eq!(work.next(), page("news", 0));
        let news = vec![row("a", 300), row("c", 150), row("older", 50)];
        work.receive(Some(&Found::Page(news)), &roles, "me");
        let ids: Vec<_> = work.mail.iter().map(|m| m.row.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c"]);
        // Only the Inbox is opened.
        for id in ["a", "b"] {
            assert_eq!(work.next(), Some(Lookup::Conversation(id.parse().unwrap())));
            work.receive(None, &roles, "me");
        }
        assert!(work.next().is_none() && work.partial);
    }

    #[test]
    fn only_new_messages_of_a_conversation_are_passed_on() {
        let mut thread = Thread::default();
        let message = |id: &str, folder: &str, seconds: u64, from: &str| {
            let mut message = crate::demo::message(id, folder, id, &format!("text of {id}"));
            message.received_at = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
            message.details.from = Some(from.into());
            Ok(message)
        };
        thread.merge([
            message("old", "in", 50, "a@example.invalid"),
            message("new", "in", 200, "a@example.invalid"),
            message("reply", "sent", 300, "ME@example.invalid"),
            message("gone", "trash", 400, "a@example.invalid"),
        ]);
        let roles = HashMap::from([("trash".parse().unwrap(), FolderRole::Deleted)]);
        let text = new_text(&thread, &roles, 100, "me@example.invalid");
        assert!(text.contains("text of new") && text.contains("the owner, "));
        assert!(!text.contains("text of old") && !text.contains("text of gone"));
        assert!(text.find("text of new") < text.find("text of reply"));
    }

    #[test]
    fn lines_refer_only_to_real_mail_and_the_rest_is_reported() {
        let answer = "Here you go\nDO|2|請在週五前回覆 | Mia\nREST|[3], 4,9|系統通知\n\
                      KNOW|7|Invented\nKNOW|2|Again\nKNOW||Nothing";
        let lines = lines(answer, 5);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].about, [1]);
        assert_eq!(lines[0].text, "請在週五前回覆 | Mia");
        assert_eq!(lines[1].about, [2, 3]);
        let source = |n: usize| Source {
            folder: "in".parse().unwrap(),
            conversation: format!("c{n}").parse().unwrap(),
            sender: "Mia".into(),
            subject: "參加".into(),
            inbox: true,
        };
        let overview = Overview {
            from: 1,
            to: 2,
            lines,
            sources: (0..5).map(source).collect(),
            partial: false,
        };
        assert_eq!(overview.unmentioned(), [0, 4]);
        let list = VecDeque::from([overview]);
        let bytes = save_text("me@example.invalid", &list);
        assert_eq!(saved(&bytes, "me@example.invalid"), list);
        assert!(saved(&bytes, "other@example.invalid").is_empty());
        assert!(saved(b"{", "me@example.invalid").is_empty());
    }
}
