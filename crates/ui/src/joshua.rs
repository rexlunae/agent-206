//! Joshua: the managed local model. The page shows the process and its
//! controls; starting a model is a dialog, since it is done once per model.
use crate::{PageFrame, State, call, dispatch, error::ErrorNotice, route::Route};
use a206_core::{Command, ErrorReport, Reply};
use fc_dioxus::prelude::*;

/// What the start form asks for, checked before anything is sent.
#[derive(Clone, Debug, PartialEq)]
struct Start {
    label: String,
    model_file: String,
    port: u16,
    remote: Option<String>,
}

/// Why the form cannot be sent yet.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Problem {
    Model,
    Port,
}

/// The lowest port the gateway serves Joshua on: lower ones need privileges.
const FIRST_PORT: u16 = 1025;
/// The connection's name when the form leaves it empty.
const DEFAULT_LABEL: &str = "Joshua";

/// The command `label`, `model`, `port` and `remote` describe, or the first
/// field that needs fixing.
fn start(label: &str, model: &str, port: &str, remote: &str) -> Result<Start, Problem> {
    let model_file = model.trim();
    if model_file.is_empty() {
        return Err(Problem::Model);
    }
    let port = port
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port >= FIRST_PORT)
        .ok_or(Problem::Port)?;
    let remote = remote.trim();
    let label = label.trim();
    Ok(Start {
        label: if label.is_empty() {
            DEFAULT_LABEL
        } else {
            label
        }
        .to_owned(),
        model_file: model_file.to_owned(),
        port,
        remote: (!remote.is_empty()).then(|| remote.to_owned()),
    })
}

#[component]
pub(crate) fn Joshua() -> Element {
    let state = use_context::<State>();
    let mut starting = use_signal(|| false);
    // The form's draft outlives the dialog, so a model that starts and then
    // fails can be started again without typing everything anew.
    let draft = Draft {
        label: use_signal(String::new),
        model: use_signal(String::new),
        port: use_signal(String::new),
        remote: use_signal(String::new),
    };
    let mut service_status = use_signal(|| "Check status to see the managed process.".to_owned());
    rsx! { PageFrame { icon: IconName::Terminal, title: "Joshua", description: "Run a model from ~/models on this computer or over SSH.",
        Card { CardHeader { CardTitle { "Managed process" } }
            CardBody { Text { tone: TextTone::Muted, role: "status", "{service_status}" } }
            CardFooter {
                Button { variant: ButtonVariant::Primary, aria_haspopup: "dialog", onclick: move |_| starting.set(true), "Start a model…" }
                Button { variant: ButtonVariant::Secondary, onclick: move |_| dispatch(state, Command::StopJoshua), "Stop managed process" }
                Button { variant: ButtonVariant::Ghost, onclick: move |_| { spawn(async move { if let Ok(Reply::Text(text)) = call(Command::JoshuaStatus).await { service_status.set(text); } }); }, "Check status" }
            }
        }
        Cluster {
            LinkButton { variant: ButtonVariant::Secondary, href: Route::Downloads {}.to_string(), "Download a model" }
            LinkButton { variant: ButtonVariant::Secondary, href: Route::Providers {}.to_string(), "Discover models" }
        }
        Disclosure { summary: rsx! { "About the managed process" }, hint: rsx! { "What start and stop affect" },
            p { "Start requires an installed joshua executable. Stop affects only the process started here. To switch models, stop it and start the selected file. Remote release installation and updating are not implemented yet." }
        }
        if starting() {
            StartDialog { draft, onclose: move |_| starting.set(false), onstarted: move |text| { service_status.set(text); starting.set(false); } }
        }
    } }
}

/// What the start form holds, kept by the page.
#[derive(Clone, Copy, PartialEq)]
struct Draft {
    label: Signal<String>,
    model: Signal<String>,
    port: Signal<String>,
    remote: Signal<String>,
}

