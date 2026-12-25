//! Joshua: the engines that run models on the user's own computers, each
//! with the models in its folder.
mod form;
mod hub;
mod install;
mod load;
mod models;
mod options;
mod outside;

use crate::pages::Shell;
use crate::places::{Place, Section};
use crate::ui::{self, Colors, Tone};
use a206_core::joshua::draft::Runs;
use a206_core::{
    Command, DEFAULT_JOSHUA_N_CTX, Id, JoshuaHost, JoshuaInstanceConfig, JoshuaInstanceState,
    JoshuaRunState, ModelKey,
};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::component::progress::Progress;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClipboardItem, Div, FontWeight, SharedString, Window, div};

pub fn render(shell: &Shell, cx: &App) -> Div {
    let gateway = shell.gateway.read(cx);
    let engines = &gateway.snapshot.joshua_instances;
    let ready = gateway.ready();
    let add = || {
        let shell = shell.clone();
        ui::button(
            "engines",
            "Add an engine…",
            ButtonVariant::Primary,
            ready,
            move |_, window, cx| form::open(&shell, None, window, cx),
        )
    };
    if engines.is_empty() {
        let body = EmptyState::new("engines-empty", "No engines yet")
            .icon(IconName::Code)
            .description("Joshua runs models on your own computers. Add an engine, get models for it, and chat with them.")
            .action(add());
        return ui::page("joshua", IconName::Code, "Joshua", div(), body, cx);
    }
    let cards = engines.iter().map(|engine| card(shell, engine, cx));
    let body = div().flex().flex_col().gap_4().children(cards);
    ui::page("joshua", IconName::Code, "Joshua", add(), body, cx)
}

/// The engine `id` as the gateway last said it stands.
fn engine(shell: &Shell, id: Id, cx: &App) -> Option<JoshuaInstanceState> {
    let snapshot = &shell.gateway.read(cx).snapshot;
    snapshot.joshua_instance(id).cloned()
}

/// How it stands, in color.
fn pill(engine: &JoshuaInstanceState, cx: &App) -> Div {
    let (tone, label) = match engine.run_state {
        JoshuaRunState::Running { managed: true, .. } => (Tone::Success, "Running"),
        JoshuaRunState::Running { managed: false, .. } => (Tone::Info, "Started elsewhere"),
        JoshuaRunState::Starting => (Tone::Warning, "Starting"),
        JoshuaRunState::Error { .. } => (Tone::Danger, "Failed"),
        JoshuaRunState::Stopped => (Tone::Neutral, "Stopped"),
    };
    ui::status_pill(label, tone, cx)
}

/// Whether this gateway runs it or is starting it.
fn active(engine: &JoshuaInstanceState) -> bool {
    engine.run_state.is_managed_running() || engine.run_state == JoshuaRunState::Starting
}

/// The computer it runs on.
fn computer(config: &JoshuaInstanceConfig) -> String {
    match &config.host {
        JoshuaHost::Local => "the gateway’s computer".to_owned(),
        JoshuaHost::Ssh { endpoint, .. } => {
            let named = endpoint.strip_prefix("ssh://").unwrap_or(endpoint);
            named.to_owned()
        }
    }
}

fn runs(config: &JoshuaInstanceConfig) -> Runs {
    match config.host {
        JoshuaHost::Ssh { .. } => Runs::Remote,
        JoshuaHost::Local if config.embedded => Runs::Embedded,
        JoshuaHost::Local => Runs::Process,
    }
}

/// How the form and the page say what runs an engine.
fn runs_label(runs: Runs) -> &'static str {
    match runs {
        Runs::Embedded => "Inside Agent 206",
        Runs::Process => "As its own program",
        Runs::Remote => "On another computer, over SSH",
    }
}

/// The context window it gives a model that is loaded without one.
fn window_size(config: &JoshuaInstanceConfig) -> u32 {
    let set = config.options.n_ctx.filter(|tokens| *tokens > 0);
    set.unwrap_or(DEFAULT_JOSHUA_N_CTX)
}

/// The model `name` of an engine as a conversation chooses it, once its
/// models are offered in Chat.
fn chat_model(engine: &JoshuaInstanceState, name: &str) -> Option<ModelKey> {
    let provider = engine
        .provider_id
        .filter(|_| engine.run_state.is_running())?;
    Some(ModelKey {
        provider,
        model: name.to_owned(),
    })
}

