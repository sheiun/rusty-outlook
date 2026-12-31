//! View an attachment inside the reading pane. System tools turn the private
//! viewing copy into images in separate processes, so untrusted files are
//! never parsed here. Only the images they write are decoded.
use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};

const MAX_PAGES: usize = 10;
const MAX_TEXT: usize = 64 * 1024;
/// Enough for what precedes the pixels, such as a color profile.
const MAX_HEADER: u64 = 4 * 1024 * 1024;
const RENDER_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) struct Preview {
    conversation: ConversationId,
    path: PathBuf,
    content: Content,
    scroll: ScrollHandle,
    size: Size,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Size {
    /// As wide as the reading pane.
    Pane,
    /// The whole window, showing all of a picture.
    Window,
    /// One point for each pixel of the file.
    Actual,
}

impl Size {
    /// What a click on the page changes to.
    fn next(self) -> Self {
        match self {
            Self::Pane | Self::Actual => Self::Window,
            Self::Window => Self::Actual,
        }
    }

    /// The largest width of a page in a window with this much height.
    fn width(self, page: &Page, height: f32, alone: bool) -> f32 {
        let (wide, high) = (page.width as f32, page.height as f32);
        match self {
            // Several pages are read by scrolling, so they use the width.
            Self::Window if alone => wide.min(height.max(100.) * wide / high),
            _ => wide,
        }
    }
}

#[derive(Debug, PartialEq)]
enum Content {
    Loading,
    /// Rendered pages and how many the file has, when that is known.
    Pages(Vec<Page>, Option<usize>),
    Text(String, bool),
    Unavailable,
}

#[derive(Debug, PartialEq)]
struct Page {
    path: Arc<Path>,
    width: u32,
    height: u32,
}

/// Runs a system tool without output. A stuck tool is stopped.
fn run_tool(command: &mut Command) -> Option<()> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + RENDER_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success().then_some(()),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Whether the picture is stored on its side. Drawing turns it upright, which
/// swaps the width and height in the header. `sips` keeps this note of photos.
fn sideways(mut chunks: &[u8]) -> bool {
    while let Some((head, rest)) = chunks.split_at_checked(8) {
        let length = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
        let Some(data) = rest.get(..length) else {
            return false;
        };
        match &head[4..] {
            b"eXIf" => return orientation(data).is_some_and(|value| (5..=8).contains(&value)),
            b"IDAT" => return false,
            _ => (),
        }
        // A checksum follows the data.
        chunks = rest.get(length + 4..).unwrap_or_default();
    }
    false
}

fn orientation(exif: &[u8]) -> Option<u16> {
    let little = match exif.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let short = |at: usize| {
        let bytes = exif.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let bytes = exif.get(4..8)?.try_into().ok()?;
    let start = if little {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    } as usize;
    (0..usize::from(short(start)?))
        .map(|index| start + 2 + index * 12)
        .find(|entry| short(*entry) == Some(0x112))
        .and_then(|entry| short(entry + 8))
}

/// Reads the size from a PNG header.
fn page(path: PathBuf) -> Option<Page> {
    use std::io::Read;
    let mut header = Vec::new();
    fs::File::open(&path)
        .ok()?
        .take(MAX_HEADER)
        .read_to_end(&mut header)
        .ok()?;
    if header.len() < 24 || !header.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let number = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().unwrap());
    let (mut width, mut height) = (number(16), number(20));
    if sideways(&header[8..]) {
        std::mem::swap(&mut width, &mut height);
    }
    (1..=5000)
        .contains(&width)
        .then_some(())
        .filter(|()| (1..=5000).contains(&height))?;
    Some(Page {
        path: path.into(),
        width,
        height,
    })
}

fn text(path: &Path) -> Option<Content> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_TEXT as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let truncated = bytes.len() > MAX_TEXT;
    bytes.truncate(MAX_TEXT);
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        // Cutting the file can split its last character.
        Err(e) if truncated && e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    let text = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    (!text.contains('\0')).then_some(Content::Text(text, truncated))
}

fn render(path: &Path) -> Content {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(extension.as_str(), "txt" | "csv" | "log" | "md")
        && let Some(content) = text(path)
    {
        return content;
    }
    pages(path, &extension).unwrap_or(Content::Unavailable)
}

