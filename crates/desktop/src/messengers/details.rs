//! One messenger in a dialog: how it stands, who asks to be let in, and the
//! chats and senders that are.
use super::{connect, form, pill, running, status, switch};
use crate::forms;
use crate::gateway;
use crate::pages::Shell;
use crate::places::Place;
use crate::ui;
use crate::vault::{Place as VaultPlace, unlock};
use a206_core::{
    Admission, Command, ErrorReport, MessengerConfig, MessengerState, MessengerStatus, RefusedChat,
    Settings,
};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, Entity, SharedString, Window, div};

/// The messages that were refused and could be let in, newest first.
pub fn asking(config: &MessengerConfig, status: &MessengerStatus) -> Vec<(RefusedChat, Admission)> {
    let refused = status.refused.iter().rev();
    refused
        .filter_map(|refused| Some((refused.clone(), Admission::of(config, refused)?)))
        .collect()
}

pub fn open(shell: &Shell, name: &str, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        cx.observe(&shell.vault, |_, _, cx| cx.notify()).detach();
        let mut line = |list: List| {
            let field = forms::line("", list.example(), window, cx);
            let entered = move |this: &mut Details,
                                _: &Entity<InputState>,
                                event: &InputEvent,
                                window: &mut Window,
                                cx: &mut Context<Details>| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.allow(list, window, cx);
                }
            };
            cx.subscribe_in(&field, window, entered).detach();
            field
        };
        Details {
            chat: line(List::Chats),
            sender: line(List::Senders),
            shell: shell.clone(),
            name: name.to_owned(),
            busy: false,
            told: None,
        }
    });
    let title = SharedString::from(name.to_owned());
    ui::show(move |_| title.clone(), 600., view, window, cx);
}

/// One of the two lists of who is let in.
#[derive(Debug, Clone, Copy, PartialEq)]
enum List {
    Chats,
    Senders,
}

impl List {
    fn label(self) -> &'static str {
        match self {
            Self::Chats => "Allowed chats",
            Self::Senders => "Allowed senders",
        }
    }

    fn example(self) -> &'static str {
        match self {
            Self::Chats => "Id of a chat",
            Self::Senders => "Id of a sender",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Chats => "Each talks to an agent in a conversation of its own.",
            Self::Senders => {
                "Only they are heard in group chats. Once one is listed, that goes for private chats too."
            }
        }
    }

    fn of(self, config: &mut MessengerConfig) -> &mut std::collections::BTreeSet<String> {
        match self {
            Self::Chats => &mut config.allowed_chats,
            Self::Senders => &mut config.allowed_users,
        }
    }
}

