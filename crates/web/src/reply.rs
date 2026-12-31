//! A response that keeps the original in its sender's format. Exchange builds
//! the quoted original. The editor owns one marked block above it, and every
//! later save replaces only the contents of that block.
use outlook_core::look::{self, Looks};
use scraper::{Html, Node};
use std::ops::Range;

const MARK: &str = "rusty-outlook-reply";
const SIGNATURE: &str = "rusty-outlook-signature";
const PICTURES: &str = "@rusty-outlook";
const TAGS: [(u8, &str); 4] = [
    (look::BOLD, "b"),
    (look::ITALIC, "i"),
    (look::UNDERLINE, "u"),
    (look::STRIKE, "s"),
];
/// Leaves room for the response and the header Exchange adds to the original.
pub(crate) const MAX_ORIGINAL: usize = crate::html::MAX_FORMATTED * 3 / 4;

/// The block a new response starts with.
pub(crate) fn opening(body: &str, looks: &Looks, signature: Option<&str>) -> String {
    let signature = signature.map(signed).unwrap_or_default();
    format!(
        "<div id=\"{MARK}\" style=\"font-family:Calibri,Microsoft JhengHei,PingFang TC,sans-serif;\
         font-size:11pt\">{}</div>{signature}<div><br></div>",
        markup(body, looks)
    )
}

fn signed(signature: &str) -> String {
    format!("<div id=\"{SIGNATURE}\"><div><br></div>{signature}</div>")
}

/// Typed text as inert markup. Runs of spaces survive as they were typed.
pub(crate) fn markup(body: &str, looks: &Looks) -> String {
    let mut result = String::with_capacity(body.len());
    let mut start = true;
    let mut open = 0;
    let change = |result: &mut String, open: &mut u8, next: u8| {
        if *open != next {
            for (_, tag) in TAGS.iter().rev().filter(|(look, _)| *open & look != 0) {
                result.push_str(&format!("</{tag}>"));
            }
            for (_, tag) in TAGS.iter().filter(|(look, _)| next & look != 0) {
                result.push_str(&format!("<{tag}>"));
            }
            *open = next;
        }
    };
    let body = body.trim_end_matches(['\n', '\r']);
    let mut runs = looks.runs().iter().peekable();
    let mut skip = 0;
    // Line breaks and tabs keep the offsets that formatting refers to.
    let mut chars = body
        .char_indices()
        .filter(|(i, c)| *c != '\r' || !body[i + 1..].starts_with('\n'))
        .flat_map(|(i, c)| {
            let (c, count) = if c == '\t' { (' ', 4) } else { (c, 1) };
            std::iter::repeat_n((i, c), count)
        })
        .peekable();
    while let Some((at, c)) = chars.next() {
        if at < skip {
            continue;
        }
        while runs.next_if(|run| run.range.end <= at).is_some() {}
        let run = runs.peek().filter(|run| run.range.start <= at);
        if let Some(run) = run
            && run.look & look::PICTURE != 0
            && run.range.start == at
            && let Some(name) = body.get(run.range.clone()).and_then(look::picture_name)
        {
            change(&mut result, &mut open, 0);
            result.push_str(&format!("<img src=\"cid:{}\" alt=\"\">", picture_id(name)));
            skip = run.range.end;
            start = false;
            continue;
        }
        change(
            &mut result,
            &mut open,
            run.map_or(0, |run| run.look & !look::PICTURE),
        );
        let mut space = false;
        match c {
            '\n' => result.push_str("<br>"),
            ' ' | '\u{a0}' if start || matches!(chars.peek(), None | Some((_, '\n'))) => {
                result.push_str("&nbsp;");
            }
            ' ' | '\u{a0}' => {
                result.push(' ');
                space = true;
            }
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            c if c.is_control() => continue,
            c => result.push(c),
        }
        // A space after a line start or another space would collapse.
        start = space || c == '\n';
    }
    change(&mut result, &mut open, 0);
    result
}

/// The content ID that ties a pasted picture to its place in the text.
pub(crate) fn picture_id(name: &str) -> String {
    format!("{name}{PICTURES}")
}

fn picture(tag: &str) -> Option<String> {
    let page = Html::parse_fragment(tag);
    let source = page
        .tree
        .values()
        .filter_map(Node::as_element)
        .find(|e| e.name() == "img")?
        .attr("src")?;
    let name = source.strip_prefix("cid:")?.strip_suffix(PICTURES)?;
    look::pasted_picture(name).then(|| format!("[{name}]"))
}

fn look_of(tag: &str) -> Option<u8> {
    Some(match tag.to_ascii_lowercase().as_str() {
        "b" | "strong" => look::BOLD,
        "i" | "em" => look::ITALIC,
        "u" | "ins" => look::UNDERLINE,
        "s" | "strike" | "del" => look::STRIKE,
        _ => return None,
    })
}

