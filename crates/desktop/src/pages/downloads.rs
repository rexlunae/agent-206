//! Files the gateway downloads, with Pause/Resume, BitTorrent peer info, and
//! unified grouping for multi-chunk split GGUF model downloads.
use super::Shell;
use crate::forms::{self, Form, Saving};
use crate::ui::{self, Colors, Tone};
use a206_core::words::bytes;
use a206_core::{Command, Download, DownloadState, DownloadTransport, ErrorReport, Id};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, Entity, FontWeight, SharedString, Window, div};
use std::collections::{BTreeMap, HashSet};

/// How much of it is there, in words.
fn amount(download: &Download) -> String {
    amount_totals(
        download.received,
        download.total,
        download.state == DownloadState::Complete,
    )
}

fn amount_totals(received: u64, total: Option<u64>, complete: bool) -> String {
    let got = bytes(received);
    match total {
        Some(total) if !complete => format!("{got} of {}", bytes(total)),
        _ => got,
    }
}

/// How much of it is there, of a hundred; unknown without its size.
fn share(download: &Download) -> Option<f32> {
    share_totals(download.received, download.total)
}

fn share_totals(received: u64, total: Option<u64>) -> Option<f32> {
    let total = total.filter(|total| *total > 0)?;
    Some((received as f64 / total as f64 * 100.0).clamp(0.0, 100.0) as f32)
}

/// A top-level item on the Downloads page: either one standalone transfer or a
/// multi-chunk model group collapsed into one entry.
pub enum DownloadEntry<'a> {
    Single(&'a Download),
    Group {
        group_id: Id,
        label: String,
        parts: Vec<&'a Download>,
    },
}

impl<'a> DownloadEntry<'a> {
    fn sort_rank(&self) -> u8 {
        match self {
            Self::Single(d) => match d.state {
                DownloadState::Running | DownloadState::Queued => 0,
                DownloadState::Paused => 1,
                _ => 2,
            },
            Self::Group { parts, .. } => {
                if parts.iter().any(|d| d.state.is_active()) {
                    0
                } else if parts.iter().any(|d| d.state == DownloadState::Paused) {
                    1
                } else {
                    2
                }
            }
        }
    }
}

/// Collapse downloads sharing a [`a206_core::DownloadGroup`] into unified
/// entries while preserving standalone downloads, active items first.
pub fn grouped_entries(downloads: &[Download]) -> Vec<DownloadEntry<'_>> {
    let mut groups: BTreeMap<Id, (usize, String, Vec<&Download>)> = BTreeMap::new();
    let mut ordered: Vec<(usize, Option<Id>, Option<&Download>)> = Vec::new();

    for (pos, download) in downloads.iter().rev().enumerate() {
        if let Some(group) = &download.group {
            let entry = groups
                .entry(group.id)
                .or_insert_with(|| (pos, group.label.clone(), Vec::new()));
            entry.2.push(download);
            if entry.2.len() == 1 {
                ordered.push((pos, Some(group.id), None));
            }
        } else {
            ordered.push((pos, None, Some(download)));
        }
    }

    let mut entries = Vec::with_capacity(ordered.len());
    for (_, group_id, single) in ordered {
        if let Some(gid) = group_id {
            if let Some((_, label, mut parts)) = groups.remove(&gid) {
                parts.sort_by_key(|d| d.group.as_ref().map_or(0, |g| g.part_index));
                entries.push(DownloadEntry::Group {
                    group_id: gid,
                    label,
                    parts,
                });
            }
        } else if let Some(d) = single {
            entries.push(DownloadEntry::Single(d));
        }
    }
    entries.sort_by_key(DownloadEntry::sort_rank);
    entries
}

/// Aggregate state, byte progress, and peer count for a multi-chunk group.
pub struct GroupSummary {
    pub state: DownloadState,
    pub received: u64,
    pub total: Option<u64>,
    pub done_parts: usize,
    pub total_parts: usize,
    pub transport: DownloadTransport,
    pub peers: Option<u32>,
    pub resumable: bool,
    pub first_failure: Option<ErrorReport>,
}

