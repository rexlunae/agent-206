//! Loading a model with a context window of its own.
use super::window_size;
use crate::forms::{self, Form, Saving};
use crate::gateway::Gateway;
use crate::pages::Shell;
use a206_core::joshua::draft::context_window;
use a206_core::{Command, Id, JoshuaInstanceState, JoshuaModelInfo};
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, Window};

pub fn open(
    shell: &Shell,
    engine: &JoshuaInstanceState,
    model: &JoshuaModelInfo,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| Load {
        gateway: shell.gateway.clone(),
        engine: engine.config.id,
        usual: window_size(&engine.config),
        most: model.max_context_length,
        model: model.id.clone(),
        tokens: forms::line("", "", window, cx),
        saving: Saving::default(),
    });
    forms::open(format!("Load {}", model.id), 480., form, window, cx);
}

struct Load {
    gateway: Entity<Gateway>,
    engine: Id,
    model: String,
    /// What the engine gives a model that asks for nothing else.
    usual: u32,
    /// What the model was trained for, when the engine knows.
    most: Option<u32>,
    tokens: Entity<InputState>,
    saving: Saving,
}

impl Form for Load {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn refused(&self) -> &'static str {
        "Not loaded"
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let tokens = context_window(&self.tokens.read(cx).value());
        forms::lacking([(tokens.is_ok(), "a number of tokens, or none")])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(n_ctx) = context_window(&self.tokens.read(cx).value()) else {
            return;
        };
        let command = Command::LoadJoshuaModel {
            instance_id: self.engine,
            model: self.model.clone(),
            n_ctx,
        };
        let gateway = self.gateway.clone();
        let doing = "Loading the model";
        forms::save(self, &gateway, doing, command, window, cx, |_, _, _| {});
    }
}

impl Render for Load {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let usual = self.usual.to_string();
        self.tokens
            .update(cx, |field, cx| field.set_placeholder(usual, window, cx));
        let input =
            gpui_kit::component::input::Input::new(&self.tokens).aria_label("Context window");
        let hint = match self.most {
            Some(most) => format!(
                "In tokens. The model was trained for up to {most}. A larger one takes more memory."
            ),
            None => "In tokens. A larger one takes more memory.".to_owned(),
        };
        forms::fields()
            .child(forms::field_with(
                "Context window".into(),
                Some(hint.into()),
                crate::ui::filled("Context window", input),
                cx,
            ))
            .child(forms::footer(self, "Load", cx))
    }
}
