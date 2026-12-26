//! Finding models on Hugging Face and downloading them into an engine's
//! folder.
use super::engine;
use crate::forms;
use crate::gateway;
use crate::pages::models::{is_there, matching_downloads};
use crate::pages::{Shell, downloads};
use crate::ui::{self, Colors, Pressable as _, Tone};
use a206_core::words::bytes;
use a206_core::{
    Command, Download, DownloadState, ErrorReport, GgufModelEntry, HubGgufFile, HubModelSummary,
    Id, JoshuaInstanceState, ModelSource, Reply, group_gguf_files,
};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, Entity, Window, div, px};

/// How many repositories a search shows.
const MOST: u16 = 30;

pub fn open(shell: &Shell, id: Id, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let wanted = forms::line("", "A model’s name, or owner/repository", window, cx);
        cx.subscribe_in(&wanted, window, |hub: &mut Hub, _, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                hub.search(cx);
            }
        })
        .detach();
        Hub {
            shell: shell.clone(),
            engine: id,
            wanted,
            asked: 0,
            found: Found::Nothing,
            repo: None,
            queueing: None,
            refused: None,
        }
    });
    let (titled, wanted) = (shell.clone(), view.read(cx).wanted.clone());
    ui::show(
        move |cx| {
            engine(&titled, id, cx).map_or_else(
                || "Get a model".into(),
                |engine| format!("Get a model for {}", engine.config.name).into(),
            )
        },
        760.,
        view,
        window,
        cx,
    );
    wanted.update(cx, |field, cx| field.focus(window, cx));
}

/// What was asked of Hugging Face, and how it answered.
enum Found<T> {
    Nothing,
    Asking,
    Here(Vec<T>),
    Failed(ErrorReport),
}

struct Hub {
    shell: Shell,
    engine: Id,
    wanted: Entity<InputState>,
    /// Counts what was asked: the answer to anything but the last is late.
    asked: u64,
    found: Found<HubModelSummary>,
    /// The repository that is open, with its files.
    repo: Option<(String, Found<HubGgufFile>)>,
    /// The file whose download is being asked for.
    queueing: Option<String>,
    /// The file whose download was refused, and why.
    refused: Option<(String, ErrorReport)>,
}