pub fn summarize_group(parts: &[&Download]) -> GroupSummary {
    let any_running = parts.iter().any(|d| d.state == DownloadState::Running);
    let any_queued = parts.iter().any(|d| d.state == DownloadState::Queued);
    let any_paused = parts.iter().any(|d| d.state == DownloadState::Paused);
    let any_failed = parts.iter().any(|d| d.state == DownloadState::Failed);
    let all_complete =
        !parts.is_empty() && parts.iter().all(|d| d.state == DownloadState::Complete);
    let all_cancelled =
        !parts.is_empty() && parts.iter().all(|d| d.state == DownloadState::Cancelled);

    let state = if any_running {
        DownloadState::Running
    } else if any_queued {
        DownloadState::Queued
    } else if any_paused {
        DownloadState::Paused
    } else if all_complete {
        DownloadState::Complete
    } else if any_failed {
        DownloadState::Failed
    } else if all_cancelled {
        DownloadState::Cancelled
    } else {
        DownloadState::Failed
    };

    let received = parts
        .iter()
        .fold(0u64, |acc, d| acc.saturating_add(d.received));
    let total = if parts.iter().all(|d| d.total.is_some()) {
        Some(
            parts
                .iter()
                .fold(0u64, |acc, d| acc.saturating_add(d.total.unwrap_or(0))),
        )
    } else {
        None
    };
    let done_parts = parts
        .iter()
        .filter(|d| d.state == DownloadState::Complete)
        .count();
    let total_parts = parts
        .first()
        .and_then(|d| d.group.as_ref().map(|g| usize::from(g.part_total)))
        .unwrap_or(parts.len())
        .max(parts.len());
    let transport = parts
        .first()
        .map_or(DownloadTransport::Http, |d| d.transport);
    let peers = parts.iter().filter_map(|d| d.peers).max();
    let resumable = parts.iter().any(|d| d.resumable);
    let first_failure = parts.iter().find_map(|d| d.failure_report());

    GroupSummary {
        state,
        received,
        total,
        done_parts,
        total_parts,
        transport,
        peers,
        resumable,
        first_failure,
    }
}

fn transport_chip(transport: DownloadTransport, peers: Option<u32>, cx: &App) -> Option<Div> {
    if transport != DownloadTransport::BitTorrent {
        return None;
    }
    let label = match peers {
        Some(n) if n > 0 => format!("BitTorrent · {n} peers"),
        _ => "BitTorrent".to_owned(),
    };
    Some(ui::chip(label, Tone::Accent, cx))
}

fn guard_outdated(shell: &Shell, doing: &str, feature: &str, cx: &mut App) -> bool {
    let outdated = crate::vault::pair::running(shell.gateway.read(cx))
        .is_some_and(|info| info.is_outdated(a206_core::BUILD_ID));
    if !outdated {
        return false;
    }
    shell.gateway.update(cx, |gateway, cx| {
        gateway.failure = Some(crate::gateway::Failure {
            doing: doing.to_owned(),
            report: super::models::outdated_gateway_error(feature),
        });
        cx.notify();
    });
    true
}

