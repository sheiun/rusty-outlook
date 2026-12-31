//! Formatted bodies for display. The mailbox model, search, replies and local
//! stores keep using the plain text. Nothing read here is written to disk.
use super::*;
use base64::prelude::*;
use outlook_core::AttachmentId;
use wire::compose::Operation;

const IMAGE: u64 = 5 * 1024 * 1024;
const IMAGES: usize = 16 * 1024 * 1024;
const COUNT: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Embedded {
    pub id: AttachmentId,
    pub content_id: Option<String>,
    pub name: String,
    pub size: Option<u64>,
}

/// One message as its sender formatted it. The source is untrusted. Only
/// [`page`] may turn it into something to display.
#[derive(Clone, Debug)]
pub struct Formatted {
    pub id: ItemId,
    pub unique: Option<String>,
    pub full: Option<String>,
    /// Embedded pictures as data addresses, by lowercase content identifier.
    pub images: HashMap<String, String>,
    /// Voting buttons the sender offered.
    pub options: Vec<String>,
    /// The option this message votes for, when it is a vote.
    pub vote: Option<String>,
    wanted: Vec<(String, AttachmentId)>,
}

impl Formatted {
    pub(crate) fn new(
        id: ItemId,
        unique: Option<String>,
        full: Option<String>,
        files: Vec<Embedded>,
    ) -> Self {
        let mut wanted: Vec<(String, AttachmentId)> = Vec::new();
        for source in [&unique, &full].into_iter().flatten() {
            for key in html::embedded(source) {
                if wanted.len() == COUNT || wanted.iter().any(|(k, _)| *k == key) {
                    continue;
                }
                let named = |f: &&Embedded| {
                    f.content_id
                        .as_deref()
                        .is_some_and(|id| html::content_key(id) == key)
                };
                // Some messages omit the identifier. Outlook's own start with the file name.
                let guessed = |f: &&Embedded| {
                    f.content_id.is_none()
                        && key.split('@').next() == Some(f.name.to_lowercase().as_str())
                };
                if let Some(file) = files
                    .iter()
                    .find(named)
                    .or_else(|| files.iter().find(guessed))
                    && file.size.is_none_or(|size| size <= IMAGE)
                {
                    wanted.push((key, file.id.clone()));
                }
            }
        }
        Self {
            id,
            unique,
            full,
            images: HashMap::new(),
            options: Vec::new(),
            vote: None,
            wanted,
        }
    }

    /// Whether the full body reads differently from the message's own part.
    pub fn has_history(&self) -> bool {
        match (&self.unique, &self.full) {
            (Some(own), Some(full)) => {
                html::plain(own).is_some_and(|own| html::plain(full).is_some_and(|f| f != own))
            }
            _ => false,
        }
    }

    /// Pictures that have not been requested yet.
    pub fn incomplete(&self) -> bool {
        !self.wanted.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.unique.as_ref().map_or(0, String::len)
            + self.full.as_ref().map_or(0, String::len)
            + self.images.values().map(String::len).sum::<usize>()
    }
}

/// The type comes from the content. A declared type is never trusted, and a
/// vector picture could carry markup.
pub(crate) fn picture(bytes: &[u8]) -> Option<&'static str> {
    Some(match bytes {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [b'B', b'M', ..] => "image/bmp",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "image/webp",
        _ => return None,
    })
}

impl<T: Transport> Service<T> {
    pub(crate) fn formatted(
        &mut self,
        conversation: &ConversationId,
        ids: &[ItemId],
    ) -> Result<Vec<Formatted>> {
        let data = match self.transport.read(wire::Read::Formatted(ids)) {
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(_) => return Err(Error::ReadUnavailable),
            Ok(data) => data,
        };
        let found = wire::formatted(&data, conversation, ids)?;
        self.verify()?;
        Ok(found)
    }

    /// Request only pictures that belong to this message and appear in it.
    /// A picture that cannot be loaded is left out and not requested again.
    pub(crate) fn formatted_images(
        &mut self,
        message: &mut Formatted,
        current: impl Fn() -> bool,
    ) -> Result<()> {
        let mut total: usize = message.images.values().map(String::len).sum();
        while let Some((key, id)) = message.wanted.first().cloned() {
            if !current() {
                return Err(Error::Cancelled);
            }
            let reply = match self.transport.compose(Operation::Download(&id)) {
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                reply => reply,
            };
            message.wanted.remove(0);
            let Some(encoded) = reply
                .as_ref()
                .ok()
                .and_then(|r| r["Content"].as_str())
                .filter(|s| s.len() / 4 * 3 <= IMAGE as usize && total + s.len() <= IMAGES)
            else {
                continue;
            };
            let Some(kind) = BASE64_STANDARD
                .decode(encoded)
                .ok()
                .and_then(|bytes| picture(&bytes))
            else {
                continue;
            };
            total += encoded.len();
            message
                .images
                .insert(key, format!("data:{kind};base64,{encoded}"));
        }
        self.verify()
    }
}

