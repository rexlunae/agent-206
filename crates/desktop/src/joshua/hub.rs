//! Finding models on Hugging Face and downloading them into an engine's
//! folder.
use super::engine;
use crate::forms;
use crate::gateway;
use crate::pages::{Shell, downloads};
use crate::ui::{self, Colors, Pressable as _, Tone};
use a206_core::words::bytes;
use a206_core::{
    Command, Download, DownloadState, ErrorReport, HubGgufFile, HubModelSummary, Id,
    JoshuaInstanceState, Reply,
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
        gateway::read(&gateway, command, cx, move |hub, result, _| {
            if hub.asked != asked {
                return;
            }
            let found = match result.map(read) {
                Ok(Some(all)) => Found::Here(all),
                Ok(None) => Found::Failed(gateway::unexpected("what was asked for")),
                Err(report) => Found::Failed(report),
            };
            put(hub, found);
        });
        cx.notify();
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

    fn download(&mut self, file_path: String, window: &Window, cx: &mut Context<Self>) {
        let Some((repo_id, _)) = &self.repo else {
            return;
        };
        let command = Command::DownloadHubModel {
            instance_id: self.engine,
            repo_id: repo_id.clone(),
            file_path: file_path.clone(),
        };
        self.queueing = Some(file_path.clone());
        self.refused = None;
        let gateway = self.shell.gateway.clone();
        let doing = "Downloading the model";
        gateway::change(
            &gateway,
            doing,
            command,
            window,
            cx,
            move |hub: &mut Self, result, _, _| {
                hub.queueing = None;
                hub.refused = result.err().map(|report| (file_path, report));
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
        let rows = all.iter().map(|file| {
            let coming = newest(&snapshot.downloads, self.engine, file);
            self.file(repo_id, file, coming, engine.as_ref(), cx)
        });
        let rows: Vec<_> = rows.collect();
        let unchecked = all.iter().any(|file| file.sha256.is_none()).then(|| {
            let words = "Agent 206 downloads only files whose checksum Hugging Face gives.";
            ui::small(words, cx).px_2().pt_2()
        });
        let list = div().flex().flex_col().children(rows);
        list.children(unchecked).into_any_element()
    }

    fn file(
        &self,
        repo_id: &str,
        file: &HubGgufFile,
        coming: Option<&Download>,
        engine: Option<&JoshuaInstanceState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let ready = self.shell.gateway.read(cx).ready();
        // Shown as on its way, or for why it did not get here.
        if let Some(download) = coming.filter(|d| d.state != DownloadState::Complete) {
            let row = downloads::row(&self.shell, download, None, ready, cx).px_2();
            if download.state.is_active() {
                return row;
            }
            return row.child(self.offer(file, "Try again", ready, cx));
        }
        // Only authoritative engine model inventory proves the file is still
        // present on disk; historical completed downloads stay after deletion.
        let done = engine.is_some_and(|engine| is_there(engine, repo_id, file));
        let act = if done {
            ui::chip("In its folder", Tone::Success, cx).into_any_element()
        } else if file.sha256.is_none() {
            ui::chip("No checksum", Tone::Warning, cx).into_any_element()
        } else {
            self.offer(file, "Download", ready, cx)
        };
        let refused = self.refused.as_ref();
        let refused = refused.filter(|(path, _)| *path == file.path);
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
                    .child(ui::clipped(file.path.clone()))
                    .child(cell(file.quantization.clone().unwrap_or_default(), cx))
                    .child(cell(bytes(file.size_bytes), cx))
                    .child(
                        div()
                            .w(px(110.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .child(act),
                    ),
            )
            .children(refused.map(|(_, report)| ui::problem("Not downloaded", report, cx)))
    }

    fn offer(
        &self,
        file: &HubGgufFile,
        label: &'static str,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = file.path.clone();
        let asked = self.queueing.as_ref() == Some(&path);
        let free = ready && self.queueing.is_none();
        let label = if asked { "Starting…" } else { label };
        ui::button(
            format!("hub-{path}"),
            label,
            ButtonVariant::Secondary,
            free,
            cx.listener(move |hub, _, window, cx| hub.download(path.clone(), window, cx)),
        )
    }
}

/// The last download of `file` for the engine `id`: the gateway lists them
/// as they were started.
fn newest<'a>(all: &'a [Download], id: Id, file: &HubGgufFile) -> Option<&'a Download> {
    all.iter().rev().find(|download| {
        download.joshua_instance == Some(id)
            && download.sha256.is_some()
            && download.sha256 == file.sha256
    })
}

/// Whether the engine's folder currently holds `file` at its Hub destination.
fn is_there(engine: &JoshuaInstanceState, repo_id: &str, file: &HubGgufFile) -> bool {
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
