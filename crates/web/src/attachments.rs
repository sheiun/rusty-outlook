//! User-selected files only. Downloads never follow attachment or message URLs.
use super::*;
use base64::prelude::*;
use outlook_core::{Attachment, AttachmentId};
use std::{
    fs::File,
    io::{Read as _, Write},
    path::{Path, PathBuf},
};
use wire::compose::{Operation, result};

const UPLOAD: u64 = 10 * 1024 * 1024;
const DOWNLOAD: u64 = 25 * 1024 * 1024;
const MAX_DOWNLOAD_B64: usize = 35_000_000;

#[derive(Clone, PartialEq, Eq)]
pub enum Transfer {
    Upload(SavedDraft, PathBuf),
    Remove(SavedDraft, AttachmentId),
    Download(ConversationId, ItemId, AttachmentId, PathBuf),
}

impl std::fmt::Debug for Transfer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Transfer")
    }
}

pub enum TransferResult {
    Changed(Box<SavedDraft>),
    Downloaded,
    Cancelled,
    Exists,
    Size,
    Failed,
    Uncertain,
}

pub fn safe_name(value: &str) -> String {
    let name = value.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut safe = String::new();
    for c in name.chars() {
        if safe.len() + c.len_utf8() > 200 {
            break;
        }
        if c.is_control()
            || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|':'|'*'|'?'|'"'|'<'|'>'|'|')
        {
            safe.push('_');
        } else {
            safe.push(c);
        }
    }
    let safe = safe.trim_matches([' ', '.']);
    if safe.is_empty() {
        "attachment".into()
    } else {
        safe.to_owned()
    }
}

/// Documents and images that a viewer opens. Never programs, scripts, disk
/// images, archives, web pages or macro-enabled documents.
const OPENABLE: [&str; 28] = [
    "pdf", "png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp", "heic", "txt", "csv", "log",
    "md", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "pages",
    "numbers", "key", "dxf",
];

pub fn openable(name: &str) -> bool {
    Path::new(&safe_name(name))
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| OPENABLE.contains(&e.to_ascii_lowercase().as_str()))
}

fn opened_root() -> Option<PathBuf> {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library/Caches"))
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home().map(|h| h.join(".cache")))
    };
    base.filter(|p| p.is_absolute())
        .map(|p| p.join("rusty-outlook/attachments"))
}

/// A new private path for viewing an attachment without choosing a location.
pub fn open_destination(name: &str) -> Option<PathBuf> {
    open_destination_in(&opened_root()?, name)
}

fn open_destination_in(root: &Path, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)
        .ok()?;
    let dir = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(root)
        .ok()?;
    Some(dir.keep().join(safe_name(name)))
}

/// A viewing copy of a picture that a page holds, named by its content.
pub fn save_picture(source: &str) -> Option<PathBuf> {
    save_picture_in(&opened_root()?, source)
}

fn save_picture_in(root: &Path, source: &str) -> Option<PathBuf> {
    let (kind, data) = source.strip_prefix("data:")?.split_once(',')?;
    if data.len() > MAX_DOWNLOAD_B64 || !kind.ends_with(";base64") {
        return None;
    }
    let bytes = BASE64_STANDARD.decode(data).ok()?;
    let kind = formatted::picture(&bytes)?.strip_prefix("image/")?;
    let path = open_destination_in(root, &format!("Picture.{kind}"))?;
    matches!(
        publish(&path, &bytes, &|| false),
        TransferResult::Downloaded
    )
    .then_some(path)
}

pub fn for_viewing(path: &Path) -> bool {
    opened_root().is_some_and(|root| path.starts_with(root))
}

/// Removes the copies made for viewing. These are not encrypted, so they are
/// cleared at the next launch and on sign-out.
pub fn clear_opened() {
    if let Some(root) = opened_root() {
        let _ = std::fs::remove_dir_all(root);
    }
}

