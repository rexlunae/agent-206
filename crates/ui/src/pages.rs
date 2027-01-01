pub(crate) use crate::extensions::Extensions;
use crate::health::HealthChecks;
use crate::{PageColumn, PageFrame, State, View, call, dispatch, error::ErrorNotice, route::Route};
use a206_core::words::bytes;
use a206_core::{Command, Download, ErrorReport, Mode, Reply, Snapshot};
use fc_dioxus::prelude::*;
use std::path::{Path, PathBuf};
use uuid::Uuid;
/// What Home shows from the snapshot. Home renders again only when one of
/// these changes, not with every reply that streams into a conversation.
#[derive(Debug, PartialEq)]
struct Summary {
    /// Approvals and questions waiting on the user.
    waiting: usize,
    /// Conversations whose reply is running.
    running: usize,
    projects: usize,
    providers: usize,
    conversations: usize,
    /// The newest conversations a person started, newest first.
    recent: Vec<Recent>,
    setup_unfinished: bool,
}

#[derive(Debug, PartialEq)]
struct Recent {
    id: Uuid,
    title: String,
    mode: &'static str,
    state: a206_core::RunState,
}

/// How many recent conversations Home lists.
const RECENT: usize = 6;

fn summary(snapshot: &Snapshot, now: u64) -> Summary {
    Summary {
        waiting: a206_core::waiting::total(snapshot),
        running: snapshot
            .threads
            .iter()
            .filter(|thread| thread.state.is_active())
            .count(),
        projects: snapshot.projects.len(),
        providers: snapshot.settings.providers.len(),
        conversations: snapshot.threads.len(),
        recent: snapshot
            .threads
            .iter()
            .rev()
            .filter(|thread| thread.parent.is_none())
            .take(RECENT)
            .map(|thread| Recent {
                id: thread.id,
                title: thread.title.clone(),
                mode: thread.mode.label(),
                state: thread.state.clone(),
            })
            .collect(),
        setup_unfinished: crate::welcome::unfinished(snapshot, now),
    }
}

/// Home: what needs the user, what is running, and the way back into
/// recent work.
#[component]
pub(crate) fn Overview() -> Element {
    let state = use_context::<State>();
    let now = crate::catalogs::use_catalog_clock(state);
    let summary = use_memo(move || summary(&state.data.read(), now()));
    let summary = summary.read();
    let tasks = crate::tasks::Tasks::listener();
    let line = at_a_glance(summary.waiting, summary.running);
    rsx! { View { icon: Route::Workspace {}.icon(), title: Route::Workspace {}.label().to_string(),
        PageColumn {
            crate::app_requests::RequestsOnPage {}
            // The theme's own surface leads the page, so the chosen design
            // and palette color it at once.
            Card { variant: CardVariant::Feature,
                CardBody { Stack {
                    Text { tag: HtmlTag::H2, type_role: TypeRole::Heading2, "Agent 206" }
                    Text { "{line}" if summary.setup_unfinished { " Some setup steps remain." } }
                    Cluster {
                        Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(state.ready()),
                            onclick: move |_| dispatch(state, Command::CreateThread { title: "New conversation".into(), mode: Mode::Chat }),
                            Icon { name: IconName::Plus, size: IconSize::Sm } "New chat" }
                        if summary.setup_unfinished {
                            Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog",
                                onclick: move |_| crate::tasks::open(tasks, crate::tasks::Task::GetStarted),
                                "Continue setup" Icon { name: IconName::ArrowEnd, size: IconSize::Sm } }
                        }
                        LinkButton { variant: ButtonVariant::Secondary, href: Route::Projects {}.to_string(),
                            Icon { name: IconName::Folder, size: IconSize::Sm } "Open a project" }
                    }
                } }
            }
            GridAuto {
                Glance { target: GlanceTarget::Page(Route::Inbox {}), label: name!("Waiting on you"), title: "Waiting on you", count: summary.waiting,
                    note: if summary.waiting == 0 { "No approvals, questions or tickets" } else { "Approvals, questions and tickets to answer" }, urgent: summary.waiting > 0 }
                Glance { target: GlanceTarget::Page(Route::Running {}), label: name!("Running"), title: "Running", count: summary.running,
                    note: "Responses in progress", urgent: false }
                Glance { target: GlanceTarget::Page(Route::Projects {}), label: name!("Projects"), title: "Projects", count: summary.projects,
                    note: "Workspaces with a board and memory", urgent: false }
                Glance { target: GlanceTarget::Settings(crate::overlays::SettingsSection::Connections), label: name!("Connections"), title: "Connections", count: summary.providers,
                    note: "Model providers configured", urgent: false }
            }
            Card { variant: CardVariant::Elevated,
                CardHeader { CardTitle { Cluster { tag: HtmlTag::Span, gap: ClusterGap::S2, inline: true, Icon { name: IconName::Sparkles, size: IconSize::Sm } "Recent conversations" } } }
                CardBody {
                    if summary.recent.is_empty() { Text { tone: TextTone::Muted, "Start a conversation to begin." } }
                    List { divided: true,
                        for thread in &summary.recent {
                            ListItem { key: "{thread.id}",
                                action: ListAction::Link(Route::chat(thread.id).to_string()),
                                leading: rsx! { Icon { name: IconName::Sparkles, size: IconSize::Sm } },
                                headline: rsx! { "{thread.title}" },
                                supporting: rsx! { "{thread.mode}" },
                                trailing: match thread.state {
                                    a206_core::RunState::Running => Some(rsx! { Badge { tone: BadgeTone::Accent, dot: true, "Running" } }),
                                    a206_core::RunState::Cancelling => Some(rsx! { Badge { tone: BadgeTone::Warning, dot: true, "Cancelling" } }),
                                    a206_core::RunState::Failed => Some(rsx! { Badge { tone: BadgeTone::Danger, dot: true, "Failed" } }),
                                    _ => None,
                                }
                            }
                        }
                    }
                }
                CardFooter { LinkButton { variant: ButtonVariant::Ghost, href: Route::Conversations {}.to_string(), "All conversations ({summary.conversations})" Icon { name: IconName::ArrowEnd, size: IconSize::Sm } } }
            }
        }
    } }
}

