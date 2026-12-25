//! Files the gateway downloads, with how far each is.
use super::{Pages, Shell};
use crate::forms::{self, Form, Saving};
use crate::ui::{self, Colors};
use a206_core::words::bytes;
use a206_core::{Command, Download, DownloadState};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, Entity, FontWeight, SharedString, Window, div};

/// How much of it is there, in words.
fn amount(download: &Download) -> String {
    let received = bytes(download.received);
    match download.total {
        Some(total) if download.state != DownloadState::Complete => {
            format!("{received} of {}", bytes(total))
        }
        _ => received,
    }
}

/// How much of it is there, of a hundred; unknown without its size.
fn share(download: &Download) -> Option<f32> {
    let total = download.total.filter(|total| *total > 0)?;
    Some((download.received as f64 / total as f64 * 100.0).clamp(0.0, 100.0) as f32)
}

/// Those under way first, then the newest: the gateway lists them as they
/// were started.
fn in_order(downloads: &[Download]) -> Vec<&Download> {
    let mut shown: Vec<&Download> = downloads.iter().rev().collect();
    shown.sort_by_key(|download| !download.state.is_active());
    shown
}

/// One download: how far it is, and why it failed. `whose` says what it is
/// for, where the page does not.
pub fn row(shell: &Shell, download: &Download, whose: Option<Div>, ready: bool, cx: &App) -> Div {
    let c = Colors::of(cx);
    let id = download.id;
    let (tone, state) = download.state.words();
    let active = download.state.is_active();
    let cancel = active.then(|| {
        let shell = shell.clone();
        ui::button(
            id,
            "Cancel",
            ButtonVariant::Ghost,
            ready,
            move |_, _, cx| {
                let command = Command::CancelDownload { id };
                shell.send("Cancelling the download", command, cx);
            },
        )
    });
    let progress = (download.state == DownloadState::Running).then(|| {
        let bar = Progress::new(SharedString::from(format!("download-bar-{id}")))
            .accessibility_label(format!("{} downloaded", download.name));
        match share(download) {
            Some(share) => bar.value(share),
            None => bar.loading(true),
        }
    });
    let failure = download.failure_report();
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .py_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .text_sm()
                .child(
                    Icon::new(
                        SharedString::from(format!("download-icon-{id}")),
                        IconName::Download,
                    )
                    .size(IconSize::Sm)
                    .color(if active { c.accent_text } else { c.muted })
                    .decorative(),
                )
                .child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::MEDIUM)
                        .child(download.name.clone()),
                )
                .child(
                    ui::clipped(download.source.clone())
                        .text_xs()
                        .text_color(c.muted),
                )
                .children(whose)
                .child(ui::small(amount(download), cx).flex_none())
                .child(ui::status_pill(state, tone, cx).flex_none())
                .children(cancel),
        )
        .children(progress)
        .children(failure.map(|report| ui::problem("It failed", &report, cx)))
}

pub fn render(pages: &Pages, cx: &mut Context<Pages>) -> Div {
    let shell = pages.shell.clone();
    let gateway = shell.gateway.read(cx);
    let (snapshot, ready) = (gateway.snapshot.clone(), gateway.ready());
    let body = if snapshot.downloads.is_empty() {
        div().child(
            EmptyState::new("downloads-empty", "No downloads")
                .icon(IconName::Download)
                .description("The gateway keeps downloading after this window is closed."),
        )
    } else {
        let rows = in_order(&snapshot.downloads).into_iter();
        let rows = rows.map(|download| {
            let engine = download.joshua_instance;
            let engine = engine.and_then(|id| snapshot.joshua_instance(id));
            let whose = engine.map(|engine| {
                let words = format!("For {}", engine.config.name);
                ui::chip(words, ui::Tone::Info, cx)
            });
            row(&shell, download, whose, ready, cx)
        });
        let rows = div().flex().flex_col().children(rows);
        ui::card("Downloads", rows, cx)
    };
    let add = ui::button(
        "downloads",
        "New download",
        ButtonVariant::Primary,
        ready,
        move |_, window, cx| open(&shell, window, cx),
    );
    ui::page(
        "downloads-page",
        IconName::Download,
        "Downloads",
        div().child(add),
        body,
        cx,
    )
}

fn open(shell: &Shell, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let form = cx.new(|cx| NewDownload::new(shell, window, cx));
    let address = form.read(cx).address.clone();
    forms::open("New download", 560., form, window, cx);
    address.update(cx, |address, cx| address.focus(window, cx));
}

