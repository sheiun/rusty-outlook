//! Fixed compose operations. Only Send can request transport submission.
use super::*;
use crate::{SavedDraft, SensitivityLabel, Version};
use outlook_core::compose::{Draft, Response};

pub(crate) enum Operation<'a> {
    Inspect(&'a ItemId),
    /// The complete, unfiltered body, so that it can be written back.
    InspectFormatted(&'a ItemId),
    Create(&'a Draft, &'a FolderId, Option<&'a str>),
    /// Formatted drafts supply the complete body to store.
    Update(&'a Draft, &'a Version, Option<&'a str>),
    Send(
        &'a Draft,
        &'a Version,
        &'a FolderId,
        Option<(&'a SensitivityLabel, &'a str, &'a str)>,
    ),
    Discard(&'a Version),
    /// With `true`, the file is a picture placed in the text.
    Upload(&'a Version, &'a str, &'a [u8], bool),
    Remove(&'a outlook_core::AttachmentId),
    Download(&'a outlook_core::AttachmentId),
}

fn target(folder: &FolderId) -> Value {
    json!({"__type":"TargetFolderId:#Exchange",
        "BaseFolderId":{"__type":"FolderId:#Exchange","Id":folder.as_str()}})
}

fn item_id(id: &ItemId, key: &str) -> Value {
    json!({"__type":"ItemId:#Exchange","Id":id.as_str(),"ChangeKey":key})
}

/// PidLidVerbResponse. Exchange counts a vote by this property.
fn vote_property() -> Value {
    json!({"__type":"ExtendedPropertyUri:#Exchange","DistinguishedPropertySetId":"Common",
        "PropertyId":0x8524,"PropertyType":"String"})
}

fn vote(item: &Value) -> Option<String> {
    item["ExtendedProperty"].as_array()?.iter().find(|p| {
        p["ExtendedFieldURI"]["PropertyId"] == 0x8524
            && p["ExtendedFieldURI"]["DistinguishedPropertySetId"] == "Common"
    })?["Value"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(String::from)
}

fn fields(draft: &Draft, sending: bool, body: Option<Value>) -> Result<Value> {
    let addresses = draft.validate(sending).map_err(|_| Error::Checkpoint)?;
    let recipients = addresses.map(|group| {
        group.into_iter().map(|address|
        json!({"Name":address,"EmailAddress":address,"RoutingType":"SMTP","MailboxType":"OneOff"})
    ).collect::<Vec<_>>()
    });
    let mut fields = json!({
        "ToRecipients":recipients[0],"CcRecipients":recipients[1],"BccRecipients":recipients[2],
        "Subject":draft.subject,
        "IsDeliveryReceiptRequested":false,"IsReadReceiptRequested":false
    });
    if let Some(body) = body {
        fields["Body"] = body;
    }
    Ok(fields)
}

impl Operation<'_> {
    pub(crate) fn request(&self) -> Result<Value> {
        let (action, body) = match *self {
            Self::Inspect(item) | Self::InspectFormatted(item) => {
                let mut shape = item_shape();
                if matches!(self, Self::InspectFormatted(_)) {
                    shape["BodyType"] = json!("HTML");
                    shape["MaximumBodySize"] = json!(crate::html::MAX_FORMATTED);
                    for key in [
                        "FilterHtmlContent",
                        "BlockContentFromUnknownSenders",
                        "BlockExternalImagesIfSenderUntrusted",
                    ] {
                        shape[key] = json!(false);
                    }
                }
                shape["AdditionalProperties"] = json!(
                    [
                        "Body",
                        "Subject",
                        "ToRecipients",
                        "CcRecipients",
                        "BccRecipients",
                        "IsDraft",
                        "ItemParentId",
                        "ConversationId",
                        "InternetMessageId",
                        "HasAttachments",
                        "Attachments",
                        "IsSubmitted",
                        "ItemClass",
                        "From",
                        "ReplyTo"
                    ]
                    .map(|key| json!({"__type":"PropertyUri:#Exchange","FieldURI":key}))
                );
                shape["AdditionalProperties"]
                    .as_array_mut()
                    .unwrap()
                    .push(vote_property());
                (
                    "GetItem",
                    json!({"__type":"GetItemRequest:#Exchange","ItemShape":shape,
                    "ItemIds":[{"__type":"ItemId:#Exchange","Id":item.as_str()}]}),
                )
            }
            Self::Create(draft, drafts, source_key) => {
                let body = if draft.formatted {
                    json!({"BodyType":"HTML","Value":crate::reply::opening(
                        &draft.body, &draft.looks, draft.signature.as_deref())})
                } else {
                    json!({"BodyType":"Text","Value":draft.body})
                };
                let mut message = fields(draft, false, Some(body))?;
                message["__type"] = json!("Message:#Exchange");
                if let Some((kind, id)) = &draft.reference {
                    message["ReferenceItemId"] = item_id(id, source_key.ok_or(Error::Checkpoint)?);
                    message["__type"] = json!(match kind {
                        Response::Reply => "ReplyToItem:#Exchange",
                        Response::ReplyAll => "ReplyAllToItem:#Exchange",
                        Response::Forward => "ForwardItem:#Exchange",
                    });
                    // A plain-text body already contains the quote. Above a formatted
                    // one the server adds it. Never request server-generated
                    // recipients or copy an attachment list.
                    message["NewBodyContent"] = message["Body"].take();
                    message.as_object_mut().unwrap().remove("Body");
                }
                (
                    "CreateItem",
                    json!({"__type":"CreateItemRequest:#Exchange",
                    "Items":[message],"MessageDisposition":"SaveOnly","ComposeOperation":"newMail",
                    "SavedItemFolderId":target(drafts),"SendOnNotFoundError":false,
                    "ShouldSuppressReadReceipt":true,"SuppressMarkAsReadOnReplyOrForward":true,
                    "ItemShape":{"__type":"ItemResponseShape:#Exchange","BaseShape":"IdOnly"}}),
                )
            }
            Self::Update(draft, version, _) | Self::Send(draft, version, _, _) => {
                let sending = matches!(self, Self::Send(..));
                let body = match self {
                    Self::Update(_, _, Some(html)) => Some(json!({"BodyType":"HTML","Value":html})),
                    // The verified body is already stored. Sending leaves it alone.
                    _ if draft.formatted && sending => None,
                    _ if draft.formatted => return Err(Error::Checkpoint),
                    _ => Some(json!({"BodyType":"Text","Value":draft.body})),
                };
                let values = fields(draft, sending, body)?;
                let mut updates = values
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(field, value)| {
                        json!({"__type":"SetItemField:#Exchange",
                        "Path":{"__type":"PropertyUri:#Exchange","FieldURI":field},
                        "Item":{"__type":"Message:#Exchange",(field):value}})
                    })
                    .collect::<Vec<_>>();
                if let Some(option) = &draft.vote {
                    updates.push(crate::labels::extended_update(
                        vote_property(),
                        option.clone(),
                    ));
                }
                if let Self::Send(_, _, _, Some((label, tenant_id, set_date))) = self {
                    updates.extend(label.update_fields(tenant_id, set_date));
                }
                let mut body = json!({"__type":"UpdateItemRequest:#Exchange",
                    "ConflictResolution":"NeverOverwrite","ComposeOperation":"newMail",
                    "MessageDisposition":"SaveOnly","SendOnNotFoundError":false,
                    "SuppressReadReceipts":true,"PromoteInlineAttachments":false,
                    "ItemChanges":[{"__type":"ItemChange:#Exchange",
                        "ItemId":item_id(&version.item,&version.change_key),"Updates":updates}],
                    "ItemShape":{"__type":"ItemResponseShape:#Exchange","BaseShape":"IdOnly"}});
                if let Self::Send(_, _, sent, _) = self {
                    body["MessageDisposition"] = json!("SendAndSaveCopy");
                    body["SavedItemFolderId"] = target(sent);
                }
                ("UpdateItem", body)
            }
            Self::Upload(v, name, bytes, placed) => {
                use base64::prelude::*;
                let mut file = json!({"__type":"FileAttachment:#Exchange","Name":name,
                    "IsInline":placed,"Content":BASE64_STANDARD.encode(bytes)});
                if placed {
                    file["ContentId"] = json!(crate::reply::picture_id(name));
                }
                (
                    "CreateAttachment",
                    json!({"__type":"CreateAttachmentRequest:#Exchange",
                    "ParentItemId":item_id(&v.item,&v.change_key),
                    "Attachments":[file]}),
                )
            }
            Self::Remove(id) => (
                "DeleteAttachment",
                json!({"__type":"DeleteAttachmentRequest:#Exchange",
                "AttachmentIds":[{"__type":"AttachmentId:#Exchange","Id":id.as_str()}]}),
            ),
            Self::Download(id) => {
                let query = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("id", id.as_str())
                    .append_pair("isDownload", "true")
                    .finish();
                return Ok(
                    json!({"action":"GetFileAttachment","path":format!("/owa/service.svc/s/GetFileAttachment?{query}")}),
                );
            }
            Self::Discard(version) => (
                "DeleteItem",
                json!({"__type":"DeleteItemRequest:#Exchange",
                "DeleteType":"MoveToDeletedItems","SuppressReadReceipts":true,
                "ItemIds":[item_id(&version.item,&version.change_key)]}),
            ),
        };
        let mut request = service_request(action, "V2018_01_08", body);
        request["compose"] = json!(true);
        Ok(request)
    }
}

pub(crate) fn result<'a>(data: &'a Value, kind: &str) -> Result<&'a Value> {
    let msg = single(data)?;
    let common = matches!(kind, "GetItem" | "CreateItem")
        && msg["__type"] == "ItemInfoResponseMessage:#Exchange";
    let attachment =
        kind == "CreateAttachment" && msg["__type"] == "AttachmentInfoResponseMessage:#Exchange";
    if !common && !attachment && msg["__type"] != format!("{kind}ResponseMessage:#Exchange") {
        return Err(Error::Protocol);
    }
    Ok(msg)
}

pub(crate) fn saved_id(data: &Value, kind: &str) -> Result<ItemId> {
    let [item] = array(&result(data, kind)?["Items"])? else {
        return Err(Error::Protocol);
    };
    id(&item["ItemId"])
}

pub(crate) fn inspected<'a>(data: &'a Value, expected: &ItemId) -> Result<&'a Value> {
    let [item] = array(&result(data, "GetItem")?["Items"])? else {
        return Err(Error::Protocol);
    };
    if id::<ItemId>(&item["ItemId"])? != *expected
        || item["__type"] != "Message:#Exchange"
        || protected(item)
        || item["ItemClass"]
            .as_str()
            .is_some_and(|class| class != "IPM.Note")
    {
        return Err(Error::Checkpoint);
    }
    Ok(item)
}

pub(crate) fn version(item: &Value) -> Result<Version> {
    Ok(Version {
        item: id(&item["ItemId"])?,
        change_key: required(&item["ItemId"]["ChangeKey"])?.into(),
        conversation: id(&item["ConversationId"])?,
        internet_id: item["InternetMessageId"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(String::from),
    })
}

pub(crate) fn located(item: &Value, folder: &FolderId, draft: bool) -> bool {
    item["ParentFolderId"]["Id"] == folder.as_str() && item["IsDraft"] == draft
}

/// `formatted` drafts must contain the editor's block above the original.
pub(crate) fn draft(
    item: &Value,
    folder: &FolderId,
    own: &str,
    formatted: bool,
) -> Result<SavedDraft> {
    if !located(item, folder, true)
        || item["IsSubmitted"] == true
        || item["IsSendIndividually"] == true
        || (!item["From"].is_null()
            && !item["From"]["Mailbox"]["EmailAddress"]
                .as_str()
                .is_some_and(|a| a.eq_ignore_ascii_case(own)))
        || !item["ReplyTo"].as_array().is_none_or(Vec::is_empty)
    {
        return Err(Error::Checkpoint);
    }
    let addresses = |field: &str| -> Result<String> {
        if item[field].is_null() {
            return Ok(String::new());
        }
        array(&item[field])?
            .iter()
            .map(|r| {
                let r = r.get("Mailbox").unwrap_or(r);
                let a = required(&r["EmailAddress"])?;
                if !outlook_core::compose::suggestion(a) {
                    return Err(Error::Checkpoint);
                }
                Ok(a)
            })
            .collect::<Result<Vec<_>>>()
            .map(|a| a.join("; "))
    };
    let body = &item["Body"];
    if body["IsTruncated"] == true || body["BodyType"] != if formatted { "HTML" } else { "Text" } {
        return Err(Error::Checkpoint);
    }
    let value = body["Value"].as_str();
    let ((text, looks), source) = if formatted {
        let source = value.ok_or(Error::Checkpoint)?;
        (
            crate::reply::typed(source).ok_or(Error::Checkpoint)?,
            Some(source.to_owned()),
        )
    } else {
        let text = value.ok_or(Error::Protocol)?.replace("\r\n", "\n");
        ((text, Default::default()), None)
    };
    let draft = Draft {
        reference: None,
        to: addresses("ToRecipients")?,
        cc: addresses("CcRecipients")?,
        bcc: addresses("BccRecipients")?,
        subject: item["Subject"].as_str().unwrap_or_default().into(),
        body: text,
        looks,
        vote: vote(item),
        signature: source
            .as_deref()
            .and_then(crate::reply::signature)
            .map(Into::into),
        formatted,
    };
    draft.validate(false).map_err(|_| Error::Checkpoint)?;
    let attachments = super::details(item).attachments.unwrap_or_default();
    let mut ids = HashSet::new();
    if (item["HasAttachments"] == true && attachments.is_empty())
        || item["Attachments"]
            .as_array()
            .is_some_and(|a| a.len() != attachments.len())
        || attachments
            .iter()
            .any(|a| a.id.as_ref().is_none_or(|id| !ids.insert(id)))
    {
        return Err(Error::Checkpoint);
    }
    Ok(SavedDraft {
        version: version(item)?,
        draft,
        attachments,
        source,
    })
}
