//! Files dropped or pasted into the draft, and pictures placed in its text.
use super::compose::BODY;
use super::*;
use gpui::{ClipboardEntry, ExternalPaths, Image, ImageFormat};
use outlook_core::{AttachmentId, look};
use std::path::{Path, PathBuf};

/// What an upload still has to do for the files of a saved draft.
#[derive(Debug, PartialEq)]
pub(super) enum Step {
    Add(PathBuf),
    /// A picture that is no longer in the text. It must not be sent unseen.
    Drop(AttachmentId),
}

/// The next difference between pictures in the text and stored ones.
pub(super) fn next_step(
    placed: &[&str],
    stored: &[outlook_core::Attachment],
    known: &HashMap<String, PathBuf>,
) -> Option<Step> {
    let has = |name: &str| stored.iter().any(|file| file.inline && file.name == name);
    placed
        .iter()
        .filter(|name| !has(name))
        .find_map(|name| known.get(*name).cloned().map(Step::Add))
        .or_else(|| {
            stored
                .iter()
                .find(|file| {
                    file.inline
                        && look::pasted_picture(&file.name)
                        && !placed.contains(&file.name.as_str())
                })
                .and_then(|file| file.id.clone())
                .map(Step::Drop)
        })
}

/// Bytes that mail programs show, and the file extension for them.
fn sendable(image: &Image) -> Option<(Vec<u8>, &'static str)> {
    let kind = match image.format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Gif => "gif",
        _ => return converted(&image.bytes).map(|bytes| (bytes, "png")),
    };
    Some((image.bytes.clone(), kind))
}

#[cfg(target_os = "macos")]
fn converted(bytes: &[u8]) -> Option<Vec<u8>> {
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
    use objc2_foundation::{NSData, NSDictionary};
    let picture = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(bytes))?;
    // SAFETY: an empty property list is valid for every file type.
    let data = unsafe {
        picture.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }?;
    Some(data.to_vec())
}

#[cfg(not(target_os = "macos"))]
fn converted(_: &[u8]) -> Option<Vec<u8>> {
    None
}

/// A private copy, removed with the copies made for viewing.
fn store(name: &str, bytes: &[u8]) -> Option<PathBuf> {
    use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
    let path = outlook_web::open_destination(name)?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| file.write_all(bytes))
        .ok()?;
    Some(path)
}

impl Reader {
    /// Whether the clipboard has something besides text that a draft takes.
    pub(super) fn can_paste_files(&self, target: input::Target, cx: &mut Context<Self>) -> bool {
        matches!(target, input::Target::Compose(_))
            && cx.read_from_clipboard().is_some_and(|item| {
                item.entries()
                    .iter()
                    .any(|entry| !matches!(entry, ClipboardEntry::String(_)))
            })
    }

    /// Takes files, or a picture that has no text with it. A copied table has
    /// both, and its text is what belongs in a message.
    pub(super) fn paste_files(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        let mut picture = None;
        for entry in item.entries() {
            match entry {
                ClipboardEntry::ExternalPaths(paths) => {
                    self.add_files(paths.paths(), cx);
                    return true;
                }
                ClipboardEntry::Image(image) => picture = picture.or(Some(image)),
                ClipboardEntry::String(_) => (),
            }
        }
        match picture {
            Some(image) if item.text().is_none_or(|text| text.trim().is_empty()) => {
                self.add_picture(image, cx);
                true
            }
            _ => false,
        }
    }

    fn add_picture(&mut self, image: &Image, cx: &mut Context<Self>) {
        let saved = sendable(image).and_then(|(bytes, kind)| {
            let name = format!("picture-{:016x}.{kind}", image.id);
            Some((store(&name, &bytes)?, name))
        });
        let Some(draft) = self.composer.as_mut() else {
            return;
        };
        let Some((path, name)) = saved else {
            draft.refused = Some("Couldn’t use the copied picture.");
            cx.notify();
            return;
        };
        draft.refused = None;
        if draft.formatted {
            draft.focus(BODY);
            if let Some(body) = draft.field_mut(BODY) {
                body.insert_picture(&name);
            }
            draft.pictures.insert(name, path);
            self.changed(cx);
            cx.notify();
        } else {
            // A plain-text message cannot show it, so it is attached.
            self.add_files(&[path], cx);
        }
    }

    pub(super) fn add_files(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if self.frozen() {
            return;
        }
        let Some(draft) = self.composer.as_mut().filter(|draft| draft.takes_files()) else {
            return;
        };
        draft.refused = None;
        for path in paths {
            // The upload refuses links and special files again when it reads.
            if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
                draft.refused = Some("Only files can be attached. Compress a folder first.");
            } else if !draft.files.contains(path) {
                draft.files.push(path.clone());
            }
        }
        self.upload_next(cx);
        cx.notify();
    }

    /// Accepts files dragged from another program anywhere in the draft.
    pub(super) fn drop_target(&self, panel: Div, cx: &mut Context<Self>) -> Div {
        let wash = self.colors.wash;
        panel
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(rgb(wash)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.add_files(paths.paths(), cx);
            }))
    }
}

/// Small copies of the pictures, because the text shows only their names.
pub(super) fn strip<'a>(paths: impl Iterator<Item = &'a Path>, colors: Palette) -> Option<Div> {
    let mut paths = paths.peekable();
    paths.peek()?;
    Some(
        line()
            .flex_wrap()
            .gap_2()
            .flex_shrink_0()
            .children(paths.take(12).map(|path| {
                div()
                    .border_1()
                    .border_color(rgb(colors.border))
                    .rounded_sm()
                    .child(gpui::img(path.to_path_buf()).h(px(52.)).max_w(px(120.)))
            })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_added_and_removed_with_their_place_in_the_text() {
        let file = |name: &str, inline| outlook_core::Attachment {
            id: Some(name.parse().unwrap()),
            content_type: None,
            name: name.into(),
            size: None,
            inline,
        };
        let (one, two) = ("picture-0001.png", "picture-0002.png");
        let known = HashMap::from([(one.to_owned(), PathBuf::from("/x/1"))]);
        let logo = file("image001.png", true);
        assert_eq!(
            next_step(&[one], std::slice::from_ref(&logo), &known),
            Some(Step::Add("/x/1".into()))
        );
        let stored = [logo, file(one, true)];
        assert_eq!(next_step(&[one, one], &stored, &known), None);
        assert_eq!(
            next_step(&[], &stored, &known),
            Some(Step::Drop(one.parse().unwrap()))
        );
        // Another program's pictures and regular files are left alone.
        assert_eq!(next_step(&[], &[file(two, false)], &known), None);
        assert_eq!(next_step(&[two], &[], &known), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_format_mail_cannot_show_becomes_png() {
        // One white pixel as TIFF.
        let tiff = {
            use objc2_app_kit::NSBitmapImageRep;
            use objc2_foundation::NSData;
            const PNG: &[u8] = &[
                137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0,
                1, 8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 11, 73, 68, 65, 84, 120, 156, 99, 248,
                15, 4, 0, 9, 251, 3, 253, 251, 94, 107, 43, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
                96, 130,
            ];
            NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(PNG))
                .and_then(|image| image.TIFFRepresentation())
                .unwrap()
                .to_vec()
        };
        let image = Image::from_bytes(ImageFormat::Tiff, tiff);
        let (bytes, kind) = sendable(&image).unwrap();
        assert!(bytes.starts_with(b"\x89PNG") && kind == "png");
        assert!(sendable(&Image::from_bytes(ImageFormat::Tiff, vec![1, 2])).is_none());
    }
}
