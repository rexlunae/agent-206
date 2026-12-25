//! A form's choice of a model, with the provider it comes from.
use super::pick::{ModelPick, Now, Picked};
use crate::gateway::Gateway;
use crate::{forms, ui};
use a206_core::ModelKey;
use gpui_kit::prelude::*;
use gpui_kit::{Context, Div, Entity, Window, div};

pub struct ModelField {
    pub model: Option<ModelKey>,
    pick: Entity<ModelPick>,
}

impl ModelField {
    /// The field of the form that holds it at `at`, starting on `model`.
    /// `nothing` names going without a model, where that may be chosen.
    pub fn new<V: 'static>(
        gateway: &Entity<Gateway>,
        model: Option<ModelKey>,
        nothing: Option<&'static str>,
        at: fn(&mut V) -> &mut Self,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Self {
        let now = |model| Now { model, agent: None };
        let starts = now(model.clone());
        let pick = cx.new(|cx| ModelPick::new(gateway, starts, nothing, window, cx));
        cx.observe(&pick, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&pick, window, move |form, pick, picked, window, cx| {
            let model = match picked {
                Picked::Model(model) => Some(model.clone()),
                Picked::Nothing | Picked::Agent(_) => None,
            };
            at(form).model = model.clone();
            pick.update(cx, |pick, cx| pick.follow(now(model), window, cx));
            cx.notify();
        })
        .detach();
        Self { model, pick }
    }

    /// Whether what is shown is what was chosen: no provider waits for one of
    /// its models.
    pub fn settled(&self, cx: &gpui_kit::App) -> bool {
        self.pick.read(cx).settled()
    }

    /// The "Provider" and "Model" fields, and why models could not be read.
    pub fn fields<V: 'static>(&self, cx: &mut Context<V>) -> Div {
        let (provider, model, again) = self.pick.update(cx, |pick, cx| {
            (
                pick.provider_menu(cx),
                pick.model_menu(cx),
                pick.read_again(cx),
            )
        });
        let failure = self.pick.read(cx).failure(cx).cloned();
        let failure =
            failure.map(|report| ui::problem("The models could not be read", &report, cx));
        let model = model.map(|model| {
            let control = div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().flex_1().min_w_0().child(model))
                .children(again);
            forms::field("Model", None, control, cx)
        });
        let provider = forms::field("Provider", None, div().flex().child(provider), cx);
        forms::fields()
            .child(provider)
            .children(model)
            .children(failure)
    }
}