fn card(shell: &Shell, engine: &JoshuaInstanceState, cx: &App) -> Div {
    let c = Colors::of(cx);
    let (config, id) = (&engine.config, engine.config.id);
    let icon = Icon::new(
        SharedString::from(format!("engine-icon-{id}")),
        IconName::Code,
    )
    .size(IconSize::Md)
    .color(c.accent_text)
    .decorative();
    let head = div()
        .flex()
        .items_center()
        .gap_2()
        .child(icon)
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(config.name.clone()),
        )
        .child(div().flex_none().child(pill(engine, cx)))
        .child(div().flex_1())
        .children(actions(shell, engine, cx));
    div()
        .flex()
        .flex_col()
        .gap_3()
        .px_4()
        .py_3()
        .rounded_lg()
        .border_1()
        .border_color(c.card_border)
        .bg(c.card)
        .child(head)
        .child(facts(engine, cx))
        .children(notice(shell, engine, cx))
        .child(models::list(shell, engine, cx))
}

fn facts(engine: &JoshuaInstanceState, cx: &App) -> Div {
    let config = &engine.config;
    let place = match &config.host {
        JoshuaHost::Local => runs_label(runs(config)).to_owned(),
        JoshuaHost::Ssh { .. } => format!("On {}", computer(config)),
    };
    let window = crate::chat::composer::short(window_size(config).into());
    let mut row = div()
        .flex()
        .flex_wrap()
        .gap_x_8()
        .gap_y_2()
        .child(ui::fact("Runs", place, cx))
        .child(ui::fact("Models folder", config.models_dir.clone(), cx))
        .child(ui::fact("Context window", format!("{window} tokens"), cx));
    if let Some(version) = &engine.installed_version {
        row = row.child(ui::fact("Installed", version.clone(), cx));
    }
    if engine.run_state.is_running() {
        row = row.child(ui::fact("Address", config.api_base_url(), cx));
    }
    let exposed = engine.exposed.as_ref();
    let Some(exposed) = exposed.filter(|_| engine.run_state.is_running()) else {
        return row;
    };
    let url = exposed.url.clone();
    let copy = ui::button(
        "outside-address",
        "Copy",
        ButtonVariant::Ghost,
        true,
        move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(url.clone())),
    );
    let address = div()
        .flex()
        .items_center()
        .gap_1()
        .child(exposed.url.clone())
        .child(copy);
    let print = exposed.fingerprint.clone().map(|print| {
        let print = div().text_xs().font_family(ui::mono(cx)).child(print);
        ui::fact("Its certificate’s SHA-256", print, cx)
    });
    row.child(ui::fact("Address for other programs", address, cx))
        .children(print)
}

/// What the user should know before anything else about it, and what helps.
fn notice(shell: &Shell, engine: &JoshuaInstanceState, cx: &App) -> Option<AnyElement> {
    let c = Colors::of(cx);
    let id = engine.config.id;
    let ready = shell.gateway.read(cx).ready();
    let install = |label: &'static str, enabled| {
        let shell = shell.clone();
        ui::button(
            id,
            label,
            ButtonVariant::Secondary,
            enabled,
            move |_, window, cx| install::open(&shell, id, window, cx),
        )
    };
    let bar = |tone: Tone, text: String| {
        use crate::ui::Shades as _;
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_md()
            .text_sm()
            .bg(tone.subtle(&c))
            .text_color(tone.text(&c))
            .child(div().flex_1().min_w_0().child(text))
    };
    if engine.deploy_running {
        let progress = Progress::new(SharedString::from(format!("installing-{id}")))
            .accessibility_label("Installing Joshua")
            .loading(true);
        let row =
            bar(Tone::Info, "Installing Joshua…".to_owned()).child(install("Show progress…", true));
        let both = div().flex().flex_col().gap_1().child(row).child(progress);
        return Some(both.into_any_element());
    }
    if let JoshuaRunState::Error { message } = &engine.run_state {
        return Some(bar(Tone::Danger, format!("It failed: {message}")).into_any_element());
    }
    if engine.run_state.is_external() {
        let words = "Something else started this server. Agent 206 uses it, and will not stop it.";
        return Some(bar(Tone::Info, words.to_owned()).into_any_element());
    }
    if let Some(reason) = engine.rebuild_reason() {
        let row = bar(Tone::Warning, reason).child(install("Reinstall…", ready));
        return Some(row.into_any_element());
    }
    let missing = !engine.config.embedded
        && engine.installed_version.is_none()
        && !engine.run_state.is_running();
    missing.then(|| {
        let words = format!(
            "Joshua was not found on {}. Install it there first.",
            computer(&engine.config)
        );
        let again = {
            let shell = shell.clone();
            ui::button(
                id,
                "Check again",
                ButtonVariant::Ghost,
                ready,
                move |_, _, cx| look(&shell, id, cx),
            )
        };
        bar(Tone::Warning, words)
            .child(again)
            .child(install("Install…", ready))
            .into_any_element()
    })
}

