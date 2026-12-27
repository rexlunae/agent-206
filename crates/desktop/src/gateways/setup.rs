//! Choosing where a gateway runs: this computer, or another one reached over
//! SSH once its host key was compared. Nothing is saved before the gateway
//! answered.
use super::profile::{Known, Profile};
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use crate::places::Place;
use crate::ui::{self, Tone};
use a206_core::{ErrorReport, GatewayProbe, GatewayTarget, HostKey, valid_gateway_name};
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::InputState;
use gpui_kit::component::radio::Radio;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, Entity, FocusHandle, SharedString, Window, div};

/// Set up the profile's first gateway, which this window then shows. When
/// what was saved cannot be used, `problem` says why.
pub fn first(shell: &Shell, problem: Option<ErrorReport>, window: &mut Window, cx: &mut App) {
    open(shell, What::First, problem, window, cx);
}

/// Add a gateway beside those the profile has, or change where `known` is.
pub fn add(shell: &Shell, known: Option<Known>, window: &mut Window, cx: &mut App) {
    let what = known.map_or(What::Another, What::Change);
    open(shell, what, None, window, cx);
}

/// What the dialog is there for.
enum What {
    First,
    Another,
    Change(Known),
}

/// How far it is.
enum At {
    /// Where the gateway runs.
    Where,
    /// The host at an address is not known: which of its keys the user
    /// compared.
    Keys {
        endpoint: String,
        keys: Vec<HostKey>,
        chosen: Option<String>,
    },
    /// The gateway at an address answered with its version.
    Ready { endpoint: String, version: String },
}

struct Setup {
    shell: Shell,
    profile: Profile,
    what: What,
    /// The names already taken.
    taken: Vec<String>,
    /// Whether this computer can be the answer: one gateway at most is here.
    here: bool,
    ssh: bool,
    name: Entity<InputState>,
    address: Entity<InputState>,
    at: At,
    /// Whether a host key had to be compared on the way.
    compared: bool,
    /// Has the focus while no field does, so that Enter goes on.
    rest: FocusHandle,
    saving: Saving,
}

fn open(
    shell: &Shell,
    what: What,
    problem: Option<ErrorReport>,
    window: &mut Window,
    cx: &mut App,
) {
    let gateway = shell.gateway.read(cx);
    let Some(profile) = gateway.profile.clone() else {
        return;
    };
    let others = gateway.known.iter().filter(|known| match &what {
        What::Change(changed) => known.name != changed.name,
        // Setting up again replaces the default one.
        What::First => !known.default,
        What::Another => true,
    });
    let others: Vec<&Known> = others.collect();
    let here = !others
        .iter()
        .any(|known| known.target == GatewayTarget::Local);
    let taken = others.iter().map(|known| known.name.clone()).collect();
    let (title, name, address) = match &what {
        What::First => ("Set up your gateway", "", ""),
        What::Another => ("Add a gateway", "", ""),
        What::Change(known) => (
            "Change where it runs",
            known.name.as_str(),
            known.target.remote().unwrap_or_default(),
        ),
    };
    let (name, address) = (name.to_owned(), address.to_owned());
    let named = matches!(what, What::Another);
    let form = cx.new(|cx| Setup {
        shell: shell.clone(),
        profile,
        what,
        taken,
        here,
        ssh: !here || !address.is_empty(),
        name: forms::line(name, "lab", window, cx),
        address: forms::line(address, "ssh://me@computer", window, cx),
        at: At::Where,
        compared: false,
        rest: cx.focus_handle(),
        saving: Saving {
            busy: false,
            failure: problem,
        },
    });
    forms::open(title, 560., form.clone(), window, cx);
    form.update(cx, |form, cx| {
        if named {
            form.name.update(cx, |name, cx| name.focus(window, cx));
        } else if form.ssh {
            form.address.update(cx, |line, cx| line.focus(window, cx));
        } else {
            form.rest.focus(window, cx);
        }
    });
}

impl Setup {
    fn endpoint(&self, cx: &App) -> String {
        forms::written(&self.address, cx)
    }