struct NewDownload {
    shell: Shell,
    address: Entity<InputState>,
    name: Entity<InputState>,
    /// The name taken from the address, replaced as the address changes
    /// unless the user wrote another.
    suggested: String,
    digest: Entity<InputState>,
    for_joshua: bool,
    saving: Saving,
}

impl NewDownload {
    fn new(shell: Shell, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address = forms::line("", "https://", window, cx);
        cx.subscribe_in(&address, window, |form, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                form.suggest(window, cx);
            }
        })
        .detach();
        Self {
            shell,
            address,
            name: forms::line("", "", window, cx),
            suggested: String::new(),
            digest: forms::line("", "", window, cx),
            for_joshua: false,
            saving: Saving::default(),
        }
    }

    fn suggest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let named = Download::name_in(&forms::written(&self.address, cx));
        let named = named.unwrap_or_default();
        if forms::written(&self.name, cx) == self.suggested {
            let name = named.clone();
            self.name
                .update(cx, |field, cx| field.set_value(name, window, cx));
        }
        self.suggested = named;
    }
}

/// Whether `written` is a SHA-256 digest, or nothing.
fn is_digest(written: &str) -> bool {
    written.is_empty()
        || (written.len() == 64 && written.bytes().all(|digit| digit.is_ascii_hexdigit()))
}

impl Form for NewDownload {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let written = |field| !forms::written(field, cx).is_empty();
        forms::lacking([
            (written(&self.address), "an address"),
            (written(&self.name), "a file name"),
            (
                is_digest(&forms::written(&self.digest, cx)),
                "a SHA-256 of 64 hexadecimal digits",
            ),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let digest = forms::written(&self.digest, cx);
        let command = Command::Download {
            url: forms::written(&self.address, cx),
            name: forms::written(&self.name, cx),
            sha256: (!digest.is_empty()).then_some(digest),
            models_directory: self.for_joshua,
        };
        let gateway = self.shell.gateway.clone();
        let doing = "Starting the download";
        forms::save(self, &gateway, doing, command, window, cx, |_, _, _| {});
    }
}

impl Render for NewDownload {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let joshua = ui::check(
            "Save it in ~/models, for Joshua",
            self.for_joshua,
            cx.listener(|form, on: &bool, _, cx| {
                form.for_joshua = *on;
                cx.notify();
            }),
        );
        forms::fields()
            .child(forms::line_field("Address", None, &self.address, cx))
            .child(forms::line_field("File name", None, &self.name, cx))
            .child(forms::line_field(
                "Expected SHA-256",
                Some("Optional. A file with another one is refused."),
                &self.digest,
                cx,
            ))
            .child(div().flex().child(joshua))
            .child(forms::footer(self, "Download", cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Id;

    fn download(state: DownloadState, received: u64, total: Option<u64>) -> Download {
        Download {
            id: Id::new_v4(),
            name: Id::new_v4().to_string(),
            source: String::new(),
            received,
            total,
            state,
            error: None,
            sha256: None,
            failure: None,
            joshua_instance: None,
        }
    }

    #[test]
    fn a_download_says_how_much_of_what_is_known_is_there() {
        let half = download(DownloadState::Running, 512, Some(1024));
        assert_eq!(amount(&half), "512 B of 1 KiB");
        assert_eq!(share(&half), Some(50.0));
        let unknown = download(DownloadState::Running, 512, None);
        assert_eq!(amount(&unknown), "512 B");
        assert_eq!(share(&unknown), None);
        let done = download(DownloadState::Complete, 1024, Some(1024));
        assert_eq!(amount(&done), "1 KiB");
        assert_eq!(share(&download(DownloadState::Queued, 0, Some(0))), None);
    }

    #[test]
    fn those_under_way_come_first_then_the_newest() {
        let all = [
            download(DownloadState::Complete, 1, None),
            download(DownloadState::Running, 1, None),
            download(DownloadState::Failed, 1, None),
            download(DownloadState::Queued, 1, None),
        ];
        let order: Vec<Id> = in_order(&all).iter().map(|download| download.id).collect();
        assert_eq!(order, [all[3].id, all[1].id, all[2].id, all[0].id]);
    }

    #[test]
    fn a_digest_is_64_hexadecimal_digits_or_left_out() {
        let digest = format!("{0}{0}", Id::new_v4().simple());
        assert!(is_digest(""));
        assert!(is_digest(&digest));
        assert!(!is_digest(&digest[1..]));
        assert!(!is_digest(&digest.replacen(|_: char| true, "x", 1)));
    }
}
