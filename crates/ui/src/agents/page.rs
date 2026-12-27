//! One agent's page: what it is, the projects it is staffed on and its
//! queue of tickets (TKT-095), with Edit, Disable and Delete.
use super::{AgentAvatar, AgentDialog, decode_agent};
use crate::{
    PageColumn, State, View, error::ErrorNotice, forms::PageSection, fresh::use_fresh, route::Route,
};
use a206_core::{Agent as Definition, Command, ErrorReport, Function};
use fc_dioxus::prelude::*;

const TOGGLE: &str = "toggle";
const DELETE: &str = "delete";

/// The page at `/agents/:id`.
#[component]
pub(crate) fn Agent(id: String, gateway: Option<crate::gateway_link::GatewayLink>) -> Element {
    rsx! { crate::gateway_link::OnGateway { gateway, AgentPage { key: "{id}", id } } }
}

#[component]
fn AgentPage(id: String) -> Element {
    let state = use_context::<State>();
    let agent = {
        let id = id.clone();
        use_fresh(
            false,
            move || Command::Agent { id: id.clone() },
            decode_agent,
        )
    };
    let mut editing = use_signal(|| false);
    let mut deleting = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let shown = agent.value.read().clone();
    let Some(shown) = shown else {
        return rsx! { View { icon: IconName::User, title: "Agent",
            PageColumn {
                if let Some(report) = (agent.failure)() {
                    ErrorNotice { report, title: format!("Agent {id} unavailable") }
                    Cluster {
                        Button { variant: ButtonVariant::Secondary, onclick: move |_| agent.reload(), "Try again" }
                        LinkButton { href: Route::Prompts {}.to_string(), variant: ButtonVariant::Secondary, "All agents" }
                    }
                } else {
                    Text { tone: TextTone::Muted, "Reading the agent…" }
                }
            }
        } };
    };
    let definition = shown.definition.clone();
    let disabled = definition.disabled;
    let mut toggle = {
        let shown = shown.clone();
        move || {
            let mut draft = shown.definition.clone();
            draft.disabled = !draft.disabled;
            let expected_digest = Some(shown.digest.clone());
            busy.set(true);
            failure.set(None);
            crate::send_from(
                state,
                Command::SaveAgent {
                    draft,
                    expected_digest,
                },
                busy,
                failure,
                None,
                // Read again whatever the outcome: a change whose answer was
                // lost may still have been made.
                move |_| agent.reload(),
            );
        }
    };
    // Nothing new starts from what shows until a change's re-read is in,
    // so an editor never opens on a definition already replaced.
    let settled = !busy() && !agent.reading() && (agent.failure)().is_none();
    rsx! { View { icon: IconName::User, title: definition.name.clone(),
        detail: rsx! { Cluster {
            AgentAvatar { name: definition.name.clone(), avatar: definition.avatar.clone(), size: AvatarSize::Sm }
            Badge { tone: BadgeTone::Accent, "{definition.function.label()}" }
            if disabled { Badge { tone: BadgeTone::Warning, "Disabled" } }
        } },
        actions: rsx! {
            Button { variant: ButtonVariant::Secondary, availability: Availability::enabled_when(settled), onclick: move |_| editing.set(true),
                Icon { name: IconName::Edit, size: IconSize::Sm } "Edit" }
            MenuButton { label: name!("More for this agent"), icon_label: name!("More for this agent"),
                variant: ButtonVariant::Ghost, availability: Availability::enabled_when(settled),
                entries: vec![
                    MenuEntry::item(TOGGLE, if disabled { "Enable" } else { "Disable" }),
                    MenuEntry::Item { id: DELETE.into(), label: "Delete…".into(), shortcut: None, danger: true, disabled: false },
                ],
                onselect: move |chosen: String| match chosen.as_str() {
                    TOGGLE => toggle(),
                    DELETE => deleting.set(true),
                    _ => {}
                },
                Icon { name: IconName::MoreHorizontal, size: IconSize::Sm }
            }
        },
        PageColumn {
            crate::app_requests::RequestsOnPage {}
            Breadcrumb { label: name!("Agent navigation"),
                Crumb { href: Route::Prompts {}.to_string(), "Agents" }
                Crumb { "{definition.name}" }
            }
            PageLead { "{definition.role}" }
            if let Some(report) = failure() {
                ErrorNotice { report, title: "Not changed".to_string(), dismiss: move |()| failure.set(None) }
            }
            if let Some(report) = (agent.failure)() {
                ErrorNotice { report, title: "Could not read it again; what shows may be out of date".to_string() }
                Cluster { Button { variant: ButtonVariant::Secondary, onclick: move |_| agent.reload(), "Try again" } }
            }
            if disabled {
                Alert { tone: AlertTone::Warning, title: rsx! { "Disabled" },
                    "It takes no new tickets and no new conversation starts with it; conversations already open with it can still run. Its open tickets stay assigned to it and show as held up." }
            }
            // Read again with each version of the agent: its limit and
            // whether it is disabled shape the queue.
            for version in std::iter::once(shown.digest.clone()) {
                super::queue::Queue { key: "{version}", agent: id.clone() }
            }
            super::staffing::Staffed { agent: shown.clone() }
            About { agent: shown.clone() }
        }
        if editing() {
            AgentDialog { initial: Some(shown.clone()), onclose: move |_| editing.set(false),
                onsaved: move |_| { editing.set(false); agent.reload(); } }
        }
        if deleting() {
            DeleteDialog { agent: shown.clone(), onclose: move |_| deleting.set(false) }
        }
    } }
}

