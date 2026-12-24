//! The form that schedules a message to one conversation: what is sent, and
//! when.
use super::args::ArgFields;
use super::when::When;
use crate::finder::{self, Finder, Named};
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use crate::ui;
use a206_core::scheduled::form::{Sends, send_choices};
use a206_core::{Command, Id, JobKind, Snapshot};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, Entity, Window, div, px};

/// Open the form, for the conversation `thread` when it is given.
pub fn open(shell: &Shell, thread: Option<Id>, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let form = cx.new(|cx| MessageForm::new(shell, thread, window, cx));
    let name = form.read(cx).name.clone();
    forms::open("Schedule a message", 640., form, window, cx);
    name.update(cx, |name, cx| name.focus(window, cx));
}

struct MessageForm {
    shell: Shell,
    name: Entity<InputState>,
    thread: Option<Id>,
    threads: Entity<Finder<Id>>,
    sends: Sends,
    args: Entity<ArgFields>,
    text: Entity<TextareaState>,
    when: Entity<When>,
    saving: Saving,
}

/// The conversations to choose from, with the project each is in: not a
/// helper's, and no archived one, unless it is `chosen`.
fn conversations(snapshot: &Snapshot, chosen: Option<Id>) -> Vec<Named<Id>> {
    let project = |id: Option<Id>| {
        let mut projects = snapshot.projects.iter();
        projects.find(|project| Some(project.id) == id)
    };
    snapshot
        .threads
        .iter()
        .filter(|thread| {
            let listed = thread.parent.is_none() && !thread.annotations.archived;
            listed || chosen == Some(thread.id)
        })
        .map(|thread| {
            let label = match project(thread.project) {
                Some(project) => format!("{} · {}", thread.title, project.name),
                None => thread.title.clone(),
            };
            Named::new(thread.id, label)
        })
        .collect()
}

impl MessageForm {
    fn new(shell: Shell, thread: Option<Id>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let all = conversations(&shell.gateway.read(cx).snapshot, thread);
        let thread = thread.or(match &all[..] {
            [only] => Some(*only.value()),
            _ => None,
        });
        let threads = finder::finder(
            all,
            thread.as_ref(),
            window,
            cx,
            |form: &mut Self, id, _| form.thread = Some(id),
        );
        let when = cx.new(|cx| When::new(None, window, cx));
        cx.observe(&when, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            name: forms::line("", "Morning summary", window, cx),
            thread,
            threads,
            args: Self::arguments(&Sends::Message, window, cx),
            sends: Sends::Message,
            text: forms::text("", 3, window, cx),
            when,
            saving: Saving::default(),
        }
    }

    fn arguments(sends: &Sends, window: &mut Window, cx: &mut Context<Self>) -> Entity<ArgFields> {
        let spec = match sends {
            Sends::Trigger { spec, .. } => Some(spec),
            _ => None,
        };
        let args = cx.new(|cx| ArgFields::new(spec, &Default::default(), window, cx));
        cx.observe(&args, |_, _, cx| cx.notify()).detach();
        args
    }

    /// What is sent, with the fields that needs.
    fn sent(&self, cx: &mut Context<Self>) -> Div {
        let choices = send_choices(&self.shell.gateway.read(cx).snapshot.plugins);
        let options = choices
            .iter()
            .map(|(sends, label)| (sends.key(), label.clone().into()))
            .collect();
        let this = cx.entity().downgrade();
        let choice = ui::choice(
            "Send",
            &self.sends.key(),
            options,
            move |key, window, cx| {
                let picked = choices.iter().find(|(sends, _)| sends.key() == key);
                let Some((sends, _)) = picked.cloned() else {
                    return;
                };
                this.update(cx, |form, cx| {
                    form.args = Self::arguments(&sends, window, cx);
                    form.sends = sends;
                    cx.notify();
                })
                .ok();
            },
        );
        let fields =
            forms::fields().child(forms::field("Send", None, div().flex().child(choice), cx));
        match &self.sends {
            Sends::Message => {
                fields.child(forms::text_field("Message", None, &self.text, cx))
            }
            Sends::Heartbeat => fields.child(ui::small(
                "The checklist in HEARTBEAT.md of the conversation’s project, which it must be allowed to read.",
                cx,
            )),
            Sends::Trigger { spec, .. } => {
                let inputs = self.args.read(cx).inputs(cx);
                let wrong = self.sends.job(&inputs).err();
                fields
                    .child(ui::small(
                        format!("{} When it finds nothing, nothing is sent.", spec.description),
                        cx,
                    ))
                    .child(self.args.clone())
                    .children(wrong.map(|error| ui::small(error.to_string(), cx)))
                    .child(forms::text_field(
                        "Message",
                        Some("Optional. What the check reports follows it."),
                        &self.text,
                        cx,
                    ))
            }
        }
    }
}

impl Form for MessageForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let written = !forms::written_text(&self.text, cx).is_empty();
        let schedule = self.when.read(cx).schedule(cx);
        let kind = self.sends.job(&self.args.read(cx).inputs(cx));
        forms::lacking([
            (!forms::written(&self.name, cx).is_empty(), "a name"),
            (self.thread.is_some(), "a conversation"),
            (written || self.sends != Sends::Message, "a message"),
            (kind.is_ok(), "the check’s values"),
            (matches!(schedule, Some(Ok(_))), "a time"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let schedule = self.when.read(cx).schedule(cx);
        let kind = self.sends.job(&self.args.read(cx).inputs(cx));
        let (Some(thread), Some(Ok(schedule)), Ok(kind)) = (self.thread, schedule, kind) else {
            return;
        };
        let text = if kind == JobKind::Heartbeat {
            String::new()
        } else {
            forms::whole_text(&self.text, cx)
        };
        let command = Command::ScheduleJob {
            name: forms::written(&self.name, cx),
            thread,
            text,
            schedule,
            kind,
        };
        let gateway = self.shell.gateway.clone();
        let doing = "Scheduling the message";
        forms::save(self, &gateway, doing, command, window, cx, |_, _, _| {});
    }
}

impl Render for MessageForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sent = self.sent(cx);
        forms::fields()
            .child(forms::line_field("Name", None, &self.name, cx).w(px(320.)))
            .child(forms::field(
                "Conversation",
                None,
                finder::field("Conversation", &self.threads),
                cx,
            ))
            .child(sent)
            .child(self.when.clone())
            .child(forms::footer(self, "Schedule", cx))
    }
}
