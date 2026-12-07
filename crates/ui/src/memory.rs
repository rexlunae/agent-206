//! Project-scoped memory, accessed through the same granted extension tools
//! available to conversations.
use crate::{PageFrame, State, call, error::ErrorNotice, route::Route};
use a206_core::{
    Capability, Command, ErrorKind, ErrorReport, Reply,
    extension::{Args, Value},
};
use fc_dioxus::prelude::*;
use uuid::Uuid;

fn advance_generation(mut generation: Signal<u64>) -> u64 {
    let request = (*generation.peek()).wrapping_add(1);
    generation.set(request);
    request
}

fn memory_get_args(path: String, from: u32) -> Args {
    let mut args = Args::new();
    args.insert("path".into(), Value::Str(path));
    args.insert("from".into(), Value::Int(i64::from(from)));
    args
}

fn run_tool(
    project: Uuid,
    tool: &'static str,
    args: Args,
    mut result: Signal<Option<(String, String)>>,
    mut failure: Signal<Option<ErrorReport>>,
    mut busy: Signal<bool>,
    generation: Signal<u64>,
) {
    let request = advance_generation(generation);
    result.set(None);
    failure.set(None);
    busy.set(true);
    spawn(async move {
        let reply = call(Command::CallTool {
            extension: "agent206.memory".into(),
            tool: tool.into(),
            args,
            project: Some(project),
        })
        .await;
        if generation() != request {
            return;
        }
        match reply {
            Ok(Reply::Text(text)) => result.set(Some((tool.to_owned(), text))),
            Ok(_) => failure.set(Some(ErrorReport::new(
                ErrorKind::Protocol,
                "The gateway returned an unexpected response for project memory",
            ))),
            Err(report) => failure.set(Some(report)),
        }
        busy.set(false);
    });
}