enum Token<'a> {
    Text(&'a str),
    Open(&'a str, &'a str),
    Close(&'a str),
    Other,
}

/// The next piece of markup and where it ends.
fn token(source: &str, at: usize) -> Option<(Token<'_>, usize)> {
    let rest = source.get(at..).filter(|rest| !rest.is_empty())?;
    let tag = |rest: &str| {
        rest.strip_prefix('<').is_some_and(|rest| {
            rest.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'))
        })
    };
    if !tag(rest) {
        let end = rest
            .char_indices()
            .skip(1)
            .find(|(i, c)| *c == '<' && tag(&rest[*i..]))
            .map_or(rest.len(), |(i, _)| i);
        return Some((Token::Text(&rest[..end]), at + end));
    }
    if rest.starts_with("<!--") {
        return Some((Token::Other, at + rest.find("-->")? + 3));
    }
    let mut quote = None;
    let end = rest.char_indices().find_map(|(i, c)| {
        match (quote, c) {
            (Some(open), c) if open == c => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return Some(i),
            _ => (),
        }
        None
    })?;
    let inner = &rest[1..end];
    let closing = inner.starts_with('/');
    let inner = inner.trim_start_matches('/');
    let name = inner
        .find(|c: char| !c.is_ascii_alphanumeric())
        .map_or(inner, |i| &inner[..i]);
    if closing {
        return Some((Token::Close(name), at + end + 1));
    }
    if ["style", "title", "script"]
        .iter()
        .any(|raw| name.eq_ignore_ascii_case(raw))
    {
        let close = format!("</{}", name.to_ascii_lowercase());
        let found = rest.to_ascii_lowercase().find(&close)?;
        return Some((Token::Other, at + found + rest[found..].find('>')? + 1));
    }
    Some((Token::Open(name, &inner[name.len()..]), at + end + 1))
}

/// Where the marked block's contents are. Nothing visible may come before it,
/// so a block inside the quoted original is never taken for the response.
pub(crate) fn locate(source: &str) -> Option<Range<usize>> {
    let mut at = 0;
    let start = loop {
        let (next, end) = token(source, at)?;
        match next {
            Token::Text(text) if !text.trim_start_matches('\u{feff}').trim().is_empty() => {
                return None;
            }
            Token::Open(name, rest) if name.eq_ignore_ascii_case("div") && marked(rest, MARK) => {
                break end;
            }
            Token::Open(name, _)
                if !["html", "head", "body", "meta", "div"]
                    .iter()
                    .any(|n| name.eq_ignore_ascii_case(n)) =>
            {
                return None;
            }
            _ => at = end,
        }
    };
    Some(start..close(source, start)?)
}

/// Where the end tag of a `div` is, from the start of its contents.
fn close(source: &str, mut at: usize) -> Option<usize> {
    let mut depth = 1;
    loop {
        let (next, end) = token(source, at)?;
        match next {
            Token::Open(name, _) if name.eq_ignore_ascii_case("div") => depth += 1,
            Token::Close(name) if name.eq_ignore_ascii_case("div") => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => (),
        }
        at = end;
    }
}

fn marked(attributes: &str, mark: &str) -> bool {
    [
        format!("id=\"{mark}\""),
        format!("id='{mark}'"),
        format!("id={mark}"),
    ]
    .iter()
    .any(|id| {
        attributes.match_indices(id.as_str()).any(|(i, _)| {
            attributes[..i].ends_with(|c: char| c.is_ascii_whitespace())
                && attributes[i + id.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_ascii_whitespace() || c == '/')
        })
    })
}

/// The typed text, unless another program put more than text into the block.
pub(crate) fn typed(source: &str) -> Option<(String, Looks)> {
    let inner = &source[locate(source)?];
    let mut text = String::new();
    let mut looks = Looks::default();
    let mut open = Vec::new();
    let mut at = 0;
    while let Some((next, end)) = token(inner, at) {
        let start = text.len();
        let mut look = open.iter().fold(0, |all, look| all | look);
        match next {
            Token::Text(value) => {
                let value = Html::parse_fragment(value)
                    .tree
                    .values()
                    .filter_map(Node::as_text)
                    .map(|t| t.to_string())
                    .collect::<String>();
                text.push_str(&value.replace('\u{a0}', " ").replace(['\r', '\n'], ""));
            }
            Token::Open(name, _) if name.eq_ignore_ascii_case("br") => text.push('\n'),
            Token::Open(name, _) if name.eq_ignore_ascii_case("img") => {
                text.push_str(&picture(&inner[at..end])?);
                look = look::PICTURE;
            }
            Token::Open(name, _) => open.push(look_of(name)?),
            Token::Close(name) => {
                let closed = look_of(name)?;
                let last = open.iter().rposition(|look| *look == closed)?;
                open.remove(last);
            }
            Token::Other => return None,
        }
        looks.push(start..text.len(), look);
        at = end;
    }
    (at == inner.len()).then_some((text, looks))
}

/// The end of the typed block, including its end tag.
fn after(source: &str) -> Option<usize> {
    Some(token(source, locate(source)?.end)?.1)
}

/// The signature element directly below the typed text, and its contents.
/// One inside the quoted original has visible content before it.
fn placed(source: &str) -> Option<(Range<usize>, Range<usize>)> {
    let mut at = after(source)?;
    loop {
        let (next, end) = token(source, at)?;
        match next {
            Token::Open(name, rest)
                if name.eq_ignore_ascii_case("div") && marked(rest, SIGNATURE) =>
            {
                let inner = end..close(source, end)?;
                return Some((at..token(source, inner.end)?.1, inner));
            }
            Token::Open(name, _) if !["div", "br"].iter().any(|n| name.eq_ignore_ascii_case(n)) => {
                return None;
            }
            Token::Text(text) if !text.replace("&nbsp;", " ").trim().is_empty() => return None,
            _ => at = end,
        }
    }
}

pub(crate) fn signature(source: &str) -> Option<&str> {
    placed(source).map(|(_, inner)| &source[inner])
}

/// The same message with another signature, or without one.
pub(crate) fn sign(source: &str, signature: Option<&str>) -> Option<String> {
    let range = match placed(source) {
        Some((outer, _)) => outer,
        None => {
            let end = after(source)?;
            end..end
        }
    };
    let signature = signature.map(signed).unwrap_or_default();
    Some(format!(
        "{}{signature}{}",
        &source[..range.start],
        &source[range.end..]
    ))
}

/// Exchange may tidy a signature, but its text and pictures must stay.
pub(crate) fn same_signature(a: Option<&str>, b: Option<&str>) -> bool {
    a == b || a.zip(b).is_some_and(|(a, b)| contents(a) == contents(b))
}

/// The same message with other typed text. Everything else stays untouched.
pub(crate) fn replace(source: &str, body: &str, looks: &Looks) -> Option<String> {
    let range = locate(source)?;
    let mut result = String::with_capacity(source.len() + body.len());
    result.push_str(&source[..range.start]);
    result.push_str(&markup(body, looks));
    result.push_str(&source[range.end..]);
    Some(result)
}

/// Everything a recipient reads below the response, without layout.
fn original(source: &str) -> Option<(String, Vec<String>)> {
    let start = match placed(source) {
        Some((outer, _)) => outer.end,
        None => after(source)?,
    };
    Some(contents(&source[start..]))
}

/// Text without spaces, and embedded pictures.
fn contents(rest: &str) -> (String, Vec<String>) {
    let text = Html::parse_document(rest)
        .tree
        .nodes()
        .filter(|node| {
            !node
                .parent()
                .and_then(|p| p.value().as_element())
                .is_some_and(|e| matches!(e.name(), "style" | "script" | "title"))
        })
        .filter_map(|node| node.value().as_text())
        .flat_map(|t| t.chars().filter(|c| !c.is_whitespace()).collect::<Vec<_>>())
        .collect();
    (text, crate::html::embedded(rest))
}

pub(crate) fn has_original(source: &str) -> bool {
    original(source).is_some_and(|(text, _)| !text.is_empty())
}

/// Exchange may tidy markup. Text and embedded pictures must not change.
pub(crate) fn same_original(before: &str, after: &str) -> bool {
    before == after
        || original(before).is_some_and(|before| original(after).is_some_and(|a| a == before))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(source: &str) -> Option<String> {
        typed(source).map(|(text, _)| text)
    }

    fn message(block: &str) -> String {
        format!(
            "<html><head><meta charset=\"utf-8\"><style>p > b {{}}</style></head><body dir=\"ltr\">\
             {block}<hr><div id=\"divRplyFwdMsg\"><b>From:</b> Mia</div>\
             <table><tr><td>參加</td></tr></table><img src=\"cid:a@b\"></body></html>"
        )
    }

    #[test]
    fn typed_text_survives_and_never_becomes_markup() {
        for body in [
            "",
            "早安 Mia，\n\n  兩格  中間\n<b>&amp; \"x\"</b> a<b 1 < 2",
            "- a\n- b & c",
            " x ",
        ] {
            let source = message(&opening(body, &Looks::default(), None));
            assert_eq!(words(&source).as_deref(), Some(body));
            assert!(has_original(&source));
            assert!(
                !markup(body, &Looks::default())
                    .replace("<br>", "")
                    .contains('<')
            );
        }
        assert_eq!(
            markup("a\tb\u{7}\r\nc\n\n", &Looks::default()),
            "a &nbsp; &nbsp;b<br>c"
        );
    }

    #[test]
    fn replacing_the_text_keeps_the_rest_byte_for_byte() {
        let source = message(&opening("one", &Looks::default(), None));
        let next = replace(&source, "two\n</div>", &Looks::default()).unwrap();
        assert_eq!(words(&next).as_deref(), Some("two\n</div>"));
        let (before, after) = (locate(&source).unwrap(), locate(&next).unwrap());
        assert_eq!(source[..before.start], next[..after.start]);
        assert_eq!(source[before.end..], next[after.end..]);
        assert!(same_original(&source, &next));
        assert!(same_original(
            &source,
            &next.replace("<table>", "<table >\n")
        ));
        assert!(!same_original(&source, &next.replace("參加", "不參加")));
        assert!(!same_original(&source, &next.replace("cid:a@b", "cid:c@d")));
    }

    #[test]
    fn a_signature_changes_without_touching_text_or_original() {
        let plain = message(&opening("hi", &Looks::default(), None));
        let sign = "<div style=\"color:red\">Alex<div>Lab</div></div>";
        let source = message(&opening("hi", &Looks::default(), Some(sign)));
        assert!(same_signature(signature(&source), Some(sign)));
        assert_eq!(signature(&plain), None);
        assert!(!same_signature(signature(&plain), Some(sign)));
        assert_eq!(words(&source).as_deref(), Some("hi"));
        assert!(same_original(&plain, &source));
        assert!(!same_original(&source, &source.replace("參加", "")));
        // Turning it off and on again adds nothing else.
        assert_eq!(sign_text(&source, None), plain);
        assert_eq!(sign_text(&plain, Some(sign)), source);
        assert_eq!(sign_text(&source, Some(sign)), source);
        let next = replace(&source, "bye", &Looks::default()).unwrap();
        assert!(same_signature(signature(&next), Some(sign)));
        // The signature alone is not an original.
        let new = format!(
            "<body>{}</body>",
            opening("hi", &Looks::default(), Some(sign))
        );
        assert!(!has_original(&new) && has_original(&source));
        // One in an earlier message belongs to that message.
        let older = opening("sent before", &Looks::default(), Some(sign));
        let quoted = message(&format!(
            "{}<hr>{older}",
            opening("new", &Looks::default(), None)
        ));
        assert_eq!(signature(&quoted), None);
    }

    fn sign_text(source: &str, signature: Option<&str>) -> String {
        sign(source, signature).unwrap()
    }

    #[test]
    fn a_block_from_an_earlier_response_is_not_the_editors() {
        let older = opening("sent before", &Looks::default(), None);
        assert_eq!(locate(&message(&format!("<div>Mine</div>{older}"))), None);
        assert_eq!(locate(&message(&format!("<div><br></div>{older}"))), None);
        assert_eq!(locate(&message(&format!("<hr>{older}"))), None);
        assert_eq!(locate(&message("<div>Mine</div>")), None);
        let both = message(&format!(
            "{}{older}",
            opening("new", &Looks::default(), None)
        ));
        assert_eq!(words(&both).as_deref(), Some("new"));
        // Formatting added in Outlook is not flattened by accident.
        let styled = opening("x", &Looks::default(), None).replace(">x<", "><div><b>x</b></div><");
        assert!(locate(&message(&styled)).is_some());
        assert_eq!(typed(&message(&styled)), None);
        assert_eq!(locate("<body><div id=\"rusty-outlook-reply\">open"), None);
    }

    #[test]
    fn formatting_and_pictures_survive_the_way_through_markup() {
        let body = "Hi  早安 b\n[picture-00ff.png] end [picture-1.png]\nlast ";
        let picture = body.find('[').unwrap();
        let mut looks = Looks::default();
        looks.set(2..body.len(), look::BOLD, true);
        looks.set(4..10, look::ITALIC | look::STRIKE, true);
        looks.replace(picture..picture + 18, 18, look::PICTURE);
        let source = message(&opening(body, &looks, None));
        assert_eq!(typed(&source), Some((body.into(), looks.clone())));
        assert!(source.contains("<img src=\"cid:picture-00ff.png@rusty-outlook\" alt=\"\">"));
        // Exchange may choose other names for the same formatting.
        let other = source
            .replace("<b>", "<STRONG>")
            .replace("</b>", "</STRONG>");
        assert_eq!(typed(&other), Some((body.into(), looks)));
        let mut wrong = Looks::default();
        wrong.push(0..5, look::PICTURE);
        assert_eq!(markup("<img>", &wrong), "&lt;img&gt;");
        for foreign in [
            "<img src=\"cid:a@b\">",
            "<img src=\"https://x.invalid/picture-00ff.png\">",
            "<span>x</span>",
            "x</b>",
        ] {
            let source = format!("<div id=\"{MARK}\">{foreign}</div>");
            assert_eq!(typed(&source), None, "{foreign}");
        }
    }
}