/// What the agent is: its function, model, team and words.
#[component]
fn About(agent: Definition) -> Element {
    let d = &agent.definition;
    let ceiling = agent.ceiling();
    // What it holds on every project it is staffed on: its grant beyond
    // any one project, within its ceiling.
    let everywhere = agent.holds(&Default::default());
    let names = super::use_agents();
    let name_of = move |id: &str| {
        names
            .value
            .read()
            .as_ref()
            .and_then(|listed| listed.get(id).map(|agent| agent.name.clone()))
            .unwrap_or_else(|| id.to_owned())
    };
    let managers: Vec<String> = names
        .value
        .read()
        .iter()
        .flat_map(|listed| listed.managers(&d.id))
        .map(|manager| manager.name.clone())
        .collect();
    // A manager's team is whom it hands tickets to (AGT-090).
    let team = match d.function {
        Function::Manage => "Its team",
        _ => "Hands tickets to",
    };
    let list = |ids: &[String]| {
        if ids.is_empty() {
            "No one".to_owned()
        } else {
            ids.iter()
                .map(|id| name_of(id))
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    rsx! { PageSection { title: "About", note: "Its definition. Edits apply to conversations started after them; a conversation already open keeps the definition it started with.",
        DescriptionList {
            DescriptionItem { term: rsx! { "ID" }, code { "{d.id}" } }
            DescriptionItem { term: rsx! { "Function" }, "{d.function.label()}: {d.function.purpose()}" }
            DescriptionItem { term: rsx! { "Model" },
                match &d.model { Some(model) => rsx! { "{model}" }, None => rsx! { Badge { tone: BadgeTone::Warning, "Not chosen yet" } } }
            }
            if !d.helper_models.is_empty() {
                DescriptionItem { term: rsx! { "Helper models" }, {d.helper_models.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")} }
            }
            DescriptionItem { term: rsx! { "The most it may hold" },
                Cluster {
                    if ceiling.is_empty() { Badge { "Nothing" } }
                    for capability in ceiling.iter().copied() { Badge { key: "{capability:?}", tone: BadgeTone::Info, "{capability.label()}" } }
                }
            }
            DescriptionItem { term: rsx! { "On every project" },
                Cluster {
                    if everywhere.is_empty() { Badge { "Nothing beyond each project's staffing" } }
                    for capability in everywhere.iter().copied() { Badge { key: "everywhere-{capability:?}", tone: BadgeTone::Success, "{capability.label()}" } }
                }
            }
            if !d.tool_permissions.is_empty() {
                DescriptionItem { term: rsx! { "Tool settings on every project" },
                    {d.tool_permissions.iter().map(|(tool, setting)| format!("{tool}: {}", setting.label())).collect::<Vec<_>>().join(", ")}
                }
            }
            if !managers.is_empty() {
                DescriptionItem { term: rsx! { "Managed by" }, {managers.join(", ")} }
            }
            DescriptionItem { term: rsx! { {team} }, {list(&d.routes)} }
            DescriptionItem { term: rsx! { "Reviewed by" }, {list(&d.reviewers)} }
            DescriptionItem { term: rsx! { "Tickets at once" }, numeric: true, "{d.max_active}" }
            if !d.skills.is_empty() {
                DescriptionItem { term: rsx! { "Skills" }, {d.skills.join(", ")} }
            }
            if !d.accepts_from.is_empty() {
                DescriptionItem { term: rsx! { "Takes tickets from gateways" }, {d.accepts_from.join(", ")} }
            }
        }
        if let Some(personality) = &d.personality {
            Disclosure { summary: rsx! { "Personality" }, Prose { p { "{personality}" } } }
        }
        if !d.instructions.is_empty() {
            Disclosure { summary: rsx! { "Instructions" }, Prose { p { "{d.instructions}" } } }
        }
    } }
}

/// What a failed delete may have left, shown beside the gateway's report in
/// the dialog, or over it in the shell's notice once the dialog is gone.
const DELETE_UNFINISHED: &str = "Deleting an agent did not finish. If the gateway refused, nothing changed. If it failed partway, the agent's past conversations may already be closed: reopen the agents list, and if it is still listed, delete it again.";

/// Deleting the agent, once confirmed. The gateway refuses while it is
/// staffed somewhere or holds open tickets (AGT-007).
#[component]
fn DeleteDialog(agent: Definition, onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let navigator = use_navigator();
    let mut busy = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    // The version confirmed is the one the dialog opened on: a newer one
    // read meanwhile makes the delete a conflict, not a silent go-ahead.
    let shown = use_hook(|| agent.clone());
    let name = shown.definition.name.clone();
    let delete = move |_| {
        let command = Command::DeleteAgent {
            id: shown.definition.id.clone(),
            expected_digest: shown.digest.clone(),
        };
        busy.set(true);
        failure.set(None);
        crate::send_from(
            state,
            command,
            busy,
            failure,
            Some(DELETE_UNFINISHED),
            move |taken| {
                if taken {
                    navigator.push(Route::Prompts {});
                }
            },
        );
    };
    rsx! { Dialog { open: true, onclose: move |_| if !busy() { onclose.call(()) }, title: rsx! { "Delete {name}?" },
        footer: rsx! {
            Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!busy()), onclick: move |_| onclose.call(()), "Cancel" }
            Button { variant: ButtonVariant::Danger, availability: Availability::enabled_when(!busy()), onclick: delete,
                if busy() { "Deleting…" } else { "Delete agent" } }
        },
        Stack {
            Text { "Its file is removed from the gateway. Its past conversations keep the definition they ran with." }
            Text { tone: TextTone::Muted, "An agent still staffed on a project, or holding open tickets, cannot be deleted: remove its staffing and reassign or close its tickets first." }
            if let Some(report) = failure() {
                ErrorNotice { report, title: "Deletion did not finish".to_string() }
                Text { tone: TextTone::Muted, {DELETE_UNFINISHED} }
            }
        }
    } }
}
