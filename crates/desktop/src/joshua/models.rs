//! The models in an engine's folder, and those on their way there.
use super::{chat_model, hub, load};
use crate::pages::{Shell, downloads};
use crate::ui::{self, Colors, Tone};
use a206_core::words::bytes;
use a206_core::{Command, JoshuaInstanceState, JoshuaModelInfo};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Div, SharedString, Window, div, px};

pub fn list(shell: &Shell, engine: &JoshuaInstanceState, cx: &App) -> Div {
    let c = Colors::of(cx);
    let gateway = shell.gateway.read(cx);
    let (snapshot, ready) = (&gateway.snapshot, gateway.ready());
    let id = engine.config.id;
    let opened = shell.clone();
    let get = ui::button(
        id,
        "Get a model…",
        ButtonVariant::Secondary,
        ready,
        move |_, window, cx| hub::open(&opened, id, window, cx),
    );
    let title = if engine.models.is_empty() {
        "No models in its folder yet".to_owned()
    } else {
        ui::count(engine.models.len(), "model", "models")
    };
    let mut models: Vec<&JoshuaModelInfo> = engine.models.iter().collect();
    models.sort_by_key(|model| !model.loaded);
    let coming = snapshot
        .downloads
        .iter()
        .filter(|download| download.joshua_instance == Some(id))
        // Once it is there, it is one of the models.
        .filter(|download| download.state != a206_core::DownloadState::Complete);
    div()
        .flex()
        .flex_col()
        .pt_2()
        .border_t_1()
        .border_color(c.border_subtle)
        .child(
            div()
                .flex()
                .items_center()
                .child(ui::small(title, cx).flex_1())
                .child(get),
        )
        .children(coming.map(|download| downloads::row(shell, download, None, ready, cx)))
        .children(
            models
                .into_iter()
                .map(|model| row(shell, engine, model, cx)),
        )
}

fn row(shell: &Shell, engine: &JoshuaInstanceState, model: &JoshuaModelInfo, cx: &App) -> Div {
    let c = Colors::of(cx);
    let ready = shell.gateway.read(cx).ready();
    let running = engine.run_state.is_running();
    let instance_id = engine.config.id;
    let icon = Icon::new(
        SharedString::from(format!("model-icon-{instance_id}-{}", model.id)),
        IconName::File,
    )
    .size(IconSize::Sm)
    .color(if model.loaded {
        c.success_text
    } else {
        c.muted
    })
    .decorative();
    // What it can hold now, of what it was trained for.
    let context = match (model.n_ctx, model.max_context_length) {
        (Some(now), Some(most)) if model.loaded => format!("{} of {}", tokens(now), tokens(most)),
        (Some(now), None) if model.loaded => tokens(now),
        (_, Some(most)) => format!("Up to {}", tokens(most)),
        _ => String::new(),
    };
    let busy = match (model.in_flight, model.max_concurrency) {
        (Some(now), Some(most)) if model.loaded && now > 0 => Some(format!("{now} of {most} busy")),
        _ => None,
    };
    let on = model.backend.clone().filter(|_| model.loaded);
    let act = running.then(|| {
        let shell = shell.clone();
        if model.loaded {
            let command = Command::UnloadJoshuaModel {
                instance_id,
                model_id: model.id.clone(),
            };
            return ui::button(
                format!("{instance_id}-{}", model.id),
                "Unload",
                ButtonVariant::Ghost,
                ready,
                move |_, _, cx| shell.send("Unloading the model", command.clone(), cx),
            );
        }
        let (engine, model) = (engine.clone(), model.clone());
        ui::button(
            format!("{instance_id}-{}", model.id),
            "Load…",
            ButtonVariant::Ghost,
            ready,
            move |_, window, cx| load::open(&shell, &engine, &model, window, cx),
        )
    });
    div()
        .flex()
        .items_center()
        .gap_3()
        .min_h(px(34.))
        .text_sm()
        .child(icon)
        .child(ui::clipped(model.id.clone()))
        .children(on.map(|on| ui::chip(on, Tone::Accent, cx)))
        .children(busy.map(|busy| ui::chip(busy, Tone::Info, cx)))
        .child(cell(
            model.quantization.clone().unwrap_or_default(),
            px(90.),
            cx,
        ))
        .child(cell(
            model.size_bytes.map(bytes).unwrap_or_default(),
            px(70.),
            cx,
        ))
        .child(cell(context, px(110.), cx))
        .child(div().w(px(80.)).flex_none().flex().child(if model.loaded {
            ui::chip("Loaded", Tone::Success, cx)
        } else {
            ui::chip("On disk", Tone::Neutral, cx)
        }))
        .child(
            div()
                .w(px(70.))
                .flex_none()
                .flex()
                .justify_end()
                .children(act),
        )
        .child(more(shell, engine, model, ready))
}

fn tokens(n: u32) -> String {
    crate::chat::composer::short(n.into())
}

fn cell(text: String, width: gpui_kit::Pixels, cx: &App) -> Div {
    ui::small(text, cx).w(width).flex_none()
}

fn more(
    shell: &Shell,
    engine: &JoshuaInstanceState,
    model: &JoshuaModelInfo,
    ready: bool,
) -> AnyElement {
    let chat = chat_model(engine, &model.id);
    let instance_id = engine.config.id;
    // Only a file nobody uses can go.
    let file = model.path.clone().filter(|_| !model.loaded);
    let shell = shell.clone();
    let id = model.id.clone();
    let enabled = ready && (chat.is_some() || file.is_some());
    ui::more(format!("more:{id}"), enabled, move |mut menu, _, _| {
        if let Some(model) = chat.clone() {
            let starting = shell.clone();
            menu = menu.item(ui::menu_item("New chat").on_click(move |_, window, cx| {
                crate::chat::start_with(&starting, model.clone(), window, cx);
            }));
        }
        if let Some(path) = file.clone() {
            let deleting = shell.clone();
            menu = menu.item(
                ui::menu_item("Delete the file…").on_click(move |_, window, cx| {
                    let command = Command::DeleteJoshuaModel {
                        instance_id,
                        path: path.clone(),
                    };
                    delete(&deleting, &path, command, window, cx);
                }),
            );
        }
        menu
    })
}

fn delete(shell: &Shell, path: &str, command: Command, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    ui::confirm(
        "Delete this model?",
        format!("{path} is deleted from the engine’s folder. To use it again, download it again."),
        "Delete",
        window,
        cx,
        move |_, cx| shell.send("Deleting the model", command.clone(), cx),
    );
}