/// What came of the last thing asked here.
enum Told {
    Done(String),
    Failed(&'static str, ErrorReport),
}

struct Details {
    shell: Shell,
    name: String,
    chat: Entity<InputState>,
    sender: Entity<InputState>,
    busy: bool,
    told: Option<Told>,
}

impl Details {
    fn ask(
        &mut self,
        doing: &'static str,
        command: Command,
        window: &Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(
            &mut Self,
            Result<(), ErrorReport>,
            &mut Window,
            &mut Context<Self>,
        ) -> Option<Told>
        + 'static,
    ) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        self.told = None;
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            doing,
            command,
            window,
            cx,
            |this: &mut Self, result, window, cx| {
                this.busy = false;
                this.told = done(this, result.map(|_| ()), window, cx);
            },
        );
        cx.notify();
    }

    /// Save `edit` of this messenger, and do `then` once the gateway took it.
    fn save(
        &mut self,
        edit: impl FnOnce(&mut MessengerConfig),
        window: &Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let mut settings: Settings = self.shell.gateway.read(cx).settings().clone();
        let mut known = settings.messengers.iter_mut();
        let Some(messenger) = known.find(|known| known.name == self.name) else {
            return;
        };
        edit(messenger);
        let command = Command::SaveSettings(Box::new(settings));
        self.ask(
            "Saving the messenger",
            command,
            window,
            cx,
            |this, result, window, cx| match result {
                Ok(()) => {
                    then(this, window, cx);
                    None
                }
                Err(report) => Some(Told::Failed("Not saved", report)),
            },
        );
    }

    /// Let in what is written in the field of `list`.
    fn allow(&mut self, list: List, window: &mut Window, cx: &mut Context<Self>) {
        let field = match list {
            List::Chats => self.chat.clone(),
            List::Senders => self.sender.clone(),
        };
        let id = forms::written(&field, cx);
        if id.is_empty() {
            return;
        }
        let add = |messenger: &mut MessengerConfig| {
            let id = messenger.kind.fold(&id);
            list.of(messenger).insert(id);
        };
        self.save(add, window, cx, move |_, window, cx| {
            field.update(cx, |field, cx| field.set_value("", window, cx));
        });
    }

    fn test(&mut self, destination: String, window: &Window, cx: &mut Context<Self>) {
        let command = Command::SendTestMessage {
            destination: destination.clone(),
        };
        self.ask(
            "Sending a test",
            command,
            window,
            cx,
            move |_, result, _, _| {
                Some(match result {
                    Ok(()) => Told::Done(format!("A test message is on its way to {destination}.")),
                    Err(report) => Told::Failed("The test was not sent", report),
                })
            },
        );
    }

    fn state(
        &self,
        config: &MessengerConfig,
        status: &MessengerStatus,
        cx: &mut Context<Self>,
    ) -> Div {
        let ready = self.shell.gateway.read(cx).ready() && !self.busy;
        let account = status.account.clone();
        let act: Option<AnyElement> = if config.kind.is_send_only() {
            let able = config.enabled
                && status.state == MessengerState::Ready
                && config.credential.is_some();
            Some(ui::button(
                "messenger",
                "Send a test",
                ButtonVariant::Secondary,
                ready && able,
                cx.listener(|this, _, window, cx| {
                    let destination = this.name.clone();
                    this.test(destination, window, cx);
                }),
            ))
        } else if config.enabled {
            let running = running(status);
            let (shell, name) = (self.shell.clone(), self.name.clone());
            let label = if running { "Disconnect" } else { "Connect" };
            Some(ui::button(
                "messenger",
                label,
                ButtonVariant::Secondary,
                ready,
                move |_, _, cx| connect(&shell, &name, !running, cx),
            ))
        } else {
            None
        };
        let (shell, edited) = (self.shell.clone(), config.clone());
        let edit = ui::button(
            "messenger",
            "Edit…",
            ButtonVariant::Secondary,
            ready,
            move |_, window, cx| form::open(&shell, Some(&edited), window, cx),
        );
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(switch(&self.shell, config, cx))
            .child(pill(config, status, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .children(account.map(|account| ui::small(account, cx).truncate())),
            )
            .children(self.unlock(status, cx))
            .children(act)
            .child(edit)
    }

    /// The way into the vault that holds its key, while it waits for that.
    fn unlock(&self, status: &MessengerStatus, cx: &App) -> Option<AnyElement> {
        let vault = &self.shell.vault;
        let here = matches!(vault.read(cx).place, VaultPlace::Here(_));
        if !here || status.state != MessengerState::WaitingForVault {
            return None;
        }
        let vault = vault.clone();
        Some(ui::button(
            "messenger",
            "Unlock the vault…",
            ButtonVariant::Primary,
            true,
            move |_, window, cx| unlock::open(&vault, None, window, cx),
        ))
    }

    fn waiting(&self, asking: Vec<(RefusedChat, Admission)>, cx: &mut Context<Self>) -> Div {
        let mut list = div().flex().flex_col().gap_1();
        for (at, (refused, admission)) in asking.into_iter().enumerate() {
            let (who, whose) = match &refused.sender {
                Some(sender) => (sender.clone(), format!("In {}", refused.chat)),
                None => match &refused.title {
                    Some(title) => (title.clone(), refused.chat.clone()),
                    None => (refused.chat.clone(), String::new()),
                },
            };
            let count = usize::try_from(refused.count).unwrap_or(usize::MAX);
            let count = ui::count(count, "message", "messages");
            let when = format!("{count}, {}", ui::ago(refused.last_at));
            let allow = ui::button(
                format!("admit-{at}"),
                admission.label(),
                ButtonVariant::Secondary,
                !self.busy,
                cx.listener(move |this, _, window, cx| {
                    let admission = admission.clone();
                    let admit = move |messenger: &mut MessengerConfig| admission.apply(messenger);
                    this.save(admit, window, cx, |_, _, _| {});
                }),
            );
            list = list.child(
                line()
                    .child(div().flex_1().min_w_0().truncate().child(who))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(ui::small(whose, cx).truncate()),
                    )
                    .child(ui::small(when, cx).flex_none())
                    .child(allow),
            );
        }
        let hint = "Names come from the service. Allow only chats and people you recognize.";
        forms::field("Waiting to be let in", Some(hint), list, cx)
    }

    fn allowed(
        &self,
        list: List,
        config: &MessengerConfig,
        status: &MessengerStatus,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut config = config.clone();
        let testable = config.chats_can_be_tested(status);
        let entries = std::mem::take(list.of(&mut config));
        let field = match list {
            List::Chats => &self.chat,
            List::Senders => &self.sender,
        };
        let empty = forms::written(field, cx).is_empty();
        let mut rows = div().flex().flex_col();
        for id in entries {
            rows = rows.child(self.entry(list, id, testable, cx));
        }
        let add = ui::button(
            list.label(),
            "Allow",
            ButtonVariant::Secondary,
            !empty && !self.busy,
            cx.listener(move |this, _, window, cx| this.allow(list, window, cx)),
        );
        let input = Input::new(field).aria_label(list.example());
        let write = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ui::sends_on_enter()
                    .flex_1()
                    .child(ui::filled(list.example(), input)),
            )
            .child(add);
        let control = div().flex().flex_col().gap_1().child(rows).child(write);
        forms::field(list.label(), Some(list.hint()), control, cx)
    }

    fn entry(&self, list: List, id: String, testable: bool, cx: &mut Context<Self>) -> Div {
        let mut row = line().child(div().flex_1().min_w_0().truncate().child(id.clone()));
        if list == List::Chats {
            let snapshot = &self.shell.gateway.read(cx).snapshot;
            let talks = snapshot.threads.iter().find(|thread| {
                let chat = thread.chat.as_ref();
                chat.is_some_and(|chat| chat.messenger == self.name && chat.chat == id)
            });
            row = row.children(talks.map(|thread| {
                let (shell, place) = (self.shell.clone(), Place::Chat(Some(thread.id)));
                ui::button(
                    format!("open-{id}"),
                    "Open conversation",
                    ButtonVariant::Ghost,
                    true,
                    move |_, window, cx| {
                        window.close_dialog(cx);
                        shell.go(place, window, cx);
                    },
                )
            }));
            let destination = format!("{}/{id}", self.name);
            row = row.child(ui::button(
                format!("test-{id}"),
                "Send a test",
                ButtonVariant::Ghost,
                testable && !self.busy,
                cx.listener(move |this, _, window, cx| {
                    this.test(destination.clone(), window, cx);
                }),
            ));
        }
        row.child(ui::button(
            format!("{}-{id}", list.label()),
            "Remove",
            ButtonVariant::Ghost,
            !self.busy,
            cx.listener(move |this, _, window, cx| {
                let id = id.clone();
                let remove = move |messenger: &mut MessengerConfig| {
                    list.of(messenger).remove(&id);
                };
                this.save(remove, window, cx, |_, _, _| {});
            }),
        ))
    }
}

