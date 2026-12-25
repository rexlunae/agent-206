//! One model provider in a dialog: its account, and the models its API
//! lists.
use super::{form, not_secured};
use crate::forms;
use crate::gateway;
use crate::pages::Shell;
use crate::ui::{self, Tone};
use a206_core::{Command, ErrorReport, Id, ModelInfo, ProviderConfig, words};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Div, Entity, Pixels, SharedString, Window, div, px, uniform_list,
};
use std::ops::Range;
use std::rc::Rc;

/// How tall a model's row is, and how many show before the list scrolls.
const ROW: Pixels = px(34.);
const SHOWN: usize = 9;
/// From how many models on they can be searched.
const MANY: usize = 10;

/// Open the provider `id`, and read its models again when `load`.
pub fn open(shell: &Shell, id: Id, load: bool, window: &mut Window, cx: &mut App) {
    let titled = shell.gateway.clone();
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let mut view = Details {
            shell: shell.clone(),
            id,
            loading: false,
            failure: None,
            search: forms::line("", "Find a model", window, cx),
        };
        if load {
            view.load(window, cx);
        }
        view
    });
    ui::show(
        move |cx| {
            let provider = titled.read(cx).snapshot.provider(id);
            provider.map_or_else(|| "Provider".into(), |p| p.label.clone().into())
        },
        720.,
        view,
        window,
        cx,
    );
}

struct Details {
    shell: Shell,
    id: Id,
    loading: bool,
    /// Why its models could not be read.
    failure: Option<ErrorReport>,
    search: Entity<InputState>,
}

