//! General: what new conversations start with, and what each mode asks of the
//! model.
use crate::forms::{self, Form, Saving};
use crate::limits::{self, Limits};
use crate::models::field::ModelField;
use crate::pages::Shell;
use crate::ui;
use a206_core::{Capability, ErrorKind, ErrorReport, Mode, ModePrompt, Settings, ToolBudget};
use future_css_gpui::IconName;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::input::TextareaState;
use gpui_kit::prelude::*;
use gpui_kit::{App, ClickEvent, Context, Div, Entity, Window, div};
use std::collections::BTreeSet;

pub fn render(shell: &Shell, cx: &App) -> Div {
    let body = div()
        .flex()
        .flex_col()
        .gap_4()
        .child(defaults(shell, cx))
        .child(modes(shell, cx));
    ui::page("general", IconName::Settings, "General", div(), body, cx)
}

fn defaults(shell: &Shell, cx: &App) -> Div {
    let gateway = shell.gateway.read(cx);
    let settings = gateway.settings();
    let budget = settings.default_tool_budget;
    let model = settings.default_model.as_ref().map_or_else(
        || NO_MODEL.to_owned(),
        |key| crate::chat::composer::model_label(key, &gateway.snapshot),
    );
    let tokens = budget
        .tokens
        .map_or_else(|| "No limit".to_owned(), |tokens| tokens.to_string());
    let opened = shell.clone();
    let edit = ui::button(
        "general",
        "Change…",
        ButtonVariant::Secondary,
        gateway.ready(),
        move |_, window, cx| open_defaults(&opened, window, cx),
    );
    let facts = div()
        .flex()
        .flex_col()
        .child(ui::field_row("Model", model, cx))
        .child(ui::field_row(
            "Model calls a run",
            budget.rounds.to_string(),
            cx,
        ))
        .child(ui::field_row(
            "Tool calls a run",
            budget.tool_calls.to_string(),
            cx,
        ))
        .child(ui::field_row("Tokens a run", tokens, cx));
    ui::card_with("New conversations", Some(edit), facts, cx)
}

const NO_MODEL: &str = "Chosen in each conversation";

fn open_defaults(shell: &Shell, window: &mut Window, cx: &mut App) {
    let settings = shell.gateway.read(cx).settings();
    let before = (settings.default_model.clone(), settings.default_tool_budget);
    let form = cx.new(|cx| DefaultsForm {
        model: ModelField::new(
            &shell.gateway,
            before.0.clone(),
            Some(NO_MODEL),
            |form: &mut DefaultsForm| &mut form.model,
            window,
            cx,
        ),
        limits: Limits::new(before.1, window, cx),
        shell: shell.clone(),
        before,
        saving: Saving::default(),
    });
    forms::open("New conversations", 520., form, window, cx);
}

struct DefaultsForm {
    shell: Shell,
    /// What the form was opened on.
    before: (Option<a206_core::ModelKey>, ToolBudget),
    model: ModelField,
    limits: Limits,
    saving: Saving,
}

impl Form for DefaultsForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let budget = self.limits.read(cx);
        let starts = budget.is_none_or(|budget| budget.starts_conversations());
        forms::lacking([
            (self.model.settled(cx), "a model"),
            (budget.is_some(), limits::NEEDED),
            (starts, "at least one tool call a run"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(budget) = self.limits.read(cx) else {
            return;
        };
        let gateway = self.shell.gateway.clone();
        let (before, model) = (self.before.clone(), self.model.model.clone());
        let change = |settings: &mut Settings| {
            unchanged(
                (&settings.default_model, settings.default_tool_budget) == (&before.0, before.1),
            )?;
            settings.default_model = model;
            settings.default_tool_budget = budget;
            Ok(())
        };
        let doing = "Saving the defaults";
        forms::save_settings(self, &gateway, doing, change, window, cx, |_, _, _| {});
    }
}

/// Refuse to save over what changed since the form was opened.
fn unchanged(same: bool) -> Result<(), ErrorReport> {
    if same {
        return Ok(());
    }
    Err(ErrorReport::new(
        ErrorKind::Conflict,
        "This was changed elsewhere since you opened it.",
    ))
}

impl Render for DefaultsForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.model
            .fields(cx)
            .child(self.limits.row(cx))
            .child(Limits::hint(cx))
            .child(forms::footer(self, "Save", cx))
    }
}

fn modes(shell: &Shell, cx: &App) -> Div {
    let mut list = div().flex().flex_col();
    for mode in Mode::ALL {
        list = list.child(mode_row(shell, mode, cx));
    }
    ui::card_with("Modes", None, list, cx)
}

