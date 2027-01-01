//! Get started: what a new profile still needs before it can chat, each step
//! with the button that does it. Every step shows how things stand now, so
//! nothing here remembers that it was done. And what this app is.
use crate::act::{self, Act, New, Now, OfVault};
use crate::dialogs;
use crate::gateway::{Gateway, Link};
use crate::pages::Shell;
use crate::places::{Place, Section};
use crate::ui::{self, Colors, Shades as _, Tone};
use crate::vault::{Vault, pair, setup};
use crate::{app, gateways};
use a206_core::{BUILD_ID, GatewayAction, Snapshot};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, SharedString, Window, div, img, px};

/// How far a step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    Done,
    /// The user can do it now.
    Open,
    /// It waits on a step before it, or on an answer.
    Later,
    /// It is done on another computer.
    Elsewhere,
}

/// What a step's button does.
#[derive(Debug, Clone, PartialEq)]
enum Do {
    Act(Act),
    /// Choose where the first gateway runs.
    First,
    /// Let the gateway use the vault.
    Pair,
    TwoFactor,
}

#[derive(Debug, Clone, PartialEq)]
struct Step {
    title: &'static str,
    detail: String,
    at: At,
    /// The first is the usual way.
    does: Vec<(SharedString, Do)>,
}

impl Step {
    fn new(title: &'static str, at: At, detail: impl Into<String>) -> Self {
        Self {
            title,
            detail: detail.into(),
            at,
            does: vec![],
        }
    }

    fn by(mut self, label: impl Into<SharedString>, does: Do) -> Self {
        self.does.push((label.into(), does));
        self
    }

    fn by_act(self, now: &Now, act: Act) -> Self {
        if !now.has(&act) {
            return self;
        }
        self.by(now.label(&act), Do::Act(act))
    }
}

/// Whether the dialog opens by itself: a gateway with neither a provider nor
/// a coding agent has nothing to answer with yet.
pub fn needed(gateway: &Gateway) -> bool {
    let settings = gateway.settings();
    gateway.loaded
        && gateway.ready()
        && settings.providers.is_empty()
        && settings.backends.is_empty()
}

fn gateway_step(gateway: &Gateway, now: &Now) -> Step {
    const TITLE: &str = "Gateway";
    let step = |at, detail: String| Step::new(TITLE, at, detail);
    match &gateway.link {
        Link::Connected => step(At::Done, format!("Runs on: {}", gateway.place())),
        Link::Connecting => step(At::Later, "Connecting…".to_owned()),
        Link::NotSetUp(_) if gateway.known.is_empty() => step(
            At::Open,
            "Runs your agents and keeps your conversations.".to_owned(),
        )
        .by("Set up a gateway…", Do::First),
        link => {
            let step = step(At::Open, link.label().to_owned());
            let starts = [GatewayAction::Start, GatewayAction::Reconnect].map(Act::Gateway);
            match starts.into_iter().find(|act| now.allows(act)) {
                Some(act) => step.by_act(now, act),
                None => step.by(
                    "Open Gateway settings",
                    Do::Act(Act::Go(Place::Settings(Section::Gateway))),
                ),
            }
        }
    }
}

fn vault_step(vault: &Vault, gateway: &Gateway, now: &Now) -> Step {
    const TITLE: &str = "Vault";
    let step = |at, detail: &str| Step::new(TITLE, at, detail);
    if vault.broker().is_none() {
        return match gateway.link {
            Link::NotSetUp(_) => step(At::Later, "Keeps your keys encrypted."),
            _ => step(
                At::Elsewhere,
                "On the gateway’s computer. Run agent206 setup there.",
            ),
        };
    }
    let Some(status) = &vault.status else {
        return match &vault.failure {
            Some(report) => Step::new(TITLE, At::Later, format!("{report:#}")),
            None => step(At::Later, "Checking…"),
        };
    };
    match (status.exists, status.unlocked) {
        (false, _) => step(At::Open, "Keeps your keys encrypted on this computer.")
            .by_act(now, Act::Vault(OfVault::Create)),
        (true, false) => step(At::Open, "Locked").by_act(now, Act::Vault(OfVault::Unlock)),
        _ if pair::need(gateway, Some(status)).is_some() => {
            step(At::Open, "The gateway cannot use it yet.").by("Let the gateway use it…", Do::Pair)
        }
        _ => step(At::Done, "Unlocked"),
    }
}

