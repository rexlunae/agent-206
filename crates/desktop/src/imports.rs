//! Bringing over what another tool was set up with: where its settings are,
//! what of them to add, and what is left to do for each.
use crate::folders::FolderField;
use crate::forms::{self, Form, Saving};
use crate::gateway::{self, unexpected};
use crate::pages::Shell;
use crate::ui::{self, Tone};
use crate::vault::import as vault_import;
use crate::waiting::RequestsAt;
use crate::{messengers, providers};
use a206_core::imports::{
    Applied, MessengerAction, Preview, ProviderAction, Review, Selection, Tool, VaultPlan,
    VaultProtection,
};
use a206_core::{Command, ErrorReport, Reply, app};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::WindowExt;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, Entity, FocusHandle, SharedString, Window, div, px};

pub fn open(shell: &Shell, window: &mut Window, cx: &mut App) {
    let tool = Tool::ClaudeCode;
    let form = cx.new(|cx| ImportForm {
        requests: cx.new(|cx| RequestsAt::new(shell.clone(), Some(app::Place::Import), cx)),
        shell: shell.clone(),
        tool,
        folder: folder(tool, window, cx),
        at: At::Source,
        rest: cx.focus_handle(),
        saving: Saving::default(),
    });
    forms::open("Import settings", 600., form, window, cx);
}

fn folder(tool: Tool, window: &mut Window, cx: &mut Context<ImportForm>) -> FolderField {
    let usual = tool.usual_folder();
    FolderField::titled("Settings folder", usual, usual, window, cx)
}

/// What is read of a tool's folder.
fn reads(tool: Tool) -> &'static str {
    match tool {
        Tool::RustyClaw => {
            "Its model providers and messengers are read. The files stay as they are."
        }
        Tool::ClaudeCode => {
            "The API address in its settings.json is read. The file stays as it is."
        }
        Tool::Codex => "The model providers in its config.toml are read. The file stays as it is.",
    }
}

/// How far the import is.
enum At {
    Source,
    /// What was found there, and what of it to add.
    Choose(Box<Review>, Selection),
    Done(Box<Applied>, Box<Preview>),
}

struct ImportForm {
    shell: Shell,
    requests: Entity<RequestsAt>,
    tool: Tool,
    folder: FolderField,
    at: At,
    /// Has the focus while no field does, so that Enter goes on.
    rest: FocusHandle,
    saving: Saving,
}

impl ImportForm {
    fn step(&self) -> usize {
        match self.at {
            At::Source => 0,
            At::Choose(..) => 1,
            At::Done(..) => 2,
        }
    }

    /// Send `command`, and go on with what `next` makes of its answer.
    fn go_on(
        &mut self,
        doing: &'static str,
        command: Command,
        next: impl FnOnce(&mut Self, Reply) -> Result<At, ErrorReport> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::replace(&mut self.saving.busy, true) {
            return;
        }
        self.saving.failure = None;
        gateway::change(
            &self.shell.gateway.clone(),
            doing,
            command,
            window,
            cx,
            move |form, answer, window, cx| {
                form.saving.busy = false;
                match answer.and_then(|reply| next(form, reply)) {
                    Ok(at) => {
                        form.at = at;
                        form.rest.focus(window, cx);
                    }
                    Err(report) => {
                        // A review counts once: it takes reading them again.
                        form.at = At::Source;
                        form.saving.failure = Some(report);
                    }
                }
            },
        );
    }

    fn source(&mut self, cx: &mut Context<Self>) -> Div {
        let tools = Tool::ALL.map(|tool| (tool, tool.label()));
        let this = cx.entity().downgrade();
        let pick = ui::segmented(
            "import-from",
            self.tool,
            &tools,
            move |tool, window, cx| {
                this.update(cx, |form, cx| {
                    if form.tool != tool {
                        form.tool = tool;
                        form.folder = folder(tool, window, cx);
                        form.saving.failure = None;
                        cx.notify();
                    }
                })
                .ok();
            },
            cx,
        );
        let gateway = self.shell.gateway.clone();
        let folder = self.folder.field(
            reads(self.tool),
            &gateway,
            |form: &mut Self| &mut form.folder,
            cx,
        );
        forms::fields()
            .child(forms::field("From", None, div().flex().child(pick), cx))
            .child(folder)
            .child(ui::small(
                "Keys, permissions, hooks and MCP servers are never brought over.",
                cx,
            ))
    }
}

