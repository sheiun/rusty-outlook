//! Plain text and display pages for the two authorized message body fields.
//! Nothing here loads a resource, resolves a URL or evaluates CSS.
use ego_tree::iter::Edge;
use scraper::{ElementRef, Html, Node, Selector, node::Element};
use std::collections::HashMap;

const MAX_BYTES: usize = 256 * 1024;
const MAX_TAGS: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
pub enum RichBlock {
    Heading(String),
    Paragraph(String),
    Table(Vec<Vec<String>>),
    Link { text: String, href: String },
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RichDocument {
    pub blocks: Vec<RichBlock>,
    pub signature: Vec<RichBlock>,
    pub quoted: Vec<RichBlock>,
    pub inline_images: usize,
    pub blocked_images: usize,
}

/// Parse an inert document. Only the reader decides whether a link can be
/// reviewed; this parser never resolves or fetches its destination.
pub fn rich_document(source: &str) -> Option<RichDocument> {
    if source.len() > MAX_BYTES || source.matches('<').count() > MAX_TAGS {
        return None;
    }
    let html = Html::parse_document(source);
    let mut result = RichDocument::default();
    let table_rows = Selector::parse("tr").expect("static selector");
    let mut covered = None;
    enum Section {
        Quote,
        Signature,
    }
    for edge in html.tree.root().traverse() {
        let node = match edge {
            Edge::Close(node) => {
                if covered == Some(node.id()) {
                    covered = None;
                }
                continue;
            }
            Edge::Open(node) => node,
        };
        if covered.is_some() {
            continue;
        }
        let section = node.ancestors().filter_map(ElementRef::wrap).find_map(|e| {
            if e.value().name() == "blockquote" {
                Some(Section::Quote)
            } else if e
                .value()
                .classes()
                .any(|c| c.eq_ignore_ascii_case("signature"))
            {
                Some(Section::Signature)
            } else {
                None
            }
        });
        let blocks = match section {
            Some(Section::Quote) => &mut result.quoted,
            Some(Section::Signature) => &mut result.signature,
            None => &mut result.blocks,
        };
        if let Some(element) = ElementRef::wrap(node) {
            let tag = element.value();
            if skip(tag) {
                covered = Some(node.id());
            } else if tag.name() == "table" {
                let rows: Vec<Vec<String>> = element
                    .select(&table_rows)
                    .take(64)
                    .filter(|row| {
                        !row.ancestors()
                            .take_while(|n| n.id() != node.id())
                            .filter_map(ElementRef::wrap)
                            .any(|e| skip(e.value()))
                    })
                    .map(|row| {
                        row.child_elements()
                            .filter(|cell| {
                                matches!(cell.value().name(), "td" | "th") && !skip(cell.value())
                            })
                            .take(12)
                            .map(|cell| plain(&cell.html()).unwrap_or_default())
                            .collect()
                    })
                    .collect();
                if rows.iter().any(|row| row.len() > 1) {
                    blocks.push(RichBlock::Table(rows));
                    covered = Some(node.id());
                }
            } else if matches!(
                tag.name(),
                "a" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "pre"
            ) {
                if let Some(text) = plain(&element.html()) {
                    blocks.push(match tag.name() {
                        "a" if tag.attr("href").is_some() => RichBlock::Link {
                            text,
                            href: tag.attr("href").unwrap_or_default().to_owned(),
                        },
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => RichBlock::Heading(text),
                        _ => RichBlock::Paragraph(text),
                    });
                }
                covered = Some(node.id());
            } else if tag.name() == "img" {
                if tag.attr("src").is_some_and(|s| s.starts_with("cid:")) {
                    result.inline_images += 1;
                } else if tag.attr("src").is_some() {
                    result.blocked_images += 1;
                }
            }
        } else if let Node::Text(text) = node.value() {
            let text = text.trim();
            if !text.is_empty() {
                blocks.push(RichBlock::Paragraph(text.to_owned()));
            }
        }
    }
    Some(result)
}

fn skip(element: &Element) -> bool {
    matches!(
        element.name(),
        "head"
            | "title"
            | "script"
            | "style"
            | "template"
            | "noscript"
            | "iframe"
            | "object"
            | "embed"
            | "svg"
            | "math"
            | "audio"
            | "video"
            | "canvas"
            | "select"
            | "textarea"
            | "button"
            | "noembed"
            | "xmp"
            | "plaintext"
    ) || element.attr("hidden").is_some()
        || element
            .attr("aria-hidden")
            .is_some_and(|s| s.eq_ignore_ascii_case("true"))
        || element.attr("style").is_some_and(|style| {
            // Common inline preheaders. Do not interpret stylesheets.
            style.split(';').any(|entry| {
                let Some((name, value)) = entry.split_once(':') else {
                    return false;
                };
                let value = value.split('!').next().unwrap_or_default().trim();
                [
                    ("display", "none"),
                    ("visibility", "hidden"),
                    ("mso-hide", "all"),
                ]
                .iter()
                .any(|(k, v)| name.trim().eq_ignore_ascii_case(k) && value.eq_ignore_ascii_case(v))
            })
        })
}

#[derive(Default)]
struct Text {
    value: String,
    space: bool,
    breaks: u8,
}

impl Text {
    fn push(&mut self, text: &str, pre: bool) {
        for c in text.chars() {
            if !pre && (c.is_ascii_whitespace() || c == '\u{a0}') {
                self.space = true;
                continue;
            }
            if !self.value.is_empty() {
                match self.breaks {
                    2 => self.value.push_str("\n\n"),
                    1 => self.value.push('\n'),
                    _ if self.space => self.value.push(' '),
                    _ => {}
                }
            }
            self.breaks = 0;
            self.space = false;
            self.value.push(c);
        }
    }
}

pub(super) fn plain(source: &str) -> Option<String> {
    if source.len() > MAX_BYTES || source.matches('<').count() > MAX_TAGS {
        return None;
    }
    let document = Html::parse_document(source);
    let mut text = Text::default();
    let mut ignored = None;
    let mut pre = 0usize;
    let mut lists: Vec<Option<usize>> = Vec::new();
    let mut cells: Vec<usize> = Vec::new();
    for edge in document.tree.root().traverse() {
        let (node, opening) = match edge {
            Edge::Open(node) => (node, true),
            Edge::Close(node) => (node, false),
        };
        if let Some(id) = ignored {
            if !opening && id == node.id() {
                ignored = None;
            }
            continue;
        }
        match node.value() {
            Node::Text(value) if opening => text.push(value, pre > 0),
            Node::Element(element) if opening && skip(element) => ignored = Some(node.id()),
            Node::Element(element) => match element.name() {
                "br" if opening => text.breaks = (text.breaks + 1).min(2),
                "tr" => {
                    text.breaks = text.breaks.max(1);
                    if opening {
                        cells.push(0);
                    } else {
                        cells.pop();
                    }
                }
                "td" | "th" if opening => {
                    if let Some(count) = cells.last_mut() {
                        if *count > 0 {
                            text.space = true;
                            text.push("│ ", false);
                        }
                        *count += 1;
                    }
                }
                "ol" | "ul" => {
                    if opening {
                        lists.push((element.name() == "ol").then_some(0));
                    } else {
                        lists.pop();
                    }
                }
                "li" if opening => {
                    text.breaks = text.breaks.max(1);
                    if let Some(Some(index)) = lists.last_mut() {
                        *index += 1;
                        text.push(&format!("{index}. "), false);
                    } else {
                        text.push("• ", false);
                    }
                }
                "p" | "blockquote" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => text.breaks = 2,
                "div" | "section" | "article" | "li" | "hr" | "table" | "address" => {
                    text.breaks = text.breaks.max(1);
                }
                "pre" => {
                    text.breaks = text.breaks.max(1);
                    if opening { pre += 1 } else { pre -= 1 }
                }
                _ => {}
            },
            _ => {}
        }
    }
    (!text.value.trim().is_empty() && text.value.len() <= MAX_BYTES).then_some(text.value)
}

/// The largest formatted body to request and display.
pub(crate) const MAX_FORMATTED: usize = 2 * 1024 * 1024;
/// Marks a destination for the reader's prompt. A view connects to a real
/// address as soon as it is clicked, even if the navigation is refused.
pub const LINK: &str = "rusty-link:";
const MAX_FORMATTED_TAGS: usize = 60_000;

#[derive(Clone, Copy, Default)]
pub struct PageOptions {
    /// The reader asked for pictures from the sender's servers.
    pub remote_images: bool,
    /// The background to blend with, turning light mail dark.
    pub dark: Option<u32>,
}

/// A page for a view that runs no scripts.
#[derive(Debug, PartialEq, Eq)]
pub struct Page {
    pub html: String,
    /// Pictures and backgrounds that would contact another server.
    pub remote: usize,
}

pub(crate) fn content_key(value: &str) -> String {
    value
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_lowercase()
}

fn cid(source: &str) -> Option<String> {
    let source = source.trim();
    source
        .get(..4)
        .filter(|scheme| scheme.eq_ignore_ascii_case("cid:"))?;
    // Identifiers are percent-encoded when they contain reserved characters.
    let encoded = url::form_urlencoded::parse(source[4..].replace('+', "%2B").as_bytes())
        .next()
        .map(|(key, _)| key.into_owned())?;
    Some(content_key(&encoded))
}

/// Balanced markup without active elements, for use inside another message.
/// `None` if a picture is not on the web.
pub(crate) fn inert(source: &str) -> Option<String> {
    let mut document = Html::parse_fragment(source);
    let nodes: Vec<_> = document.tree.nodes().map(|node| node.id()).collect();
    for id in nodes {
        let mut node = document.tree.get_mut(id)?;
        match node.value() {
            Node::Comment(_) | Node::ProcessingInstruction(_) => node.detach(),
            Node::Element(element) if active(element.name()) => node.detach(),
            Node::Element(element) => {
                if element.name() == "img" && !element.attr("src").is_some_and(web_address) {
                    return None;
                }
                element.attrs.retain(|(name, _)| {
                    !name
                        .local
                        .get(..2)
                        .is_some_and(|on| on.eq_ignore_ascii_case("on"))
                });
            }
            _ => (),
        }
    }
    let html = document.root_element().inner_html();
    let visible = html.contains("<img") || plain(&html).is_some_and(|text| !text.trim().is_empty());
    visible.then_some(html)
}

/// Content identifiers of the pictures a body shows, in order.
pub(crate) fn embedded(source: &str) -> Vec<String> {
    if source.len() > MAX_FORMATTED || !source.to_ascii_lowercase().contains("cid:") {
        return Vec::new();
    }
    Html::parse_document(source)
        .tree
        .values()
        .filter_map(|node| node.as_element()?.attr("src"))
        .filter_map(cid)
        .collect()
}

fn web_address(value: &str) -> bool {
    let value = value.trim_start().to_ascii_lowercase();
    ["http://", "https://", "//"]
        .iter()
        .any(|scheme| value.starts_with(scheme))
}

fn css_requests(style: &str) -> usize {
    let style = style.to_ascii_lowercase();
    style
        .split("url(")
        .skip(1)
        .filter(|rest| web_address(rest.trim_start_matches(['\'', '"', ' '])))
        .count()
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

/// Build a page from an untrusted body. The policy in its head forbids
/// everything but inline styles and embedded pictures. Removing active
/// elements first also covers name lookups, which a policy does not.
pub fn page(source: &str, images: &HashMap<String, String>, options: PageOptions) -> Option<Page> {
    if source.len() > MAX_FORMATTED || source.matches('<').count() > MAX_FORMATTED_TAGS {
        return None;
    }
    let mut document = Html::parse_document(source);
    let nodes: Vec<_> = document.tree.nodes().map(|node| node.id()).collect();
    let mut remote = 0;
    for id in nodes {
        let mut node = document.tree.get_mut(id)?;
        match node.value() {
            Node::Comment(_) | Node::ProcessingInstruction(_) => node.detach(),
            Node::Element(element) if active(element.name()) => node.detach(),
            Node::Element(element) => {
                let picture = element.name() == "img";
                let link = matches!(element.name(), "a" | "area");
                if picture && element.attr("src").is_none_or(str::is_empty) {
                    // Outlook moves an address it blocked to another attribute.
                    element.attrs.retain(|(name, _)| &*name.local != "src");
                    for (name, _) in element.attrs.iter_mut() {
                        if str::eq_ignore_ascii_case(&name.local, "blockedimagesrc") {
                            name.local = "src".into();
                        }
                    }
                }
                element.attrs.retain_mut(|(name, value)| {
                    let name = str::to_ascii_lowercase(&name.local);
                    match name.as_str() {
                        "src" if picture => {
                            if let Some(data) = cid(value).and_then(|key| images.get(&key)) {
                                *value = data.as_str().into();
                                true
                            } else if web_address(value) {
                                remote += 1;
                                options.remote_images
                            } else {
                                value
                                    .get(..11)
                                    .is_some_and(|v| v.eq_ignore_ascii_case("data:image/"))
                            }
                        }
                        "background" => {
                            remote += usize::from(web_address(value));
                            options.remote_images && web_address(value)
                        }
                        "style" => {
                            remote += css_requests(value);
                            true
                        }
                        "href" => {
                            let kept = link && (web_address(value) || value.starts_with("mailto:"));
                            if kept {
                                *value = format!("{LINK}{}", value.trim()).into();
                            }
                            kept
                        }
                        "src" | "srcset" | "srcdoc" | "ping" | "action" | "formaction"
                        | "target" | "download" | "poster" | "data" | "autofocus"
                        | "contenteditable" | "blockedimagesrc" => false,
                        _ => !name.starts_with("on"),
                    }
                });
                if picture {
                    keep_proportions(element);
                }
            }
            _ => (),
        }
    }
    let mut styles = String::new();
    let mut content = String::new();
    let mut frame = String::new();
    let mut direction = "";
    for element in document
        .tree
        .root()
        .descendants()
        .filter_map(ElementRef::wrap)
    {
        match element.value().name() {
            "style" => {
                remote += css_requests(&element.inner_html());
                if element
                    .ancestors()
                    .filter_map(ElementRef::wrap)
                    .any(|e| e.value().name() == "head")
                {
                    styles.push_str(&element.html());
                }
            }
            tag @ ("html" | "body") => {
                direction = match element.value().attr("dir") {
                    Some(v) if v.eq_ignore_ascii_case("rtl") => "rtl",
                    Some(v) if v.eq_ignore_ascii_case("ltr") => "ltr",
                    _ => direction,
                };
                if tag == "body" {
                    for (name, property) in [("bgcolor", "background-color"), ("text", "color")] {
                        if let Some(value) = element.value().attr(name) {
                            let value: String = value.chars().take_while(|c| *c != ';').collect();
                            frame.push_str(&format!("{property}:{value};"));
                        }
                    }
                    frame.push_str(element.value().attr("style").unwrap_or_default());
                    content = element.inner_html();
                }
            }
            _ => (),
        }
    }
    let pictures = if options.remote_images {
        "data: https: http:"
    } else {
        "data:"
    };
    // Reversed lightness is screened onto the surface: paper takes its color.
    let tone = options.dark.map_or(String::new(), |surface| {
        format!(
            "html{{background:#{surface:06x}!important}}\
             #rusty-mail{{background:#fff;filter:invert(1) hue-rotate(180deg);mix-blend-mode:screen}}\
             #rusty-mail img{{filter:invert(1) hue-rotate(180deg)}}"
        )
    });
    Some(Page {
        html: format!(
            "<!doctype html><html><head><meta charset=\"utf-8\">\
             <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
             style-src 'unsafe-inline'; img-src {pictures}; form-action 'none'; base-uri 'none'\">\
             <meta name=\"referrer\" content=\"no-referrer\">\
             <meta http-equiv=\"x-dns-prefetch-control\" content=\"off\">\
             <style>body{{font:15px/1.5 -apple-system,sans-serif;color:#19263b}}</style>{styles}\
             <style>html,body{{margin:0!important;padding:0!important;height:auto!important;\
             min-height:0!important;width:auto!important;overflow-y:hidden!important}}\
             body{{background:none!important}}html{{background:#fff}}\
             #rusty-mail{{display:flow-root;padding:12px;overflow-wrap:break-word;\
             font:15px/1.5 -apple-system,sans-serif;color:#19263b}}\
             #rusty-mail img{{max-width:100%}}\
             #rusty-mail img{{cursor:zoom-in}}\
             #rusty-mail a,#rusty-mail a[href] img{{cursor:pointer}}{tone}</style></head>\
             <body><div id=\"rusty-mail\" dir=\"{direction}\"><div style=\"{}\">{content}</div></div></body></html>",
            escape(&frame)
        ),
        remote,
    })
}

/// A picture wider than the pane is narrowed. A fixed height would then squeeze
/// it, so the height follows the width in the proportions the sender chose.
fn keep_proportions(element: &mut Element) {
    let style = element.attr("style").unwrap_or_default().to_owned();
    let styled = |property: &str| {
        style
            .split(';')
            .filter_map(|part| part.split_once(':'))
            .filter(|(name, _)| name.trim().eq_ignore_ascii_case(property))
            .map(|(_, value)| value)
            .next_back()
    };
    let (wide, high) = (styled("width"), styled("height"));
    let width = wide.or(element.attr("width"));
    let height = high.or(element.attr("height"));
    let added = match (width.map(pixels), height.map(pixels)) {
        (Some(Some(width)), Some(Some(height))) => {
            // A style sheet in the mail still outranks a height attribute.
            let auto = if high.is_some() { ";height:auto" } else { "" };
            format!("aspect-ratio:{width}/{height}{auto}")
        }
        (None, Some(Some(_))) => "object-fit:contain".to_owned(),
        _ => return,
    };
    let sized = width.is_some();
    let style = format!("{};{added}", style.trim_end_matches([';', ' ']));
    let style = style.trim_start_matches(';');
    // The parser does not export its name type, so take one that is present.
    let Some(mut name) = element.attrs.first().map(|(name, _)| name.clone()) else {
        return;
    };
    name.local = "style".into();
    element
        .attrs
        .retain(|(name, _)| &*name.local != "style" && !(sized && &*name.local == "height"));
    element.attrs.push((name, style.into()));
}

/// An absolute, positive length in pixels.
fn pixels(value: &str) -> Option<f32> {
    let value = value.trim().to_ascii_lowercase();
    let value = value.trim_end_matches("!important").trim_end();
    let digits = value.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
    let scale = match &value[digits.len()..] {
        "" | "px" => 1.,
        "pt" => 96. / 72.,
        "pc" => 16.,
        "in" => 96.,
        "cm" => 96. / 2.54,
        "mm" => 96. / 25.4,
        _ => return None,
    };
    let length = digits.trim_end().parse::<f32>().ok()? * scale;
    (length.is_finite() && length > 0.).then_some(length)
}

fn active(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "noscript"
            | "template"
            | "iframe"
            | "frame"
            | "frameset"
            | "object"
            | "embed"
            | "applet"
            | "link"
            | "meta"
            | "base"
            | "title"
            | "svg"
            | "math"
            | "audio"
            | "video"
            | "source"
            | "track"
            | "canvas"
            | "dialog"
            | "input"
            | "button"
            | "select"
            | "textarea"
            | "noembed"
            | "xmp"
            | "plaintext"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: &str = "<html dir=rtl><head><link rel='dns-prefetch' href='//lookup.invalid'>\
        <meta http-equiv='refresh' content='0;url=https://go.invalid'><base href='https://base.invalid'>\
        <style>@font-face{src:url(https://font.invalid/f)} p{color:red}</style></head>\
        <body bgcolor='#eeeeee' style='margin:9px' onload='x()'><!-- note --><script>run()</script>\
        <p onclick='x()' style=\"background:url('https://css.invalid/b')\">Hello</p>\
        <img src='CID:Plan%40x'><img src='cid:missing'><img src='https://pixel.invalid/1' srcset='https://set.invalid/1'>\
        <img blockedimagesrc='https://blocked.invalid/2'><iframe src='https://frame.invalid'></iframe>\
        <a href='https://link.invalid/' ping='https://ping.invalid'>Link</a><a href='javascript:x()'>Bad</a>\
        <form action='https://form.invalid'><input name=q></form><svg><image href='https://svg.invalid'/></svg></body></html>";

    #[test]
    fn page_keeps_layout_and_removes_everything_active() {
        let images = HashMap::from([("plan@x".to_owned(), "data:image/png;base64,AA".to_owned())]);
        let page = page(HOSTILE, &images, PageOptions::default()).unwrap();
        for gone in [
            "lookup.invalid",
            "go.invalid",
            "base.invalid",
            "pixel.invalid",
            "set.invalid",
            "blocked.invalid",
            "frame.invalid",
            "ping.invalid",
            "form.invalid",
            "svg.invalid",
            "javascript",
            "onclick",
            "onload",
            "run()",
            "<!-- note",
            "<input",
        ] {
            assert!(!page.html.contains(gone), "{gone}");
        }
        for kept in [
            "p{color:red}",
            "src=\"data:image/png;base64,AA\"",
            "href=\"rusty-link:https://link.invalid/\"",
            "background-color:#eeeeee;margin:9px",
            "dir=\"rtl\"",
            "img-src data:;",
        ] {
            assert!(page.html.contains(kept), "{kept}\n{}", page.html);
        }
        assert_eq!(page.remote, 4);
        let policy = page.html.find("Content-Security-Policy").unwrap();
        assert!(policy < page.html.find("p{color:red}").unwrap());
    }

    #[test]
    fn pictures_keep_the_proportions_the_sender_chose() {
        let image = |attributes: &str| {
            let source = format!("<img src='data:image/png;base64,AA' {attributes}>");
            let html = page(&source, &HashMap::new(), PageOptions::default())
                .unwrap()
                .html;
            let start = html.find("<img").unwrap();
            html[start..].split('>').next().unwrap().to_owned()
        };
        let both = image("width=1000 height='500'");
        assert!(both.contains("style=\"aspect-ratio:1000/500\""), "{both}");
        assert!(!both.contains(" height="), "{both}");
        let styled = image("width=9 height=9 style='WIDTH: 6in; height:3in !important;'");
        assert!(
            styled.contains("aspect-ratio:576/288;height:auto"),
            "{styled}"
        );
        let high = image("height=40");
        assert!(high.contains("height=\"40\"") && high.contains("object-fit:contain"));
        for kept in [
            "width=100% height=40",
            "width=90",
            "style='width:50%;height:9px'",
        ] {
            let kept = image(kept);
            assert!(!kept.contains("aspect-ratio") && !kept.contains("object-fit"));
        }
        for length in ["0", "-3px", "1e99", "NaN", "auto", "50%", "2em", ""] {
            assert_eq!(pixels(length), None, "{length}");
        }
        assert_eq!(pixels(" 72PT "), Some(96.));
    }

    #[test]
    fn page_contacts_other_servers_only_on_request() {
        let options = PageOptions {
            remote_images: true,
            dark: Some(0x202d40),
        };
        let page = page(HOSTILE, &HashMap::new(), options).unwrap();
        for kept in [
            "https://pixel.invalid/1",
            "https://blocked.invalid/2",
            "img-src data: https: http:;",
            "#202d40",
        ] {
            assert!(page.html.contains(kept), "{kept}");
        }
        for gone in ["frame.invalid", "set.invalid", "lookup.invalid", "run()"] {
            assert!(!page.html.contains(gone), "{gone}");
        }
        assert_eq!(embedded(HOSTILE), ["plan@x", "missing"]);
        assert!(
            super::page(
                &"<b>".repeat(MAX_FORMATTED_TAGS + 1),
                &HashMap::new(),
                options
            )
            .is_none()
        );
    }

    #[test]
    fn rich_document_keeps_data_tables_and_separates_hidden_or_collapsible_content() {
        let doc = rich_document(
            "<div hidden>preheader <img src='https://example.invalid'></div>\
            <h2>Rooms</h2><table><tr><th>Team</th><th>Room</th></tr>\
            <tr><td>التصميم</td><td>Atlas</td></tr></table><script>ignore me</script>\
            <p><a href='https://rooms.example.invalid'>Room map</a></p>\
            <div class='signature'>Facilities</div><blockquote>Older plan</blockquote>\
            <img src='cid:diagram'><img src='https://tracking.example.invalid/pixel'>",
        )
        .unwrap();
        assert_eq!(
            doc.signature,
            vec![RichBlock::Paragraph("Facilities".into())]
        );
        assert_eq!(doc.quoted, vec![RichBlock::Paragraph("Older plan".into())]);
        assert_eq!((doc.inline_images, doc.blocked_images), (1, 1));
        assert_eq!(
            doc.blocks,
            vec![
                RichBlock::Heading("Rooms".into()),
                RichBlock::Table(vec![
                    vec!["Team".into(), "Room".into()],
                    vec!["التصميم".into(), "Atlas".into()]
                ]),
                RichBlock::Link {
                    text: "Room map".into(),
                    href: "https://rooms.example.invalid".into()
                },
            ]
        );
        assert!(rich_document(&"<p>".repeat(MAX_TAGS + 1)).is_none());
    }

    #[test]
    fn keep_multilingual_text_paragraphs_and_table_boundaries() {
        let html = "<p> أهلاً&nbsp;<b>بكم</b> &amp; welcome.</p><div>First<br>Second</div>\
                    <table><tr><td>Room</td><td>12</td></tr></table><pre>  A\n  B</pre>";
        assert_eq!(
            plain(html).unwrap(),
            "أهلاً بكم & welcome.\n\nFirst\nSecond\nRoom │ 12\n  A\n  B"
        );
    }

    #[test]
    fn list_items_are_distinct_from_surrounding_paragraphs() {
        let html = "<p>Steps</p><ol><li>One</li><li>Two</li></ol><ul><li>مرحبا</li></ul>";
        assert_eq!(plain(html).unwrap(), "Steps\n\n1. One\n2. Two\n• مرحبا");
    }

    #[test]
    fn drop_resources_active_content_and_hidden_preheaders() {
        let html = r#"<head><title>skip</title><base href="https://track.invalid/"></head>
            <body><img src="pixel" alt="skip"><style>@import 'skip'</style>
            <script>fetch('skip')</script><iframe src="skip">skip</iframe>
            <svg><text>skip</text></svg><template>skip</template>
            <span hidden>skip</span><b aria-hidden="true">skip</b>
            <div style="color:red; DISPLAY: none !important">skip</div>
            <a href="https://track.invalid/link" onclick="skip()">Visible label</a>
            &lt;inert&gt;<!-- skip --></body>"#;
        assert_eq!(plain(html).as_deref(), Some("Visible label <inert>"));
        assert!(plain("<script>skip()</script><img src='pixel'><p>&nbsp;</p>").is_none());
    }

    #[test]
    fn malformed_or_excessive_markup_cannot_expose_scripts_or_partial_results() {
        assert_eq!(
            plain("<p>Before<script>never show").as_deref(),
            Some("Before")
        );
        assert!(plain(&"x".repeat(MAX_BYTES + 1)).is_none());
        assert!(plain(&"<div>".repeat(MAX_TAGS + 1)).is_none());
    }
}