fn provider_step(snapshot: &Snapshot, at: u64, now: &Now) -> Step {
    const TITLE: &str = "Model provider";
    let settings = &snapshot.settings;
    let current = snapshot.catalogs.iter().filter(|c| !c.stale(at));
    let models: usize = current.map(|catalog| catalog.models.len()).sum();
    let providers = settings.providers.len();
    if models > 0 {
        let providers = ui::count(providers, "provider", "providers");
        let models = ui::count(models, "model", "models");
        return Step::new(TITLE, At::Done, format!("{providers}, {models}"));
    }
    if !settings.backends.is_empty() {
        let agents = ui::count(settings.backends.len(), "coding agent", "coding agents");
        return Step::new(TITLE, At::Done, agents);
    }
    if providers > 0 {
        return Step::new(TITLE, At::Open, "Added, but it lists no models yet.").by(
            "Open Providers",
            Do::Act(Act::Go(Place::Settings(Section::Connections))),
        );
    }
    let add = Act::New(New::Provider);
    let at = if now.allows(&add) {
        At::Open
    } else {
        At::Later
    };
    Step::new(
        TITLE,
        at,
        "An online service or a model server of your own.",
    )
    .by_act(now, add)
    .by_act(now, Act::Import)
}

fn chat_step(snapshot: &Snapshot, ready: bool, now: &Now) -> Step {
    const TITLE: &str = "First chat";
    let chats = snapshot.threads.len();
    if chats > 0 {
        return Step::new(
            TITLE,
            At::Done,
            ui::count(chats, "conversation", "conversations"),
        );
    }
    let at = if ready { At::Open } else { At::Later };
    Step::new(TITLE, at, "Ask a question or hand over a task.").by_act(now, Act::New(New::Chat))
}

/// What is not needed to start, as long as it is not there.
fn extras(vault: &Vault, snapshot: &Snapshot, now: &Now) -> Vec<Step> {
    let mut extras = vec![];
    // An environment asks for what the main vault asks for.
    let status = vault.status.as_ref().filter(|_| !vault.sealed);
    let status = status.filter(|status| status.unlocked);
    if status.is_some_and(|status| status.totp_enrolled == Some(false)) {
        extras.push(
            Step::new(
                "Two-factor sign-in",
                At::Open,
                "Asks for a code of your authenticator app.",
            )
            .by("Set up two-factor…", Do::TwoFactor),
        );
    }
    let mut lacks = |none: bool, title, detail: &str, new| {
        let act = Act::New(new);
        if none && now.allows(&act) {
            extras.push(Step::new(title, At::Open, detail).by_act(now, act));
        }
    };
    lacks(
        snapshot.projects.is_empty(),
        "Project",
        "Gives agents a folder to work in.",
        New::Project,
    );
    lacks(
        snapshot.settings.messengers.is_empty(),
        "Messenger",
        "Reaches your agents from other chat apps.",
        New::Messenger,
    );
    extras
}

struct GetStarted {
    shell: Shell,
}

impl GetStarted {
    fn steps(&self, cx: &App) -> (Vec<Step>, Vec<Step>) {
        let now = Now::of(&self.shell, None, true, cx);
        let gateway = self.shell.gateway.read(cx);
        let vault = self.shell.vault.read(cx);
        let snapshot = &gateway.snapshot;
        let provider = provider_step(snapshot, ui::now(), &now);
        let answers = provider.at == At::Done && gateway.ready();
        let steps = vec![
            gateway_step(gateway, &now),
            vault_step(vault, gateway, &now),
            provider,
            chat_step(snapshot, answers, &now),
        ];
        (steps, extras(vault, snapshot, &now))
    }

    /// Do what the first open step is there for.
    fn next(&self, window: &mut Window, cx: &mut App) {
        let (steps, _) = self.steps(cx);
        if done(&steps) {
            window.close_dialog(cx);
            return;
        }
        let open = steps.iter().find(|step| step.at == At::Open);
        if let Some((_, does)) = open.and_then(|step| step.does.first()) {
            perform(&self.shell, does.clone(), window, cx);
        }
    }
}

fn done(steps: &[Step]) -> bool {
    steps
        .iter()
        .all(|step| matches!(step.at, At::Done | At::Elsewhere))
}

fn perform(shell: &Shell, does: Do, window: &mut Window, cx: &mut App) {
    match does {
        // These lead away from the dialog; the others open one over it.
        Do::Act(act @ (Act::Go(_) | Act::New(New::Chat))) => {
            window.close_dialog(cx);
            act::perform(shell, act, None, window, cx);
        }
        Do::Act(act) => act::perform(shell, act, None, window, cx),
        Do::First => gateways::first(shell, None, window, cx),
        Do::Pair => pair::open(&shell.vault, window, cx),
        Do::TwoFactor => setup::enroll(&shell.vault, window, cx),
    }
}

