//! The signatures Outlook keeps for the account. Read only, once per session.
use super::*;
use crate::{Error, Result};
use std::sync::Arc;

const LIMIT: usize = 64 * 1024;
const PATH: &str = "/ows/v1/OutlookCloudSettings/settings/";

#[derive(Clone, PartialEq, Eq)]
pub struct Signature {
    pub name: String,
    /// Balanced, inert markup. Absent if it needs pictures that are not on
    /// the web, since those would have to be uploaded with each message.
    pub html: Option<Arc<str>>,
    pub text: String,
}

/// The signature chosen in Outlook for each kind of message.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Signatures {
    pub new: Option<Arc<Signature>>,
    pub reply: Option<Arc<Signature>>,
}

/// Paths of the two reads. Names come from the first response.
pub(crate) fn defaults_path() -> String {
    format!("{PATH}?settingname=roaming_new_signature,roaming_reply_signature")
}

pub(crate) fn body_path(name: &str) -> String {
    let name: String = url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
    format!("{PATH}account?settingname={}", name.replace('+', "%20"))
}

pub(crate) fn allowed(path: &str) -> bool {
    path.starts_with(PATH)
}

fn default_name(data: &Value, setting: &str) -> Option<String> {
    data["value"].as_array()?.iter().find_map(|entry| {
        entry["name"]
            .as_str()
            .filter(|name| name.eq_ignore_ascii_case(setting))?;
        entry["value"]
            .as_str()
            .filter(|name| !name.trim().is_empty() && name.len() <= 512)
            .map(String::from)
    })
}

fn parse(data: &Value, name: &str) -> Option<Signature> {
    let part = |kind: &str| {
        data["value"].as_array()?.iter().find_map(|entry| {
            (entry["name"] == name
                && entry["parentSetting"]
                    .as_str()
                    .is_some_and(|p| p.eq_ignore_ascii_case("roaming_signature_list"))
                && entry["secondaryKey"]
                    .as_str()
                    .is_some_and(|k| k.eq_ignore_ascii_case(kind)))
            .then(|| entry["value"].as_str().filter(|v| v.len() <= LIMIT))?
        })
    };
    let source = part("htm");
    let text = part("txt")
        .map(|text| text.replace("\r\n", "\n"))
        .or_else(|| source.and_then(html::plain))
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty() && !text.contains('\0'));
    let html = source.and_then(html::inert).map(Arc::from);
    if html.is_none() && text.is_none() {
        return None;
    }
    Some(Signature {
        name: name.to_owned(),
        html,
        text: text.unwrap_or_default(),
    })
}

impl<T: Transport> Service<T> {
    /// A missing signature never affects mail, so only cancelling is an error.
    pub(crate) fn signatures(&mut self) -> Result<Signatures> {
        let mut read = |path: String| match self.transport.signature(&path) {
            Err(Error::Cancelled) => Err(Error::Cancelled),
            result => Ok(result.ok()),
        };
        let Some(defaults) = read(defaults_path())? else {
            return Ok(Signatures::default());
        };
        let new = default_name(&defaults, "roaming_new_signature");
        let reply = default_name(&defaults, "roaming_reply_signature");
        let mut load = |name: &Option<String>| -> Result<Option<Arc<Signature>>> {
            let Some(name) = name else { return Ok(None) };
            Ok(read(body_path(name))?
                .and_then(|data| parse(&data, name))
                .map(Arc::new))
        };
        let first = load(&new)?;
        Ok(Signatures {
            reply: if reply == new {
                first.clone()
            } else {
                load(&reply)?
            },
            new: first,
        })
    }
}

impl Session {
    pub fn signatures(&mut self) -> Result<Signatures> {
        self.service.signatures()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Settings(Vec<String>, Value, Value);
    impl Transport for Settings {
        fn read(&mut self, _: Read<'_>) -> Result<Value> {
            Ok(crate::tests::startup())
        }
        fn signature(&mut self, path: &str) -> Result<Value> {
            assert!(allowed(path));
            self.0.push(path.to_owned());
            let data = if path.contains("/account?") {
                &self.2
            } else {
                &self.1
            };
            if data.is_null() {
                return Err(Error::Http(404));
            }
            Ok(json!({ "value": data }))
        }
    }

    fn load(defaults: Value, bodies: Value) -> (Signatures, Vec<String>) {
        let settings = Settings(vec![], defaults, bodies);
        let (identity, _) = crate::wire::startup(&crate::tests::startup())
            .unwrap()
            .into_inbox()
            .unwrap();
        let mut service = Service {
            transport: settings,
            identity,
            guarded_inbox: None,
            capabilities: Capabilities::default(),
            label_policy: None,
        };
        let result = service.signatures().unwrap();
        (result, service.transport.0)
    }

    fn body(kind: &str, value: &str) -> Value {
        json!({"name":"工作 a&b","parentSetting":"roaming_signature_list","secondaryKey":kind,"value":value})
    }

    #[test]
    fn one_signature_for_both_kinds_is_read_once() {
        let defaults = json!([
            {"name":"Roaming_New_Signature","value":"工作 a&b"},
            {"name":"Roaming_Reply_Signature","value":"工作 a&b"}]);
        let (found, paths) = load(
            defaults,
            json!([
                body("htm", "<div>Alex<script>x</script><b>Lab</div>"),
                body("txt", "Alex\r\nLab\r\n")
            ]),
        );
        assert_eq!(paths.len(), 2);
        assert!(paths[1].ends_with("settingname=%E5%B7%A5%E4%BD%9C%20a%26b"));
        let sign = found.new.unwrap();
        assert_eq!(sign.text, "Alex\nLab");
        assert_eq!(sign.html.as_deref(), Some("<div>Alex<b>Lab</b></div>"));
        assert!(found.reply == Some(sign));
    }

    #[test]
    fn missing_or_unusable_signatures_are_left_out() {
        assert!(load(Value::Null, Value::Null).0 == Signatures::default());
        assert!(load(json!([]), Value::Null).0 == Signatures::default());
        let reply = json!([{"name":"roaming_reply_signature","value":"工作 a&b"}]);
        assert!(load(reply.clone(), Value::Null).0 == Signatures::default());
        // A picture stored in the signature leaves its text.
        let picture = "<div>Alex<br>Lab<img src=\"data:image/png;base64,AA\"></div>";
        let (found, _) = load(reply, json!([body("htm", picture)]));
        assert!(found.new.is_none());
        let sign = found.reply.unwrap();
        assert!(sign.html.is_none());
        assert_eq!(sign.text, "Alex\nLab");
    }
}