fn entry(settings: &Settings, mode: Mode) -> Option<&ModePrompt> {
    settings.prompts.iter().find(|entry| entry.mode == mode)
}

fn mode_row(shell: &Shell, mode: Mode, cx: &App) -> impl IntoElement + use<> {
    let settings = shell.gateway.read(cx).settings();
    let prompt = entry(settings, mode).map(|entry| entry.prompt.as_str());
    let prompt = match prompt.map(str::trim) {
        Some(prompt) if prompt == mode.default_prompt() => "Built-in instructions",
        Some("") | None => "No instructions",
        Some(_) => "Your instructions",
    };
    let granted = settings.default_capabilities_for(mode);
    let granted = format!("{} of {} permissions", granted.len(), mode.ceiling().len());
    let selector = format!("mode:{}", mode.label());
    let opened = shell.clone();
    ui::row(selector.clone(), cx)
        .debug_selector(move || selector)
        .child(div().flex_1().min_w_0().child(mode.label()))
        .child(div().flex_1().min_w_0().child(ui::small(prompt, cx)))
        .child(div().flex_1().min_w_0().child(ui::small(granted, cx)))
        .on_click(move |_: &ClickEvent, window, cx| open_mode(&opened, mode, window, cx))
}

/// Open the instructions and permissions of `mode`.
pub fn open_mode(shell: &Shell, mode: Mode, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| {
        let before = entry(shell.gateway.read(cx).settings(), mode).cloned();
        let prompt = before.as_ref().map(|entry| entry.prompt.clone());
        let granted = before.as_ref().map_or_else(
            || mode.default_capabilities(),
            ModePrompt::effective_capabilities,
        );
        ModeForm {
            shell: shell.clone(),
            mode,
            prompt: forms::text(prompt.unwrap_or_default(), 6, window, cx),
            granted,
            before,
            saving: Saving::default(),
        }
    });
    forms::open(format!("{} mode", mode.label()), 600., form, window, cx);
}

struct ModeForm {
    shell: Shell,
    mode: Mode,
    before: Option<ModePrompt>,
    prompt: Entity<TextareaState>,
    granted: BTreeSet<Capability>,
    saving: Saving,
}

impl ModeForm {
    fn as_built_in(&self, cx: &App) -> bool {
        forms::whole_text(&self.prompt, cx).trim() == self.mode.default_prompt()
            && self.granted == self.mode.default_capabilities()
    }

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let words = self.mode.default_prompt();
        self.prompt
            .update(cx, |prompt, cx| prompt.set_value(words, window, cx));
        self.granted = self.mode.default_capabilities();
        cx.notify();
    }
}

impl Form for ModeForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let usual = self.granted == self.mode.default_capabilities();
        let entry = ModePrompt {
            mode: self.mode,
            prompt: forms::whole_text(&self.prompt, cx),
            default_capabilities: (!usual).then(|| self.granted.clone()),
        };
        let gateway = self.shell.gateway.clone();
        let before = self.before.clone();
        let change =
            |settings: &mut Settings| forms::put(&mut settings.prompts, before.as_ref(), entry);
        let doing = "Saving the mode";
        forms::save_settings(self, &gateway, doing, change, window, cx, |_, _, _| {});
    }
}

impl Render for ModeForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let ceiling = self.mode.ceiling();
        let grants = ui::checks(
            "Permissions",
            ceiling.iter().map(|grant| (*grant, grant.label())),
            &self.granted,
            move |grant, on, _, cx| {
                this.update(cx, |form, cx| {
                    grant.toggle_in(&mut form.granted, on);
                    // What a grant brings along may be beyond the mode.
                    let ceiling = form.mode.ceiling();
                    form.granted.retain(|grant| ceiling.contains(grant));
                    cx.notify();
                })
                .ok();
            },
        );
        let restore = (!self.as_built_in(cx)).then(|| {
            div().flex().child(ui::button(
                "mode",
                "Restore the original",
                ButtonVariant::Ghost,
                true,
                cx.listener(|form, _, window, cx| form.restore(window, cx)),
            ))
        });
        forms::fields()
            .child(forms::text_field(
                "Instructions",
                Some("The model reads them at the start of every conversation in this mode."),
                &self.prompt,
                cx,
            ))
            .child(forms::field(
                "What a new conversation may do",
                Some("Whether a tool asks first is set apart from this."),
                grants,
                cx,
            ))
            .children(restore)
            .child(forms::footer(self, "Save", cx))
    }
}