/// Mark a download as coming from the internet, so that Gatekeeper and Office
/// apply their protections when it is opened.
#[cfg(target_os = "macos")]
fn quarantine(path: &Path) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    rustix::fs::setxattr(
        path,
        "com.apple.quarantine",
        format!("0081;{now:08x};Rusty Outlook;").as_bytes(),
        rustix::fs::XattrFlags::empty(),
    )
    .is_ok()
}

fn upload_file(path: &Path) -> std::result::Result<(String, Vec<u8>), TransferResult> {
    use rustix::fs::{Mode, OFlags, open};
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(TransferResult::Failed)?;
    let file = File::from(
        open(
            path,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| TransferResult::Failed)?,
    );
    let meta = file.metadata().map_err(|_| TransferResult::Failed)?;
    if !meta.is_file() {
        return Err(TransferResult::Failed);
    }
    if meta.len() > UPLOAD {
        return Err(TransferResult::Size);
    }
    let mut bytes = vec![];
    file.take(UPLOAD + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| TransferResult::Failed)?;
    if bytes.len() as u64 != meta.len() {
        return Err(TransferResult::Failed);
    }
    Ok((safe_name(name), bytes))
}

fn publish(path: &Path, bytes: &[u8], cancel: &impl Fn() -> bool) -> TransferResult {
    if cancel() {
        return TransferResult::Cancelled;
    }
    let Some(dir) = path.parent() else {
        return TransferResult::Failed;
    };
    let Ok(mut file) = tempfile::NamedTempFile::new_in(dir) else {
        return TransferResult::Failed;
    };
    if file.write_all(bytes).is_err() || file.as_file().sync_all().is_err() {
        return TransferResult::Failed;
    }
    // Viewing relies on the mark. A saved file may be on a volume without
    // extended attributes, where saving must still work.
    #[cfg(target_os = "macos")]
    if !quarantine(file.path()) && for_viewing(path) {
        return TransferResult::Failed;
    }
    if cancel() {
        return TransferResult::Cancelled;
    }
    match file.persist_noclobber(path) {
        Ok(_) => TransferResult::Downloaded,
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => TransferResult::Exists,
        Err(_) => TransferResult::Failed,
    }
}

fn file_id<'a>(reply: &'a Value, kind: &str) -> Result<(&'a Value, AttachmentId)> {
    let msg = result(reply, kind)?;
    let Some([file]) = msg["Attachments"].as_array().map(Vec::as_slice) else {
        return Err(Error::Protocol);
    };
    if file["__type"] != "FileAttachment:#Exchange" {
        return Err(Error::Protocol);
    }
    Ok((
        file,
        file["AttachmentId"]["Id"]
            .as_str()
            .ok_or(Error::Protocol)?
            .parse()
            .map_err(|_| Error::Protocol)?,
    ))
}

fn belongs(files: &[Attachment], id: &AttachmentId) -> bool {
    files.iter().filter(|a| a.id.as_ref() == Some(id)).count() == 1
}