/// A line of one of the lists.
fn line() -> Div {
    div().flex().items_center().gap_2().text_sm()
}

impl Render for Details {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = self.shell.gateway.read(cx).settings();
        let known = settings.messengers.iter();
        let Some(config) = known.into_iter().find(|m| m.name == self.name).cloned() else {
            return ui::muted("It was removed.", cx).into_any_element();
        };
        let status = status(&self.shell, &self.name, cx);
        let mut body = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.state(&config, &status, cx));
        if let Some(report) = &status.failure {
            let what = if config.kind.is_send_only() {
                "The last message was not sent"
            } else {
                "It could not connect"
            };
            body = body.child(ui::problem(what, report, cx));
        }
        body = match &self.told {
            Some(Told::Done(words)) => body.child(ui::small(words.clone(), cx)),
            Some(Told::Failed(what, report)) => body.child(ui::problem(what, report, cx)),
            None => body,
        };
        if config.kind.is_send_only() {
            let words = "Agents post to it once you allow that in a conversation, and you approve each message. Nothing comes back.";
            return body.child(ui::small(words, cx)).into_any_element();
        }
        let asking = asking(&config, &status);
        if !asking.is_empty() {
            body = body.child(self.waiting(asking, cx));
        }
        body.child(self.allowed(List::Chats, &config, &status, cx))
            .child(self.allowed(List::Senders, &config, &status, cx))
            .into_any_element()
    }
}