/// Home's one-line summary of what is going on.
fn at_a_glance(waiting: usize, running: usize) -> String {
    let waiting = match waiting {
        0 => "Nothing is waiting on you".to_owned(),
        1 => "1 thing is waiting on you".to_owned(),
        n => format!("{n} things are waiting on you"),
    };
    let running = match running {
        0 => "no replies are running".to_owned(),
        1 => "1 reply is running".to_owned(),
        n => format!("{n} replies are running"),
    };
    format!("{waiting}, and {running}.")
}

/// Where a Home metric tile leads: either a workspace page or a Settings dialog tab.
#[derive(Clone, PartialEq)]
enum GlanceTarget {
    Page(Route),
    Settings(crate::overlays::SettingsSection),
}

impl GlanceTarget {
    fn icon(&self) -> IconName {
        match self {
            Self::Page(route) => route.icon(),
            Self::Settings(section) => section.icon(),
        }
    }
    fn label(&self) -> &'static str {
        match self {
            Self::Page(route) => route.label(),
            Self::Settings(section) => section.label(),
        }
    }
}

/// One count on Home, leading to the page or settings section that holds what it counts.
#[component]
fn Glance(
    target: GlanceTarget,
    label: AccessibleName,
    title: &'static str,
    count: usize,
    note: String,
    urgent: bool,
) -> Element {
    let icon = target.icon();
    let target_label = target.label();
    rsx! { Metric { label,
        status: urgent.then(|| rsx! { Badge { tone: BadgeTone::Warning, dot: true, "Needs you" } }),
        title: rsx! { Cluster { tag: HtmlTag::Span, gap: ClusterGap::S2, inline: true, Icon { name: icon, size: IconSize::Sm } "{title}" } },
        value: Some(count as f64), display: count.to_string(), meta: rsx! { "{note}" },
        actions: match target {
            GlanceTarget::Page(route) => rsx! { LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: route.to_string(), "Open {target_label}" Icon { name: IconName::ArrowEnd, size: IconSize::Sm } } },
            GlanceTarget::Settings(section) => rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, aria_haspopup: "dialog",
                onclick: move |_| {
                    if let Some(overlays) = try_consume_context::<crate::overlays::Overlays>() {
                        overlays.open_settings(section);
                    }
                },
                "Open {target_label}" Icon { name: IconName::ArrowEnd, size: IconSize::Sm }
            } },
        }
    } }
}
#[component]
pub(crate) fn Projects() -> Element {
    let mut adding = use_signal(|| false);
    let project_cards = crate::use_snapshot(|snapshot| {
        snapshot
            .projects
            .iter()
            .map(|project| {
                let staffed = snapshot
                    .staffing
                    .iter()
                    .filter(|s| s.project == project.id)
                    .count();
                let running = snapshot
                    .thread(project.manager)
                    .is_some_and(|t| t.state.is_active());
                let threads = snapshot
                    .threads
                    .iter()
                    .filter(|t| t.project == Some(project.id))
                    .count();
                (project.clone(), staffed, threads, running)
            })
            .collect::<Vec<_>>()
    });
    let empty = project_cards.read().is_empty();
    rsx! { PageFrame { icon: IconName::Folder, title: "Projects", description: "Each project has a workspace directory, a coordinator conversation, a work board and memory.",
        actions: (!empty).then(|| rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, aria_haspopup: "dialog", onclick: move |_| adding.set(true),
            Icon { name: IconName::Plus, size: IconSize::Sm } "New project" } }),
        if empty {
            EmptyState { title: rsx! { "No projects yet" }, icon: rsx! { Icon { name: IconName::Folder } },
                body: rsx! { "A project points at a folder on the gateway host and gets a coordinator conversation of its own." },
                actions: rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, aria_haspopup: "dialog", onclick: move |_| adding.set(true),
                    Icon { name: IconName::Plus, size: IconSize::Sm } "New project" } } }
        }
        GridAuto { for (project, staffed, threads, running) in project_cards.read().iter() {
            {
                let manager = project.manager;
                let project_id = project.id;
                let staffed_label = match *staffed {
                    0 => "No agents staffed".to_owned(),
                    1 => "1 agent staffed".to_owned(),
                    n => format!("{n} agents staffed"),
                };
                let threads_label = match *threads {
                    1 => "1 conversation".to_owned(),
                    n => format!("{n} conversations"),
                };
                rsx! { Card { key: "{project_id}", variant: CardVariant::Elevated,
                    CardHeader {
                        CardHeading {
                            CardTitle { Cluster { tag: HtmlTag::Span, gap: ClusterGap::S2, inline: true, Icon { name: IconName::Folder, size: IconSize::Sm } "{project.name}" } }
                            CardSubtitle { "{project.root}" }
                        }
                        if *running {
                            Badge { tone: BadgeTone::Accent, dot: true, "Running" }
                        }
                    }
                    CardBody {
                        Cluster { gap: ClusterGap::S2,
                            Badge { tone: if *staffed > 0 { BadgeTone::Success } else { BadgeTone::Neutral }, "{staffed_label}" }
                            Badge { tone: BadgeTone::Neutral, "{threads_label}" }
                        }
                    }
                    CardFooter {
                        LinkButton { variant: ButtonVariant::Primary, size: ButtonSize::Sm, href: Route::Work { project: Some(project_id) }.to_string(), Icon { name: IconName::Check, size: IconSize::Sm } "Work board" }
                        LinkButton { variant: ButtonVariant::Secondary, size: ButtonSize::Sm, href: Route::chat(manager).to_string(), Icon { name: IconName::Sparkles, size: IconSize::Sm } "Coordinator" }
                        LinkButton { variant: ButtonVariant::Ghost, size: ButtonSize::Sm, href: Route::Memory { project: Some(project_id) }.to_string(), Icon { name: IconName::File, size: IconSize::Sm } "Memory" }
                    }
                } }
            }
        } }
        if adding() { NewProject { onclose: move |_| adding.set(false) } }
    } }
}