#[cfg(target_os = "macos")]
fn pages(path: &Path, extension: &str) -> Option<Content> {
    // The viewing copy has its own private folder.
    let out = path.parent()?.join(".preview");
    fs::create_dir(&out).ok()?;
    let first = out.join("000.png");
    match extension {
        "pdf" => {
            run_tool(
                Command::new("/usr/bin/osascript")
                    .args(["-l", "JavaScript", "-e", PDF_PAGES])
                    .args([path, &out])
                    .arg(MAX_PAGES.to_string()),
            )?;
            let total = fs::read_to_string(out.join("total")).ok()?.parse().ok()?;
            let pages = (0..MAX_PAGES.min(total))
                .map(|index| page(out.join(format!("{index:03}.png"))))
                .collect::<Option<Vec<_>>>()?;
            (!pages.is_empty()).then_some(Content::Pages(pages, Some(total)))
        }
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "tif" | "tiff" | "webp" | "heic" => {
            let convert = |source: &Path, limit: Option<&str>| {
                let mut command = Command::new("/usr/bin/sips");
                command.args(["-s", "format", "png"]);
                if let Some(limit) = limit {
                    command.args(["-Z", limit]);
                }
                run_tool(command.arg(source).arg("--out").arg(&first))
            };
            convert(path, None)?;
            // sips would also enlarge a small image, so only shrink large ones.
            let small = page(first.clone()).filter(|p| p.width.max(p.height) <= 2400);
            let page = match small {
                Some(page) => page,
                None => {
                    convert(path, Some("2400"))?;
                    page(first.clone())?
                }
            };
            Some(Content::Pages(vec![page], Some(1)))
        }
        _ => {
            run_tool(
                Command::new("/usr/bin/qlmanage")
                    .args(["-t", "-s", "1600", "-o"])
                    .args([&out, path]),
            )?;
            let mut name = path.file_name()?.to_owned();
            name.push(".png");
            Some(Content::Pages(vec![page(out.join(name))?], None))
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn pages(path: &Path, extension: &str) -> Option<Content> {
    (extension == "png")
        .then(|| page(path.to_owned()))
        .flatten()
        .map(|page| Content::Pages(vec![page], Some(1)))
}

/// Arguments: the file, the output folder and the page limit.
#[cfg(target_os = "macos")]
const PDF_PAGES: &str = r#"
ObjC.import('Quartz');
ObjC.import('AppKit');
function run(argv) {
  const doc = $.PDFDocument.alloc.initWithURL($.NSURL.fileURLWithPath(argv[0]));
  if (doc.isNil() || doc.isLocked) throw new Error('unreadable');
  const total = Number(doc.pageCount), limit = Math.min(total, Number(argv[2]));
  for (let i = 0; i < limit; i++) {
    const page = doc.pageAtIndex(i);
    const box = page.boundsForBox($.kPDFDisplayBoxCropBox).size;
    const turned = Number(page.rotation) % 180 !== 0;
    const w = turned ? box.height : box.width, h = turned ? box.width : box.height;
    const s = Math.min(1400 / w, 2800 / h);
    const image = page.thumbnailOfSizeForBox($.NSMakeSize(w * s, h * s), $.kPDFDisplayBoxCropBox);
    const png = $.NSBitmapImageRep.imageRepWithData(image.TIFFRepresentation)
      .representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $.NSDictionary.dictionary);
    const name = String(i).padStart(3, '0') + '.png';
    if (!png.writeToFileAtomically(argv[1] + '/' + name, true)) throw new Error('write');
  }
  $(String(total)).writeToFileAtomicallyEncodingError(argv[1] + '/total', true, 4, null);
}
"#;

impl Reader {
    /// The open preview, if its conversation is still the selected one.
    pub(super) fn visible_preview(&self) -> Option<&Preview> {
        self.preview
            .as_ref()
            .filter(|p| self.selected_id().as_ref() == Some(&p.conversation))
    }

    pub(super) fn start_preview(
        &mut self,
        conversation: ConversationId,
        path: PathBuf,
        size: Size,
        cx: &mut Context<Self>,
    ) {
        self.close_preview(cx);
        self.preview = Some(Preview {
            conversation,
            path: path.clone(),
            content: Content::Loading,
            scroll: ScrollHandle::new(),
            size,
        });
        let source = path.clone();
        let task = cx
            .background_executor()
            .spawn(async move { render(&source) });
        cx.spawn(async move |this, cx| {
            let content = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(preview) = this.preview.as_mut().filter(|p| p.path == path) {
                    preview.content = content;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Shows a picture from the text of a message.
    #[cfg(target_os = "macos")]
    pub(super) fn open_picture(&mut self, source: String, cx: &mut Context<Self>) {
        let Some(conversation) = self.selected_id() else {
            return;
        };
        if !source.starts_with("data:") {
            // Only the sender's server has the original.
            match links::clicked_destination(&source) {
                Some(url) => self.review_link = Some(url),
                None => self.model.status = "This picture can’t be opened from here.",
            }
            cx.notify();
            return;
        }
        let task = cx
            .background_executor()
            .spawn(async move { outlook_web::save_picture(&source) });
        cx.spawn(async move |this, cx| {
            let path = task.await;
            let _ = this.update(cx, |this, cx| {
                match path {
                    Some(path) if this.selected_id().as_ref() == Some(&conversation) => {
                        this.start_preview(conversation, path, Size::Window, cx);
                    }
                    Some(_) => (),
                    None => this.model.status = "This picture can’t be opened from here.",
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the preview takes the place of the lists as well.
    pub(super) fn large_preview(&self) -> bool {
        self.search.is_none()
            && self.batch.is_empty()
            && self
                .visible_preview()
                .is_some_and(|preview| preview.size != Size::Pane)
    }

    fn resize_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(preview) = &mut self.preview {
            preview.size = preview.size.next();
            preview.scroll.set_offset(gpui::Point::default());
            cx.notify();
        }
    }

    pub(super) fn close_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(preview) = self.preview.take()
            && let Content::Pages(pages, _) = preview.content
        {
            // Decoded pages are large. Do not keep them in the image cache.
            for page in pages {
                gpui::ImageSource::from(page.path).remove_asset(cx);
            }
        }
        cx.notify();
    }

    fn open_preview_file(&mut self, cx: &mut Context<Self>) {
        if let Some(preview) = &self.preview {
            cx.open_with_system(&preview.path);
        }
    }

    /// `height` is that of the window.
    pub(super) fn preview_pane(
        &self,
        preview: &Preview,
        height: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let size = preview.size;
        let name = preview
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (note, body) = match &preview.content {
            Content::Loading => (Some("Preparing preview…".to_owned()), div()),
            Content::Unavailable => (
                Some("No preview for this file. Open it in its app instead.".to_owned()),
                div(),
            ),
            Content::Text(text, truncated) => (
                truncated.then(|| "Showing the beginning of this file".to_owned()),
                div().children(
                    text.split('\n')
                        .map(|line| div().min_h(px(21.)).child(line.to_owned())),
                ),
            ),
            Content::Pages(pages, total) => (
                match total {
                    None => Some("First page only".to_owned()),
                    Some(total) if *total > pages.len() => {
                        Some(format!("First {} of {total} pages", pages.len()))
                    }
                    Some(_) => None,
                },
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    // Its own width lets a large picture scroll sideways.
                    .when(size == Size::Actual, |d| {
                        let widest = pages.iter().map(|page| page.width).max();
                        d.w(px(widest.unwrap_or_default() as f32))
                    })
                    .when(size == Size::Window, |d| d.items_center())
                    .children(pages.iter().enumerate().map(|(index, page)| {
                        // An image without a height takes that of the file, so
                        // the frame decides the size.
                        // The bars around it and the padding take the rest.
                        let widest = size.width(page, height - 210., pages.len() == 1);
                        div()
                            .id(("preview-page", index))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.resize_preview(cx)))
                            .w_full()
                            .max_w(px(widest))
                            .aspect_ratio(page.width as f32 / page.height as f32)
                            .flex_shrink_0()
                            .child(gpui::img(page.path.clone()).size_full())
                    })),
            ),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                line()
                    .px_5()
                    .min_h_12()
                    .gap_3()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(rgb(self.colors.border))
                    .bg(rgb(self.colors.sidebar))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .children(note.map(|note| self.detail(note).flex_shrink_0()))
                    .when(matches!(preview.content, Content::Pages(..)), |d| {
                        d.child(self.read_button(
                            "preview-size",
                            match size.next() {
                                Size::Actual => "Actual size",
                                _ => "Fit window",
                            },
                            Self::resize_preview,
                            cx,
                        ))
                    })
                    .child(self.read_button(
                        "preview-open",
                        "Open in app",
                        Self::open_preview_file,
                        cx,
                    ))
                    .child(self.read_button(
                        "preview-close",
                        "Close · Esc",
                        Self::close_preview,
                        cx,
                    )),
            )
            .child(
                div()
                    .id("attachment-preview")
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .track_scroll(&preview.scroll)
                    .px_6()
                    .py_4()
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_shows_a_whole_picture_without_enlarging_it() {
        let page = |width, height| Page {
            path: Path::new("a.png").into(),
            width,
            height,
        };
        let tall = page(500, 2000);
        assert_eq!(Size::Window.width(&tall, 1000., true), 250.);
        assert_eq!(Size::Window.width(&tall, 1000., false), 500.);
        assert_eq!(Size::Window.width(&page(200, 100), 1000., true), 200.);
        assert_eq!(Size::Actual.width(&tall, 1000., true), 500.);
        assert_eq!(Size::Pane.next(), Size::Window);
        assert_eq!(Size::Window.next().next(), Size::Window);
    }

    #[test]
    fn text_is_limited_and_never_guesses_an_encoding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.csv");
        fs::write(&path, "\u{feff}名稱,數量\r\n繪圖,324").unwrap();
        assert_eq!(
            render(&path),
            Content::Text("名稱,數量\n繪圖,324".into(), false)
        );
        fs::write(&path, "圖".repeat(MAX_TEXT)).unwrap();
        let Some(Content::Text(text, true)) = text(&path) else {
            panic!("expected truncated text");
        };
        assert!(text.len() <= MAX_TEXT && text.chars().all(|c| c == '圖'));
        fs::write(&path, b"\xb9\xcf").unwrap(); // Big5
        assert_eq!(super::text(&path), None);
    }

    #[test]
    fn pictures_stored_on_their_side_swap_width_and_height() {
        let dir = tempfile::tempdir().unwrap();
        let chunk = |kind: &[u8; 4], data: &[u8]| {
            let length = u32::try_from(data.len()).unwrap().to_be_bytes();
            [&length[..], kind, data, &[0; 4]].concat()
        };
        let size = |exif: &[u8]| {
            let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
            bytes.extend(chunk(b"IHDR", b"\0\0\x07\x08\0\0\x01\xf4\x08\x02\0\0\0"));
            bytes.extend(chunk(b"sRGB", b"\0"));
            bytes.extend(exif);
            bytes.extend(chunk(b"IDAT", b""));
            let path = dir.path().join("a.png");
            fs::write(&path, bytes).unwrap();
            page(path).map(|page| (page.width, page.height))
        };
        let big = |turn| {
            [
                &b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0"[..],
                &[turn, 0, 0],
            ]
            .concat()
        };
        let little = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x08\0\0\0";
        assert_eq!(size(b""), Some((1800, 500)));
        assert_eq!(size(&chunk(b"eXIf", &big(3))), Some((1800, 500)));
        assert_eq!(size(&chunk(b"eXIf", &big(6))), Some((500, 1800)));
        assert_eq!(size(&chunk(b"eXIf", little)), Some((500, 1800)));
        // A damaged note is ignored.
        assert_eq!(size(&chunk(b"eXIf", &little[..12])), Some((1800, 500)));
        assert_eq!(
            size(&chunk(b"eXIf", b"II*\0\xff\xff\xff\xff")),
            Some((1800, 500))
        );
        assert_eq!(size(b"\xff\xff\xff\xffeXIf"), Some((1800, 500)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "runs the macOS rendering tools"]
    fn system_tools_render_documents_and_images() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let folder = dir.path().join(name.replace('.', "-"));
            fs::create_dir(&folder).unwrap();
            folder.join(name)
        };
        let text = file("source.txt");
        fs::write(&text, "會議 Floor plan\n".repeat(900)).unwrap();
        let pdf = file("會議 plan.pdf");
        let made = Command::new("/usr/sbin/cupsfilter")
            .arg(&text)
            .stderr(Stdio::null())
            .output()
            .unwrap();
        fs::write(&pdf, made.stdout).unwrap();
        let Content::Pages(pages, Some(total)) = render(&pdf) else {
            panic!("no PDF pages");
        };
        assert!(total > MAX_PAGES && pages.len() == MAX_PAGES);
        assert!(pages[0].width >= 1300);

        let small = file("small.jpg");
        let source = &pages[0].path;
        let shrink = |size: &str, to: &Path| {
            run_tool(
                Command::new("/usr/bin/sips")
                    .args(["-s", "format", "jpeg", "-Z", size])
                    .arg(&**source)
                    .arg("--out")
                    .arg(to),
            )
            .unwrap();
        };
        shrink("100", &small);
        let large = file("large.jpg");
        shrink("4000", &large);
        for (path, expected) in [(&small, 100), (&large, 2400)] {
            let Content::Pages(pages, Some(1)) = render(path) else {
                panic!("no image");
            };
            assert_eq!(pages[0].width.max(pages[0].height), expected);
        }

        let office = file("notes.docx");
        run_tool(
            Command::new("/usr/bin/textutil")
                .args(["-convert", "docx", "-output"])
                .args([&office, &text]),
        )
        .unwrap();
        assert!(matches!(render(&office), Content::Pages(pages, None) if pages.len() == 1));

        let broken = file("broken.pdf");
        fs::write(&broken, "not a document").unwrap();
        assert_eq!(render(&broken), Content::Unavailable);
    }
}