/// One standalone download: progress, Pause/Resume/Cancel, and failure detail.
pub fn row(shell: &Shell, download: &Download, whose: Option<Div>, ready: bool, cx: &App) -> Div {
    let c = Colors::of(cx);
    let id = download.id;
    let (tone, state) = download.state.words();
    let active = download.state.is_active();
    let paused = download.state == DownloadState::Paused;
    let incomplete = download.state.is_incomplete();

    let pause = (active && download.resumable).then(|| {
        let shell = shell.clone();
        ui::button(
            format!("download-pause-{id}"),
            "Pause",
            ButtonVariant::Ghost,
            ready,
            move |_, _, cx| {
                if !guard_outdated(
                    &shell,
                    "Pausing the download",
                    "pausing or resuming downloads",
                    cx,
                ) {
                    shell.send("Pausing the download", Command::PauseDownload { id }, cx);
                }
            },
        )
    });
    let resume = (paused && download.resumable).then(|| {
        let shell = shell.clone();
        ui::button(
            format!("download-resume-{id}"),
            "Resume",
            ButtonVariant::Secondary,
            ready,
            move |_, _, cx| {
                if !guard_outdated(
                    &shell,
                    "Resuming the download",
                    "pausing or resuming downloads",
                    cx,
                ) {
                    shell.send("Resuming the download", Command::ResumeDownload { id }, cx);
                }
            },
        )
    });
    let cancel = incomplete.then(|| {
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
    let progress = (download.state == DownloadState::Running || paused).then(|| {
        let bar = Progress::new(SharedString::from(format!("download-bar-{id}")))
            .accessibility_label(format!("{} downloaded", download.name));
        match share(download) {
            Some(share) => bar.value(share),
            None if active => bar.loading(true),
            None => bar.value(0.0),
        }
    });
    let failure = download.failure_report();
    let p2p = transport_chip(download.transport, download.peers, cx);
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
                .children(p2p)
                .children(whose)
                .child(ui::small(amount(download), cx).flex_none())
                .child(ui::status_pill(state, tone, cx).flex_none())
                .children(pause)
                .children(resume)
                .children(cancel),
        )
        .children(progress)
        .children(failure.map(|report| ui::problem("It failed", &report, cx)))
}

/// One unified multi-chunk model download group: combined progress, single
/// Pause/Resume/Cancel, and optional expandable per-shard detail.
#[allow(clippy::too_many_arguments)]
pub fn group_row(
    shell: &Shell,
    group_id: Id,
    label: &str,
    parts: &[&Download],
    whose: Option<Div>,
    expanded: bool,
    toggle: Option<gpui_kit::AnyElement>,
    ready: bool,
    cx: &App,
) -> Div {
    let c = Colors::of(cx);
    let summary = summarize_group(parts);
    let (tone, state_label) = summary.state.words();
    let active = summary.state.is_active();
    let paused = summary.state == DownloadState::Paused;
    let incomplete = summary.state.is_incomplete();

    let pause = (active && summary.resumable).then(|| {
        let shell = shell.clone();
        ui::button(
            format!("group-pause-{group_id}"),
            "Pause",
            ButtonVariant::Ghost,
            ready,
            move |_, _, cx| {
                if !guard_outdated(
                    &shell,
                    "Pausing the model download",
                    "pausing or resuming multi-part downloads",
                    cx,
                ) {
                    shell.send(
                        "Pausing the model download",
                        Command::PauseDownloadGroup { group_id },
                        cx,
                    );
                }
            },
        )
    });
    let resume = (paused && summary.resumable).then(|| {
        let shell = shell.clone();
        ui::button(
            format!("group-resume-{group_id}"),
            "Resume",
            ButtonVariant::Secondary,
            ready,
            move |_, _, cx| {
                if !guard_outdated(
                    &shell,
                    "Resuming the model download",
                    "pausing or resuming multi-part downloads",
                    cx,
                ) {
                    shell.send(
                        "Resuming the model download",
                        Command::ResumeDownloadGroup { group_id },
                        cx,
                    );
                }
            },
        )
    });
    let cancel = incomplete.then(|| {
        let shell = shell.clone();
        ui::button(
            format!("group-cancel-{group_id}"),
            "Cancel",
            ButtonVariant::Ghost,
            ready,
            move |_, _, cx| {
                if !guard_outdated(
                    &shell,
                    "Cancelling the model download",
                    "grouped model downloads",
                    cx,
                ) {
                    shell.send(
                        "Cancelling the model download",
                        Command::CancelDownloadGroup { group_id },
                        cx,
                    );
                }
            },
        )
    });
    let progress = (summary.state == DownloadState::Running || paused).then(|| {
        let bar = Progress::new(SharedString::from(format!("download-group-bar-{group_id}")))
            .accessibility_label(format!("{label} downloaded"));
        match share_totals(summary.received, summary.total) {
            Some(share) => bar.value(share),
            None if active => bar.loading(true),
            None => bar.value(0.0),
        }
    });
    let p2p = transport_chip(summary.transport, summary.peers, cx);
    let parts_chip = ui::chip(
        format!("{}/{} parts", summary.done_parts, summary.total_parts),
        Tone::Neutral,
        cx,
    );
    let source = parts.first().map(|d| d.source.clone()).unwrap_or_default();

    let mut box_div = div()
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
                        SharedString::from(format!("download-group-icon-{group_id}")),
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
                        .child(label.to_owned()),
                )
                .child(ui::clipped(source).text_xs().text_color(c.muted))
                .child(parts_chip)
                .children(p2p)
                .children(whose)
                .child(
                    ui::small(
                        amount_totals(
                            summary.received,
                            summary.total,
                            summary.state == DownloadState::Complete,
                        ),
                        cx,
                    )
                    .flex_none(),
                )
                .child(ui::status_pill(state_label, tone, cx).flex_none())
                .children(pause)
                .children(resume)
                .children(cancel)
                .children(toggle),
        )
        .children(progress)
        .children(
            summary
                .first_failure
                .map(|report| ui::problem("Part of the model failed", &report, cx)),
        );

    if expanded {
        let mut details = div()
            .pl_6()
            .flex()
            .flex_col()
            .gap_1()
            .border_l_1()
            .border_color(c.border_subtle);
        for part in parts {
            let (ptone, pstate) = part.state.words();
            details = details.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_xs()
                    .py_0p5()
                    .child(ui::clipped(part.name.clone()))
                    .child(ui::small(amount(part), cx).flex_none())
                    .child(ui::status_pill(pstate, ptone, cx).flex_none()),
            );
        }
        box_div = box_div.child(details);
    }
    box_div
}

