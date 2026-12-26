//! Dedicated Model Browser page organized by source (Hugging Face, OpenFace,
//! and extensible future sources), with mirror selection, multi-chunk split
//! GGUF collapsing, and inline Pause/Resume/Cancel controls.
use super::Shell;
use super::downloads;
use crate::forms;
use crate::gateway;
use crate::places::{Place, Section};
use crate::ui::{self, Colors, Pressable as _, Tone};
use a206_core::words::bytes;
use a206_core::{
    Command, Download, DownloadState, ErrorReport, GgufModelEntry, HubGgufFile, HubModelSummary,
    Id, JoshuaInstanceState, ModelSource, OpenFaceMirror, Reply, group_gguf_files,
};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, Entity, FontWeight, SharedString, Window, div, px,
};
use std::collections::HashSet;

const MOST: u16 = 30;
const DEFAULT_OPENFACE_MIRROR: &str = "https://us.mirror.openface.co";

/// Whether the running gateway is known to predate multi-source model browsing
/// and resumable/grouped download commands. Build mismatches alone do NOT block
/// commands when the running gateway advertises `model_sources: true`.
pub(crate) fn lacks_model_sources(gateway: &crate::gateway::Gateway) -> bool {
    crate::vault::pair::running(gateway).is_some_and(|info| !info.model_sources)
}

pub(crate) fn outdated_gateway_error(feature: &str) -> ErrorReport {
    ErrorReport::new(
        a206_core::ErrorKind::Protocol,
        format!(
            "The running gateway is an older build that does not support {feature} yet. Restart the gateway from the banner above or Settings → Gateway."
        ),
    )
}

/// Wrap an underlying `ErrorReport` with outdated-gateway restart guidance while
/// preserving its cause chain and correlation ID (`AGENTS.md`, `INV-007`).
pub(crate) fn outdated_gateway_error_with_cause(feature: &str, cause: ErrorReport) -> ErrorReport {
    let correlation = cause.correlation;
    let mut wrapped = outdated_gateway_error(feature).caused_by(cause);
    if let Some(id) = correlation {
        wrapped = wrapped.with_correlation(id);
    }
    wrapped
}

enum Found<T> {
    Nothing,
    Asking,
    Here(Vec<T>),
    Failed(ErrorReport),
}

/// Model browser organized by source (Hugging Face, OpenFace).
pub struct ModelsPage {
    shell: Shell,
    /// Target Joshua engine receiving downloaded models; falls back to the first configured engine.
    engine: Option<Id>,
    /// Active catalog source on the left source rail.
    source: ModelSource,
    /// Selected OpenFace HTTPS catalog mirror URL.
    openface_mirror: String,
    /// Live OpenFace mirrors fetched from `/api/v1/mirrors`.
    mirrors: Vec<OpenFaceMirror>,
    mirrors_loading: bool,
    wanted: Entity<InputState>,
    asked: u64,
    found: Found<HubModelSummary>,
    /// Opened repository and its GGUF files.
    repo: Option<(String, Found<HubGgufFile>)>,
    /// Logical group key currently being queued.
    queueing: Option<String>,
    /// Logical group key whose download request was refused.
    refused: Option<(String, ErrorReport)>,
    /// Multi-chunk entries expanded to show individual shard files.
    expanded_entries: HashSet<String>,
}