impl Session {
    pub fn formatted(
        &mut self,
        conversation: &ConversationId,
        ids: &[ItemId],
    ) -> Result<Vec<Formatted>> {
        self.service.formatted(conversation, ids)
    }

    pub fn formatted_images(
        &mut self,
        message: &mut Formatted,
        current: impl Fn() -> bool,
    ) -> Result<()> {
        self.service.formatted_images(message, current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Fake(Value, Vec<String>);
    impl Transport for Fake {
        fn read(&mut self, read: wire::Read<'_>) -> Result<Value> {
            if matches!(read, wire::Read::Startup) {
                return Ok(crate::tests::startup());
            }
            let shape = &read.request()["body"]["Body"]["ItemShape"];
            assert_eq!(shape["UniqueBodyType"], "HTML");
            assert_eq!(shape["BlockExternalImagesIfSenderUntrusted"], true);
            Ok(self.0.clone())
        }
        fn compose(&mut self, request: Operation<'_>) -> Result<Value> {
            let Operation::Download(id) = request else {
                panic!("a display read must not write");
            };
            self.1.push(id.as_str().into());
            Ok(json!({"Content": BASE64_STANDARD.encode(match id.as_str() {
                "svg" => &b"<svg onload='x'>"[..],
                _ => b"\x89PNG\r\n\x1a\n",
            })}))
        }
    }

    fn service(item: Value) -> Service<Fake> {
        Service {
            guarded_inbox: None,
            capabilities: Capabilities::default(),
            label_policy: None,
            identity: wire::identity(&crate::tests::startup()).unwrap(),
            transport: Fake(crate::tests::single(json!({"Items":[item]})), vec![]),
        }
    }

    fn item() -> Value {
        let file = |id: &str, cid: Value, name: &str| {
            json!({"__type":"FileAttachment:#Exchange","AttachmentId":{"Id":id},
                "ContentId":cid,"Name":name,"Size":10})
        };
        json!({"__type":"Message:#Exchange","ItemId":{"Id":"one"},"ConversationId":{"Id":"Ab"},
            "UniqueBody":{"BodyType":"HTML","Value":
                "<img src='cid:A@x'><img src='cid:b'><img src='cid:image001.png@01D'><img src='cid:none'>"},
            "NormalizedBody":{"BodyType":"HTML","IsTruncated":true,"Value":"<p>cut"},
            "Attachments":[file("png",json!("<a@X>"),"a.png"),file("svg",json!("b"),"b.png"),
                file("guess",Value::Null,"Image001.png"),file("unused",json!("c"),"c.png")]})
    }

    #[test]
    fn formatted_bodies_load_only_their_own_visible_pictures() {
        let mut service = service(item());
        let mut found = service
            .formatted(&"Ab".parse().unwrap(), &["one".parse().unwrap()])
            .unwrap();
        let message = &mut found[0];
        assert!(message.full.is_none() && message.incomplete());
        assert_eq!(
            service.formatted_images(message, || false),
            Err(Error::Cancelled)
        );
        assert!(message.incomplete());
        service.formatted_images(message, || true).unwrap();
        assert!(!message.incomplete());
        assert_eq!(service.transport.1, ["png", "svg", "guess"]);
        assert_eq!(message.images.len(), 2);
        assert!(message.images["a@x"].starts_with("data:image/png;base64,"));
    }

    #[test]
    fn voting_options_and_votes_are_distinct() {
        let read = |voting: Value| {
            let mut item = item();
            item["VotingInformation"] = voting;
            service(item)
                .formatted(&"Ab".parse().unwrap(), &["one".parse().unwrap()])
                .unwrap()
                .remove(0)
        };
        let option = |name: &str| json!({"DisplayName":name,"SendPrompt":"VotingOption"});
        let poll = read(json!({"UserOptions":[option("參加"),option("不參加"),option(" ")]}));
        assert_eq!(poll.options, ["參加", "不參加"]);
        assert_eq!(poll.vote, None);
        let vote = read(json!({"VotingResponse":"參加"}));
        assert!(vote.options.is_empty());
        assert_eq!(vote.vote.as_deref(), Some("參加"));
    }

    #[test]
    fn formatted_bodies_reject_other_messages_and_skip_protected_ones() {
        let read = |item: Value| {
            service(item).formatted(&"Ab".parse().unwrap(), &["one".parse().unwrap()])
        };
        let mut other = item();
        other["ConversationId"]["Id"] = json!("ab");
        assert_eq!(read(other).err(), Some(Error::Identity));
        let mut other = item();
        other["ItemId"]["Id"] = json!("two");
        assert_eq!(read(other).err(), Some(Error::Identity));
        let mut protected = item();
        protected["IsRightsManaged"] = json!(true);
        assert!(read(protected).unwrap().is_empty());
    }
}