    /// Go on with what the computer at `endpoint` answers.
    fn check(
        &mut self,
        endpoint: String,
        answer: impl Future<Output = Result<GatewayProbe, ErrorReport>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::replace(&mut self.saving.busy, true) {
            return;
        }
        self.saving.failure = None;
        cx.spawn_in(window, async move |form, cx| {
            let answer = answer.await;
            form.update_in(cx, |form, window, cx| {
                form.saving.busy = false;
                cx.notify();
                // The user went on writing: this is no answer about that.
                if !form.ssh || form.endpoint(cx) != endpoint {
                    return;
                }
                match answer {
                    Ok(GatewayProbe::Reachable { version }) => {
                        form.at = At::Ready { endpoint, version };
                        form.rest.focus(window, cx);
                    }
                    Ok(GatewayProbe::Unverified { keys }) => {
                        form.compared = true;
                        form.at = At::Keys {
                            endpoint,
                            keys,
                            chosen: None,
                        };
                        form.rest.focus(window, cx);
                    }
                    Err(report) => form.saving.failure = Some(report),
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Save it, and show it when the window has no other to show.
    fn keep(&mut self, target: GatewayTarget, window: &mut Window, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        // The first one, or the one this window shows at its old address.
        let shows = match &self.what {
            What::First => true,
            What::Another => false,
            What::Change(known) => gateway.read(cx).name.as_ref() == Some(&known.name),
        };
        // Not saved when the window could not follow it there.
        let may = if shows {
            gateway.read(cx).may_leave()
        } else {
            Ok(())
        };
        let kept = may.and_then(|()| match &self.what {
            What::First => self.profile.save(None, target),
            What::Another => self.profile.add(&forms::written(&self.name, cx), target),
            What::Change(known) => self.profile.save(Some(&known.name), target),
        });
        if let Err(report) = kept {
            self.saving.failure = Some(report);
            cx.notify();
            return;
        }
        window.close_dialog(cx);
        gateway.update(cx, |gateway, cx| gateway.read_profile(cx));
        let name = match &self.what {
            What::Change(known) => Some(known.name.clone()),
            _ => {
                let known = &gateway.read(cx).known;
                let default = known.iter().find(|known| known.default);
                default.map(|known| known.name.clone())
            }
        };
        if let Some(name) = name.filter(|_| shows) {
            self.shell.switch(&name, Place::Home, window, cx);
        }
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.at = At::Where;
        self.compared = false;
        self.saving.failure = None;
        self.address.update(cx, |line, cx| line.focus(window, cx));
        cx.notify();
    }

    fn place(&self, cx: &mut Context<Self>) -> Div {
        let mut fields = forms::fields();
        if matches!(self.what, What::Another) {
            let written = forms::written(&self.name, cx);
            let hint = if self.taken.contains(&written) {
                "There is a gateway with this name."
            } else {
                "Small letters, digits, - and _."
            };
            fields = fields.child(forms::line_field("Name", Some(hint), &self.name, cx));
        }
        if self.here {
            let this = cx.entity().downgrade();
            let pick = ui::segmented(
                "runs-on",
                self.ssh,
                &[(false, "This computer"), (true, "Another computer")],
                move |ssh, window, cx| {
                    this.update(cx, |form, cx| {
                        form.ssh = ssh;
                        form.saving.failure = None;
                        if ssh {
                            form.address.update(cx, |line, cx| line.focus(window, cx));
                        } else {
                            form.rest.focus(window, cx);
                        }
                        cx.notify();
                    })
                    .ok();
                },
                cx,
            );
            let hint = "The gateway runs your agents and keeps your conversations there.";
            let pick = div().flex().child(pick);
            fields = fields.child(forms::field("Runs on", Some(hint), pick, cx));
        }
        if self.ssh {
            fields = fields.child(forms::line_field(
                "SSH address",
                Some("Agent 206 must be installed there. Your own SSH keys sign you in."),
                &self.address,
                cx,
            ));
        }
        fields
    }
}

/// The host's keys, for the user to pick the one that is its own.
fn keys(keys: &[HostKey], chosen: Option<&str>, cx: &mut Context<Setup>) -> Div {
    let mut list = div().flex().flex_col().gap_2().pt_1();
    for key in keys {
        let fingerprint = key.fingerprint.clone();
        list = list.child(ui::filled(
            format!("key:{fingerprint}"),
            Radio::new(SharedString::from(format!("key-{fingerprint}")))
                .checked(chosen == Some(&key.fingerprint))
                .accessibility_label(format!("{} {fingerprint}", key.algorithm))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(ui::small(key.algorithm.clone(), cx).w_16().flex_none())
                        .child(
                            div()
                                .text_xs()
                                .font_family(ui::mono(cx))
                                .child(fingerprint.clone()),
                        ),
                )
                .on_change(cx.listener(move |form, _, _, cx| {
                    if let At::Keys { chosen, .. } = &mut form.at {
                        *chosen = Some(fingerprint.clone());
                        cx.notify();
                    }
                })),
        ));
    }
    let command = "for key in /etc/ssh/ssh_host_*.pub; do ssh-keygen -lf $key; done";
    forms::fields()
        .child(forms::field(
            "This computer is new. Which of its keys did you compare?",
            None,
            list,
            cx,
        ))
        .child(forms::field(
            "Run this there to see its keys",
            None,
            ui::code(command, cx),
            cx,
        ))
}

impl Form for Setup {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let name = forms::written(&self.name, cx);
        let named = !matches!(self.what, What::Another)
            || (valid_gateway_name(&name) && !self.taken.contains(&name));
        forms::lacking([
            (named, "a name"),
            (!self.ssh || !self.endpoint(cx).is_empty(), "an address"),
            (
                !matches!(self.at, At::Keys { chosen: None, .. }),
                "the key you compared",
            ),
        ])
    }

    fn refused(&self) -> &'static str {
        match self.at {
            At::Where if !self.ssh => "Not saved",
            At::Where | At::Keys { .. } => "Not connected",
            At::Ready { .. } => "Not saved",
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = self.profile.clone();
        match &self.at {
            At::Where if !self.ssh => self.keep(GatewayTarget::Local, window, cx),
            At::Where => {
                let endpoint = self.endpoint(cx);
                let asked = endpoint.clone();
                let answer = async move { profile.probe(asked).await };
                self.check(endpoint, answer, window, cx);
            }
            At::Keys {
                endpoint,
                chosen: Some(key),
                ..
            } => {
                let (endpoint, key) = (endpoint.clone(), key.clone());
                let asked = endpoint.clone();
                let answer = async move { profile.trust(asked, key).await };
                self.check(endpoint, answer, window, cx);
            }
            At::Keys { chosen: None, .. } => {}
            At::Ready { endpoint, .. } => {
                let endpoint = endpoint.clone();
                self.keep(GatewayTarget::Ssh { endpoint }, window, cx);
            }
        }
    }
}

impl Render for Setup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (step, body) = match &self.at {
            At::Where => (0, self.place(cx)),
            At::Keys {
                keys: offered,
                chosen,
                ..
            } => (1, keys(offered, chosen.as_deref(), cx)),
            At::Ready { endpoint, version } => {
                let answers = div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(ui::field_row("Address", endpoint.clone(), cx))
                    .child(ui::field_row(
                        "Answers",
                        ui::chip(version.clone(), Tone::Success, cx),
                        cx,
                    ));
                (2, answers)
            }
        };
        let connects = !matches!(self.what, What::Another);
        let verb = match self.at {
            At::Where if self.ssh => "Check connection",
            At::Keys { .. } => "Trust this key",
            _ if connects => "Connect",
            _ => "Add gateway",
        };
        let footer: AnyElement = if step == 0 {
            forms::footer(self, verb, cx).into_any_element()
        } else {
            forms::footer_after(self, Self::back, verb, cx).into_any_element()
        };
        let steps = self
            .ssh
            .then(|| ui::steps(&["Address", "Host key", "Connect"], step, cx));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .track_focus(&self.rest)
            .children(steps)
            .child(body)
            .child(footer)
    }
}