impl ModelsPage {
    pub fn new(shell: Shell, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let wanted = forms::line("", "A model’s name, or owner/repository", window, cx);
        cx.subscribe_in(&wanted, window, |page: &mut Self, _, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                page.search(cx);
            }
        })
        .detach();
        Self {
            shell,
            engine: None,
            source: ModelSource::HuggingFace,
            openface_mirror: DEFAULT_OPENFACE_MIRROR.to_owned(),
            mirrors: Vec::new(),
            mirrors_loading: false,
            wanted,
            asked: 0,
            found: Found::Nothing,
            repo: None,
            queueing: None,
            refused: None,
            expanded_entries: HashSet::new(),
        }
    }

    pub fn select_engine(&mut self, id: Id, cx: &mut Context<Self>) {
        self.engine = Some(id);
        cx.notify();
    }

    fn effective_engine(&self, cx: &App) -> Option<JoshuaInstanceState> {
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        if let Some(id) = self.engine
            && let Some(found) = snapshot.joshua_instance(id)
        {
            return Some(found.clone());
        }
        snapshot.joshua_instances.first().cloned()
    }

    fn switch_source(&mut self, source: ModelSource, cx: &mut Context<Self>) {
        if self.source == source {
            return;
        }
        self.source = source;
        self.asked += 1;
        self.found = Found::Nothing;
        self.repo = None;
        self.refused = None;
        self.expanded_entries.clear();
        if source == ModelSource::OpenFace && self.mirrors.is_empty() && !self.mirrors_loading {
            self.load_mirrors(cx);
        }
        if !forms::written(&self.wanted, cx).is_empty() {
            self.search(cx);
        } else {
            cx.notify();
        }
    }

    fn lacks_model_sources(&self, cx: &App) -> bool {
        lacks_model_sources(self.shell.gateway.read(cx))
    }

    fn load_mirrors(&mut self, cx: &mut Context<Self>) {
        if self.lacks_model_sources(cx) {
            return;
        }
        self.mirrors_loading = true;
        let gateway = self.shell.gateway.clone();
        gateway::read(
            &gateway,
            Command::ListOpenFaceMirrors,
            cx,
            |page, result, _| {
                page.mirrors_loading = false;
                if let Ok(Reply::OpenFaceMirrors(mirrors)) = result
                    && !mirrors.is_empty()
                {
                    if !mirrors.iter().any(|m| m.url == page.openface_mirror)
                        && let Some(first) = mirrors.first()
                    {
                        page.openface_mirror = first.url.clone();
                    }
                    page.mirrors = mirrors;
                }
            },
        );
        cx.notify();
    }

    fn active_mirror(&self) -> Option<String> {
        (self.source == ModelSource::OpenFace).then(|| self.openface_mirror.clone())
    }

    fn ask<T: 'static>(
        &mut self,
        command: Command,
        cx: &mut Context<Self>,
        read: fn(Reply) -> Option<Vec<T>>,
        put: fn(&mut Self, Found<T>),
    ) {
        self.asked += 1;
        let asked = self.asked;
        put(self, Found::Asking);
        let gateway = self.shell.gateway.clone();
        gateway::read(&gateway, command, cx, move |page, result, cx| {
            if page.asked != asked {
                return;
            }
            let found = match result.map(read) {
                Ok(Some(all)) => Found::Here(all),
                Ok(None) => Found::Failed(gateway::unexpected("what was asked for")),
                Err(report)
                    if report.kind == a206_core::ErrorKind::Unavailable
                        && page.lacks_model_sources(cx) =>
                {
                    Found::Failed(outdated_gateway_error_with_cause(
                        "this model browser request",
                        report,
                    ))
                }
                Err(report) => Found::Failed(report),
            };
            put(page, found);
        });
        cx.notify();
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let query = forms::written(&self.wanted, cx);
        if query.is_empty() {
            return;
        }
        self.repo = None;
        self.refused = None;
        let command = match self.source {
            // Use the established Hub command so Hugging Face search works
            // identically on both current and older running gateways.
            ModelSource::HuggingFace => Command::SearchModelHub { query, limit: MOST },
            ModelSource::OpenFace => {
                if self.lacks_model_sources(cx) {
                    self.asked += 1;
                    self.found = Found::Failed(outdated_gateway_error("OpenFace model search"));
                    cx.notify();
                    return;
                }
                Command::SearchModelSource {
                    source: ModelSource::OpenFace,
                    query,
                    limit: MOST,
                    mirror: self.active_mirror(),
                }
            }
        };
        let read = |reply| match reply {
            Reply::HubModels(all) => Some(all),
            _ => None,
        };
        self.ask(command, cx, read, |page, found| page.found = found);
    }

    fn look_into(&mut self, repo_id: String, cx: &mut Context<Self>) {
        self.refused = None;
        self.expanded_entries.clear();
        self.repo = Some((repo_id.clone(), Found::Nothing));
        let command = match self.source {
            ModelSource::HuggingFace => Command::ListHubModelFiles { repo_id },
            ModelSource::OpenFace => {
                if self.lacks_model_sources(cx) {
                    self.asked += 1;
                    self.repo = Some((
                        repo_id,
                        Found::Failed(outdated_gateway_error("OpenFace model browsing")),
                    ));
                    cx.notify();
                    return;
                }
                Command::ListModelSourceFiles {
                    source: ModelSource::OpenFace,
                    repo_id,
                    mirror: self.active_mirror(),
                }
            }
        };
        let read = |reply| match reply {
            Reply::HubFiles(all) => Some(all),
            _ => None,
        };
        self.ask(command, cx, read, |page, found| {
            if let Some((_, files)) = &mut page.repo {
                *files = found;
            }
        });
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        self.asked += 1;
        self.repo = None;
        self.refused = None;
        cx.notify();
    }

    fn download_entry(&mut self, entry: &GgufModelEntry, window: &Window, cx: &mut Context<Self>) {
        let Some((repo_id, _)) = &self.repo else {
            return;
        };
        let Some(engine) = self.effective_engine(cx) else {
            return;
        };
        let key = entry.group_key.clone();
        let file_paths = entry.file_paths();
        let command = if self.source == ModelSource::HuggingFace
            && !entry.is_split()
            && file_paths.len() == 1
        {
            Command::DownloadHubModel {
                instance_id: engine.config.id,
                repo_id: repo_id.clone(),
                file_path: file_paths[0].clone(),
            }
        } else {
            if self.lacks_model_sources(cx) {
                let feature = if self.source == ModelSource::OpenFace {
                    "OpenFace downloads"
                } else {
                    "multi-part split GGUF downloads"
                };
                self.refused = Some((key, outdated_gateway_error(feature)));
                cx.notify();
                return;
            }
            Command::DownloadModelFiles {
                instance_id: engine.config.id,
                source: self.source,
                repo_id: repo_id.clone(),
                file_paths,
                group_label: entry.is_split().then(|| entry.display_name.clone()),
                mirror: self.active_mirror(),
            }
        };
        self.queueing = Some(key.clone());
        self.refused = None;
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Downloading the model",
            command,
            window,
            cx,
            move |page: &mut Self, result, _, cx| {
                page.queueing = None;
                page.refused = result.err().map(|report| {
                    let report = if report.kind == a206_core::ErrorKind::Unavailable
                        && page.lacks_model_sources(cx)
                    {
                        outdated_gateway_error_with_cause("this model download", report)
                    } else {
                        report
                    };
                    (key, report)
                });
            },
        );
        cx.notify();
    }

    fn source_sidebar(&self, cx: &mut Context<Self>) -> Div {
        let c = Colors::of(cx);
        let mut rail = div()
            .w(px(210.))
            .flex_none()
            .flex()
            .flex_col()
            .gap_3()
            .pr_4()
            .border_r_1()
            .border_color(c.border_subtle)
            .child(ui::small("Sources", cx));

        let mut list = div().flex().flex_col().gap_1();
        for source in ModelSource::ALL {
            let active = self.source == source;
            let transport_note = match source {
                ModelSource::HuggingFace => "HTTPS · LFS SHA-256",
                ModelSource::OpenFace => "BitTorrent P2P · SHA-256",
            };
            list = list.child(
                div()
                    .id(SharedString::from(format!("model-source-{}", source.id())))
                    .debug_selector(move || format!("model-source:{}", source.id()))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .when(active, |d| d.bg(c.accent_subtle).text_color(c.accent_text))
                    .when(!active, |d| d.pressable(cx))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .child(source.label()),
                    )
                    .child(ui::small(transport_note, cx))
                    .on_click(cx.listener(move |page, _: &ClickEvent, _, cx| {
                        page.switch_source(source, cx);
                    })),
            );
        }
        rail = rail.child(list);

        if self.source == ModelSource::OpenFace {
            let mut mirror_options: Vec<(String, SharedString)> = self
                .mirrors
                .iter()
                .map(|m| (m.url.clone(), SharedString::from(m.name.clone())))
                .collect();
            if mirror_options.is_empty() {
                mirror_options.push((
                    DEFAULT_OPENFACE_MIRROR.to_owned(),
                    SharedString::from("OpenFace Mirror (US Chicago)"),
                ));
            }
            let page_entity = cx.entity().downgrade();
            let mirror_picker = ui::choice(
                "OpenFace mirror",
                &self.openface_mirror,
                mirror_options,
                move |url, _, cx| {
                    page_entity
                        .update(cx, |p, cx| {
                            p.openface_mirror = url;
                            cx.notify();
                        })
                        .ok();
                },
            );
            rail = rail.child(
                div()
                    .pt_2()
                    .border_t_1()
                    .border_color(c.border_subtle)
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(ui::small("OpenFace mirror", cx))
                    .child(mirror_picker)
                    .child(ui::small(
                        "Downloads model shards over BitTorrent P2P and verifies every file’s SHA-256 against the mirror manifest.",
                        cx,
                    )),
            );
        }

        rail
    }

    fn repositories(&self, cx: &mut Context<Self>) -> AnyElement {
        let all = match &self.found {
            Found::Nothing => {
                let prompt = match self.source {
                    ModelSource::HuggingFace => "Search Hugging Face for GGUF models.",
                    ModelSource::OpenFace => {
                        "Search OpenFace’s BitTorrent mirror archive for GGUF models."
                    }
                };
                return blank(prompt, cx);
            }
            Found::Asking => return blank("Searching…", cx),
            Found::Failed(report) => {
                return ui::problem("The search failed", report, cx)
                    .debug_selector(|| "model-search-failed".to_owned())
                    .into_any_element();
            }
            Found::Here(all) if all.is_empty() => {
                return blank("No GGUF models matched that search.", cx);
            }
            Found::Here(all) => all,
        };
        let rows = all.iter().map(|repo| {
            let id = repo.repo_id.clone();
            let selector = format!("repo:{id}");
            let count = |n: u64| crate::chat::composer::short(n);
            let mut row = ui::row(selector.clone(), cx)
                .debug_selector(move || selector)
                .pressable(cx)
                .child(ui::clipped(id.clone()));
            if repo.source == ModelSource::OpenFace {
                let seeders = repo
                    .seeders
                    .map(|n| format!("{n} seeders"))
                    .unwrap_or_default();
                let size = repo.total_size_bytes.map(bytes).unwrap_or_default();
                row = row.child(cell(seeders, cx)).child(cell(size, cx));
            } else {
                row = row
                    .child(cell(format!("{} downloads", count(repo.downloads)), cx))
                    .child(cell(format!("{} likes", count(repo.likes)), cx));
            }
            row.on_click(cx.listener(move |page, _: &ClickEvent, _, cx| {
                page.look_into(id.clone(), cx);
            }))
        });
        div().flex().flex_col().children(rows).into_any_element()
    }

    fn files(&self, files: &Found<HubGgufFile>, cx: &mut Context<Self>) -> AnyElement {
        let all = match files {
            Found::Nothing | Found::Asking => return blank("Reading its files…", cx),
            Found::Failed(report) => {
                return ui::problem("Its files could not be read", report, cx).into_any_element();
            }
            Found::Here(all) if all.is_empty() => {
                return blank("This repository has no GGUF files.", cx);
            }
            Found::Here(all) => all,
        };
        let engine = self.effective_engine(cx);
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let repo_id = self
            .repo
            .as_ref()
            .map(|(id, _)| id.as_str())
            .unwrap_or_default();
        let grouped = group_gguf_files(all);
        let rows: Vec<_> = grouped
            .iter()
            .map(|entry| self.entry_row(repo_id, entry, &snapshot.downloads, engine.as_ref(), cx))
            .collect();
        let unchecked = all.iter().any(|file| file.sha256.is_none()).then(|| {
            ui::small(
                "Agent 206 downloads only files whose SHA-256 checksum the source publishes.",
                cx,
            )
            .px_2()
            .pt_2()
        });
        div()
            .flex()
            .flex_col()
            .children(rows)
            .children(unchecked)
            .into_any_element()
    }

    fn entry_row(
        &self,
        repo_id: &str,
        entry: &GgufModelEntry,
        all_downloads: &[Download],
        engine: Option<&JoshuaInstanceState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let c = Colors::of(cx);
        let ready = self.shell.gateway.read(cx).ready() && engine.is_some();
        let refused = self
            .refused
            .as_ref()
            .filter(|(key, _)| *key == entry.group_key);

        // Check for an active/paused/failed download group or single download for this entry.
        if let Some(engine) = engine {
            let matching = matching_downloads(all_downloads, engine.config.id, entry);
            if !matching.is_empty() && matching.iter().any(|d| d.state != DownloadState::Complete) {
                if let Some(gid) = matching.first().and_then(|d| d.group_id()) {
                    let expanded = self.expanded_entries.contains(&entry.group_key);
                    let key = entry.group_key.clone();
                    let toggle = ui::button(
                        format!("model-group-toggle-{gid}"),
                        if expanded { "Hide parts" } else { "Show parts" },
                        ButtonVariant::Ghost,
                        true,
                        cx.listener(move |page, _, _, cx| {
                            if !page.expanded_entries.remove(&key) {
                                page.expanded_entries.insert(key.clone());
                            }
                            cx.notify();
                        }),
                    );
                    let row = downloads::group_row(
                        &self.shell,
                        gid,
                        &entry.display_name,
                        &matching,
                        None,
                        expanded,
                        Some(toggle),
                        ready,
                        cx,
                    )
                    .px_2();
                    if matching.iter().any(|d| d.state.is_incomplete()) {
                        return row;
                    }
                    return row
                        .child(self.offer(entry, "Try again", ready, cx))
                        .children(refused.map(|(_, report)| {
                            ui::problem("Not downloaded", report, cx)
                                .debug_selector(|| "model-download-refused".to_owned())
                        }));
                } else if let Some(single) = matching.first() {
                    let row = downloads::row(&self.shell, single, None, ready, cx).px_2();
                    if single.state.is_incomplete() {
                        return row;
                    }
                    return row
                        .child(self.offer(entry, "Try again", ready, cx))
                        .children(refused.map(|(_, report)| {
                            ui::problem("Not downloaded", report, cx)
                                .debug_selector(|| "model-download-refused".to_owned())
                        }));
                }
            }
        }

        let all_present = engine.is_some_and(|engine| {
            entry
                .parts
                .iter()
                .all(|part| is_there(engine, repo_id, part))
        });

        let act = if all_present {
            ui::chip("In its folder", Tone::Success, cx).into_any_element()
        } else if !entry.complete_set {
            ui::chip("Incomplete shards", Tone::Warning, cx).into_any_element()
        } else if !entry.all_have_sha256 {
            ui::chip("No checksum", Tone::Warning, cx).into_any_element()
        } else {
            let label = if entry.is_split() {
                format!("Download {} parts", entry.parts.len())
            } else {
                "Download".to_owned()
            };
            self.offer(entry, label, ready, cx)
        };

        let split_chip = entry.is_split().then(|| {
            let tone = if entry.complete_set {
                Tone::Info
            } else {
                Tone::Warning
            };
            ui::chip(format!("{} parts", entry.parts.len()), tone, cx)
        });
        let expanded = self.expanded_entries.contains(&entry.group_key);
        let toggle = entry.is_split().then(|| {
            let key = entry.group_key.clone();
            ui::button(
                format!("entry-parts-{}", entry.group_key),
                if expanded { "Hide parts" } else { "Parts" },
                ButtonVariant::Ghost,
                true,
                cx.listener(move |page, _, _, cx| {
                    if !page.expanded_entries.remove(&key) {
                        page.expanded_entries.insert(key.clone());
                    }
                    cx.notify();
                }),
            )
        });

        let mut container = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .min_h(px(36.))
                    .text_sm()
                    .child(ui::clipped(entry.display_name.clone()))
                    .children(split_chip)
                    .child(cell(entry.quantization.clone().unwrap_or_default(), cx))
                    .child(cell(bytes(entry.total_bytes), cx))
                    .children(toggle)
                    .child(
                        div()
                            .min_w(px(130.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .child(act),
                    ),
            )
            .children(refused.map(|(_, report)| {
                ui::problem("Not downloaded", report, cx)
                    .debug_selector(|| "model-download-refused".to_owned())
            }));

        if expanded && entry.is_split() {
            let mut shard_list = div()
                .pl_6()
                .pb_1()
                .flex()
                .flex_col()
                .gap_0p5()
                .border_l_1()
                .border_color(c.border_subtle);
            for part in &entry.parts {
                shard_list = shard_list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .text_xs()
                        .child(ui::clipped(part.path.clone()))
                        .child(ui::small(bytes(part.size_bytes), cx).flex_none()),
                );
            }
            container = container.child(shard_list);
        }
        container
    }

    fn offer(
        &self,
        entry: &GgufModelEntry,
        label: impl Into<SharedString>,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = entry.clone();
        let asked = self.queueing.as_ref() == Some(&entry.group_key);
        let free = ready && self.queueing.is_none();
        let label = if asked {
            SharedString::from("Starting…")
        } else {
            label.into()
        };
        ui::button(
            format!("model-dl-{}", entry.group_key),
            label,
            ButtonVariant::Secondary,
            free,
            cx.listener(move |page, _, window, cx| page.download_entry(&entry, window, cx)),
        )
    }
}