impl<T: Transport> Service<T> {
    fn download(
        &mut self,
        mail: &Mailbox,
        task: &Transfer,
        cancel: &impl Fn() -> bool,
    ) -> Result<TransferResult> {
        let Transfer::Download(conversation, key, id, path) = task else {
            return Err(Error::Protocol);
        };
        let Some(item) = mail
            .thread(conversation)
            .and_then(|t| t.items().iter().find(|i| i.id == *key))
        else {
            return Err(Error::Checkpoint);
        };
        let files = item.details.attachments.as_deref().unwrap_or_default();
        if !belongs(files, id) {
            return Err(Error::Checkpoint);
        }
        if path.symlink_metadata().is_ok() {
            return Ok(TransferResult::Exists);
        }
        let fresh = self.inspect(key)?;
        let files = wire::details(&fresh).attachments.unwrap_or_default();
        if fresh["ConversationId"]["Id"] != conversation.as_str()
            || !item
                .folder
                .as_ref()
                .is_some_and(|f| fresh["ParentFolderId"]["Id"] == f.as_str())
            || !belongs(&files, id)
        {
            return Err(Error::Checkpoint);
        }
        if files
            .iter()
            .any(|a| a.id.as_ref() == Some(id) && a.size.is_some_and(|n| n > DOWNLOAD))
        {
            return Ok(TransferResult::Size);
        }
        if cancel() {
            return Ok(TransferResult::Cancelled);
        }
        let reply = self.transport.compose(Operation::Download(id))?;
        if reply["tooLarge"] == true {
            return Ok(TransferResult::Size);
        }
        let encoded = reply["Content"].as_str().ok_or(Error::Protocol)?;
        if encoded.len() > MAX_DOWNLOAD_B64 {
            return Ok(TransferResult::Size);
        }
        let bytes = BASE64_STANDARD
            .decode(encoded)
            .map_err(|_| Error::Protocol)?;
        if bytes.len() as u64 > DOWNLOAD {
            return Ok(TransferResult::Size);
        }
        self.verify()?;
        Ok(publish(path, &bytes, cancel))
    }

    fn transfer(
        &mut self,
        mail: &Mailbox,
        task: &Transfer,
        cancel: impl Fn() -> bool,
    ) -> Result<TransferResult> {
        if mail.account() != &self.identity.account || mail.id() != &self.identity.mailbox {
            return Err(Error::Identity);
        }
        if cancel() {
            return Ok(TransferResult::Cancelled);
        }
        let startup = self.checked_startup()?;
        let mut dispatched = false;
        let outcome = (|| {
            let saved = match task {
                Transfer::Download(..) => return self.download(mail, task, &cancel),
                Transfer::Upload(s, _) | Transfer::Remove(s, _) => s,
            };
            let folder = startup.folder_for(FolderRole::Drafts)?;
            if self.current_draft(saved, folder)? != *saved {
                return Err(Error::Checkpoint);
            }
            let mut expected = saved.attachments.clone();
            let added = match task {
                Transfer::Upload(_, path) => {
                    let (name, bytes) = match upload_file(path) {
                        Ok(v) => v,
                        Err(e) => return Ok(e),
                    };
                    if cancel() {
                        return Ok(TransferResult::Cancelled);
                    }
                    if expected.len() >= 100 {
                        return Ok(TransferResult::Size);
                    }
                    let placed = saved.draft.formatted
                        && saved
                            .draft
                            .looks
                            .pictures(&saved.draft.body)
                            .any(|picture| picture == name);
                    dispatched = true;
                    let data = self.transport.compose(Operation::Upload(
                        &saved.version,
                        &name,
                        &bytes,
                        placed,
                    ))?;
                    let (_, key) = file_id(&data, "CreateAttachment")?;
                    Some((key, name, placed))
                }
                Transfer::Remove(_, id) => {
                    if !belongs(&expected, id) {
                        return Err(Error::Checkpoint);
                    }
                    expected.retain(|f| f.id.as_ref() != Some(id));
                    if cancel() {
                        return Ok(TransferResult::Cancelled);
                    }
                    dispatched = true;
                    let data = self.transport.compose(Operation::Remove(id))?;
                    result(&data, "DeleteAttachment")?;
                    None
                }
                Transfer::Download(..) => unreachable!(),
            };
            let fresh = self.read_draft(&saved.version.item, folder, saved.draft.formatted)?;
            let mut remaining = fresh.attachments.clone();
            if let Some((key, name, placed)) = added {
                if !belongs(&remaining, &key) {
                    return Err(Error::Checkpoint);
                }
                remaining.retain(|a| {
                    a.id.as_ref() != Some(&key) || a.name != name || a.inline != placed
                });
            }
            if fresh.draft != saved.draft || remaining != expected || !fresh.same_original(saved) {
                return Err(Error::Checkpoint);
            }
            self.verify()?;
            Ok(TransferResult::Changed(Box::new(fresh)))
        })();
        match outcome {
            Err(
                Error::Checkpoint
                | Error::Http(_)
                | Error::Protocol
                | Error::Offline
                | Error::ReadUnavailable,
            ) => {
                self.verify()?;
                Ok(if dispatched {
                    TransferResult::Uncertain
                } else if cancel() {
                    TransferResult::Cancelled
                } else {
                    TransferResult::Failed
                })
            }
            other => other,
        }
    }
}