/// The new-project form. It closes once the gateway created the project.
/// The folder is chosen with the system's folder picker where it shows the
/// gateway's disk, and by browsing the gateway's folders otherwise; a folder
/// that does not exist yet is made.
#[component]
fn NewProject(onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let mut name = use_signal(String::new);
    let mut name_edited = use_signal(|| false);
    // What the folder field shows, and the folder a picker chose, which is
    // sent exactly as chosen until the field is typed in.
    let mut root = use_signal(String::new);
    let mut picked = use_signal(|| None::<PathBuf>);
    let mut browsing = use_signal(|| false);
    let mut suggest = move |folder: &Path| {
        let suggested = folder
            .file_name()
            .map(|n| n.to_string_lossy().trim().to_owned());
        if !*name_edited.peek()
            && let Some(suggested) = suggested.filter(|n| !n.is_empty())
        {
            name.set(suggested);
        }
    };
    let mut choose = move |folder: PathBuf| {
        suggest(&folder);
        root.set(folder.display().to_string());
        picked.set(Some(folder));
    };
    let folder = move || picked().unwrap_or_else(|| PathBuf::from(root()));
    // Paths travel as text, so a folder whose path is not UTF-8 is not sent.
    let sendable = folder().to_str().is_some();
    let ready = !name().trim().is_empty() && !root().trim().is_empty() && sendable;
    let native = crate::folder_picker::native_available();
    rsx! { crate::forms::FormDialog { title: "New project", submit: "Create project", onclose, ready,
        description: "The coordinator conversation starts in the project folder.",
        onsubmit: move |saving| crate::submit(state, Command::CreateProject { name: name().trim().to_owned(), root: folder(), create: true }, saving),
        Field { label: rsx! { "Project folder" }, hint: rsx! { "A folder on the gateway host. A folder that does not exist yet is created." },
            Cluster { gap: ClusterGap::S2,
                Input { value: ReadSignal::from(root), oninput: move |v: String| {
                    suggest(Path::new(&v));
                    picked.set(None);
                    root.set(v);
                }, placeholder: "~/projects/new-project" }
                Button { variant: ButtonVariant::Secondary, aria_label: "Choose project folder", aria_expanded: (!native).then(|| browsing().to_string()),
                    onclick: move |_| {
                        if native {
                            let start = folder();
                            spawn(async move {
                                if let Some(folder) = crate::folder_picker::pick_native(start).await {
                                    choose(folder);
                                }
                            });
                        } else {
                            browsing.toggle();
                        }
                    },
                    Icon { name: IconName::Folder, size: IconSize::Sm } "Choose…" }
            }
        }
        if !sendable {
            Text { tone: TextTone::Danger, "This folder's path is not UTF-8, so it cannot be used for a project. Choose or rename another folder." }
        }
        if browsing() {
            crate::folder_picker::GatewayFolders { start: picked.peek().clone().unwrap_or_else(|| PathBuf::from(root.peek().as_str())),
                onchoose: move |folder: PathBuf| { choose(folder); browsing.set(false); },
                oncancel: move |()| browsing.set(false) }
        }
        Field { label: rsx! { "Project name" }, hint: rsx! { "Filled in from the folder name until edited." },
            Input { value: ReadSignal::from(name), oninput: move |v| {
                name_edited.set(true);
                name.set(v);
            } } }
    } }
}

#[component]
pub(crate) fn Models() -> Element {
    rsx! {
        PageFrame {
            icon: IconName::Globe,
            title: "Models",
            description: "Browse and download local models for Joshua.",
            crate::joshua::JoshuaContent {}
        }
    }
}