/// Find the latest downloads targeting `engine_id` that correspond to `entry`'s shards.
pub(crate) fn matching_downloads<'a>(
    all: &'a [Download],
    engine_id: Id,
    entry: &GgufModelEntry,
) -> Vec<&'a Download> {
    if entry.is_split() {
        let hashes: HashSet<&str> = entry
            .parts
            .iter()
            .filter_map(|p| p.sha256.as_deref())
            .collect();
        // Find the newest group_id containing any of this entry's shard hashes.
        if let Some(gid) = all.iter().rev().find_map(|d| {
            (d.joshua_instance == Some(engine_id)
                && d.sha256.as_deref().is_some_and(|h| hashes.contains(h)))
            .then(|| d.group_id())
            .flatten()
        }) {
            let mut parts: Vec<&Download> =
                all.iter().filter(|d| d.group_id() == Some(gid)).collect();
            parts.sort_by_key(|d| d.group.as_ref().map_or(0, |g| g.part_index));
            return parts;
        }
    }
    if let Some(first) = entry.parts.first()
        && let Some(found) = all.iter().rev().find(|d| {
            d.joshua_instance == Some(engine_id) && d.sha256.is_some() && d.sha256 == first.sha256
        })
    {
        return vec![found];
    }
    Vec::new()
}