/// One thing that was found, and what becomes of it.
fn found(
    label: String,
    about: String,
    chosen: bool,
    outcome: Option<&'static str>,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let marker: SharedString = format!("import:{label}").into();
    let tick = Checkbox::new(marker.clone())
        .label(label)
        .checked(chosen)
        .disabled(outcome.is_some())
        .on_click(on_change);
    div()
        .flex()
        .items_center()
        .gap_3()
        .py_1()
        .child(div().flex_1().min_w_0().child(ui::marked(marker, tick)))
        .child(ui::small(about, cx).flex_none())
        .children(outcome.map(|outcome| ui::chip(outcome, Tone::Neutral, cx)))
}

impl ImportForm {
    fn choose(&self, cx: &mut Context<Self>) -> Div {
        let At::Choose(review, chosen) = &self.at else {
            return div();
        };
        let preview = &review.preview;
        // Takes an item in or out, by its place in the list `of`.
        let toggles = |of: fn(&mut Selection) -> &mut std::collections::BTreeSet<usize>,
                       index: usize| {
            cx.listener(move |form: &mut Self, on: &bool, _, cx| {
                if let At::Choose(_, chosen) = &mut form.at {
                    if *on {
                        of(chosen).insert(index);
                    } else {
                        of(chosen).remove(&index);
                    }
                    cx.notify();
                }
            })
        };
        let mut lists = div()
            .id("import-found")
            .max_h(px(380.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3();
        let mut providers = div().flex().flex_col();
        for (index, item) in preview.providers.iter().enumerate() {
            providers = providers.child(found(
                item.label.clone(),
                item.base_url.clone(),
                chosen.providers.contains(&index),
                (item.action != ProviderAction::Add).then(|| item.action.label()),
                toggles(|chosen| &mut chosen.providers, index),
                cx,
            ));
        }
        let mut messengers = div().flex().flex_col();
        for (index, item) in preview.messengers.iter().enumerate() {
            let mut about = item.source_kind.clone();
            if let Some(endpoint) = &item.endpoint {
                about = format!("{about}, {endpoint}");
            }
            if !item.allowed_chats.is_empty() {
                let chats: Vec<&str> = item.allowed_chats.iter().map(String::as_str).collect();
                about = format!("{about} · chats: {}", chats.join(", "));
            }
            if !item.allowed_users.is_empty() {
                let senders: Vec<&str> = item.allowed_users.iter().map(String::as_str).collect();
                about = format!("{about} · senders: {}", senders.join(", "));
            }
            messengers = messengers.child(found(
                item.name.clone(),
                about,
                chosen.messengers.contains(&index),
                (item.action != MessengerAction::Add).then(|| item.action.label()),
                toggles(|chosen| &mut chosen.messengers, index),
                cx,
            ));
        }
        if !preview.providers.is_empty() {
            lists = lists.child(forms::field("Model providers", None, providers, cx));
        }
        if !preview.messengers.is_empty() {
            let off = Some("They are added turned off.");
            lists = lists.child(forms::field("Messengers", off, messengers, cx));
        }
        if preview.providers.is_empty() && preview.messengers.is_empty() {
            lists = lists.child(ui::muted(
                "No providers or messengers were found there.",
                cx,
            ));
        }
        let behind: Vec<String> = preview
            .inactive
            .iter()
            .map(|item| format!("{} ({})", item.category.label(), item.count))
            .chain(preview.unsupported.iter().map(|it| it.label().to_owned()))
            .collect();
        if !behind.is_empty() {
            let behind = ui::small(behind.join(", "), cx);
            lists = lists.child(forms::field("Stays behind", None, behind, cx));
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::code(preview.source.display().to_string(), cx))
            .child(lists)
    }

    /// What was added, each with what it still takes.
    fn done(&self, cx: &App) -> Div {
        let At::Done(applied, preview) = &self.at else {
            return div();
        };
        let settings = self.shell.gateway.read(cx).settings();
        let receipt = &applied.receipt;
        let mut rows = div().flex().flex_col().gap_1();
        let row = |name: String, needs: Option<&'static str>, open: AnyElement| {
            let state = needs.map_or(("Ready", Tone::Success), |needs| (needs, Tone::Warning));
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().flex_1().min_w_0().text_sm().child(name))
                .child(ui::chip(state.0, state.1, cx))
                .child(open)
        };
        let provider = |id| settings.providers.iter().find(|known| known.id == id);
        for provider in receipt
            .providers_added
            .iter()
            .filter_map(|id| provider(*id))
        {
            let (shell, edits) = (self.shell.clone(), provider.clone());
            let open = ui::button(
                "imported",
                "Set up…",
                ButtonVariant::Secondary,
                true,
                move |_, window, cx| providers::edit(&shell, &edits, window, cx),
            );
            let needs = provider.credential.is_none().then_some("No key yet");
            rows = rows.child(row(provider.label.clone(), needs, open));
        }
        let messenger = |name: &String| settings.messengers.iter().find(|m| &m.name == name);
        for config in receipt.messengers_added.iter().filter_map(messenger) {
            let (shell, edits) = (self.shell.clone(), config.clone());
            let open = ui::button(
                "imported",
                "Set up…",
                ButtonVariant::Secondary,
                true,
                move |_, window, cx| messengers::edit(&shell, &edits, window, cx),
            );
            let needs = (!config.enabled).then_some("Turned off");
            rows = rows.child(row(config.name.clone(), needs, open));
        }
        let vault = self.shell.vault.read(cx);
        let none = vault.status.as_ref().is_some_and(|status| !status.exists);
        let vault = preview.vault.as_ref().and_then(|source| {
            if source.protection == VaultProtection::KeyFile
                || source.plan == VaultPlan::KeyFileUnsupported
            {
                return Some(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(div().flex_1().min_w_0().text_sm().child("Its vault"))
                        .child(ui::small(
                            "Encrypted with a key file, which cannot be imported yet.",
                            cx,
                        )),
                );
            }
            let can_import = matches!(source.plan, VaultPlan::Import | VaultPlan::TargetUnknown)
                && none
                && vault.broker().is_some();
            if !can_import {
                return None;
            }
            let (vault, file) = (self.shell.vault.clone(), source.path.clone());
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().flex_1().min_w_0().text_sm().child("Its vault"))
                    .child(ui::button(
                        "imported",
                        "Import its vault…",
                        ButtonVariant::Secondary,
                        true,
                        move |_, window, cx| vault_import::open_on(&vault, Some(&file), window, cx),
                    )),
            )
        });
        let unwritten = applied
            .receipt_error
            .as_ref()
            .map(|report| ui::problem("Added, but not written down", report, cx));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(forms::field("Added", None, rows, cx))
            .children(vault)
            .children(unwritten)
    }
}