#[component]
pub(crate) fn Downloads() -> Element {
    let state = use_context::<State>();
    let downloads = crate::use_snapshot(|snapshot| snapshot.downloads.clone());
    let mut adding = use_signal(|| false);
    let empty = downloads.read().is_empty();
    rsx! { PageFrame { icon: IconName::Download, title: "Downloads", description: "Files the gateway downloads, such as models for Joshua, with their progress.",
        actions: (!empty).then(|| rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, aria_haspopup: "dialog", onclick: move |_| adding.set(true),
            Icon { name: IconName::Plus, size: IconSize::Sm } "New download" } }),
        if empty {
            EmptyState { title: rsx! { "No downloads" }, icon: rsx! { Icon { name: IconName::Download } },
                body: rsx! { "Downloads you start appear here with their progress." },
                actions: rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, aria_haspopup: "dialog", onclick: move |_| adding.set(true),
                    Icon { name: IconName::Plus, size: IconSize::Sm } "New download" } } }
        }
        for download in downloads.read().iter() {
            { let id = download.id; let running = download.state.is_active();
              let paused = download.state == a206_core::DownloadState::Paused;
              let incomplete = download.state.is_incomplete();
              let resumable = download.resumable;
              let (tone, state_label) = download.state.words();
              let tone = crate::tone::badge_tone(tone);
              rsx! { Transfer { key: "{id}", label: name!("Download progress"), title: rsx! { "{download.name}" },
                  meta: rsx! { "{bytes(download.received)} received" },
                  progress: download.total.filter(|t| *t > 0).map(|total| ProgressValue::Of { value: download.received as f64, max: total as f64 }),
                  status: rsx! { Badge { tone, dot: true, "{state_label}" } },
                  actions: rsx! {
                      if running && resumable { Button { variant: ButtonVariant::Ghost, onclick: move |_| dispatch(state, Command::PauseDownload { id }), "Pause" } }
                      if paused && resumable { Button { variant: ButtonVariant::Ghost, onclick: move |_| dispatch(state, Command::ResumeDownload { id }), "Resume" } }
                      if incomplete { Button { variant: ButtonVariant::Ghost, onclick: move |_| dispatch(state, Command::CancelDownload { id }), "Cancel" } }
                  },
                  if let Some(error) = download.failure_report() { ErrorNotice { report: error, title: "Download failed".to_string() } }
              } }
            }
        }
        if adding() { NewDownload { onclose: move |_| adding.set(false) } }
    } }
}