impl Session {
    pub fn transfer(
        &mut self,
        mail: &Mailbox,
        task: &Transfer,
        cancel: impl Fn() -> bool,
    ) -> Result<TransferResult> {
        self.service.transfer(mail, task, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_pictures_are_named_by_their_content() {
        let root = tempfile::tempdir().unwrap();
        let save = |kind: &str, bytes: &[u8]| {
            let source = format!("data:{kind};base64,{}", BASE64_STANDARD.encode(bytes));
            save_picture_in(root.path(), &source)
        };
        let path = save("image/svg+xml", b"\x89PNG\r\n\x1a\nrest").unwrap();
        assert_eq!(path.file_name().unwrap(), "Picture.png");
        assert_eq!(std::fs::read(&path).unwrap(), b"\x89PNG\r\n\x1a\nrest");
        assert!(openable("Picture.jpeg") && openable("Picture.webp"));
        assert!(save("image/png", b"<svg onload='x()'/>").is_none());
        for source in ["https://a.invalid/x.png", "data:image/png,x", "data:", ""] {
            assert!(save_picture_in(root.path(), source).is_none(), "{source}");
        }
    }

    #[test]
    fn only_documents_open_and_viewing_paths_are_private_and_unique() {
        use std::os::unix::fs::PermissionsExt;
        for name in ["plan.PDF", "a.b.docx", "../image001.jpg"] {
            assert!(openable(name), "{name}");
        }
        for name in [
            "run.command",
            "a.pdf.app",
            "x.sh",
            "x.dmg",
            "x.html",
            "x.docm",
            "x.zip",
            "pdf",
            "",
        ] {
            assert!(!openable(name), "{name}");
        }
        let root = tempfile::tempdir().unwrap();
        let root = root.path().join("attachments");
        let first = open_destination_in(&root, "../plan.pdf").unwrap();
        let second = open_destination_in(&root, "plan.pdf").unwrap();
        assert!(first != second && first.starts_with(&root));
        assert_eq!(first.file_name().unwrap(), "plan.pdf");
        let mode = first
            .parent()
            .unwrap()
            .metadata()
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        assert!(matches!(
            publish(&first, b"x", &|| false),
            TransferResult::Downloaded
        ));
        #[cfg(target_os = "macos")]
        {
            let mut mark = [0u8; 64];
            let n = rustix::fs::getxattr(&first, "com.apple.quarantine", &mut mark[..]).unwrap();
            assert!(mark[..n].starts_with(b"0081;"));
        }
    }

    #[test]
    fn downloads_are_private_and_never_replace_existing_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(safe_name("../a/..\\hidden\u{202e}.txt"));
        assert!(p.ends_with("hidden_.txt"));
        assert!(matches!(
            publish(&p, b"test", &|| true),
            TransferResult::Cancelled
        ));
        assert!(!p.exists());
        assert!(matches!(
            publish(&p, b"test", &|| false),
            TransferResult::Downloaded
        ));
        assert_eq!(p.metadata().unwrap().permissions().mode() & 0o077, 0);
        assert!(matches!(
            publish(&p, b"changed", &|| false),
            TransferResult::Exists
        ));
        assert_eq!(std::fs::read(p).unwrap(), b"test");
    }
    #[test]
    fn upload_rejects_links_and_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("file");
        File::create(&p).unwrap().set_len(UPLOAD + 1).unwrap();
        assert!(matches!(upload_file(&p), Err(TransferResult::Size)));
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(p, &link).unwrap();
        assert!(matches!(upload_file(&link), Err(TransferResult::Failed)));
    }
}