impl Form for ImportForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([match &self.at {
            At::Source => (self.folder.is_there(cx), "a folder"),
            At::Choose(review, chosen) => (chosen.valid_for(&review.preview), "something to add"),
            At::Done(..) => return Vec::new(),
        }])
    }

    fn refused(&self) -> &'static str {
        "Not imported"
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.at {
            At::Source => {
                let (tool, source) = (self.tool, self.folder.path(cx));
                let command = match tool {
                    Tool::RustyClaw => Command::PreviewImport { source },
                    Tool::ClaudeCode | Tool::Codex => Command::PreviewSourceImport { tool, source },
                };
                self.go_on(
                    "Reading the settings",
                    command,
                    move |_, reply| match reply {
                        Reply::ImportPreview(review) if review.answers(tool) => {
                            let chosen = Selection::default();
                            Ok(At::Choose(review, chosen))
                        }
                        _ => Err(unexpected("what it found")),
                    },
                    window,
                    cx,
                );
            }
            At::Choose(review, chosen) => {
                let command = Command::ApplyImport {
                    review: review.id,
                    selection: chosen.clone(),
                };
                let preview = Box::new(review.preview.clone());
                self.go_on(
                    "Importing",
                    command,
                    move |_, reply| match reply {
                        Reply::ImportApplied(applied) => Ok(At::Done(applied, preview)),
                        _ => Err(unexpected("what it added")),
                    },
                    window,
                    cx,
                );
            }
            At::Done(..) => window.close_dialog(cx),
        }
    }
}

impl Render for ImportForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let steps = ui::steps(&["Source", "What to add", "Finish"], self.step(), cx);
        let (body, footer) = match &self.at {
            At::Source => {
                let body = self.source(cx);
                (body, forms::footer(self, "Next", cx).into_any_element())
            }
            At::Choose(..) => {
                let body = self.choose(cx);
                let back = |form: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    form.at = At::Source;
                    cx.notify();
                };
                let footer = forms::footer_after(self, back, "Import", cx);
                (body, footer.into_any_element())
            }
            At::Done(..) => {
                let body = self.done(cx);
                (body, forms::finished(self, cx).into_any_element())
            }
        };
        div()
            .track_focus(&self.rest)
            .flex()
            .flex_col()
            .gap_4()
            .child(self.requests.clone())
            .child(steps)
            .child(body)
            .child(footer)
    }
}
