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
                pending.push(TextAttachment {
                    name: file.name(),
                    text,
                });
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
            icon: IconName::File,
            label: format!("{} · {} B", file.name, file.text.len()),
            remove: format!("Remove attachment {}", file.name),
            title: "Remove attachment",
        })
        .collect();
    rsx! {
        StagedList { label: "Attached images", items: pictures, running, onremove: move |index| { images.write().remove(index); } }
        StagedList { label: "Attached text documents", items: documents, running, onremove: move |index| { attachments.write().remove(index); } }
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
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Subtle, availability: if running { Availability::Disabled } else { Availability::Enabled },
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