pub(crate) fn is_there(engine: &JoshuaInstanceState, repo_id: &str, file: &HubGgufFile) -> bool {
    let Some(name) = file.path.rsplit('/').next().filter(|n| !n.is_empty()) else {
        return false;
    };
    let expected = a206_runtime::joshua::hub_model_folder(repo_id, &file.path)
        .map(|folder| format!("{folder}/{name}"));
    let Some(expected) = expected else {
        return false;
    };
    engine.models.iter().any(|model| {
        model.size_bytes == Some(file.size_bytes)
            && model.path.as_deref() == Some(expected.as_str())
    })
}

fn cell(text: String, cx: &App) -> Div {
    ui::small(text, cx).w(px(110.)).flex_none()
}

fn blank(words: &'static str, cx: &App) -> AnyElement {
    div()
        .py_8()
        .flex()
        .justify_center()
        .child(ui::muted(words, cx))
        .into_any_element()
}

impl Render for ModelsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let ready = self.shell.gateway.read(cx).ready();
        let instances = self
            .shell
            .gateway
            .read(cx)
            .snapshot
            .joshua_instances
            .clone();
        let active_engine = self.effective_engine(cx);

        let header_actions: AnyElement = if instances.is_empty() {
            let shell = self.shell.clone();
            ui::button(
                "models-setup-joshua",
                "Set up Joshua",
                ButtonVariant::Secondary,
                true,
                move |_, window, cx| shell.go(Place::Settings(Section::Joshua), window, cx),
            )
        } else {
            let current_id = active_engine
                .as_ref()
                .map(|e| e.config.id)
                .unwrap_or_else(|| instances[0].config.id);
            let options: Vec<(Id, SharedString)> = instances
                .iter()
                .map(|inst| (inst.config.id, SharedString::from(inst.config.name.clone())))
                .collect();
            let page_entity = cx.entity().downgrade();
            ui::choice("Target engine", &current_id, options, move |id, _, cx| {
                page_entity.update(cx, |p, cx| p.select_engine(id, cx)).ok();
            })
        };

        let written = !forms::written(&self.wanted, cx).is_empty();
        let search_label = format!("Search {}", self.source.label());
        let search_bar = div()
            .flex()
            .items_center()
            .gap_2()
            .child(ui::filled(
                search_label.clone(),
                Input::new(&self.wanted).aria_label(search_label),
            ))
            .child(ui::button(
                "models-search",
                "Search",
                ButtonVariant::Primary,
                ready && written,
                cx.listener(|page, _, _, cx| page.search(cx)),
            ));

        let head = self.repo.as_ref().map(|(repo, _)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child(ui::button(
                    "models-back",
                    "Back to results",
                    ButtonVariant::Ghost,
                    true,
                    cx.listener(|page, _, _, cx| page.back(cx)),
                ))
                .child(ui::clipped(repo.clone()))
        });

        let results = match &self.repo {
            Some((_, files)) => self.files(files, cx),
            None => self.repositories(cx),
        };

        let no_engine_notice = active_engine.is_none().then(|| {
            EmptyState::new("models-no-engine", "No Joshua engine configured")
                .icon(IconName::Code)
                .description(
                    "Browse models here, then configure a Joshua engine in Settings to download them.",
                )
        });

        let main = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::small(self.source.description(), cx))
            .child(search_bar)
            .children(no_engine_notice)
            .children(head)
            .child(
                div()
                    .border_t_1()
                    .border_color(c.border_subtle)
                    .pt_2()
                    .child(results),
            );

        let layout = div()
            .flex()
            .items_start()
            .gap_4()
            .child(self.source_sidebar(cx))
            .child(main);

        ui::page(
            "models-page",
            IconName::Globe,
            "Models",
            header_actions,
            layout,
            cx,
        )
    }
}