impl Details {
    fn load(&mut self, window: &Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.loading, true) {
            return;
        }
        self.failure = None;
        let command = Command::RefreshCatalog { provider: self.id };
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Loading models",
            command,
            window,
            cx,
            |this, result, _, _| {
                this.loading = false;
                this.failure = result.err();
            },
        );
        cx.notify();
    }

    fn account(&self, provider: &ProviderConfig, cx: &mut Context<Self>) -> Div {
        let catalog = super::catalog(&self.shell, self.id, cx);
        let key = provider.credential.clone().filter(|name| !name.is_empty());
        let models = catalog.as_ref().map_or_else(
            || "Not loaded".to_owned(),
            |catalog| {
                let count = ui::count(catalog.models.len(), "model", "models");
                let old = if catalog.stale(ui::now()) {
                    ", out of date"
                } else {
                    ""
                };
                format!("{count}, read {}{old}", ui::ago(catalog.fetched_at))
            },
        );
        let read = ui::button(
            "provider",
            if self.loading {
                "Loading…"
            } else {
                "Read again"
            },
            ButtonVariant::Ghost,
            !self.loading && self.shell.gateway.read(cx).ready(),
            cx.listener(|this, _, window, cx| this.load(window, cx)),
        );
        let key = if provider.shared {
            div().child(not_secured(cx)).child(ui::small(
                "From the main profile: its key and its calls stay with the main vault, outside this environment.",
                cx,
            ))
        } else {
            div().child(key.unwrap_or_else(|| "None".to_owned()))
        };
        let balance = catalog.as_ref().and_then(words::balance);
        div()
            .flex()
            .flex_col()
            .child(ui::field_row("Address", provider.base_url.clone(), cx))
            .child(ui::field_row("Protocol", provider.api.label(), cx))
            .child(ui::field_row("Key", key, cx))
            .children(balance.map(|left| ui::field_row("Account balance", left, cx)))
            .child(ui::field_row(
                "Models",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(models)
                    .child(read),
                cx,
            ))
    }

    fn models(&self, cx: &mut Context<Self>) -> Option<Div> {
        let catalog = super::catalog(&self.shell, self.id, cx)?;
        if catalog.models.is_empty() {
            return None;
        }
        let wanted = forms::written(&self.search, cx).to_lowercase();
        let many = catalog.models.len() > MANY;
        let found: Rc<Vec<ModelInfo>> = Rc::new(
            catalog
                .models
                .into_iter()
                .filter(|model| {
                    [&model.name, &model.key.model]
                        .iter()
                        .any(|name| name.to_lowercase().contains(&wanted))
                })
                .collect(),
        );
        let settings = self.shell.gateway.read(cx).settings();
        let default = settings.default_model.clone();
        let (count, rows) = (found.len(), found.clone());
        let list = uniform_list(
            "provider-models",
            count,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                range
                    .map(|at| {
                        let model = &rows[at];
                        let default = default.as_ref() == Some(&model.key);
                        this.model(model, default, cx)
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .h(ROW * count.min(SHOWN) as f32);
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .when(many, |column| {
                    column.child(ui::filled("Find a model", Input::new(&self.search)))
                })
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .px_2()
                        .pt_1()
                        .child(ui::small("Model", cx).flex_1())
                        .child(cell(ui::small("Context", cx)))
                        .child(cell(ui::small("In, per 1M", cx)))
                        .child(cell(ui::small("Out, per 1M", cx)))
                        .child(div().w(super::MENU).flex_none()),
                )
                .when(count == 0, |column| {
                    column.child(ui::muted("No model is called that.", cx))
                })
                .child(list),
        )
    }

    fn model(&self, model: &ModelInfo, default: bool, cx: &mut Context<Self>) -> AnyElement {
        let price = |cost: Option<f64>| cost.map(words::per_million);
        let context = model.context_limit.map(crate::chat::composer::short);
        let value = |words: Option<String>, cx: &App| {
            cell(ui::small(words.unwrap_or_else(|| "–".to_owned()), cx))
        };
        let name = model.name.clone();
        let row = div()
            .h(ROW)
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().min_w_0().truncate().child(name.clone()))
                    .when(default, |name| {
                        name.child(ui::chip("Default", Tone::Accent, cx))
                    }),
            )
            .child(value(context, cx))
            .child(value(price(model.input_cost_per_token), cx))
            .child(value(price(model.output_cost_per_token), cx))
            .child(self.menu(model, default, cx));
        row.into_any_element()
    }

    /// What can be done with a model.
    fn menu(&self, model: &ModelInfo, default: bool, cx: &App) -> AnyElement {
        let (shell, key) = (self.shell.clone(), model.key.clone());
        let ready = shell.gateway.read(cx).ready();
        ui::more(format!("more:{}", model.name), ready, move |menu, _, _| {
            let (starts, started) = (shell.clone(), key.clone());
            let (gateway, chosen) = (shell.gateway.clone(), key.clone());
            let label = if default {
                "Stop using by default"
            } else {
                "Use for new conversations"
            };
            menu.item(
                ui::menu_item("Start a chat with it").on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    crate::chat::start_with(&starts, started.clone(), window, cx);
                }),
            )
            .item(ui::menu_item(label).on_click(move |_, _, cx| {
                let chosen = (!default).then(|| chosen.clone());
                gateway.update(cx, |gateway, cx| {
                    gateway.save_settings(|settings| settings.default_model = chosen, cx);
                });
            }))
        })
    }

    fn actions(&self, provider: &ProviderConfig, cx: &App) -> Div {
        let (edits, edited) = (self.shell.clone(), provider.clone());
        let (gateway, id) = (self.shell.gateway.clone(), self.id);
        let title = SharedString::from(format!("Remove {}?", provider.label));
        let ready = gateway.read(cx).ready();
        div()
            .flex()
            .gap_2()
            .child(ui::button(
                "provider",
                "Edit…",
                ButtonVariant::Secondary,
                ready,
                move |_, window, cx| {
                    window.close_dialog(cx);
                    form::open(&edits, Some(&edited), window, cx);
                },
            ))
            .child(ui::button(
                "provider",
                "Remove…",
                ButtonVariant::Ghost,
                ready,
                move |_, window, cx| {
                    let gateway = gateway.clone();
                    ui::confirm(
                        title.clone(),
                        "Conversations that use its models need another one. Its key stays in the vault.",
                        "Remove",
                        window,
                        cx,
                        move |window, cx| {
                            gateway.update(cx, |gateway, cx| {
                                gateway.save_settings(
                                    |settings| settings.providers.retain(|p| p.id != id),
                                    cx,
                                );
                            });
                            window.close_dialog(cx);
                        },
                    );
                },
            ))
    }
}

/// A short column at the right.
fn cell(value: Div) -> Div {
    value.w(px(84.)).flex_none().text_right()
}

impl Render for Details {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let provider = self
            .shell
            .gateway
            .read(cx)
            .snapshot
            .provider(self.id)
            .cloned();
        let Some(provider) = provider else {
            return ui::muted("It was removed.", cx);
        };
        let failure = self.failure.as_ref();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .text_sm()
            .child(self.account(&provider, cx))
            .children(failure.map(|report| ui::problem("Models not read", report, cx)))
            .children(self.models(cx))
            // The main profile's providers are changed only there (ENV-017).
            .when(!provider.shared, |column| {
                column.child(self.actions(&provider, cx))
            })
    }
}
