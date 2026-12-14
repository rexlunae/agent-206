//! Staging text documents and images on a draft.
use super::Draft;
use crate::conversation::size_label;
use a206_core::{
    Command, ErrorKind, ErrorReport, ImageType, MAX_IMAGE_BYTES, MAX_IMAGES, Reply, TextAttachment,
};
use fc_dioxus::prelude::*;

/// Text attachments and the message together stay within this many bytes.
pub(super) const TEXT_LIMIT: usize = 128 * 1024;
/// At most this many text documents go with one message.
const MAX_TEXT_ATTACHMENTS: usize = 8;

/// The attach control: a label that opens the native file picker, which
/// cannot be a Button. `reading` while chosen files are read and staged.
#[component]
pub(super) fn AttachButton(
    draft: Draft,
    image_input: Option<bool>,
    running: bool,
    reading: Signal<bool>,
    error: Signal<Option<ErrorReport>>,
) -> Element {
    let mut version = use_signal(|| 0_u64);
    let look = ButtonLook {
        variant: ButtonVariant::Ghost,
        size: ButtonSize::Sm,
        icon_only: true,
    }
    .class();
    let Draft {
        mut attachments,
        mut images,
        ..
    } = draft;
    rsx! { label { class: "a206-attach {look}", title: "Attach UTF-8 text documents (128 KiB in all) or up to four PNG, JPEG, GIF or WebP images (2 MiB each)",
        Icon { name: IconName::Attach }
        // A keyed fragment replaces the native input after reading it,
        // so choosing the same file again emits a fresh change event.
        for current in [version()] {
            input { key: "{current}", r#type: "file", multiple: true, aria_label: "Attach text documents or images", disabled: running || reading(),
                onchange: move |event: FormEvent| {
                    let files = event.files();
                    if files.is_empty() { return; }
                    reading.set(true);
                    error.set(None);
                    spawn(async move {
                        let mut pending = attachments();
                        let mut pictures = images();
                        let result = stage(files, &mut pending, &mut pictures, image_input).await;
                        // What was read before a failure stays attached.
                        attachments.set(pending);
                        images.set(pictures);
                        if let Err(report) = result { crate::error::record("attach", &report); error.set(Some(report)) }
                        reading.set(false);
                        version.set(version().wrapping_add(1));
                    });
                }
            }
        }
    } }
}