/// The start form. It closes only once the gateway has started the model;
/// a refusal stays inside it.
#[component]
fn StartDialog(
    draft: Draft,
    onclose: EventHandler<()>,
    onstarted: EventHandler<String>,
) -> Element {
    let Draft {
        mut label,
        mut model,
        mut port,
        mut remote,
    } = draft;
    let mut problem = use_signal(|| None::<Problem>);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut busy = use_signal(|| false);
    let submit = move |_| {
        if busy() {
            return;
        }
        match start(&label(), &model(), &port(), &remote()) {
            Err(found) => problem.set(Some(found)),
            Ok(Start {
                label,
                model_file,
                port,
                remote,
            }) => {
                problem.set(None);
                failure.set(None);
                busy.set(true);
                spawn(async move {
                    match call(Command::StartJoshua {
                        label,
                        model_file,
                        port,
                        remote,
                    })
                    .await
                    {
                        Ok(Reply::Text(text)) => onstarted.call(text),
                        Ok(_) => onstarted.call("Joshua started.".to_owned()),
                        Err(report) => failure.set(Some(report)),
                    }
                    busy.set(false);
                });
            }
        }
    };
    rsx! { Dialog { open: true, onclose: move |_| if !busy() { onclose.call(()) }, title: rsx! { "Start a model" }, size: DialogSize::Md,
        description: rsx! { "Joshua serves the model over an API port and adds it as a connection." },
        footer: rsx! {
            Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!busy()), onclick: move |_| onclose.call(()), "Cancel" }
            Button { variant: ButtonVariant::Primary, busy: busy(), onclick: submit, "Start Joshua" }
        },
        Stack {
            Field { label: rsx! { "Model filename in ~/models" }, error: (problem() == Some(Problem::Model)).then(|| rsx! { "Enter the model's filename." }),
                Input { value: ReadSignal::from(model), invalid: problem() == Some(Problem::Model), oninput: move |v| { model.set(v); problem.set(None); } }
            }
            Field { label: rsx! { "API port" }, error: (problem() == Some(Problem::Port)).then(|| rsx! { "Enter a port from 1025 to 65535." }),
                Input { value: ReadSignal::from(port), invalid: problem() == Some(Problem::Port), r#type: InputType::Number, oninput: move |v| { port.set(v); problem.set(None); } }
            }
            Field { label: rsx! { "Connection name" }, hint: rsx! { "Optional. Shown in Connections; Joshua when empty." },
                Input { value: ReadSignal::from(label), oninput: move |v| label.set(v) }
            }
            Field { label: rsx! { "SSH endpoint" }, hint: rsx! { "Optional. Leave empty to run on the gateway host." },
                Input { value: ReadSignal::from(remote), oninput: move |v| remote.set(v), placeholder: "ssh://user@host" }
            }
            if let Some(report) = failure() { ErrorNotice { report, title: "Joshua did not start".to_string() } }
        }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_form_names_what_is_missing_before_sending() {
        assert_eq!(start("", " ", "8080", ""), Err(Problem::Model));
        assert_eq!(start("", "m.gguf", "", ""), Err(Problem::Port));
        assert_eq!(start("", "m.gguf", "0", ""), Err(Problem::Port));
        assert_eq!(start("", "m.gguf", "70000", ""), Err(Problem::Port));
        // The gateway refuses privileged ports, so the form does too.
        assert_eq!(start("", "m.gguf", "1024", ""), Err(Problem::Port));
        assert_eq!(start("", "m.gguf", "1025", "").map(|s| s.port), Ok(1025));
        // An empty name gets one, since the gateway needs a name.
        assert_eq!(
            start("  ", "m.gguf", "8080", "").map(|s| s.label),
            Ok(DEFAULT_LABEL.to_owned())
        );
        assert_eq!(
            start(" Local ", " m.gguf ", " 8080 ", "  "),
            Ok(Start {
                label: "Local".into(),
                model_file: "m.gguf".into(),
                port: 8080,
                remote: None,
            })
        );
        assert_eq!(
            start("", "m.gguf", "8080", "ssh://me@host").map(|s| s.remote),
            Ok(Some("ssh://me@host".into()))
        );
    }
}