/// The download form. It closes once the gateway queued the download.
#[component]
fn NewDownload(onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let mut url = use_signal(String::new);
    let mut name = use_signal(String::new);
    let mut name_edited = use_signal(|| false);
    let mut hash = use_signal(String::new);
    let mut models_directory = use_signal(|| false);
    let ready = !url().trim().is_empty() && !name().trim().is_empty();
    rsx! { crate::forms::FormDialog { title: "New download", submit: "Start download", onclose, ready,
        onsubmit: move |saving| {
            let hash = hash().trim().to_owned();
            crate::submit(state, Command::Download { url: url().trim().to_owned(), name: name().trim().to_owned(), sha256: (!hash.is_empty()).then_some(hash), models_directory: models_directory() }, saving)
        },
        Field { label: rsx! { "Download URL" }, Input { value: ReadSignal::from(url), oninput: move |v: String| {
            if !*name_edited.peek()
                && let Some(suggested) = Download::name_in(&v)
            {
                name.set(suggested);
            }
            url.set(v);
        }, r#type: InputType::Url } }
        Field { label: rsx! { "Filename" }, hint: rsx! { "Auto-filled from the URL until edited." },
            Input { value: ReadSignal::from(name), oninput: move |v| {
                name_edited.set(true);
                name.set(v);
            } } }
        Field { label: rsx! { "Expected SHA-256" }, hint: rsx! { "Optional. The file is checked against it once downloaded." },
            Input { value: ReadSignal::from(hash), oninput: move |v| hash.set(v) } }
        Checkbox { label: rsx! { "Save in ~/models for Joshua" }, onchange: move |v| models_directory.set(v) }
    } }
}
#[component]
pub(crate) fn Documents() -> Element {
    let projects = crate::use_snapshot(|snapshot| snapshot.projects.clone());
    let default_project = {
        let list = projects.peek();
        if list.len() == 1 {
            list[0].id.to_string()
        } else {
            String::new()
        }
    };
    let mut project = use_signal(|| default_project);
    let mut path = use_signal(String::new);
    let mut output = use_signal(String::new);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let read = move |command| {
        spawn(async move {
            match call(command).await {
                Ok(Reply::Text(text)) => {
                    failure.set(None);
                    output.set(text);
                }
                Err(e) => {
                    output.set(String::new());
                    failure.set(Some(e));
                }
                _ => {}
            }
        });
    };
    let selected_project = Uuid::parse_str(&project()).ok();
    let can_read = selected_project.is_some() && !path().trim().is_empty();
    let can_git = selected_project.is_some();
    rsx! { PageFrame { icon: IconName::File, title: "Files & git", description: "Read a project file or inspect its Git status.",
        GridAuto {
            Field { label: rsx! { "Project" }, NativeSelect { value: project(), onchange: move |v| project.set(v), option { value: "", "Select a project…" } for p in projects.read().iter() { option { value: "{p.id}", "{p.name}" } } } }
            Field { label: rsx! { "Document path" }, Input { value: ReadSignal::from(path), oninput: move |v| path.set(v), placeholder: "Path relative to your project" } }
        }
        Cluster {
            Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(can_read), onclick: move |_| if let Some(project) = selected_project { read(Command::ReadDocument { project, path: path().trim().to_owned() }); }, "Read document" }
            Button { variant: ButtonVariant::Secondary, availability: Availability::enabled_when(can_git), onclick: move |_| if let Some(project) = selected_project { read(Command::GitStatus { project }); }, "Git status" }
        }
        if let Some(report) = failure() { ErrorNotice { report } }
        Card { CardBody { if output().is_empty() { EmptyState { compact: true, title: rsx! { "No text to display" }, body: rsx! { "Select a project to read a document or inspect Git status. Empty files return no text." } } } else { pre { class: "a206-document", "{output}" } } } }
    } }
}

#[cfg(test)]
mod new_project_tests {
    use super::NewProject;
    use crate::route::tests::Live;
    use a206_core::{
        Command, Project, Reply,
        browse::{FolderEntry, FolderListing},
    };
    use dioxus::prelude::*;
    use std::{cell::RefCell, path::Path, rc::Rc};

    fn listing(path: &str, entries: &[&str]) -> FolderListing {
        FolderListing {
            path: path.into(),
            parent: Some("/".into()),
            home: Some("/home/u".into()),
            entries: entries
                .iter()
                .map(|name| FolderEntry {
                    name: (*name).to_owned(),
                    hidden: name.starts_with('.'),
                })
                .collect(),
            truncated: false,
        }
    }

    #[test]
    fn a_new_folder_made_on_the_gateway_becomes_the_project_folder() {
        let sent = Rc::new(RefCell::new(Vec::<Command>::new()));
        let seen = sent.clone();
        let folder = format!("p{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let mut page = Live::page_answering(
            crate::empty_snapshot(),
            || rsx! { NewProject { onclose: |_| {} } },
            move |command| {
                seen.borrow_mut().push(command.clone());
                Some(match command {
                    Command::ListFolders { path: None } => {
                        Reply::Folders(listing("/home/u", &[".cache", "code"]))
                    }
                    Command::CreateFolder { parent, name } => {
                        Reply::Folders(listing(&parent.join(name).to_string_lossy(), &[]))
                    }
                    Command::CreateProject { name, root, .. } => Reply::Project(Project {
                        id: uuid::Uuid::new_v4(),
                        name: name.clone(),
                        root: root.to_string_lossy().into_owned(),
                        manager: uuid::Uuid::new_v4(),
                    }),
                    _ => return None,
                })
            },
        );
        page.click_named("Choose project folder");
        page.work();
        let html = page.html();
        assert!(html.contains("Folders on the gateway"), "{html}");
        assert!(html.contains(">code<"), "{html}");
        assert!(
            !html.contains(".cache"),
            "hidden folders wait to be asked for: {html}"
        );
        // Fields in the order they were made: the folder, the project name,
        // then the browser's new folder name.
        page.type_nth("fc-input", 2, &folder);
        page.click_named("New folder");
        page.work();
        page.click_named("Use this folder");
        page.work();
        let html = page.html();
        assert!(!html.contains("Folders on the gateway"), "{html}");
        page.click("fc-btn--primary");
        page.work();
        let sent = sent.borrow();
        let created = sent.iter().find_map(|command| match command {
            Command::CreateProject { name, root, create } => {
                Some((name.clone(), root.clone(), *create))
            }
            _ => None,
        });
        assert_eq!(
            created,
            Some((folder.clone(), Path::new("/home/u").join(&folder), true)),
            "{sent:?}"
        );
    }
}

/// Sealed environments, listed only where this client's vault is the local
/// profile's and the client can keep passwords private: never on the web
/// (ENV-007), in the terminal, or inside an environment's own window.
#[component]
fn Environments() -> Element {
    #[cfg(unix)]
    {
        if crate::terminal_mode() || crate::environment_window() {
            return rsx! {};
        }
        match crate::vault::placement() {
            crate::vault::Placement::Local(main_root) => {
                rsx! { crate::environments::EnvironmentsCard { main_root } }
            }
            _ => rsx! {},
        }
    }
    #[cfg(not(unix))]
    {
        rsx! {}
    }
}

#[component]
#[allow(dead_code)]
pub(crate) fn SecurityContent() -> Element {
    let overlays = crate::overlays::Overlays::listener();
    let navigator = use_navigator();
    rsx! { Stack {
        VaultControls { flows_in_dialog: true }
        Environments {}
        Cluster {
            Button { variant: ButtonVariant::Secondary, onclick: move |_| {
                if let Some(overlays) = overlays {
                    overlays.open_settings(crate::overlays::SettingsSection::Gateway);
                } else {
                    navigator.push(Route::Gateway {});
                }
            }, "Open Gateway" }
        }
        Disclosure { summary: rsx! { "How security and the vault work" }, hint: rsx! { "Vault encryption, tool permissions, SSH verification" },
            Stack {
                GridAuto {
                    Card { variant: CardVariant::Subtle, CardHeader { CardTitle { "Tool access" } } CardBody { p { "New conversations have no tool permissions. Subagents cannot receive more access than their parent or mode allows. Extensions require explicit grants." } } }
                    Card { variant: CardVariant::Subtle, CardHeader { CardTitle { "Encrypted vault" } } CardBody { p { "Credentials stay encrypted when locked. Unlock the vault and pair the gateway before using provider credentials." } } }
                    Card { variant: CardVariant::Subtle, CardHeader { CardTitle { "Verified SSH" } } CardBody { p { "Remote connections use your OpenSSH configuration and verified host keys. Gateway setup shows an unknown host's fingerprint and trusts it only after you confirm it." } } }
                }
                Text { tone: TextTone::Muted,
                    if crate::terminal_mode() {
                        "Vault controls are unavailable in the TUI. Use the desktop client or `agent206 vault` on the gateway host for credential operations."
                    } else {
                        "Use Security to manage API keys, credential policies, destinations, and authenticator enrollment. Use `agent206 vault` on the gateway host for other entry kinds."
                    }
                }
            }
        }
    } }
}

#[component]
pub(crate) fn Security() -> Element {
    rsx! { PageFrame { icon: IconName::Lock, title: "Security", description: "Manage vault authentication and gateway access.",
        SecurityContent {}
    } }
}
/// Shared vault controls, with an explicit refusal on unsupported renderers.
/// On a page of their own, setting the vault up and confirming changes open
/// in dialogs; inside a dialog they stay where they are.
#[component]
pub(crate) fn VaultControls(#[props(default)] flows_in_dialog: bool) -> Element {
    rsx! { crate::vault::VaultSection { flows_in_dialog } }
}

fn format_uptime(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    let secs = seconds % 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {secs}s")
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod pages_tests {
    use super::format_uptime;

    #[test]
    fn format_uptime_uses_compact_human_units() {
        assert_eq!(format_uptime(0), "0s");
        assert_eq!(format_uptime(45), "45s");
        assert_eq!(format_uptime(125), "2m 5s");
        assert_eq!(format_uptime(3_661), "1h 1m");
        assert_eq!(format_uptime(90_000), "1d 1h");
    }
}

#[component]
#[allow(dead_code)]
pub(crate) fn GatewayContent() -> Element {
    let state = use_context::<State>();
    let overlays = crate::overlays::Overlays::listener();
    let navigator = use_navigator();
    let report = state.gateway.read();
    let info = report.as_ref().and_then(|report| report.info.as_ref());
    let outdated = info.is_some_and(|info| info.is_outdated(a206_core::BUILD_ID));
    let replaced = info.is_some_and(|info| info.executable_replaced);
    let pending_restart = report.as_ref().is_some_and(|r| r.pending_restart);
    rsx! { Stack {
        GatewayControls {}
        ProfileGateways {}
        Card { variant: CardVariant::Elevated,
            CardHeader { CardTitle { "Connection details" } }
            CardBody { Stack {
                Text { tone: TextTone::Muted, {report.as_ref().map(|report| report.target.clone()).unwrap_or_else(|| "Checking configured connection…".into())} }
                if let Some(info) = info {
                    DescriptionList {
                        DescriptionItem { term: rsx! { "Process" }, "{info.pid}" }
                        DescriptionItem { term: rsx! { "Version / protocol" }, "{info.version} / {info.protocol}" }
                        DescriptionItem { term: rsx! { "Build" },
                            Cluster { gap: ClusterGap::S2, inline: true,
                                span { {info.build.as_deref().unwrap_or("Not reported (older build)")} }
                                if outdated {
                                    Badge { tone: BadgeTone::Warning, "Out of date" }
                                }
                                if replaced {
                                    Badge { tone: BadgeTone::Warning, "Executable replaced" }
                                }
                            }
                        }
                        DescriptionItem { term: rsx! { "Uptime" }, "{format_uptime(info.uptime_seconds)}" }
                        DescriptionItem { term: rsx! { "Data directory" }, "{info.data_dir}" }
                        DescriptionItem { term: rsx! { "Active work" }, "{info.active_runs} agent runs · {info.active_downloads} downloads" }
                        DescriptionItem { term: rsx! { "Accepting work" },
                            if pending_restart {
                                "No · draining for restart"
                            } else {
                                match info.accepting_work {
                                    Some(true) => "Yes",
                                    Some(false) => "No · draining",
                                    None => "Not reported",
                                }
                            }
                        }
                        DescriptionItem { term: rsx! { "Vault pairing" },
                            match info.vault_paired {
                                Some(true) => "Paired (void once the vault locks)",
                                Some(false) => "Not paired",
                                None => "Not reported",
                            }
                        }
                    }
                }
                if let Some(error) = report.as_ref().and_then(|report| report.failure_report()) {
                    ErrorNotice { report: error, title: "Connection needs attention".to_string() }
                }
            } }
            CardFooter { Cluster {
                Button {
                    variant: ButtonVariant::Secondary,
                    availability: Availability::enabled_when(
                        (state.gateway_busy)().is_none()
                            && !overlays.is_some_and(|o| o.settings_busy()),
                    ),
                    onclick: move |_| {
                        if state.gateway_busy.peek().is_some()
                            || overlays.is_some_and(|o| o.settings_is_busy())
                        {
                            return;
                        }
                        if let Some(overlays) = overlays {
                            overlays.close_all();
                        }
                        let mut setup = state.setup;
                        setup.set(true);
                    },
                    "Change gateway"
                }
                Button { id: "gateway-open-security", variant: ButtonVariant::Ghost, onclick: move |_| {
                    if let Some(overlays) = overlays {
                        overlays.open_settings(crate::overlays::SettingsSection::Security);
                    } else {
                        navigator.push(Route::Security {});
                    }
                }, "Open Security" }
            } }
        }
        HealthChecks {}
        Disclosure { summary: rsx! { "About the shared gateway" }, hint: rsx! { "Lifecycle and vault isolation" },
            Stack {
                Text { tone: TextTone::Muted, "Stop and restart interrupt work for every connected client. Owned agent runs, downloads, and local Joshua children are cleaned up before stop is acknowledged. Start is always explicit after a stop; reconnect only attaches to an existing gateway." }
                Text { tone: TextTone::Muted,
                    if crate::terminal_mode() {
                        "Vault controls are unavailable in the TUI. Use the desktop client or `agent206 vault` on the gateway host to create, unlock, and pair the vault."
                    } else {
                        "The separate vault broker holds API keys and performs authenticated provider requests so the gateway never sees secrets. A running gateway is not proof that the vault is unlocked or paired."
                    }
                }
            }
        }
    } }
}

/// The profile's gateways, when it has more than one, with the one in use
/// marked and the others offered (GW-020).
#[component]
fn ProfileGateways() -> Element {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let state = use_context::<State>();
        let overlays = crate::overlays::Overlays::listener();
        // Read from the profile each time the page opens; a switch closes
        // Settings, so the page is read again when it next opens.
        let choices = use_hook(crate::client::profile_choices);
        let mut failure = use_signal(|| None::<ErrorReport>);
        if choices.len() < 2 {
            return rsx! {};
        }
        rsx! { GatewayChoiceList {
            choices,
            // A check or repair under way in Settings would be cut off by
            // the switch closing Settings, as Change gateway is.
            busy: (state.gateway_busy)().is_some()
                || crate::client::restart_pending(state.gateway.read().as_ref())
                || overlays.is_some_and(|o| o.settings_busy()),
            failure: failure(),
            on_use: move |name: String| {
                if overlays.is_some_and(|o| o.settings_is_busy()) {
                    return;
                }
                // A native Settings window hands the switch to the main
                // window, which owns the workspace being replaced.
                if crate::desktop_windows::request_use_gateway(name.clone()) {
                    return;
                }
                match crate::client::switch_gateway(state, &name) {
                    Ok(()) => {
                        if let Some(overlays) = overlays {
                            overlays.close_all();
                        }
                    }
                    Err(error) => failure.set(Some(error)),
                }
            },
        } }
    }
    #[cfg(target_arch = "wasm32")]
    rsx! {}
}
#[cfg(not(target_arch = "wasm32"))]
#[component]
pub(crate) fn GatewayChoiceList(
    choices: Vec<crate::client::GatewayChoice>,
    busy: bool,
    failure: Option<ErrorReport>,
    on_use: EventHandler<String>,
) -> Element {
    rsx! { Card {
        CardHeader { CardTitle { "Gateways in this profile" } }
        CardBody { Stack {
            Text { tone: TextTone::Muted, "This window talks to one gateway at a time. Switching shows the other gateway's conversations, agents and work from its Home page." }
            List { dense: true,
                for choice in choices {
                    ListItem { key: "{choice.name}",
                        headline: rsx! { "{choice.name}" },
                        supporting: rsx! { "{choice.place}" },
                        trailing: choice_action(&choice, busy, on_use),
                    }
                }
            }
            if let Some(error) = failure {
                ErrorNotice { report: error, title: "Could not switch gateways".to_string() }
            }
        } }
    } }
}
/// "In use" for the gateway in use, a button to use any other.
#[cfg(not(target_arch = "wasm32"))]
fn choice_action(
    choice: &crate::client::GatewayChoice,
    busy: bool,
    on_use: EventHandler<String>,
) -> Element {
    if choice.active {
        return rsx! { Badge { tone: BadgeTone::Success, dot: true, "In use" } };
    }
    let name = choice.name.clone();
    rsx! { Button { variant: ButtonVariant::Secondary,
    availability: Availability::enabled_when(!busy),
    aria_label: "Use gateway {choice.name}",
    onclick: move |_| on_use.call(name.clone()),
    "Use" } }
}
#[component]
pub(crate) fn Gateway() -> Element {
    rsx! { PageFrame { icon: IconName::Globe, title: "Gateway", description: "Manage the gateway shared by your clients. Starting a process and completing its security setup are separate steps.",
        GatewayContent {}
    } }
}
#[component]
fn GatewayControls() -> Element {
    use a206_core::{GatewayAction, GatewayPhase};
    if crate::environment_window() {
        // See `control_gateway_with`: only an unlock starts a sealed gateway.
        return rsx! { Card { variant: CardVariant::Feature,
            CardHeader { CardTitle { Cluster { tag: HtmlTag::Span, gap: ClusterGap::S2, inline: true, Icon { name: IconName::Lock, size: IconSize::Sm } "Gateway controls" } } }
            CardBody { p { class: "a206-gateway-copy", "This environment's gateway starts when the environment unlocks and stops when it locks. To restart it, lock the environment with the band's Lock button, then unlock it again." } }
        } };
    }
    let state = use_context::<State>();
    let busy = (state.gateway_busy)();
    crate::overlays::DialogBusy::use_guard(busy.is_some());
    let report = state.gateway.read().clone();
    let running = report
        .as_ref()
        .is_some_and(|report| report.phase == GatewayPhase::Running);
    let active_work = report
        .as_ref()
        .and_then(|report| report.info.as_ref())
        .map(a206_core::GatewayInfo::active_work)
        .unwrap_or(0);
    let pending_restart = report.as_ref().is_some_and(|report| report.pending_restart);
    let draining = pending_restart
        || report
            .as_ref()
            .and_then(|report| report.info.as_ref())
            .is_some_and(|info| info.accepting_work == Some(false));
    // A confirmation names the gateway it was asked for, so it never acts on
    // another the client has switched to since.
    let mut confirm = use_signal(|| None::<(GatewayAction, Option<String>)>);
    let stopped = report
        .as_ref()
        .is_some_and(|report| report.phase == GatewayPhase::Stopped);
    let label = if pending_restart {
        "Draining for restart"
    } else if draining {
        "Draining"
    } else {
        match report.as_ref().map(|report| report.phase) {
            Some(GatewayPhase::Running) => "Running",
            Some(GatewayPhase::Stopped) => "Stopped",
            Some(GatewayPhase::Offline) => "Offline",
            None => "Checking connection",
        }
    };
    let availability = Availability::enabled_when(busy.is_none());
    rsx! { Card { variant: CardVariant::Feature,
        CardHeader { CardTitle { Cluster { tag: HtmlTag::Span, gap: ClusterGap::S2, inline: true, Icon { name: IconName::Terminal, size: IconSize::Sm } "Gateway controls" } }
            Badge { tone: if running && !draining { BadgeTone::Success } else { BadgeTone::Warning }, dot: true,
                if let Some(action) = busy { "{action:?} in progress" } else { "{label}" }
            }
        }
        CardBody { p { class: "a206-gateway-copy", if running { "Connected to the configured gateway." } else { "Start the gateway, or reconnect if another client has started it." } } }
        CardFooter {
            Button { variant: ButtonVariant::Primary, availability: if !running { availability.clone() } else { Availability::Disabled }, busy: busy == Some(GatewayAction::Start),
                onclick: move |_| crate::control_gateway(state, GatewayAction::Start), Icon { name: IconName::Play, size: IconSize::Sm } "Start gateway" }
            Button { variant: ButtonVariant::Secondary, availability: if !stopped { availability.clone() } else { Availability::Disabled },
                onclick: move |_| confirm.set(Some((GatewayAction::Stop, crate::client::active_name()))), Icon { name: IconName::Stop, size: IconSize::Sm } "Stop gateway" }
            if running && active_work > 0 && !pending_restart {
                Button { variant: ButtonVariant::Secondary, availability: availability.clone(), busy: busy == Some(GatewayAction::RestartWhenIdle),
                    onclick: move |_| crate::control_gateway(state, GatewayAction::RestartWhenIdle), Icon { name: IconName::Clock, size: IconSize::Sm } "Restart when idle" }
            }
            if running && draining {
                Button { variant: ButtonVariant::Secondary, availability: availability.clone(), busy: busy == Some(GatewayAction::CancelRestart),
                    onclick: move |_| crate::control_gateway(state, GatewayAction::CancelRestart),
                    if pending_restart { "Cancel restart" } else { "Resume accepting work" }
                }
            }
            Button { variant: ButtonVariant::Secondary, availability: if !stopped { availability.clone() } else { Availability::Disabled },
                onclick: move |_| confirm.set(Some((GatewayAction::Restart, crate::client::active_name()))), Icon { name: IconName::Refresh, size: IconSize::Sm } if active_work > 0 { "Restart now" } else { "Restart gateway" } }
            Button { variant: ButtonVariant::Secondary, availability,
                onclick: move |_| crate::control_gateway(state, GatewayAction::Reconnect), Icon { name: IconName::Link, size: IconSize::Sm } "Reconnect" }
        }
        if let Some((action, asked_for)) = confirm() {
            CardBody { Alert { title: rsx! { "Interrupt shared work?" }, "This affects all clients, active agent runs, downloads and managed local inference.",
                Button { variant: ButtonVariant::Danger, onclick: move |_| {
                    confirm.set(None);
                    if crate::client::active_name() == asked_for {
                        crate::control_gateway(state, action);
                    }
                }, if action == GatewayAction::Stop { "Confirm stop" } else { "Confirm restart" } }
                Button { variant: ButtonVariant::Ghost, onclick: move |_| confirm.set(None), "Keep running" }
            } }
        }
    } }
}

#[cfg(test)]
mod gateway_choice_tests {
    use super::GatewayChoiceList;
    use crate::client::{GatewayChoice, choices};
    use crate::route::tests::Live;
    use a206_core::{GatewayConnection, GatewayTarget};
    use fc_dioxus::prelude::*;

    #[test]
    fn a_profiles_gateways_are_listed_default_first_with_the_active_marked() {
        let mut profile = GatewayConnection::new(GatewayTarget::Local);
        profile.name = Some("home".into());
        profile.gateways.insert(
            "lab".into(),
            GatewayTarget::Ssh {
                endpoint: "ssh://me@lab.test".into(),
            },
        );
        assert_eq!(
            choices(&profile, Some("lab")),
            [
                GatewayChoice {
                    name: "home".into(),
                    place: "This computer".into(),
                    active: false,
                },
                GatewayChoice {
                    name: "lab".into(),
                    place: "ssh://me@lab.test".into(),
                    active: true,
                },
            ]
        );
        // Started with --remote, none of the profile's is in use.
        assert!(choices(&profile, None).iter().all(|choice| !choice.active));
    }

    #[test]
    fn using_another_gateway_names_it_and_the_one_in_use_offers_nothing() {
        #[component]
        fn Host() -> Element {
            let mut used = use_signal(|| None::<String>);
            rsx! {
                GatewayChoiceList {
                    choices: vec![
                        GatewayChoice { name: "home".into(), place: "This computer".into(), active: true },
                        GatewayChoice { name: "lab".into(), place: "ssh://me@lab.test".into(), active: false },
                    ],
                    busy: false,
                    failure: None,
                    on_use: move |name| used.set(Some(name)),
                }
                if let Some(name) = used() { p { "switched to {name}" } }
            }
        }
        let mut page = Live::page(crate::empty_snapshot(), || rsx! { Host {} });
        let html = page.html();
        assert!(html.contains("In use"), "{html}");
        assert!(html.contains("ssh://me@lab.test"), "{html}");
        assert!(!html.contains("aria-label=\"Use gateway home\""), "{html}");
        page.click_named("Use gateway lab");
        assert!(page.html().contains("switched to lab"));
    }
}

#[cfg(test)]
mod draining_tests {
    use a206_core::{GatewayInfo, GatewayPhase, GatewayReport};

    #[test]
    fn only_a_restart_this_client_waits_to_make_keeps_it_on_its_gateway() {
        let info = |accepting_work| GatewayInfo {
            pid: 1,
            version: "0.1.0".into(),
            protocol: 1,
            uptime_seconds: 1,
            data_dir: "/tmp/gw".into(),
            active_runs: 1,
            active_downloads: 0,
            accepting_work,
            vault_paired: None,
            tool_defaults: true,
            build: None,
            active_background: 0,
            identity: None,
            model_sources: true,
            executable_replaced: false,
            pushes: false,
        };
        let mut report = GatewayReport::new(
            "local".into(),
            GatewayPhase::Running,
            Some(info(Some(true))),
            None,
        );
        assert!(!crate::client::restart_pending(Some(&report)));
        assert!(!crate::client::restart_pending(None));
        report.pending_restart = true;
        assert!(crate::client::restart_pending(Some(&report)));
        // A drain another client left behind holds no restart here.
        report.pending_restart = false;
        report.info = Some(info(Some(false)));
        assert!(!crate::client::restart_pending(Some(&report)));
    }
}
