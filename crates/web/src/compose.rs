//! One command per user intent. Unknown write outcomes are never retryable reads.
use super::*;
use outlook_core::compose::Draft;
use wire::compose::{self as wire_mail, Operation};

#[derive(Clone, PartialEq, Eq)]
pub struct Version {
    pub item: ItemId,
    pub(crate) change_key: String,
    pub conversation: ConversationId,
    pub(crate) internet_id: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SavedDraft {
    pub version: Version,
    pub draft: Draft,
    pub attachments: Vec<outlook_core::Attachment>,
    /// The complete stored body of a formatted draft.
    pub(crate) source: Option<String>,
}

impl SavedDraft {
    /// The stored original without the typed text and signature, for display.
    pub fn original(&self) -> Option<String> {
        let source = self.source.as_deref().filter(|s| reply::has_original(s))?;
        reply::sign(&reply::replace(source, "", &Default::default())?, None)
    }

    /// The complete body to store when a formatted draft's text changes.
    fn with_text(&self, draft: &Draft) -> Result<Option<String>> {
        if !draft.formatted {
            return Ok(None);
        }
        let source = self.source.as_deref().ok_or(Error::Checkpoint)?;
        let signature = draft.signature.as_deref();
        let same = reply::same_signature(reply::signature(source), signature);
        reply::replace(source, &draft.body, &draft.looks)
            .and_then(|html| {
                if same {
                    Some(html)
                } else {
                    reply::sign(&html, signature)
                }
            })
            .map(Some)
            .ok_or(Error::Checkpoint)
    }

    pub(crate) fn same_original(&self, other: &Self) -> bool {
        match (&self.source, &other.source) {
            (Some(a), Some(b)) => reply::same_original(b, a),
            (a, b) => a == b,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum DraftCommand {
    Open(ConversationId, ItemId),
    Save(Draft, Option<Version>),
    Discard(Version),
    /// Submit a saved draft with the user's chosen sensitivity label GUID
    /// (validated against the mailbox's loaded `LabelPolicy`).
    Send(SavedDraft, Option<String>),
    CheckSent(Version),
}

impl std::fmt::Debug for DraftCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DraftCommand")
    }
}

pub enum DraftResult {
    Opened(SavedDraft),
    Saved(SavedDraft),
    ReviewAttachments(SavedDraft),
    /// Nothing was written. The original is too large to keep its format.
    TextOnly,
    Discarded,
    Sent,
    Submitted,
    Uncertain,
    Rejected,
    LabelPolicyUnavailable,
    Conflict,
    Unavailable,
}

impl Startup {
    pub(crate) fn folder_for(&self, role: FolderRole) -> Result<&FolderId> {
        let mut ids = self
            .roles
            .iter()
            .filter_map(|(id, r)| (*r == role).then_some(id));
        let one = ids.next().ok_or(Error::Checkpoint)?;
        if ids.next().is_some() {
            return Err(Error::Checkpoint);
        }
        Ok(one)
    }
}

impl<T: Transport> Service<T> {
    pub(crate) fn inspect(&mut self, key: &ItemId) -> Result<Value> {
        let data = self.transport.compose(Operation::Inspect(key))?;
        Ok(wire_mail::inspected(&data, key)?.clone())
    }

    fn inspect_as(&mut self, key: &ItemId, formatted: bool) -> Result<Value> {
        if !formatted {
            return self.inspect(key);
        }
        let data = self.transport.compose(Operation::InspectFormatted(key))?;
        Ok(wire_mail::inspected(&data, key)?.clone())
    }

    pub(crate) fn read_draft(
        &mut self,
        key: &ItemId,
        folder: &FolderId,
        formatted: bool,
    ) -> Result<SavedDraft> {
        let item = self.inspect_as(key, formatted)?;
        wire_mail::draft(&item, folder, &self.identity.address, formatted)
    }

    pub(crate) fn current_draft(
        &mut self,
        known: &SavedDraft,
        folder: &FolderId,
    ) -> Result<SavedDraft> {
        self.unchanged_draft(&known.version, folder, known.draft.formatted)
    }

    fn unchanged_draft(
        &mut self,
        v: &Version,
        folder: &FolderId,
        formatted: bool,
    ) -> Result<SavedDraft> {
        let saved = self.read_draft(&v.item, folder, formatted)?;
        if &saved.version != v {
            return Err(Error::Checkpoint);
        }
        Ok(saved)
    }