/// The mark before a step: its number until it is done.
fn mark(step: &Step, number: Option<usize>, cx: &App) -> Div {
    let c = Colors::of(cx);
    let (tone, icon) = match (step.at, number) {
        (At::Done, _) => (Tone::Success, Some((IconName::Check, "Done"))),
        (At::Elsewhere, _) => (
            Tone::Neutral,
            Some((IconName::ExternalLink, "On another computer")),
        ),
        (At::Open, Some(_)) => (Tone::Accent, None),
        (_, Some(_)) => (Tone::Neutral, None),
        (_, None) => (Tone::Neutral, Some((IconName::Plus, "Optional"))),
    };
    let mark = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded_full()
        .text_xs()
        .bg(tone.subtle(&c))
        .text_color(tone.text(&c));
    match icon {
        Some((icon, label)) => mark.child(
            Icon::new(format!("step-{}", step.title), icon)
                .size(IconSize::Sm)
                .color(tone.text(&c))
                .label(ui::name(label)),
        ),
        None => mark.child(number.unwrap_or_default().to_string()),
    }
}

fn row(shell: &Shell, step: Step, number: Option<usize>, next: bool, cx: &App) -> Div {
    let c = Colors::of(cx);
    let mut row = div()
        .flex()
        .items_center()
        .gap_3()
        .py_2()
        .child(mark(&step, number, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_sm()
                        .when(step.at == At::Later, |title| title.text_color(c.muted))
                        .child(step.title),
                )
                .child(ui::small(step.detail, cx)),
        );
    if step.at != At::Open {
        return row;
    }
    for (at, (label, does)) in step.does.into_iter().enumerate().rev() {
        let variant = match (next, at) {
            (true, 0) => ButtonVariant::Primary,
            (_, 0) => ButtonVariant::Secondary,
            _ => ButtonVariant::Ghost,
        };
        let shell = shell.clone();
        row = row.child(ui::button(
            "start",
            label,
            variant,
            true,
            move |_, window, cx| {
                perform(&shell, does.clone(), window, cx);
            },
        ));
    }
    row
}

impl Render for GetStarted {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (steps, extras) = self.steps(cx);
        let next = steps.iter().position(|step| step.at == At::Open);
        let finished = done(&steps);
        let mut body = div().flex().flex_col();
        for (at, step) in steps.into_iter().enumerate() {
            let next = next == Some(at);
            body = body.child(row(&self.shell, step, Some(at + 1), next, cx));
        }
        if !extras.is_empty() {
            body = body.child(div().pt_3().child(ui::small("Optional", cx)));
        }
        for step in extras {
            body = body.child(row(&self.shell, step, None, false, cx));
        }
        let (label, variant) = if finished {
            ("Done", ButtonVariant::Primary)
        } else {
            ("Not now", ButtonVariant::Ghost)
        };
        body.child(div().flex().justify_end().pt_3().child(ui::button(
            "start",
            label,
            variant,
            true,
            |_, window, cx| window.close_dialog(cx),
        )))
    }
}

/// Open the steps.
pub fn open(shell: &Shell, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        cx.observe(&shell.vault, |_, _, cx| cx.notify()).detach();
        GetStarted { shell }
    });
    dialogs::open(window, cx, move |dialog, _, _| {
        let next = view.clone();
        dialog
            .title("Get started")
            .w(px(560.))
            // Enter does the first open step.
            .on_ok(move |_, window, cx| {
                next.update(cx, |view, cx| view.next(window, cx));
                false
            })
            .child(view.clone())
    });
}

struct About {
    shell: Shell,
}

impl Render for About {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.read(cx);
        let info = pair::running(gateway);
        let build = |build: &Option<String>| build.clone().unwrap_or_else(|| "Not known".into());
        let facts = [
            ("Version", Some(env!("CARGO_PKG_VERSION").to_owned())),
            ("Build", Some(BUILD_ID.to_owned())),
            ("Gateway version", info.map(|info| info.version.clone())),
            ("Gateway build", info.map(|info| build(&info.build))),
        ];
        let facts = facts
            .into_iter()
            .filter_map(|(label, value)| Some(ui::field_row(label, value?, cx)));
        div()
            .debug_selector(|| "about".to_owned())
            .flex()
            .items_start()
            .gap_4()
            .child(
                img(app::app_icon())
                    .id("about-icon")
                    .size(px(56.))
                    .rounded_lg()
                    .flex_none(),
            )
            .child(div().flex_1().min_w_0().flex().flex_col().children(facts))
    }
}

/// Say which version this is, and which one the gateway is.
pub fn about(shell: &Shell, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        About { shell }
    });
    ui::show(|_| "About Agent 206".into(), 520., view, window, cx);
}