fn look(shell: &Shell, id: Id, cx: &mut App) {
    shell.send(
        "Checking the engine",
        Command::RefreshJoshuaInstance { id },
        cx,
    );
}

fn actions(shell: &Shell, engine: &JoshuaInstanceState, cx: &App) -> Vec<AnyElement> {
    let ready = shell.gateway.read(cx).ready();
    let id = engine.config.id;
    let running = engine.run_state.is_running();
    let mut actions = Vec::new();
    let send = |label: &'static str, doing: &'static str, variant, enabled, command: Command| {
        let shell = shell.clone();
        ui::button(id, label, variant, enabled, move |_, _, cx| {
            shell.send(doing, command.clone(), cx);
        })
    };
    // Its loaded model answers at once; any other loads as it is asked.
    let loaded = engine.models.iter().find(|model| model.loaded);
    let first = loaded.or_else(|| engine.models.first());
    if let Some(model) = first.and_then(|model| chat_model(engine, &model.id)) {
        let shell = shell.clone();
        actions.push(ui::button(
            id,
            "New chat",
            ButtonVariant::Primary,
            ready,
            move |_, window, cx| crate::chat::start_with(&shell, model.clone(), window, cx),
        ));
    }
    if active(engine) {
        actions.push(send(
            "Stop",
            "Stopping the engine",
            ButtonVariant::Secondary,
            ready,
            Command::StopJoshuaInstance { id },
        ));
    } else if !running {
        let there = engine.config.embedded || engine.installed_version.is_some();
        actions.push(send(
            "Start",
            "Starting the engine",
            if there {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Secondary
            },
            ready && !engine.deploy_running,
            Command::StartJoshuaInstance { id },
        ));
    }
    actions.push(more(shell, engine, ready));
    actions
}

fn more(shell: &Shell, engine: &JoshuaInstanceState, ready: bool) -> AnyElement {
    let (shell, engine) = (shell.clone(), engine.clone());
    let id = engine.config.id;
    let name = format!("more:{}", engine.config.name);
    ui::more(name, ready, move |mut menu, _, _| {
        let (opened, config) = (shell.clone(), engine.config.clone());
        menu = menu.item(ui::menu_item("Edit…").on_click(move |_, window, cx| {
            form::open(&opened, Some(&config), window, cx);
        }));
        if engine.run_state.is_managed_running() {
            let sending = shell.clone();
            menu = menu.item(ui::menu_item("Restart").on_click(move |_, _, cx| {
                let command = Command::RestartJoshuaInstance { id };
                sending.send("Restarting the engine", command, cx);
            }));
        }
        let looking = shell.clone();
        menu = menu
            .item(ui::menu_item("Check again").on_click(move |_, _, cx| look(&looking, id, cx)));
        if !engine.config.embedded {
            let (installing, there) = (shell.clone(), engine.installed_version.is_some());
            let label = if there { "Reinstall…" } else { "Install…" };
            menu = menu.item(ui::menu_item(label).on_click(move |_, window, cx| {
                install::open(&installing, id, window, cx);
            }));
        }
        if engine.provider_id.is_some() {
            let going = shell.clone();
            menu = menu.item(
                ui::menu_item("Show its provider").on_click(move |_, window, cx| {
                    going.go(Place::Settings(Section::Connections), window, cx);
                }),
            );
        }
        if active(&engine) {
            return menu.item(ui::menu_item("Remove (stop it first)").disabled(true));
        }
        let (removing, name) = (shell.clone(), engine.config.name.clone());
        menu.item(ui::menu_item("Remove…").on_click(move |_, window, cx| {
            remove(&removing, id, &name, window, cx);
        }))
    })
}

fn remove(shell: &Shell, id: Id, name: &str, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    ui::confirm(
        format!("Remove {name}?"),
        "Chats can no longer use its models. The model files stay where they are.",
        "Remove",
        window,
        cx,
        move |_, cx| {
            let command = Command::DeleteJoshuaInstance { id };
            shell.send("Removing the engine", command, cx);
        },
    );
}
