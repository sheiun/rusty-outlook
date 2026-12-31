//! Finds conversations that received mail since the last look at the Inbox.
//! Compares server times only, so the clock of this computer does not matter.
use super::*;
use outlook_core::Conversation;

/// What a notification says. Message text stays out of it, because the
/// system keeps notifications outside the protected store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arrival {
    pub conversation: ConversationId,
    pub sender: String,
    pub subject: String,
}

pub(super) struct Watch {
    pub inbox: FolderId,
    latest: SystemTime,
    /// Conversations already counted at exactly the latest time.
    counted: Vec<ConversationId>,
}

impl Watch {
    /// Everything already in the Inbox counts as known.
    pub fn new(inbox: FolderId, rows: &[Conversation]) -> Self {
        let mut watch = Self {
            inbox,
            latest: SystemTime::UNIX_EPOCH,
            counted: Vec::new(),
        };
        watch.arrivals(rows);
        if rows.is_empty() {
            watch.latest = SystemTime::now();
        }
        watch
    }

    /// Unread conversations with newer mail, oldest first. Mail read on
    /// another device and older mail moved back to the Inbox stay quiet.
    pub fn arrivals(&mut self, rows: &[Conversation]) -> Vec<Arrival> {
        let mut fresh: Vec<_> = rows
            .iter()
            .filter(|row| {
                row.received_at > self.latest
                    || (row.received_at == self.latest && !self.counted.contains(&row.id))
            })
            .collect();
        fresh.sort_by_key(|row| row.received_at);
        if let Some(newest) = fresh.last().map(|row| row.received_at) {
            if newest > self.latest {
                self.latest = newest;
                self.counted.clear();
            }
            self.counted.extend(
                fresh
                    .iter()
                    .filter(|row| row.received_at == newest)
                    .map(|row| row.id.clone()),
            );
        }
        fresh
            .into_iter()
            .filter(|row| row.unread.is_unread_in_folder())
            .map(|row| Arrival {
                conversation: row.id.clone(),
                sender: row.sender.clone(),
                subject: row.subject.clone(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_newer_unread_mail_is_announced_and_only_once() {
        let base = demo::mailbox(false).active_folder().unwrap().rows()[0].clone();
        let at = |id: &str, seconds: u64, unread: u32| {
            let mut row = base.clone();
            row.id = id.parse().unwrap();
            row.received_at = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
            row.unread.in_folder = unread;
            row
        };
        let ids = |found: Vec<Arrival>| {
            found
                .iter()
                .map(|a| a.conversation.as_str().to_owned())
                .collect::<Vec<_>>()
        };
        let inbox: FolderId = "inbox".parse().unwrap();
        let mut watch = Watch::new(inbox.clone(), &[at("b", 20, 1), at("a", 10, 1)]);
        assert!(ids(watch.arrivals(&[at("b", 20, 1), at("a", 10, 1)])).is_empty());
        // New mail, a reply in a known conversation, mail read elsewhere,
        // and old mail moved back.
        let page = [
            at("d", 40, 1),
            at("a", 35, 2),
            at("c", 30, 0),
            at("b", 20, 1),
            at("moved", 5, 1),
        ];
        assert_eq!(ids(watch.arrivals(&page)), ["a", "d"]);
        assert!(ids(watch.arrivals(&page)).is_empty());
        // A second message in the same second, then rows leaving and returning.
        assert_eq!(
            ids(watch.arrivals(&[at("e", 40, 1), at("d", 40, 1)])),
            ["e"]
        );
        assert!(ids(watch.arrivals(&[])).is_empty());
        assert!(ids(watch.arrivals(&page)).is_empty());
        // Marking a conversation unread again is not an arrival.
        assert!(ids(watch.arrivals(&[at("c", 30, 1)])).is_empty());
        let mut empty = Watch::new(inbox, &[]);
        assert!(ids(empty.arrivals(&[at("moved", 5, 1)])).is_empty());
    }
}