#[component]
pub(crate) fn Memory(project: Option<Uuid>) -> Element {
    let state = use_context::<State>();
    let mut selected = use_signal(|| project.map_or_else(String::new, |id| id.to_string()));
    let mut query = use_signal(String::new);
    let mut path = use_signal(|| "MEMORY.md".to_owned());
    let mut from = use_signal(|| "1".to_owned());
    let mut note_path = use_signal(|| "memory/notes.md".to_owned());
    let mut note = use_signal(String::new);
    let mut result = use_signal(|| None::<(String, String)>);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut busy = use_signal(|| false);
    let generation = use_signal(|| 0_u64);

    use_effect(use_reactive!(|project| {
        selected.set(project.map_or_else(String::new, |id| id.to_string()));
        advance_generation(generation);
        result.set(None);
        failure.set(None);
        busy.set(false);
        query.set(String::new());
        path.set("MEMORY.md".into());
        from.set("1".into());
        note_path.set("memory/notes.md".into());
        note.set(String::new());
    }));

    let snapshot = state.data.read();
    let projects = snapshot.projects.clone();
    let memory = snapshot
        .plugins
        .iter()
        .find(|plugin| plugin.id == "agent206.memory")
        .cloned();
    drop(snapshot);

    let selected_id = Uuid::parse_str(&selected()).ok();
    let project_exists =
        selected_id.is_some_and(|id| projects.iter().any(|project| project.id == id));
    let read_allowed = memory.as_ref().is_some_and(|plugin| {
        plugin.enabled && plugin.granted.contains(&Capability::ReadWorkspace)
    });
    let write_allowed = memory.as_ref().is_some_and(|plugin| {
        plugin.enabled
            && plugin.granted.contains(&Capability::ReadWorkspace)
            && plugin.granted.contains(&Capability::WriteWorkspace)
    });

    let can_read = (state.loaded)() && project_exists && read_allowed;

    rsx! {
        PageFrame {
            icon: IconName::File,
            kicker: "Workspace",
            title: "Project memory",
            description: "Search and read project notes, or append a new note. Memory stays in the selected project and is never added to a conversation automatically.",
            Card {
                CardHeader {
                    CardTitle { "Choose a project" }
                    CardSubtitle { "Each project has its own MEMORY.md and memory/ notes." }
                }
                CardBody {
                    Field {
                        label: rsx! { "Project" },
                        NativeSelect {
                            value: selected(),
                            onchange: move |value: String| {
                                let project = Uuid::parse_str(&value).ok();
                                selected.set(value);
                                state.navigator.push(Route::Memory { project });
                                advance_generation(generation);
                                result.set(None);
                                failure.set(None);
                                busy.set(false);
                                query.set(String::new());
                                path.set("MEMORY.md".into());
                                from.set("1".into());
                                note_path.set("memory/notes.md".into());
                                note.set(String::new());
                            },
                            option { value: "", "Select a project…" }
                            for item in &projects {
                                option { value: "{item.id}", "{item.name}" }
                            }
                        }
                    }
                    if !(state.loaded)() {
                        p { class: "fc-u-text-muted", "Loading projects and extension permissions…" }
                    } else if projects.is_empty() {
                        EmptyState {
                            compact: true,
                            title: rsx! { "Create a project first" },
                            body: rsx! { "Memory belongs to a project workspace. Create one before reading or saving notes." },
                            actions: rsx! {
                                LinkButton { href: Route::Projects {}.to_string(), variant: ButtonVariant::Primary, "Open projects" }
                            }
                        }
                    }
                }
            }

            if selected_id.is_some() && !project_exists {
                Alert {
                    title: rsx! { "Project unavailable" },
                    "This memory link no longer points to a project in the connected gateway.",
                    LinkButton { href: Route::Projects {}.to_string(), variant: ButtonVariant::Secondary, "Choose another project" }
                }
            }

            if let Some(report) = failure() {
                ErrorNotice { report, title: "Project memory action failed".to_string() }
            }
            if busy() {
                p { class: "fc-u-text-muted", "Working with project memory…" }
            }

            if let Some(plugin) = &memory {
                if !plugin.enabled {
                    Alert {
                        title: rsx! { "Project memory is disabled" },
                        "Enable the bundled Project memory extension before using these controls.",
                        LinkButton { href: Route::Extensions {}.to_string(), variant: ButtonVariant::Secondary, "Review extensions" }
                    }
                } else if !read_allowed {
                    Alert {
                        title: rsx! { "Read permission is required" },
                        "Grant Project memory the Read project files permission in Extensions. Reading and searching remain unavailable until you grant it.",
                        LinkButton { href: Route::Extensions {}.to_string(), variant: ButtonVariant::Secondary, "Manage extension permissions" }
                    }
                }
                if read_allowed {
                    div { class: "fc-grid-auto",
                        Card {
                            CardHeader {
                                CardTitle { "Search notes" }
                                CardSubtitle { "Searches MEMORY.md and Markdown files under memory/." }
                            }
                            CardBody {
                                Field {
                                    label: rsx! { "Search terms" },
                                    Input { value: ReadSignal::from(query), oninput: move |value| query.set(value), placeholder: "A project decision, preference, or topic" }
                                }
                            }
                            CardFooter {
                                Button {
                                    variant: ButtonVariant::Primary,
                                    disabled: !can_read || busy() || query().trim().is_empty(),
                                    onclick: move |_| {
                                        if let Some(project) = selected_id {
                                            let mut args = Args::new();
                                            args.insert("query".into(), Value::Str(query()));
                                            run_tool(project, "memory_search", args, result, failure, busy, generation);
                                        }
                                    },
                                    Icon { name: IconName::Search, size: IconSize::Sm }
                                    "Search memory"
                                }
                            }
                        }
                        Card {
                            CardHeader {
                                CardTitle { "Read a note" }
                                CardSubtitle { "Reads a bounded line range from MEMORY.md or a Markdown note under memory/." }
                            }
                            CardBody {
                                Field {
                                    label: rsx! { "Memory file path" },
                                    Input { value: ReadSignal::from(path), oninput: move |value| path.set(value), placeholder: "MEMORY.md or memory/decisions.md" }
                                }
                                Field {
                                    label: rsx! { "Start line" },
                                    hint: rsx! { "Search results include line numbers; enter one to read from that match." },
                                    Input { value: ReadSignal::from(from), oninput: move |value| from.set(value), placeholder: "1" }
                                }
                            }
                            CardFooter {
                                Button {
                                    variant: ButtonVariant::Secondary,
                                    disabled: !can_read || busy() || path().trim().is_empty() || valid_start_line(&from()).is_none(),
                                    onclick: move |_| {
                                        if let Some(project) = selected_id
                                            && let Some(from) = valid_start_line(&from())
                                        {
                                            run_tool(project, "memory_get", memory_get_args(path(), from), result, failure, busy, generation);
                                        }
                                    },
                                    Icon { name: IconName::File, size: IconSize::Sm }
                                    "Read note"
                                }
                                Button {
                                    variant: ButtonVariant::Ghost,
                                    disabled: !can_read || busy() || valid_start_line(&from()).is_none(),
                                    onclick: move |_| {
                                        path.set("MEMORY.md".into());
                                        if let Some(project) = selected_id
                                            && let Some(from) = valid_start_line(&from())
                                        {
                                            run_tool(project, "memory_get", memory_get_args("MEMORY.md".into(), from), result, failure, busy, generation);
                                        }
                                    },
                                    "Read MEMORY.md"
                                }
                            }
                        }
                        Card {
                            CardHeader {
                                CardTitle { "Append a note" }
                                CardSubtitle { "Creates a note or appends to one under memory/. Existing content is never replaced." }
                            }
                            CardBody {
                                Field {
                                    label: rsx! { "Note path" },
                                    Input { value: ReadSignal::from(note_path), oninput: move |value| note_path.set(value), placeholder: "memory/decisions.md" }
                                }
                                Field {
                                    label: rsx! { "Note text" },
                                    Textarea { value: ReadSignal::from(note), oninput: move |value| note.set(value), placeholder: "Write a concise project fact or decision…" }
                                }
                                if !write_allowed {
                                    p { class: "fc-u-text-muted", "Appending also requires the separate Edit project files permission." }
                                }
                            }
                            CardFooter {
                                Button {
                                    variant: ButtonVariant::Primary,
                                    disabled: !can_read || !write_allowed || busy() || note_path().trim().is_empty() || note().trim().is_empty(),
                                    onclick: move |_| {
                                        if let Some(project) = selected_id {
                                            let mut args = Args::new();
                                            args.insert("path".into(), Value::Str(note_path()));
                                            args.insert("text".into(), Value::Str(note()));
                                            run_tool(project, "memory_save", args, result, failure, busy, generation);
                                        }
                                    },
                                    Icon { name: IconName::Plus, size: IconSize::Sm }
                                    "Append note"
                                }
                            }
                        }
                    }
                }
            } else if (state.loaded)() {
                Alert {
                    title: rsx! { "Project memory is unavailable" },
                    "The bundled memory extension is not present in this gateway snapshot.",
                    LinkButton { href: Route::Extensions {}.to_string(), variant: ButtonVariant::Secondary, "Open extensions" }
                }
            }

            if let Some((tool, text)) = result() {
                Card {
                    variant: CardVariant::Elevated,
                    CardHeader {
                        CardTitle { match tool.as_str() {
                            "memory_search" => "Search results",
                            "memory_get" => "Memory note",
                            "memory_save" => "Note saved",
                            _ => "Project memory",
                        } }
                    }
                    CardBody { pre { class: "a206-document", "{text}" } }
                }
            }
        }
    }
}

