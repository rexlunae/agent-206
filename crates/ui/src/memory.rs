//! Project-scoped memory, accessed through the same granted extension tools
//! available to conversations.
use crate::{PageFrame, State, call, error::ErrorNotice, route::Route};
use a206_core::{
    Capability, Command, ErrorKind, ErrorReport, PluginSummary, Reply,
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

/// The memory tool the page last ran: its reply, failure and whether it is
/// still running. Only the latest run may report.
#[derive(Clone, Copy, PartialEq)]
struct Tools {
    project: Option<Uuid>,
    result: Signal<Option<(String, String)>>,
    failure: Signal<Option<ErrorReport>>,
    busy: Signal<bool>,
    generation: Signal<u64>,
}
impl Tools {
    /// Forget the last run, and drop any reply still on its way.
    fn reset(mut self) {
        advance_generation(self.generation);
        self.result.set(None);
        self.failure.set(None);
        self.busy.set(false);
    }
    /// Run memory `tool` in the selected project.
    fn run(mut self, tool: &'static str, args: Args) {
        let Some(project) = self.project else {
            return;
        };
        let request = advance_generation(self.generation);
        self.result.set(None);
        self.failure.set(None);
        self.busy.set(true);
        spawn(async move {
            let reply = call(Command::CallTool {
                extension: "agent206.memory".into(),
                tool: tool.into(),
                args,
                project: Some(project),
            })
            .await;
            if (self.generation)() != request {
                return;
            }
            match reply {
                Ok(Reply::Text(text)) => self.result.set(Some((tool.to_owned(), text))),
                Ok(_) => self.failure.set(Some(ErrorReport::new(
                    ErrorKind::Protocol,
                    "The gateway returned an unexpected response for project memory",
                ))),
                Err(report) => self.failure.set(Some(report)),
            }
            self.busy.set(false);
        });
    }
}

/// What is typed into the page's forms. The page owns it so that a draft
/// survives the forms being hidden while permissions change; only choosing
/// another project clears it.
#[derive(Clone, Copy, PartialEq)]
struct Drafts {
    query: Signal<String>,
    path: Signal<String>,
    from: Signal<String>,
    note_path: Signal<String>,
    note: Signal<String>,
}
impl Drafts {
    const READ_PATH: &str = "MEMORY.md";
    const NOTE_PATH: &str = "memory/notes.md";

    fn use_drafts() -> Self {
        Self {
            query: use_signal(String::new),
            path: use_signal(|| Self::READ_PATH.to_owned()),
            from: use_signal(|| "1".to_owned()),
            note_path: use_signal(|| Self::NOTE_PATH.to_owned()),
            note: use_signal(String::new),
        }
    }
    fn clear(mut self) {
        self.query.set(String::new());
        self.path.set(Self::READ_PATH.into());
        self.from.set("1".into());
        self.note_path.set(Self::NOTE_PATH.into());
        self.note.set(String::new());
    }
}

/// What the memory extension is allowed to do.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Allowed {
    read: bool,
    write: bool,
}
impl Allowed {
    fn of(plugin: &PluginSummary) -> Self {
        let read = plugin.enabled && plugin.granted.contains(&Capability::ReadWorkspace);
        Self {
            read,
            write: read && plugin.granted.contains(&Capability::WriteWorkspace),
        }
    }
}