impl Hub {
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
        gateway::read(&gateway, command, cx, move |hub, result, cx| {
            if hub.asked != asked {
                return;
            }
            let found = match result.map(read) {
                Ok(Some(all)) => Found::Here(all),
                Ok(None) => Found::Failed(gateway::unexpected("what was asked for")),
                Err(report)
                    if report.kind == a206_core::ErrorKind::Unavailable
                        && hub.lacks_model_sources(cx) =>
                {
                    Found::Failed(crate::pages::models::outdated_gateway_error_with_cause(
                        "this model search",
                        report,
                    ))
                }
                Err(report) => Found::Failed(report),
            };
            put(hub, found);
        });
        cx.notify();
    }

    fn lacks_model_sources(&self, cx: &App) -> bool {
        crate::pages::models::lacks_model_sources(self.shell.gateway.read(cx))
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let query = forms::written(&self.wanted, cx);
        if query.is_empty() {
            return;
        }
        self.repo = None;
        let command = Command::SearchModelHub { query, limit: MOST };
        let read = |reply| match reply {
            Reply::HubModels(all) => Some(all),
            _ => None,
        };
        self.ask(command, cx, read, |hub, found| hub.found = found);
    }

    fn look_into(&mut self, repo_id: String, cx: &mut Context<Self>) {
        self.refused = None;
        self.repo = Some((repo_id.clone(), Found::Nothing));
        let command = Command::ListHubModelFiles { repo_id };
        let read = |reply| match reply {
            Reply::HubFiles(all) => Some(all),
            _ => None,
        };
        self.ask(command, cx, read, |hub, found| {
            if let Some((_, files)) = &mut hub.repo {
                *files = found;
            }
        });
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        // An answer for the repository that was left is late.
        self.asked += 1;
        self.repo = None;
        cx.notify();
    }

    fn download_entry(&mut self, entry: &GgufModelEntry, window: &Window, cx: &mut Context<Self>) {
        let Some((repo_id, _)) = &self.repo else {
            return;
        };
        let key = entry.group_key.clone();
        let command = if entry.is_split() {
            if self.lacks_model_sources(cx) {
                self.refused = Some((
                    key,
                    crate::pages::models::outdated_gateway_error("multi-part split GGUF downloads"),
                ));
                cx.notify();
                return;
            }
            Command::DownloadModelFiles {
                instance_id: self.engine,
                source: ModelSource::HuggingFace,
                repo_id: repo_id.clone(),
                file_paths: entry.file_paths(),
                group_label: Some(entry.display_name.clone()),
                mirror: None,
            }
        } else {
            Command::DownloadHubModel {
                instance_id: self.engine,
                repo_id: repo_id.clone(),
                file_path: entry.parts[0].path.clone(),
            }
        };
        self.queueing = Some(key.clone());
        self.refused = None;
        let gateway = self.shell.gateway.clone();
        let doing = "Downloading the model";
        gateway::change(
            &gateway,
            doing,
            command,
            window,
            cx,
            move |hub: &mut Self, result, _, cx| {
                hub.queueing = None;
                hub.refused = result.err().map(|report| {
                    let report = if report.kind == a206_core::ErrorKind::Unavailable
                        && hub.lacks_model_sources(cx)
                    {
                        crate::pages::models::outdated_gateway_error_with_cause(
                            "this model download",
                            report,
                        )
                    } else {
                        report
                    };
                    (key, report)
                });
            },
        );
        cx.notify();
    }

    fn repositories(&self, cx: &mut Context<Self>) -> AnyElement {
        let all = match &self.found {
            Found::Nothing => return blank("Search Hugging Face for GGUF models.", cx),
            Found::Asking => return blank("Searching…", cx),
            Found::Failed(report) => {
                return ui::problem("The search failed", report, cx).into_any_element();
            }
            Found::Here(all) if all.is_empty() => {
                return blank("No GGUF models are called that.", cx);
            }
            Found::Here(all) => all,
        };
        let rows = all.iter().map(|repo| {
            let id = repo.repo_id.clone();
            let selector = format!("repo:{id}");
            let count = |n: u64| crate::chat::composer::short(n);
            ui::row(selector.clone(), cx)
                .debug_selector(move || selector)
                .pressable(cx)
                .child(ui::clipped(id.clone()))
                .child(cell(format!("{} downloads", count(repo.downloads)), cx))
                .child(cell(format!("{} likes", count(repo.likes)), cx))
                .on_click(cx.listener(move |hub, _: &ClickEvent, _, cx| {
                    hub.look_into(id.clone(), cx);
                }))
        });
        div().flex().flex_col().children(rows).into_any_element()
    }

    fn files(&self, files: &Found<HubGgufFile>, cx: &mut Context<Self>) -> AnyElement {
        let all = match files {
            Found::Nothing | Found::Asking => return blank("Reading its files…", cx),
            Found::Failed(report) => {
                let what = "Its files could not be read";
                return ui::problem(what, report, cx).into_any_element();
            }
            Found::Here(all) if all.is_empty() => {
                return blank("This repository has no GGUF files.", cx);
            }
            Found::Here(all) => all,
        };
        let engine = engine(&self.shell, self.engine, cx);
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
            let words = "Agent 206 downloads only files whose checksum Hugging Face gives.";
            ui::small(words, cx).px_2().pt_2()
        });
        let list = div().flex().flex_col().children(rows);
        list.children(unchecked).into_any_element()
    }

    fn entry_row(
        &self,
        repo_id: &str,
        entry: &GgufModelEntry,
        all_downloads: &[Download],
        engine: Option<&JoshuaInstanceState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let ready = self.shell.gateway.read(cx).ready();
        let refused = self
            .refused
            .as_ref()
            .filter(|(key, _)| *key == entry.group_key);
        let matching = matching_downloads(all_downloads, self.engine, entry);
        if !matching.is_empty() && matching.iter().any(|d| d.state != DownloadState::Complete) {
            if let Some(gid) = matching.first().and_then(|d| d.group_id()) {
                let row = downloads::group_row(
                    &self.shell,
                    gid,
                    &entry.display_name,
                    &matching,
                    None,
                    false,
                    None,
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
        // Only authoritative engine model inventory proves the files are still
        // present on disk; historical completed downloads stay after deletion.
        let done = engine.is_some_and(|engine| {
            entry
                .parts
                .iter()
                .all(|part| is_there(engine, repo_id, part))
        });
        let act = if done {
            ui::chip("In its folder", Tone::Success, cx).into_any_element()
        } else if !entry.complete_set {
            ui::chip("Incomplete shards", Tone::Warning, cx).into_any_element()
        } else if !entry.all_have_sha256 {
            ui::chip("No checksum", Tone::Warning, cx).into_any_element()
        } else if entry.is_split() {
            self.offer(
                entry,
                format!("Download {} parts", entry.parts.len()),
                ready,
                cx,
            )
        } else {
            self.offer(entry, "Download", ready, cx)
        };
        let split_chip = entry
            .is_split()
            .then(|| ui::chip(format!("{} parts", entry.parts.len()), Tone::Info, cx));
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .min_h(px(34.))
                    .text_sm()
                    .child(ui::clipped(entry.display_name.clone()))
                    .children(split_chip)
                    .child(cell(entry.quantization.clone().unwrap_or_default(), cx))
                    .child(cell(bytes(entry.total_bytes), cx))
                    .child(
                        div()
                            .min_w(px(120.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .child(act),
                    ),
            )
            .children(refused.map(|(_, report)| {
                ui::problem("Not downloaded", report, cx)
                    .debug_selector(|| "model-download-refused".to_owned())
            }))
    }

    fn offer(
        &self,
        entry: &GgufModelEntry,
        label: impl Into<gpui_kit::SharedString>,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = entry.clone();
        let asked = self.queueing.as_ref() == Some(&entry.group_key);
        let free = ready && self.queueing.is_none();
        let label = if asked {
            gpui_kit::SharedString::from("Starting…")
        } else {
            label.into()
        };
        ui::button(
            format!("hub-{}", entry.group_key),
            label,
            ButtonVariant::Secondary,
            free,
            cx.listener(move |hub, _, window, cx| hub.download_entry(&entry, window, cx)),
        )
    }
}

fn cell(text: String, cx: &App) -> Div {
    ui::small(text, cx).w(px(110.)).flex_none()
}

fn blank(words: &'static str, cx: &App) -> AnyElement {
    let words = ui::muted(words, cx);
    div()
        .py_8()
        .flex()
        .justify_center()
        .child(words)
        .into_any_element()
}

impl Render for Hub {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let ready = self.shell.gateway.read(cx).ready();
        let written = !forms::written(&self.wanted, cx).is_empty();
        let search = div()
            .flex()
            .items_center()
            .gap_2()
            .child(ui::filled(
                "Search Hugging Face",
                Input::new(&self.wanted).aria_label("Search Hugging Face"),
            ))
            .child(ui::button(
                "hub",
                "Search",
                ButtonVariant::Primary,
                ready && written,
                cx.listener(|hub, _, _, cx| hub.search(cx)),
            ));
        let head = self.repo.as_ref().map(|(repo, _)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child(ui::button(
                    "hub",
                    "Back to the results",
                    ButtonVariant::Ghost,
                    true,
                    cx.listener(|hub, _, _, cx| hub.back(cx)),
                ))
                .child(ui::clipped(repo.clone()))
        });
        let body = match &self.repo {
            Some((_, files)) => self.files(files, cx),
            None => self.repositories(cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(search)
            .children(head)
            .child(
                div()
                    .id("hub-list")
                    .h(px(400.))
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(c.border_subtle)
                    .pt_1()
                    .child(body),
            )
    }
}