    fn sent_copy(&mut self, version: &Version, sent: &FolderId) -> Result<bool> {
        // Immutable Id is requested on every operation. Some stores assign
        // a new ID on submission. Only follow an exact message ID in that case.
        match self.inspect(&version.item) {
            Ok(item) if wire_mail::located(&item, sent, false) => return Ok(true),
            Ok(_) | Err(Error::Protocol | Error::Checkpoint) => (),
            Err(e) => return Err(e),
        }
        let Some(message_id) = version.internet_id.as_ref() else {
            return Ok(false);
        };
        let data = self.optional(Read::Thread(&version.conversation, None))?;
        let messages = wire::thread(&data, &version.conversation, &[])?;
        Ok(messages.nodes.iter().any(|node| {
            node.message.as_str() == message_id
                && messages.items.iter().any(|item| {
                    node.items.contains(&item.id)
                        && item.folder.as_ref() == Some(sent)
                        && item.details.is_draft == Some(false)
                })
        }))
    }

    fn compose(&mut self, mail: &Mailbox, command: &DraftCommand) -> Result<DraftResult> {
        if mail.account() != &self.identity.account || mail.id() != &self.identity.mailbox {
            return Err(Error::Identity);
        }
        if self.capabilities.lists != Access::Verified {
            return Err(Error::ReadUnavailable);
        }
        let startup = self.checked_startup()?;
        let drafts = startup.folder_for(FolderRole::Drafts)?;
        let mut dispatched = false;
        let mut accepted = false;
        let outcome = (|| {
            match command {
                DraftCommand::Open(conversation, id) => {
                    if !mail.thread(conversation).is_some_and(|t| {
                        t.items().iter().any(|i| {
                            i.id == *id
                                && i.folder.as_ref() == Some(drafts)
                                && i.details.is_draft == Some(true)
                        })
                    }) {
                        return Err(Error::Checkpoint);
                    }
                    // Formatting from another program stays with the text editor.
                    let saved = match self.read_draft(id, drafts, true) {
                        Err(Error::Checkpoint) => self.read_draft(id, drafts, false)?,
                        result => result?,
                    };
                    if &saved.version.conversation != conversation {
                        return Err(Error::Checkpoint);
                    }
                    Ok(DraftResult::Opened(saved))
                }
                DraftCommand::Save(draft, previous) => {
                    draft.validate(false).map_err(|_| Error::Checkpoint)?;
                    let mut expected_files = Vec::new();
                    let mut created_key = None;
                    let mut before = None;
                    let key = if let Some(version) = previous {
                        let current = self.unchanged_draft(version, drafts, draft.formatted)?;
                        let html = current.with_text(draft)?;
                        expected_files = current.attachments.clone();
                        before = Some(current);
                        dispatched = true;
                        let data = self.transport.compose(Operation::Update(
                            draft,
                            version,
                            html.as_deref(),
                        ))?;
                        let id = wire_mail::saved_id(&data, "UpdateItem")?;
                        if id != version.item {
                            return Err(Error::Protocol);
                        }
                        id
                    } else {
                        let source = if let Some((_, id)) = &draft.reference {
                            let item = self.inspect_as(id, draft.formatted)?;
                            let v = wire_mail::version(&item)?;
                            if item["IsDraft"] != false
                                || !mail.thread(&v.conversation).is_some_and(|t| {
                                    t.items().iter().any(|i| {
                                        i.id == *id
                                            && i.folder.as_ref().is_some_and(|f| {
                                                wire_mail::located(&item, f, false)
                                            })
                                    })
                                })
                            {
                                return Err(Error::Checkpoint);
                            }
                            if draft.formatted
                                && (item["Body"]["BodyType"] != "HTML"
                                    || item["Body"]["IsTruncated"] == true
                                    || item["Body"]["Value"]
                                        .as_str()
                                        .is_none_or(|html| html.len() > reply::MAX_ORIGINAL))
                            {
                                return Ok(DraftResult::TextOnly);
                            }
                            Some(v)
                        } else {
                            None
                        };
                        dispatched = true;
                        let data = self.transport.compose(Operation::Create(
                            draft,
                            drafts,
                            source.as_ref().map(|v| v.change_key.as_str()),
                        ))?;
                        let id = wire_mail::saved_id(&data, "CreateItem")?;
                        created_key = wire_mail::result(&data, "CreateItem")?["Items"][0]["ItemId"]
                            ["ChangeKey"]
                            .as_str()
                            .map(String::from);
                        id
                    };
                    let mut saved = self.read_draft(&key, drafts, draft.formatted)?;
                    let response = previous.is_none() && draft.reference.is_some();
                    if response && created_key.as_ref() != Some(&saved.version.change_key) {
                        return Err(Error::Checkpoint);
                    }
                    if let Some(source) = saved.source.as_deref().filter(|_| response)
                        && !reply::has_original(source)
                    {
                        return Err(Error::Checkpoint);
                    }
                    // A smart response may inherit inline or regular files.
                    // Surface them for explicit removal without a cascade of writes.
                    let inherited = response && !saved.attachments.is_empty();
                    // Pictures inside a kept original belong to it.
                    let review = response
                        && saved
                            .attachments
                            .iter()
                            .any(|file| !(draft.formatted && file.inline));
                    if inherited {
                        expected_files = saved.attachments.clone();
                    }
                    if saved.attachments != expected_files {
                        return Err(Error::Checkpoint);
                    }
                    // Smart responses may append extra history. Restore exactly
                    // the editor's reviewed text and explicit recipients.
                    if response && !same_content(draft, &saved.draft) {
                        let html = saved.with_text(draft)?;
                        let data = self.transport.compose(Operation::Update(
                            draft,
                            &saved.version,
                            html.as_deref(),
                        ))?;
                        if wire_mail::saved_id(&data, "UpdateItem")? != key {
                            return Err(Error::Protocol);
                        }
                        before = Some(saved);
                        saved = self.read_draft(&key, drafts, draft.formatted)?;
                    }
                    if !same_content(draft, &saved.draft)
                        || saved.attachments != expected_files
                        || before.is_some_and(|before| !saved.same_original(&before))
                    {
                        return Err(Error::Checkpoint);
                    }
                    Ok(if review {
                        DraftResult::ReviewAttachments(saved)
                    } else {
                        DraftResult::Saved(saved)
                    })
                }
                DraftCommand::Discard(v) => {
                    let item = self.inspect(&v.item)?;
                    if wire_mail::version(&item)? != *v || !wire_mail::located(&item, drafts, true)
                    {
                        return Err(Error::Checkpoint);
                    }
                    dispatched = true;
                    let data = self.transport.compose(Operation::Discard(v))?;
                    wire_mail::result(&data, "DeleteItem")?;
                    Ok(DraftResult::Discarded)
                }
                DraftCommand::Send(saved, label_id) => {
                    let Some(policy) = &self.label_policy else {
                        return Ok(DraftResult::LabelPolicyUnavailable);
                    };
                    let Ok(chosen) = policy.resolve(label_id.as_deref()) else {
                        return Ok(DraftResult::LabelPolicyUnavailable);
                    };
                    let chosen = chosen.cloned();
                    let tenant_id = policy.tenant_id.clone();
                    let v = &saved.version;
                    saved.draft.validate(true).map_err(|_| Error::Checkpoint)?;
                    let sent = startup.folder_for(FolderRole::Sent)?;
                    if self.current_draft(saved, drafts)? != *saved {
                        return Err(Error::Checkpoint);
                    }
                    let set_date = jiff::Timestamp::now()
                        .strftime("%Y-%m-%dT%H:%M:%S.000Z")
                        .to_string();
                    dispatched = true;
                    let response = self
                        .transport
                        .compose(Operation::Send(
                            &saved.draft,
                            v,
                            sent,
                            chosen
                                .as_ref()
                                .map(|label| (label, tenant_id.as_str(), set_date.as_str())),
                        ))
                        .and_then(|data| {
                            wire_mail::result(&data, "UpdateItem")?;
                            Ok(())
                        });
                    match response {
                        Ok(()) => accepted = true,
                        Err(Error::Http(400) | Error::Http(413)) => {
                            return Ok(DraftResult::Rejected);
                        }
                        Err(
                            Error::Offline
                            | Error::Protocol
                            | Error::Http(_)
                            | Error::WriteUnconfirmed,
                        ) => (),
                        Err(e) => return Err(e),
                    }
                    if self.sent_copy(v, sent)? {
                        Ok(DraftResult::Sent)
                    } else if accepted {
                        Ok(DraftResult::Submitted)
                    } else {
                        Ok(DraftResult::Uncertain)
                    }
                }
                DraftCommand::CheckSent(v) => Ok(
                    if self.sent_copy(v, startup.folder_for(FolderRole::Sent)?)? {
                        DraftResult::Sent
                    } else {
                        DraftResult::Uncertain
                    },
                ),
            }
        })();
        let result = match outcome {
            Ok(result) => result,
            Err(
                e @ (Error::Protocol
                | Error::Checkpoint
                | Error::Offline
                | Error::ReadUnavailable
                | Error::Http(_)
                | Error::WriteUnconfirmed),
            ) => {
                if accepted {
                    DraftResult::Submitted
                } else if dispatched {
                    DraftResult::Uncertain
                } else if e == Error::Checkpoint {
                    DraftResult::Conflict
                } else {
                    DraftResult::Unavailable
                }
            }
            Err(e) => return Err(e),
        };
        self.verify()?;
        Ok(result)
    }
}

fn same_content(a: &Draft, b: &Draft) -> bool {
    a.subject == b.subject
        && a.vote == b.vote
        && a.formatted == b.formatted
        && if a.formatted {
            reply::markup(&a.body, &a.looks) == reply::markup(&b.body, &b.looks)
                && reply::same_signature(a.signature.as_deref(), b.signature.as_deref())
        } else {
            a.body.trim_end_matches(['\r', '\n']) == b.body.trim_end_matches(['\r', '\n'])
        }
        && a.validate(false) == b.validate(false)
}

impl Session {
    pub fn compose(&mut self, mail: &Mailbox, command: &DraftCommand) -> Result<DraftResult> {
        self.service.compose(mail, command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{page, single, startup};
    use serde_json::json;
    struct Mail {
        replies: std::collections::VecDeque<Result<Value>>,
        writes: Vec<Value>,
        policy: Option<Value>,
    }

    fn policy_json(mandatory: bool) -> Value {
        json!({
            "value": [
                {
                    "Id": "11111111-1111-1111-1111-111111111111",
                    "Name": "Internal",
                    "DisplayName_Fallback": "Internal",
                    "IsParentLabel": false,
                    "ApplicableTo": "Email, File",
                    "Setting_enabled": "true",
                    "Setting_order": "1",
                    "PolicySetting_mandatory": if mandatory { "true" } else { "false" },
                    "PolicySetting_default": "true",
                    "PolicySetting_disablemandatoryinoutlook": "false"
                }
            ]
        })
    }

    impl Transport for Mail {
        fn read(&mut self, read: Read<'_>) -> Result<Value> {
            match read {
                Read::Startup => {
                    let mut s = startup();
                    let f = s["findFolders"]["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]
                        ["Folders"]
                        .as_array_mut()
                        .unwrap();
                    for role in ["drafts", "sentitems"] {
                        f.push(json!({"FolderId":{"Id":role},"DistinguishedFolderId":role,"FolderClass":"IPF.Note"}));
                    }
                    Ok(s)
                }
                Read::Page(..) => Ok(page()),
                _ => panic!("unexpected read"),
            }
        }
        fn compose(&mut self, op: Operation<'_>) -> Result<Value> {
            let request = op.request()?;
            if request["action"] != "GetItem" {
                self.writes.push(request["body"]["Body"].clone());
            }
            self.replies.pop_front().expect("unexpected dispatch")
        }
        fn label_policy(&mut self) -> Result<Option<Value>> {
            Ok(self.policy.clone())
        }
    }
    fn item(folder: &str, key: &str) -> Value {
        single(
            json!({"__type":"ItemInfoResponseMessage:#Exchange","Items":[{
                "__type":"Message:#Exchange","IsDraft":folder=="drafts","ItemId":{"Id":"D","ChangeKey":key},
                "ParentFolderId":{"Id":folder},"ConversationId":{"Id":"C"},
                "ToRecipients":[{"EmailAddress":"alex@example.invalid"}],"Subject":"draft",
                "Body":{"BodyType":"Text","Value":"body"}
            }]}),
        )
    }
    fn write(kind: &str) -> Value {
        single(
            json!({"__type":format!("{kind}ResponseMessage:#Exchange"),"Items":[{"ItemId":{"Id":"D"}}]}),
        )
    }
    fn edit() -> Draft {
        Draft {
            to: "alex@example.invalid".into(),
            subject: "draft".into(),
            body: "body".into(),
            ..Draft::default()
        }
    }
    #[test]
    fn save_updates_exact_version_and_ambiguous_delivery_only_checks_sent() {
        for folder in ["sentitems", "drafts"] {
            let fake = Mail {
                writes: vec![],
                policy: Some(policy_json(true)),
                replies: [
                    Ok(write("CreateItem")),
                    Ok(item("drafts", "one")),
                    Ok(item("drafts", "one")),
                    Ok(write("UpdateItem")),
                    Ok(item("drafts", "two")),
                    Ok(item("drafts", "two")),
                    Err(Error::Offline),
                    Ok(item(folder, "three")),
                    Ok(item("sentitems", "three")),
                ]
                .into(),
            };
            let (mut service, inbox) = Service::connect(fake).unwrap();
            let mut run = |command| service.compose(&inbox.mail, &command).unwrap();
            let DraftResult::Saved(first) = run(DraftCommand::Save(edit(), None)) else {
                panic!()
            };
            let DraftResult::Saved(next) = run(DraftCommand::Save(edit(), Some(first.version)))
            else {
                panic!()
            };
            let label = Some("11111111-1111-1111-1111-111111111111".into());
            let result = run(DraftCommand::Send(next.clone(), label));
            assert_eq!(matches!(result, DraftResult::Sent), folder == "sentitems");
            assert_eq!(matches!(result, DraftResult::Uncertain), folder == "drafts");
            assert!(matches!(
                run(DraftCommand::CheckSent(next.version)),
                DraftResult::Sent
            ));
            let w = &service.transport.writes;
            assert_eq!(w.len(), 3);
            assert_eq!(w[0]["MessageDisposition"], "SaveOnly");
            assert_eq!(w[1]["MessageDisposition"], "SaveOnly");
            assert_eq!(w[1]["ItemChanges"][0]["ItemId"]["ChangeKey"], "one");
            assert_eq!(w[2]["ItemChanges"][0]["ItemId"]["ChangeKey"], "two");
            assert_eq!(w[2]["MessageDisposition"], "SendAndSaveCopy");
            assert_eq!(w[2]["SendOnNotFoundError"], false);
            let updates = w[2]["ItemChanges"][0]["Updates"].as_array().unwrap();
            assert!(updates.iter().any(|u| {
                u["Path"]["PropertyName"] == "X-MS-Exchange-Organization-ModifySensitivityLabel"
            }));
            assert!(
                updates
                    .iter()
                    .any(|u| u["Path"]["PropertyName"] == "msip_labels")
            );
            assert!(
                updates
                    .iter()
                    .any(|u| u["Path"]["PropertyName"] == "InformationProtectionLabelId")
            );
        }
    }
    #[test]
    fn conflicting_draft_blocks_send_and_discard() {
        let fake = Mail {
            writes: vec![],
            policy: Some(policy_json(true)),
            replies: [Ok(item("drafts", "new")), Ok(item("drafts", "new"))].into(),
        };
        let (mut service, inbox) = Service::connect(fake).unwrap();
        let saved = wire_mail::draft(
            &item("drafts", "old")["Body"]["ResponseMessages"]["Items"][0]["Items"][0],
            &"drafts".parse().unwrap(),
            &inbox.address,
            false,
        )
        .unwrap();
        for command in [
            DraftCommand::Send(
                saved.clone(),
                Some("11111111-1111-1111-1111-111111111111".into()),
            ),
            DraftCommand::Discard(saved.version),
        ] {
            assert!(matches!(
                service.compose(&inbox.mail, &command),
                Ok(DraftResult::Conflict)
            ));
        }
        assert!(service.transport.writes.is_empty());
    }
    #[test]
    fn failed_draft_readback_is_uncertain_and_never_recreates() {
        let fake = Mail {
            writes: vec![],
            policy: Some(policy_json(true)),
            replies: [Ok(write("CreateItem")), Err(Error::Offline)].into(),
        };
        let (mut service, inbox) = Service::connect(fake).unwrap();
        let result = service
            .compose(&inbox.mail, &DraftCommand::Save(edit(), None))
            .unwrap();
        assert!(matches!(result, DraftResult::Uncertain));
        assert_eq!(service.transport.writes.len(), 1);
    }

    #[test]
    fn live_submission_requires_label_policy_support() {
        let saved = wire_mail::draft(
            &item("drafts", "old")["Body"]["ResponseMessages"]["Items"][0]["Items"][0],
            &"drafts".parse().unwrap(),
            "alex@example.invalid",
            false,
        )
        .unwrap();
        // Absent policy -> blocked without dispatching.
        let fake = Mail {
            writes: vec![],
            policy: None,
            replies: [].into(),
        };
        let (mut service, inbox) = Service::connect(fake).unwrap();
        assert!(inbox.label_policy.is_none());
        assert!(matches!(
            service.compose(
                &inbox.mail,
                &DraftCommand::Send(
                    saved.clone(),
                    Some("11111111-1111-1111-1111-111111111111".into())
                )
            ),
            Ok(DraftResult::LabelPolicyUnavailable)
        ));
        assert!(service.transport.writes.is_empty());

        // Mandatory policy with missing label -> blocked without dispatching.
        let fake2 = Mail {
            writes: vec![],
            policy: Some(policy_json(true)),
            replies: [].into(),
        };
        let (mut service2, inbox2) = Service::connect(fake2).unwrap();
        assert!(inbox2.label_policy.is_some());
        assert!(matches!(
            service2.compose(&inbox2.mail, &DraftCommand::Send(saved, None)),
            Ok(DraftResult::LabelPolicyUnavailable)
        ));
        assert!(service2.transport.writes.is_empty());
    }

    #[test]
    fn a_vote_is_stored_and_read_back_before_it_can_be_sent() {
        use outlook_core::compose::Response;
        let mut vote = edit();
        vote.reference = Some((Response::Reply, "D".parse().unwrap()));
        vote.vote = Some("不參加".into());
        let voted = |option: &str| {
            let mut value = item("drafts", "two");
            value["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ExtendedProperty"] = json!([{
                "ExtendedFieldURI":{"DistinguishedPropertySetId":"Common","PropertyId":34084},
                "Value":option}]);
            value
        };
        for (stored, accepted) in [("不參加", true), ("參加", false)] {
            let mut created = write("CreateItem");
            created["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ItemId"]["ChangeKey"] =
                json!("one");
            let fake = Mail {
                writes: vec![],
                policy: None,
                replies: [
                    Ok(item("inbox", "source")),
                    Ok(created),
                    Ok(item("drafts", "one")),
                    Ok(write("UpdateItem")),
                    Ok(voted(stored)),
                ]
                .into(),
            };
            let (mut service, mut inbox) = Service::connect(fake).unwrap();
            let source = wire::thread(
                &single(json!({"Conversation":{"ConversationId":{"Id":"C"},"ConversationNodes":[{
                    "InternetMessageId":"<poll>","Items":[{"__type":"Message:#Exchange","ItemId":{"Id":"D"},
                    "ParentFolderId":{"Id":"inbox"},"UniqueBody":{"BodyType":"Text","Value":"x"}}]}]}})),
                &"C".parse().unwrap(),
                &[],
            )
            .unwrap();
            inbox.mail.thread_mut("C".parse().unwrap()).apply(source);
            let result = service
                .compose(&inbox.mail, &DraftCommand::Save(vote.clone(), None))
                .unwrap();
            assert_eq!(
                matches!(&result, DraftResult::Saved(s) if s.draft.vote == vote.vote),
                accepted
            );
            assert_eq!(matches!(result, DraftResult::Uncertain), !accepted);
            let writes = &service.transport.writes;
            assert!(writes.iter().all(|w| w["MessageDisposition"] == "SaveOnly"));
            let updates = writes[1]["ItemChanges"][0]["Updates"].as_array().unwrap();
            let property = &updates.last().unwrap()["Item"]["ExtendedProperty"][0];
            assert_eq!(property["ExtendedFieldURI"]["PropertyId"], 34084);
            assert_eq!(property["Value"], "不參加");
        }
    }

    fn formatted(folder: &str, key: &str, html: &str) -> Value {
        let mut value = item(folder, key);
        let mail = &mut value["Body"]["ResponseMessages"]["Items"][0]["Items"][0];
        mail["Body"] = json!({"BodyType":"HTML","Value":html});
        if folder == "drafts" {
            mail["HasAttachments"] = json!(true);
            mail["Attachments"] = json!([{"__type":"FileAttachment:#Exchange","Name":"logo.png",
                "Size":9,"IsInline":true,"AttachmentId":{"Id":"logo"}}]);
        }
        value
    }

    fn with_source(inbox: &mut Inbox) {
        let source = wire::thread(
            &single(json!({"Conversation":{"ConversationId":{"Id":"C"},"ConversationNodes":[{
                "InternetMessageId":"<poll>","Items":[{"__type":"Message:#Exchange","ItemId":{"Id":"D"},
                "ParentFolderId":{"Id":"inbox"},"UniqueBody":{"BodyType":"Text","Value":"x"}}]}]}})),
            &"C".parse().unwrap(),
            &[],
        )
        .unwrap();
        inbox.mail.thread_mut("C".parse().unwrap()).apply(source);
    }

    fn created() -> Value {
        let mut value = write("CreateItem");
        value["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ItemId"]["ChangeKey"] =
            json!("one");
        value
    }

    fn reply_to_source(body: &str) -> Draft {
        Draft {
            reference: Some((outlook_core::compose::Response::Reply, "D".parse().unwrap())),
            formatted: true,
            body: body.into(),
            ..edit()
        }
    }

    #[test]
    fn a_new_message_stores_its_signature_and_can_drop_it() {
        let sign = "<div style=\"color:red\">Alex</div>";
        let page = |sign| {
            format!(
                "<html><body>{}</body></html>",
                reply::opening("body", &Default::default(), sign)
            )
        };
        let bare = |key: &str, html: &str| {
            let mut value = item("drafts", key);
            value["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["Body"] =
                json!({"BodyType":"HTML","Value":html});
            Ok(value)
        };
        let fake = Mail {
            writes: vec![],
            policy: None,
            replies: [
                Ok(created()),
                bare("one", &page(Some(sign))),
                bare("one", &page(Some(sign))),
                Ok(write("UpdateItem")),
                bare("two", &page(None)),
                bare("two", &page(None)),
                Ok(write("UpdateItem")),
                // A signature that was not stored is noticed.
                bare("three", &page(None)),
            ]
            .into(),
        };
        let (mut service, inbox) = Service::connect(fake).unwrap();
        let mut draft = Draft {
            formatted: true,
            signature: Some(sign.into()),
            ..edit()
        };
        let mut save = |draft: &Draft, version| {
            service
                .compose(&inbox.mail, &DraftCommand::Save(draft.clone(), version))
                .unwrap()
        };
        let DraftResult::Saved(first) = save(&draft, None) else {
            panic!()
        };
        assert!(first.original().is_none() && first.draft.signature.is_some());
        draft.signature = None;
        let DraftResult::Saved(next) = save(&draft, Some(first.version)) else {
            panic!()
        };
        draft.signature = Some(sign.into());
        assert!(matches!(
            save(&draft, Some(next.version)),
            DraftResult::Uncertain
        ));
        let writes = &service.transport.writes;
        let created = &writes[0]["Items"][0];
        assert_eq!(created["__type"], "Message:#Exchange");
        assert_eq!(created["Body"]["BodyType"], "HTML");
        assert!(created["Body"]["Value"].as_str().unwrap().contains(sign));
        let stored = |write: &Value| {
            let updates = write["ItemChanges"][0]["Updates"].as_array().unwrap();
            updates
                .iter()
                .find_map(|u| u["Item"]["Body"]["Value"].as_str())
                .unwrap()
                .to_owned()
        };
        assert_eq!(stored(&writes[1]), page(None));
        assert_eq!(stored(&writes[2]), page(Some(sign)));
    }

    const ORIGINAL: &str =
        "<hr><div>From: Mia</div><table><tr><td>7</td></tr></table><img src=\"cid:logo\">";

    fn stored(body: &str, original: &str) -> String {
        format!(
            "<html><body>{}{original}</body></html>",
            reply::opening(body, &Default::default(), None)
        )
    }

    #[test]
    fn a_formatted_reply_keeps_the_original_through_edits_and_sending() {
        let label = "11111111-1111-1111-1111-111111111111";
        let fake = Mail {
            writes: vec![],
            policy: Some(policy_json(true)),
            replies: [
                Ok(formatted("inbox", "source", ORIGINAL)),
                Ok(created()),
                Ok(formatted("drafts", "one", &stored("早安\n", ORIGINAL))),
                // Edit
                Ok(formatted("drafts", "one", &stored("早安", ORIGINAL))),
                Ok(write("UpdateItem")),
                Ok(formatted("drafts", "two", &stored("午安 <Mia>", ORIGINAL))),
                // Send
                Ok(formatted("drafts", "two", &stored("午安 <Mia>", ORIGINAL))),
                Ok(write("UpdateItem")),
                Ok(item("sentitems", "three")),
            ]
            .into(),
        };
        let (mut service, mut inbox) = Service::connect(fake).unwrap();
        with_source(&mut inbox);
        let mut run = |command| service.compose(&inbox.mail, &command).unwrap();
        let DraftResult::Saved(first) = run(DraftCommand::Save(reply_to_source("早安\n"), None))
        else {
            panic!("an inline picture of the original needs no review")
        };
        assert!(first.original().unwrap().contains(ORIGINAL));
        assert!(!first.original().unwrap().contains("早安"));
        let next = reply_to_source("午安 <Mia>");
        let DraftResult::Saved(next) = run(DraftCommand::Save(next, Some(first.version))) else {
            panic!()
        };
        assert_eq!(next.draft.body, "午安 <Mia>");
        assert!(matches!(
            run(DraftCommand::Send(next, Some(label.into()))),
            DraftResult::Sent
        ));
        let w = &service.transport.writes;
        assert_eq!(w.len(), 3);
        assert_eq!(w[0]["MessageDisposition"], "SaveOnly");
        assert_eq!(w[0]["Items"][0]["NewBodyContent"]["BodyType"], "HTML");
        assert!(w[0]["Items"][0]["Body"].is_null());
        let body = |w: &Value| {
            w["ItemChanges"][0]["Updates"]
                .as_array()
                .unwrap()
                .iter()
                .find(|u| u["Path"]["FieldURI"] == "Body")
                .map(|u| u["Item"]["Body"].clone())
        };
        assert_eq!(
            body(&w[1]).unwrap(),
            json!({"BodyType":"HTML","Value":stored("午安 <Mia>", ORIGINAL)})
        );
        // Sending submits what was reviewed instead of writing a body again.
        assert_eq!(w[2]["MessageDisposition"], "SendAndSaveCopy");
        assert_eq!(body(&w[2]), None);
    }

    #[test]
    fn a_changed_or_missing_original_blocks_the_draft() {
        for (after, accepted) in [
            (stored("new", ORIGINAL), true),
            (stored("new", &ORIGINAL.replace(">7<", ">8<")), false),
            (stored("new", ""), false),
            (stored("other", ORIGINAL), false),
        ] {
            let fake = Mail {
                writes: vec![],
                policy: None,
                replies: [
                    Ok(formatted("inbox", "source", ORIGINAL)),
                    Ok(created()),
                    Ok(formatted("drafts", "one", &stored("old", ORIGINAL))),
                    Ok(write("UpdateItem")),
                    Ok(formatted("drafts", "two", &after)),
                ]
                .into(),
            };
            let (mut service, mut inbox) = Service::connect(fake).unwrap();
            with_source(&mut inbox);
            let result = service
                .compose(
                    &inbox.mail,
                    &DraftCommand::Save(reply_to_source("new"), None),
                )
                .unwrap();
            assert_eq!(matches!(result, DraftResult::Saved(_)), accepted);
            assert_eq!(matches!(result, DraftResult::Uncertain), !accepted);
        }
    }

    #[test]
    fn an_original_too_large_to_keep_writes_nothing() {
        let large = "x".repeat(reply::MAX_ORIGINAL + 1);
        let fake = Mail {
            writes: vec![],
            policy: None,
            replies: [Ok(formatted("inbox", "source", &large))].into(),
        };
        let (mut service, mut inbox) = Service::connect(fake).unwrap();
        with_source(&mut inbox);
        let result = service
            .compose(
                &inbox.mail,
                &DraftCommand::Save(reply_to_source("hi"), None),
            )
            .unwrap();
        assert!(matches!(result, DraftResult::TextOnly));
        assert!(service.transport.writes.is_empty());
    }

    #[test]
    fn response_creation_keeps_source_and_never_sends() {
        use outlook_core::compose::Response;
        for (kind, tag) in [
            (Response::Reply, "ReplyToItem"),
            (Response::ReplyAll, "ReplyAllToItem"),
            (Response::Forward, "ForwardItem"),
        ] {
            let mut draft = edit();
            draft.reference = Some((kind, "Message".parse().unwrap()));
            let request = Operation::Create(&draft, &"d".parse().unwrap(), Some("v"))
                .request()
                .unwrap();
            let b = &request["body"]["Body"];
            assert_eq!(b["MessageDisposition"], "SaveOnly");
            assert_eq!(b["Items"][0]["__type"], format!("{tag}:#Exchange"));
            assert_eq!(b["Items"][0]["ReferenceItemId"]["ChangeKey"], "v");
            assert!(b["Items"][0]["Attachments"].is_null());
            assert_eq!(b["SuppressMarkAsReadOnReplyOrForward"], true);
        }
    }
}