#[component]
pub(crate) fn Memory(project: Option<Uuid>) -> Element {
    let state = use_context::<State>();
    let snapshot = state.data.read();
    let projects = snapshot.projects.clone();
    let memory = snapshot
        .plugins
        .iter()
        .find(|plugin| plugin.id == "agent206.memory")
        .cloned();
    drop(snapshot);
    let project_exists =
        project.is_some_and(|id| projects.iter().any(|candidate| candidate.id == id));
    let tools = Tools {
        project: project.filter(|_| project_exists),
        result: use_signal(|| None),
        failure: use_signal(|| None),
        busy: use_signal(|| false),
        generation: use_signal(|| 0),
    };
    let drafts = Drafts::use_drafts();
    // Another project starts with nothing shown and empty forms.
    use_effect(use_reactive!(|project| {
        let _ = project;
        tools.reset();
        drafts.clear();
    }));
    let allowed = memory.as_ref().map(Allowed::of);
    let can_read = (state.loaded)() && project_exists && allowed.is_some_and(|a| a.read);
    let busy = (tools.busy)();

    rsx! {
        PageFrame {
            icon: IconName::File,
            kicker: "Workspace",
            title: "Project memory",
            description: "Search and read project notes, or append a new note. Memory stays in the selected project and is never added to a conversation automatically.",
            ProjectPicker { project }
            if project.is_some() && !project_exists {
                Alert {
                    title: rsx! { "Project unavailable" },
                    "This memory link no longer points to a project in the connected gateway.",
                    LinkButton { href: Route::Projects {}.to_string(), variant: ButtonVariant::Secondary, "Choose another project" }
                }
            }
            if let Some(report) = (tools.failure)() {
                ErrorNotice { report, title: "Project memory action failed".to_string() }
            }
            if busy {
                Text { tone: TextTone::Muted, "Working with project memory…" }
            }
            match (memory, allowed) {
                (Some(plugin), Some(allowed)) => rsx! {
                    if !plugin.enabled {
                        Alert {
                            title: rsx! { "Project memory is disabled" },
                            "Enable the bundled Project memory extension before using these controls.",
                            LinkButton { href: Route::Extensions {}.to_string(), variant: ButtonVariant::Secondary, "Review extensions" }
                        }
                    } else if !allowed.read {
                        Alert {
                            title: rsx! { "Read permission is required" },
                            "Grant Project memory the Read project files permission in Extensions. Reading and searching remain unavailable until you grant it.",
                            LinkButton { href: Route::Extensions {}.to_string(), variant: ButtonVariant::Secondary, "Manage extension permissions" }
                        }
                    }
                    if allowed.read {
                        GridAuto {
                            SearchNotes { tools, drafts, ready: can_read && !busy }
                            ReadNote { tools, drafts, ready: can_read && !busy }
                            AppendNote { tools, drafts, ready: can_read && !busy, write: allowed.write }
                        }
                    }
                },
                _ if (state.loaded)() => rsx! {
                    Alert {
                        title: rsx! { "Project memory is unavailable" },
                        "The bundled memory extension is not present in this gateway snapshot.",
                        LinkButton { href: Route::Extensions {}.to_string(), variant: ButtonVariant::Secondary, "Open extensions" }
                    }
                },
                _ => rsx! {},
            }
            if let Some((tool, text)) = (tools.result)() {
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

/// Choosing the project whose memory the page shows.
#[component]
fn ProjectPicker(project: Option<Uuid>) -> Element {
    let state = use_context::<State>();
    let projects = state.data.read().projects.clone();
    rsx! { Card {
        CardHeader {
            CardTitle { "Choose a project" }
            CardSubtitle { "Each project has its own MEMORY.md and memory/ notes." }
        }
        CardBody {
            Field {
                label: rsx! { "Project" },
                NativeSelect {
                    value: project.map_or_else(String::new, |id| id.to_string()),
                    onchange: move |value: String| {
                        state.navigator.push(Route::Memory { project: Uuid::parse_str(&value).ok() });
                    },
                    option { value: "", "Select a project…" }
                    for item in &projects {
                        option { value: "{item.id}", "{item.name}" }
                    }
                }
            }
            if !(state.loaded)() {
                Text { tone: TextTone::Muted, "Loading projects and extension permissions…" }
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
    } }
}

/// Searching notes. `ready` while a project is chosen, reading is granted
/// and no tool runs.
#[component]
fn SearchNotes(tools: Tools, drafts: Drafts, ready: bool) -> Element {
    let Drafts { mut query, .. } = drafts;
    rsx! { Card {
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
                disabled: !ready || query().trim().is_empty(),
                onclick: move |_| {
                    let mut args = Args::new();
                    args.insert("query".into(), Value::Str(query()));
                    tools.run("memory_search", args);
                },
                Icon { name: IconName::Search, size: IconSize::Sm }
                "Search memory"
            }
        }
    } }
}

/// Reading a note from a line, such as a search match's.
#[component]
fn ReadNote(tools: Tools, drafts: Drafts, ready: bool) -> Element {
    let Drafts {
        mut path, mut from, ..
    } = drafts;
    let start = valid_start_line(&from());
    rsx! { Card {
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
                disabled: !ready || path().trim().is_empty() || start.is_none(),
                onclick: move |_| {
                    if let Some(from) = start {
                        tools.run("memory_get", memory_get_args(path(), from));
                    }
                },
                Icon { name: IconName::File, size: IconSize::Sm }
                "Read note"
            }
            Button {
                variant: ButtonVariant::Ghost,
                disabled: !ready || start.is_none(),
                onclick: move |_| {
                    path.set(Drafts::READ_PATH.into());
                    if let Some(from) = start {
                        tools.run("memory_get", memory_get_args(Drafts::READ_PATH.into(), from));
                    }
                },
                "Read MEMORY.md"
            }
        }
    } }
}

/// Appending a note, which also needs `write`.
#[component]
fn AppendNote(tools: Tools, drafts: Drafts, ready: bool, write: bool) -> Element {
    let Drafts {
        note_path: mut path,
        mut note,
        ..
    } = drafts;
    rsx! { Card {
        CardHeader {
            CardTitle { "Append a note" }
            CardSubtitle { "Creates a note or appends to one under memory/. Existing content is never replaced." }
        }
        CardBody {
            Field {
                label: rsx! { "Note path" },
                Input { value: ReadSignal::from(path), oninput: move |value| path.set(value), placeholder: "memory/decisions.md" }
            }
            Field {
                label: rsx! { "Note text" },
                Textarea { value: ReadSignal::from(note), oninput: move |value| note.set(value), placeholder: "Write a concise project fact or decision…" }
            }
            if !write {
                Text { tone: TextTone::Muted, "Appending also requires the separate Edit project files permission." }
            }
        }
        CardFooter {
            Button {
                variant: ButtonVariant::Primary,
                disabled: !ready || !write || path().trim().is_empty() || note().trim().is_empty(),
                onclick: move |_| {
                    let mut args = Args::new();
                    args.insert("path".into(), Value::Str(path()));
                    args.insert("text".into(), Value::Str(note()));
                    tools.run("memory_save", args);
                },
                Icon { name: IconName::Plus, size: IconSize::Sm }
                "Append note"
            }
        }
    } }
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

    /// The test's handles on the host's project and whether its forms show.
    type Controls = std::rc::Rc<std::cell::Cell<Option<(Signal<u8>, Signal<bool>)>>>;

    /// Hides the append form while `hidden`, as losing read access does,
    /// and clears the drafts when `project` changes.
    #[component]
    fn DraftHost() -> Element {
        let project = use_signal(|| 1_u8);
        let hidden = use_signal(|| false);
        let controls = use_context::<Controls>();
        use_hook(move || controls.set(Some((project, hidden))));
        let drafts = Drafts::use_drafts();
        let tools = Tools {
            project: None,
            result: use_signal(|| None),
            failure: use_signal(|| None),
            busy: use_signal(|| false),
            generation: use_signal(|| 0),
        };
        let mut seen = use_signal(|| 1_u8);
        let mut note = drafts.note;
        use_hook(move || note.set("Keep this decision".into()));
        use_effect(move || {
            if project() != *seen.peek() {
                seen.set(project());
                drafts.clear();
            }
        });
        rsx! {
            if !hidden() {
                AppendNote { tools, drafts, ready: true, write: true }
            }
        }
    }

    fn settle(dom: &mut VirtualDom) -> String {
        for _ in 0..4 {
            dom.render_immediate_to_vec();
        }
        dioxus_ssr::render(dom)
    }

    #[test]
    fn a_draft_survives_hiding_the_forms_but_not_a_project_switch() {
        let controls = Controls::default();
        let mut dom = VirtualDom::new(DraftHost).with_root_context(controls.clone());
        dom.rebuild_to_vec();
        let draft = "Keep this decision";
        assert!(settle(&mut dom).contains(draft));
        let (mut project, mut hidden) = controls.get().expect("the host registers its controls");
        for hide in [true, false] {
            dom.in_runtime(|| hidden.set(hide));
            let html = settle(&mut dom);
            assert_eq!(html.contains(draft), !hide, "{html}");
        }
        dom.in_runtime(|| project.set(2));
        let html = settle(&mut dom);
        assert!(!html.contains(draft), "{html}");
        assert!(html.contains("memory/notes.md"), "{html}");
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