fn valid_start_line(value: &str) -> Option<u32> {
    value.trim().parse::<u32>().ok().filter(|line| *line > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[component]
    fn ResultAfterRequest(project: bool) -> Element {
        let generation = use_signal(|| 0_u64);
        let mut result = use_signal(|| None::<&'static str>);
        let mut received = use_signal(|| false);
        use_effect(use_reactive!(|project| {
            let _ = project;
            advance_generation(generation);
            result.set(None);
        }));
        use_effect(move || {
            if !received() {
                received.set(true);
                result.set(Some("search reply"));
                advance_generation(generation);
            }
        });
        rsx! {
            if let Some(reply) = result() {
                p { "{reply}" }
            }
        }
    }

    #[test]
    fn search_reply_survives_generation_bump_without_project_change() {
        let mut dom = VirtualDom::new_with_props(
            ResultAfterRequest,
            ResultAfterRequestProps { project: true },
        );
        dom.rebuild_to_vec();
        for _ in 0..4 {
            dom.render_immediate_to_vec();
        }
        assert!(dioxus_ssr::render(&dom).contains("search reply"));
    }

    #[test]
    fn memory_get_can_read_a_search_match_by_line_number() {
        let line = 137;
        let args = memory_get_args("memory/decisions.md".into(), line);
        assert_eq!(
            args.get("path"),
            Some(&Value::Str("memory/decisions.md".into()))
        );
        assert_eq!(args.get("from"), Some(&Value::Int(i64::from(line))));
    }

    #[test]
    fn memory_start_line_must_be_a_positive_integer() {
        assert_eq!(valid_start_line(" 137 "), Some(137));
        assert_eq!(valid_start_line("0"), None);
        assert_eq!(valid_start_line("-1"), None);
        assert_eq!(valid_start_line("1.5"), None);
        assert_eq!(valid_start_line("4294967296"), None);
    }
}