/// Reads `files` onto `pending` text and `pictures`, staging each image with
/// the gateway, until all are read or one is refused.
async fn stage(
    files: Vec<dioxus::html::FileData>,
    pending: &mut Vec<TextAttachment>,
    pictures: &mut Vec<a206_core::ImageAttachment>,
    image_input: Option<bool>,
) -> Result<(), ErrorReport> {
    let mut total = pending.iter().map(|f| f.text.len()).sum::<usize>();
    for file in files {
        match read_attachment(&file, TEXT_LIMIT - total).await? {
            Read::Text(text) => {
                if pending.len() == MAX_TEXT_ATTACHMENTS {
                    return Err(rejected("Attach at most eight text documents"));
                }
                total += text.len();
                pending.push(TextAttachment::new(file.name(), text));
            }
            Read::Image(data) => {
                if pictures.len() == MAX_IMAGES {
                    return Err(rejected("Attach at most four images"));
                }
                if image_input == Some(false) {
                    return Err(rejected(
                        "The selected model's API reports that it does not accept images",
                    ));
                }
                match crate::call(Command::StageImage {
                    name: file.name(),
                    data,
                })
                .await?
                {
                    Reply::Image(image) => pictures.push(image),
                    _ => {
                        return Err(ErrorReport::new(
                            ErrorKind::Protocol,
                            "Unexpected response to an image attachment",
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// The images and text documents staged on a draft, each removable while no
/// response runs.
#[component]
pub(super) fn StagedAttachments(draft: Draft, running: bool, image_input: Option<bool>) -> Element {
    let Draft {
        mut attachments,
        mut images,
        ..
    } = draft;
    let image_title = if image_input.is_none() {
        "Remove image · this model's API does not report whether it accepts images"
    } else {
        "Remove image"
    };
    let pictures: Vec<_> = images
        .read()
        .iter()
        .map(|image| Staged {
            icon: IconName::Image,
            label: format!("{} · {}", image.name, size_label(image.size)),
            remove: format!("Remove image {}", image.name),
            title: image_title,
        })
        .collect();
    let documents: Vec<_> = attachments
        .read()
        .iter()
        .map(|file| Staged {
            icon: attachment_icon(file),
            label: attachment_label(file),
            remove: format!("Remove attachment {}", file.name),
            title: "Remove attachment",
        })
        .collect();
    rsx! {
        StagedList { label: "Attached images", items: pictures, running, onremove: move |index| { images.write().remove(index); } }
        StagedList { label: "Attached text documents", items: documents, running, onremove: move |index| { attachments.write().remove(index); } }
    }
}

/// A folder's icon for an attached folder, a file's for anything else.
pub(crate) fn attachment_icon(file: &TextAttachment) -> IconName {
    match &file.path {
        Some(path) if path.kind == a206_core::PathKind::Directory => IconName::Folder,
        _ => IconName::File,
    }
}
/// What a chip says of a text attachment: its name and size, and for a
/// folder how many files it includes and leaves out.
pub(crate) fn attachment_label(file: &TextAttachment) -> String {
    let size = size_label(file.text.len() as u64);
    match &file.path {
        Some(path) if path.kind == a206_core::PathKind::Directory => {
            let mut label = format!("{} · {} files · {size}", file.name, path.included);
            if path.omitted > 0 {
                label.push_str(&format!(" · {} left out", path.omitted));
            }
            if path.truncated {
                label.push_str(" · listing cut short");
            }
            if !path.redacted.is_empty() {
                label.push_str(" · credentials removed");
            }
            label
        }
        Some(path) if !path.redacted.is_empty() => {
            format!("{} · {size} · credentials removed", file.name)
        }
        _ => format!("{} · {size}", file.name),
    }
}

/// One staged attachment as its chip shows it.
#[derive(Clone, PartialEq)]
struct Staged {
    icon: IconName,
    label: String,
    /// The remove button's accessible name.
    remove: String,
    title: &'static str,
}

/// A row of removable attachment chips; nothing when `items` is empty.
#[component]
fn StagedList(
    label: &'static str,
    items: Vec<Staged>,
    running: bool,
    onremove: EventHandler<usize>,
) -> Element {
    if items.is_empty() {
        return rsx! {};
    }
    rsx! { div { class: "a206-attachment-chips", aria_label: label,
        for (index, item) in items.into_iter().enumerate() {
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Subtle, availability: Availability::enabled_when(!running),
                aria_label: item.remove, title: item.title,
                onclick: move |_| onremove.call(index),
                Icon { name: item.icon, size: IconSize::Sm } "{item.label}" Icon { name: IconName::Close, size: IconSize::Sm }
            }
        }
    } }
}

/// An attachment as read: an image when its bytes say so, otherwise text.
enum Read {
    Text(String),
    Image(Vec<u8>),
}
/// Read one attachment: an image of at most [`MAX_IMAGE_BYTES`], or text of
/// at most `remaining` bytes.
async fn read_attachment(
    file: &dioxus::html::FileData,
    remaining: usize,
) -> Result<Read, ErrorReport> {
    let bytes = crate::files::read_bounded(file, remaining.max(MAX_IMAGE_BYTES))
        .await
        .map_err(unreadable)?
        .ok_or_else(|| rejected("Images are limited to 2 MiB each"))?;
    if ImageType::sniff(&bytes).is_some() {
        return Ok(Read::Image(bytes));
    }
    if bytes.len() > remaining {
        return Err(rejected("Text attachments exceed 128 KiB"));
    }
    let text = String::from_utf8(bytes).map_err(|error| {
        rejected("Use UTF-8 text documents or PNG, JPEG, GIF or WebP images; PDF and audio attachments are not supported yet")
            .caused_by(ErrorReport::capture(&error, |_| None))
    })?;
    if text.contains('\0') {
        return Err(rejected(
            "Use UTF-8 text documents totaling at most 128 KiB",
        ));
    }
    Ok(Read::Text(text))
}
pub(super) fn rejected(message: &str) -> ErrorReport {
    ErrorReport::new(ErrorKind::InvalidRequest, message)
}
/// Keep the browser or file system's own reason as the cause.
fn unreadable(error: dioxus::CapturedError) -> ErrorReport {
    ErrorReport::new(ErrorKind::Other, "Could not read the attachment")
        .caused_by(ErrorReport::capture(&**error, |_| None))
}

/// Attach `paths` on the gateway's computer to conversation `thread`'s
/// draft: the gateway reads them, text within what the draft leaves of
/// [`TEXT_LIMIT`], and stages images.
pub(super) async fn attach_paths(
    thread: uuid::Uuid,
    draft: Draft,
    paths: Vec<String>,
    image_input: Option<bool>,
) -> Result<(), ErrorReport> {
    let Draft {
        mut attachments,
        mut images,
        text,
        ..
    } = draft;
    let used = text.peek().len()
        + attachments
            .peek()
            .iter()
            .map(|a| a.text.len())
            .sum::<usize>();
    let room = TEXT_LIMIT.saturating_sub(used);
    if room == 0 {
        return Err(rejected("Message and attachments already fill 128 KiB"));
    }
    let read = match crate::call(Command::AttachPaths {
        thread,
        paths,
        room: u32::try_from(room).unwrap_or(u32::MAX),
    })
    .await?
    {
        Reply::AttachedPaths(read) => read,
        _ => {
            return Err(ErrorReport::new(
                ErrorKind::Protocol,
                "Unexpected response to attached paths",
            ));
        }
    };
    if attachments.peek().len() + read.attachments.len() > MAX_TEXT_ATTACHMENTS {
        return Err(rejected("Attach at most eight text documents and folders"));
    }
    if images.peek().len() + read.images.len() > MAX_IMAGES {
        return Err(rejected("Attach at most four images"));
    }
    // As the attach control refuses them: staged images nothing sends are
    // removed by the gateway in time.
    if image_input == Some(false) && !read.images.is_empty() {
        return Err(rejected(
            "The selected model's API reports that it does not accept images",
        ));
    }
    attachments.write().extend(read.attachments);
    images.write().extend(read.images);
    Ok(())
}

/// Attach what was dropped on the composer: by path when the gateway runs
/// on this computer, which reads folders too, otherwise read here as the
/// attach control reads chosen files.
pub(super) async fn attach_dropped(
    thread: uuid::Uuid,
    draft: Draft,
    files: Vec<dioxus::html::FileData>,
    image_input: Option<bool>,
) -> Result<(), ErrorReport> {
    let paths: Vec<String> = files
        .iter()
        .map(|file| file.path())
        .filter(|path| path.is_absolute())
        .map(|path| path.display().to_string())
        .collect();
    if crate::client::gateway_is_local() && paths.len() == files.len() {
        return attach_paths(thread, draft, paths, image_input).await;
    }
    let Draft {
        mut attachments,
        mut images,
        ..
    } = draft;
    let mut pending = attachments();
    let mut pictures = images();
    let result = stage(files, &mut pending, &mut pictures, image_input).await;
    attachments.set(pending);
    images.set(pictures);
    result
}

/// Choose folders to attach, offered only where the gateway runs on this
/// computer: elsewhere a folder picked here is not on the gateway's.
#[component]
pub(super) fn FolderButton(
    thread: uuid::Uuid,
    draft: Draft,
    image_input: Option<bool>,
    running: bool,
    reading: Signal<bool>,
    error: Signal<Option<ErrorReport>>,
) -> Element {
    let mut version = use_signal(|| 0_u64);
    if !crate::client::gateway_is_local() {
        return rsx! {};
    }
    let look = ButtonLook {
        variant: ButtonVariant::Ghost,
        size: ButtonSize::Sm,
        icon_only: true,
    }
    .class();
    rsx! { label { class: "a206-attach {look}", title: "Attach folders: their listing and text files, leaving out what git ignores, within 128 KiB",
        Icon { name: IconName::Folder }
        for current in [version()] {
            input { key: "{current}", r#type: "file", directory: true, multiple: true, aria_label: "Attach folders", disabled: running || reading(),
                onchange: move |event: FormEvent| {
                    let paths: Vec<String> = event.files().iter().map(|file| file.path().display().to_string()).collect();
                    if paths.is_empty() { return; }
                    reading.set(true);
                    error.set(None);
                    spawn(async move {
                        if let Err(report) = attach_paths(thread, draft, paths, image_input).await { crate::error::record("attach", &report); error.set(Some(report)) }
                        reading.set(false);
                        version.set(version().wrapping_add(1));
                    });
                }
            }
        }
    } }
}

/// Where the `@` that ends the draft starts, and the path it holds so far.
/// A path with spaces is written `@"Project Notes/`, its quote left open
/// while it is being completed.
fn mention(draft: &str) -> Option<(usize, &str)> {
    let at_word = |index: usize| {
        draft[..index]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace)
    };
    if let Some(index) = draft.rfind("@\"")
        && at_word(index)
        && !draft[index + 2..].contains('"')
    {
        return Some((index, &draft[index + 2..]));
    }
    if draft.ends_with(char::is_whitespace) {
        return None;
    }
    let start = draft
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(index, c)| index + c.len_utf8());
    draft[start..].strip_prefix('@').map(|path| (start, path))
}

/// The path an `@` at the end of the draft is completing, if any.
pub(crate) fn mentioned(draft: &str) -> Option<&str> {
    mention(draft).map(|(_, path)| path)
}

/// The draft with its trailing `@` mention replaced by `with`.
pub(crate) fn replace_mention(draft: &str, with: &str) -> String {
    let start = mention(draft).map_or(draft.len(), |(start, _)| start);
    format!("{}{with}", &draft[..start])
}

/// `path` as a mention to keep completing: quoted when it holds spaces.
pub(crate) fn mention_of(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}")
    } else {
        format!("@{path}")
    }
}

/// Files and folders completing an `@` typed at the end of the draft:
/// choosing a file attaches it, choosing a folder opens it, and a folder
/// already typed can be attached whole.
#[component]
pub(super) fn PathSuggestions(
    thread: uuid::Uuid,
    draft: Draft,
    image_input: Option<bool>,
    running: bool,
    reading: Signal<bool>,
    error: Signal<Option<ErrorReport>>,
) -> Element {
    let mut text = draft.text;
    let partial = mentioned(&text.read()).map(str::to_owned);
    let found = use_resource(use_reactive!(|partial| async move {
        let partial = partial?;
        match crate::call(Command::SuggestPaths { thread, partial }).await {
            Ok(Reply::PathSuggestions(found)) => Some(found),
            _ => None,
        }
    }));
    let Some(partial) = partial else {
        return rsx! {};
    };
    let found = found.read().clone().flatten().unwrap_or_default();
    let whole = partial.ends_with('/').then(|| partial.clone());
    if found.is_empty() && whole.is_none() {
        return rsx! {};
    }
    let mut attach = move |path: String| {
        let rest = replace_mention(&text.peek(), "").trim_end().to_owned();
        text.set(rest);
        reading.set(true);
        error.set(None);
        spawn(async move {
            if let Err(report) = attach_paths(thread, draft, vec![path], image_input).await {
                crate::error::record("attach", &report);
                error.set(Some(report));
            }
            reading.set(false);
        });
    };
    rsx! { List { class: "a206-slash-commands", aria_label: "Files and folders · choose a file to attach it",
        if let Some(folder) = whole {
            ListItem { key: "attach-{folder}", headline: rsx! { "Attach {folder}" }, supporting: rsx! { "The folder's listing and text files, leaving out what git ignores" },
                action: ListAction::Button(EventHandler::new(move |_| if !running { attach(folder.clone()) })) }
        }
        for suggestion in found {
            ListItem { key: "{suggestion.path}", headline: rsx! { "{suggestion.path}" },
                supporting: rsx! { if suggestion.kind == a206_core::PathKind::Directory { "Folder · open" } else { "File · attach" } },
                action: ListAction::Button(EventHandler::new(move |_| {
                    if suggestion.kind == a206_core::PathKind::Directory {
                        let opened = replace_mention(&text.peek(), &mention_of(&suggestion.path));
                        text.set(opened);
                    } else if !running {
                        attach(suggestion.path.clone());
                    }
                })) }
        }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{AttachedPath, PathKind};

    #[test]
    fn only_an_at_word_ending_the_draft_is_a_path_being_typed() {
        assert_eq!(mentioned("look at @src/ma"), Some("src/ma"));
        assert_eq!(mentioned("@"), Some(""));
        assert_eq!(mentioned("look at @src "), None);
        assert_eq!(mentioned("mail me@example"), None);
        assert_eq!(mentioned("no mention"), None);
        assert_eq!(
            replace_mention("look at @src/ma", "@src/main/"),
            "look at @src/main/"
        );
        assert_eq!(replace_mention("@src", ""), "");
        // A multi-byte space before the word is kept whole.
        assert_eq!(replace_mention("a\u{3000}@b", "@c"), "a\u{3000}@c");
        // A folder with spaces stays one mention, quoted until it is done.
        let opened = replace_mention("Review @Pro", &mention_of("Project Notes/"));
        assert_eq!(opened, "Review @\"Project Notes/");
        assert_eq!(mentioned(&opened), Some("Project Notes/"));
        assert_eq!(
            replace_mention(&opened, &mention_of("Project Notes/a b/")),
            "Review @\"Project Notes/a b/"
        );
        assert_eq!(replace_mention(&opened, "").trim_end(), "Review");
        assert_eq!(mentioned("@\"Project Notes/\" done"), None);
        assert_eq!(mention_of("src/"), "@src/");
    }

    #[test]
    fn a_folder_chip_says_what_it_includes_and_leaves_out() {
        let name = uuid::Uuid::new_v4().to_string();
        let mut file = TextAttachment::new(format!("{name}/"), "x".repeat(10));
        assert_eq!(attachment_icon(&file), IconName::File);
        file.path = Some(AttachedPath {
            path: format!("/{name}"),
            kind: PathKind::Directory,
            included: 3,
            omitted: 2,
            truncated: true,
            redacted: vec![],
        });
        assert_eq!(attachment_icon(&file), IconName::Folder);
        let label = attachment_label(&file);
        assert!(
            label.starts_with(&format!("{name}/ · 3 files · ")),
            "{label}"
        );
        assert!(
            label.ends_with(" · 2 left out · listing cut short"),
            "{label}"
        );
    }
}
