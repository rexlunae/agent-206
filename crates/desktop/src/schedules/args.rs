//! The fields for what an extension's check is asked with, by its declared
//! parameters.
use crate::forms;
use crate::ui;
use a206_core::extension::{ParamKind, ParamSpec, TriggerSpec};
use a206_core::scheduled::form::writable;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Div, Entity, SharedString, Window};
use std::collections::BTreeMap;

pub struct ArgFields {
    params: Vec<ParamSpec>,
    /// Those written, by the parameter's name.
    lines: BTreeMap<String, Entity<InputState>>,
    /// Those that are on, off or not set.
    flags: BTreeMap<String, String>,
}

impl ArgFields {
    /// The fields of `spec`, starting as `inputs`.
    pub fn new(
        spec: Option<&TriggerSpec>,
        inputs: &BTreeMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let params = spec.map(|spec| spec.params.clone()).unwrap_or_default();
        let (mut lines, mut flags) = (BTreeMap::new(), BTreeMap::new());
        for param in params.iter().filter(|param| writable(param.kind)) {
            let written = inputs.get(&param.name).cloned().unwrap_or_default();
            if param.kind == ParamKind::Boolean {
                flags.insert(param.name.clone(), written);
            } else {
                lines.insert(param.name.clone(), forms::line(written, "", window, cx));
            }
        }
        Self {
            params,
            lines,
            flags,
        }
    }

    /// What was typed, exactly: spaces may belong to a value.
    pub fn inputs(&self, cx: &gpui_kit::App) -> BTreeMap<String, String> {
        let lines = self
            .lines
            .iter()
            .map(|(name, field)| (name.clone(), field.read(cx).value().to_string()));
        lines.chain(self.flags.clone()).collect()
    }

    fn field(&self, param: &ParamSpec, cx: &mut Context<Self>) -> Div {
        let label = SharedString::from(param.name.clone());
        let need = if param.required { ", required" } else { "" };
        let hint = format!("{} ({}{need})", param.description, param.kind.label());
        let control = if let Some(field) = self.lines.get(&param.name) {
            ui::filled(
                param.name.clone(),
                Input::new(field).aria_label(label.clone()),
            )
        } else if let Some(flag) = self.flags.get(&param.name) {
            let unset = if param.required { "Choose" } else { "Not set" };
            let options = [("", unset), ("true", "Yes"), ("false", "No")]
                .map(|(value, label)| (value.to_owned(), label.into()))
                .to_vec();
            let (this, name) = (cx.entity().downgrade(), param.name.clone());
            ui::choice(label.clone(), flag, options, move |value, _, cx| {
                this.update(cx, |args, cx| {
                    args.flags.insert(name.clone(), value);
                    cx.notify();
                })
                .ok();
            })
        } else {
            ui::small(
                "Takes a list or table, which `agent206 schedule add --trigger` sets.",
                cx,
            )
            .into_any_element()
        };
        forms::field_with(label, Some(hint.into()), control, cx)
    }
}

impl Render for ArgFields {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let params = self.params.clone();
        forms::fields().children(params.iter().map(|param| self.field(param, cx)))
    }
}