/// Stateful Downloads page remembering which multi-chunk download groups are expanded.
pub struct DownloadsPage {
    shell: Shell,
    expanded: HashSet<Id>,
}

impl DownloadsPage {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            expanded: HashSet::new(),
        }
    }
}

impl Render for DownloadsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = self.shell.clone();
        let gateway = shell.gateway.read(cx);
        let (snapshot, ready) = (gateway.snapshot.clone(), gateway.ready());
        let body = if snapshot.downloads.is_empty() {
            div().child(
                EmptyState::new("downloads-empty", "No downloads")
                    .icon(IconName::Download)
                    .description("The gateway keeps downloading after this window is closed."),
            )
        } else {
            let entries = grouped_entries(&snapshot.downloads);
            let rows: Vec<_> = entries
                .into_iter()
                .map(|entry| match entry {
                    DownloadEntry::Single(download) => {
                        let whose = download
                            .joshua_instance
                            .and_then(|id| snapshot.joshua_instance(id))
                            .map(|engine| {
                                ui::chip(format!("For {}", engine.config.name), Tone::Info, cx)
                            });
                        row(&shell, download, whose, ready, cx)
                    }
                    DownloadEntry::Group {
                        group_id,
                        label,
                        parts,
                    } => {
                        let whose = parts
                            .first()
                            .and_then(|d| d.joshua_instance)
                            .and_then(|id| snapshot.joshua_instance(id))
                            .map(|engine| {
                                ui::chip(format!("For {}", engine.config.name), Tone::Info, cx)
                            });
                        let expanded = self.expanded.contains(&group_id);
                        let toggle_label = if expanded { "Hide parts" } else { "Show parts" };
                        let toggle = ui::button(
                            format!("group-toggle-{group_id}"),
                            toggle_label,
                            ButtonVariant::Ghost,
                            true,
                            cx.listener(move |page, _, _, cx| {
                                if !page.expanded.remove(&group_id) {
                                    page.expanded.insert(group_id);
                                }
                                cx.notify();
                            }),
                        );
                        group_row(
                            &shell,
                            group_id,
                            &label,
                            &parts,
                            whose,
                            expanded,
                            Some(toggle),
                            ready,
                            cx,
                        )
                    }
                })
                .collect();
            ui::card("Downloads", div().flex().flex_col().children(rows), cx)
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
    use a206_core::{DownloadGroup, Id};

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
            group: None,
            resumable: true,
            transport: DownloadTransport::Http,
            peers: None,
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
            download(DownloadState::Paused, 1, None),
            download(DownloadState::Failed, 1, None),
            download(DownloadState::Queued, 1, None),
        ];
        let order: Vec<Id> = grouped_entries(&all)
            .into_iter()
            .map(|entry| match entry {
                DownloadEntry::Single(download) => download.id,
                DownloadEntry::Group { group_id, .. } => group_id,
            })
            .collect();
        assert_eq!(
            order,
            [all[4].id, all[1].id, all[2].id, all[3].id, all[0].id]
        );
    }

    #[test]
    fn grouped_entries_collapse_multi_chunk_shards_and_sum_progress() {
        let gid = Id::new_v4();
        let mut p1 = download(DownloadState::Complete, 100, Some(100));
        p1.group = Some(Box::new(DownloadGroup {
            id: gid,
            label: "demo-Q4_K_M.gguf".into(),
            part_index: 1,
            part_total: 2,
        }));
        let mut p2 = download(DownloadState::Paused, 50, Some(200));
        p2.group = Some(Box::new(DownloadGroup {
            id: gid,
            label: "demo-Q4_K_M.gguf".into(),
            part_index: 2,
            part_total: 2,
        }));
        let single = download(DownloadState::Complete, 10, Some(10));

        let all = [single, p1, p2];
        let entries = grouped_entries(&all);
        assert_eq!(entries.len(), 2);
        let DownloadEntry::Group { label, parts, .. } = &entries[0] else {
            panic!("expected paused group first");
        };
        assert_eq!(label, "demo-Q4_K_M.gguf");
        assert_eq!(parts.len(), 2);
        let summary = summarize_group(parts);
        assert_eq!(summary.state, DownloadState::Paused);
        assert_eq!(summary.received, 150);
        assert_eq!(summary.total, Some(300));
        assert_eq!(summary.done_parts, 1);
        assert_eq!(summary.total_parts, 2);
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
