//! Which agents hold a credential, at which level, and adding many at once
//! (AUTH-096). The broker checks the list it replaces is the one shown here.
use super::*;
use a206_vault_channel::panel::{LEVELS, ListDraft, entry_words, level_words};
use a206_vault_channel::{AgentLevel, panel_carries};
use std::collections::BTreeSet;

/// A credential's access list being changed, and what is ticked to add.
#[derive(Clone, PartialEq)]
pub(super) struct NamedList {
    pub(super) name: String,
    pub(super) label: String,
    list: ListDraft,
    /// Agents of the gateway ticked to add.
    adding: BTreeSet<String>,
    /// The level they are added at.
    level: AgentLevel,
}
impl NamedList {
    pub(super) fn new(name: String, label: String, list: ListDraft) -> Self {
        Self {
            name,
            label,
            list,
            adding: BTreeSet::new(),
            level: AgentLevel::Use,
        }
    }
    /// What saving asks the broker to do.
    fn task(&self) -> Task {
        Task::SetAgentList {
            name: self.name.clone(),
            incarnation: self.list.incarnation.clone(),
            expected: self.list.read.clone(),
            agents: self.list.agents.clone(),
        }
    }
    fn add_ticked(&mut self) {
        let ticked = std::mem::take(&mut self.adding);
        self.list.add(ticked, self.level);
    }
}

fn level_key(level: AgentLevel) -> &'static str {
    match level {
        AgentLevel::Use => "use",
        AgentLevel::Lease => "lease",
        AgentLevel::Lend => "lend",
    }
}

fn parse_level(key: &str) -> Option<AgentLevel> {
    LEVELS.into_iter().find(|level| level_key(*level) == key)
}

impl Panel {
    /// Read `name`'s access list into the editor.
    pub(super) fn read_agent_list(mut self, name: String, label: String) {
        if !self.begin() {
            return;
        }
        self.credential_failure.set(None);
        spawn(async move {
            match self
                .session()
                .call(Request::AgentList { name: name.clone() })
                .await
            {
                Ok(Reply::AgentList {
                    incarnation,
                    agents,
                }) => self.agent_list.set(Some(NamedList::new(
                    name,
                    label,
                    ListDraft::new(incarnation, agents),
                ))),
                Ok(_) => self.fail(
                    "vault_agent_list",
                    "Could not read which agents hold this credential",
                    &unexpected(),
                ),
                Err(error) => self.fail(
                    "vault_agent_list",
                    "Could not read which agents hold this credential",
                    &error,
                ),
            }
            self.finish().await;
        });
    }
}

/// The editor for one credential's access list, offering the gateway's
/// agents to add.
#[component]
pub(super) fn AgentListForm(
    draft: Signal<Option<NamedList>>,
    busy: bool,
    onsave: EventHandler<Task>,
    oncancel: EventHandler<()>,
) -> Element {
    let known = crate::agents::use_agents();
    rsx! { AgentListEditor { draft, busy, onsave, oncancel,
    known: (known.value)().map(|list| list.agents), failure: (known.failure)() } }
}

/// [`AgentListForm`] with the gateway's agents as read: `None` while they
/// are read, or when `failure` says why they could not be.
#[component]
fn AgentListEditor(
    mut draft: Signal<Option<NamedList>>,
    busy: bool,
    onsave: EventHandler<Task>,
    oncancel: EventHandler<()>,
    known: Option<Vec<a206_core::AgentSummary>>,
    failure: Option<a206_core::ErrorReport>,
) -> Element {
    let level = use_memo(move || draft().map(|d| level_key(d.level).to_owned()));
    let Some(current) = draft() else {
        return rsx! {};
    };
    let available = Availability::enabled_when(!busy);
    let changed = current.list.is_changed();
    let fits = panel_carries(&current.list.agents);
    let gateway_agents = known.clone().unwrap_or_default();
    let name_of = |id: &str| {
        gateway_agents
            .iter()
            .find(|agent| agent.id == id)
            .map(|agent| agent.name.clone())
    };
    let addable: Vec<_> = gateway_agents
        .iter()
        .filter(|agent| !current.list.agents.contains_key(&agent.id))
        .cloned()
        .collect();
    let rows: Vec<TableRow> = current
        .list
        .agents
        .iter()
        .map(|(agent, entry)| {
            let shown = name_of(agent).map_or_else(|| agent.clone(), |name| format!("{name} ({agent})"));
            TableRow {
                key: agent.clone(),
                selected: false,
                cells: vec![
                    TableCell::text(shown.clone()),
                    TableCell::rich(agent, rsx! {
                        NativeSelect { size: InputSize::Sm, aria_label: "Level for {agent}",
                            disabled: busy,
                            value: level_key(entry.level),
                            onchange: {
                                let agent = agent.clone();
                                move |key: String| {
                                    if let Some(level) = parse_level(&key)
                                        && let Some(draft) = draft.write().as_mut()
                                    {
                                        draft.list.set_level(&agent, level);
                                    }
                                }
                            },
                            for level in LEVELS {
                                option { value: level_key(level), selected: level == entry.level, "{level_words(level)}" }
                            }
                        }
                    }),
                    TableCell::text(entry_words(entry)),
                    TableCell::rich(agent, rsx! {
                        Button { variant: ButtonVariant::Ghost, availability: available.clone(),
                            onclick: {
                                let agent = agent.clone();
                                move |_| { if let Some(draft) = draft.write().as_mut() { draft.list.switch(&agent); } }
                            },
                            if entry.disabled.is_some() { "Turn on {agent}" } else { "Turn off {agent}" }
                        }
                        Button { variant: ButtonVariant::Ghost, availability: available.clone(),
                            onclick: {
                                let agent = agent.clone();
                                move |_| { if let Some(draft) = draft.write().as_mut() { draft.list.remove(&agent); } }
                            },
                            "Remove {agent}"
                        }
                    }),
                ],
            }
        })
        .collect();
    let ticked = current.adding.len();
    rsx! {
        h3 { "Agents that hold {current.label}" }
        Text { tag: HtmlTag::Code, prewrap: true, break_anywhere: true, "{current.name:?}" }
        Text { tone: TextTone::Muted, "Use: in any of its work. Lease only: only under a live lease for a ticket. Use and lend: in any of its work, and it may lend the credential. Saving replaces the whole list; removing an agent or turning it off ends the leases it gave. The credential's policy, destinations and enabled state still apply." }
        Table { caption: rsx! { "Agents on this credential's access list" }, compact: true, busy,
            columns: vec![TableColumn::new("Agent").row_header(), TableColumn::new("Level"), TableColumn::new("State"), TableColumn::new("Action")],
            rows,
            empty: rsx! { "No agent holds this credential." },
        }
        h4 { "Add agents" }
        match known {
            None => match failure {
                Some(report) => rsx! { crate::error::ErrorNotice { report, title: "Could not read the gateway's agents".to_string() } },
                None => rsx! { Text { tone: TextTone::Muted, "Reading the gateway's agents…" } },
            },
            Some(_) if addable.is_empty() => rsx! { Text { tone: TextTone::Muted, "Every agent of the gateway is on this list." } },
            Some(_) => rsx! {
                Stack {
                    for agent in addable.clone() {
                        crate::agent_files::Toggle { key: "{agent.id}",
                            label: rsx! { "{agent.name} ({agent.id})" },
                            selected: current.adding.contains(&agent.id),
                            availability: available.clone(),
                            onchange: move |on: bool| {
                                if let Some(draft) = draft.write().as_mut() {
                                    if on { draft.adding.insert(agent.id.clone()); } else { draft.adding.remove(&agent.id); }
                                }
                            },
                        }
                    }
                }
                Cluster {
                    Button { variant: ButtonVariant::Ghost, availability: available.clone(),
                        onclick: move |_| {
                            if let Some(draft) = draft.write().as_mut() {
                                draft.adding = addable.iter().map(|agent| agent.id.clone()).collect();
                            }
                        },
                        "Tick every agent not listed"
                    }
                    Field { label: rsx! { "Level for the agents added" },
                        Select { label: name!("Level for the agents added"), value: ReadSignal::from(level), availability: available.clone(),
                            options: LEVELS.into_iter().map(|level| SelectChoice::new(level_key(level), level_words(level))).collect(),
                            onchange: move |key: String| {
                                if let Some(level) = parse_level(&key)
                                    && let Some(draft) = draft.write().as_mut() { draft.level = level; }
                            }
                        }
                    }
                    Button { variant: ButtonVariant::Secondary, availability: Availability::enabled_when(!busy && ticked > 0),
                        onclick: move |_| { if let Some(draft) = draft.write().as_mut() { draft.add_ticked(); } },
                        "Add {ticked} agents"
                    }
                }
            },
        }
        if !fits {
            p { "This list is too long for the panel to send. Change it with `agent206 vault agents` instead." }
        }
        Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(!busy && changed && fits),
            onclick: move |_| { if let Some(draft) = draft() { onsave.call(draft.task()); } },
            "Save access list"
        }
        Button { variant: ButtonVariant::Ghost, availability: available, onclick: move |_| oncancel.call(()), "Cancel access list" }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_vault_channel::{AgentEntry, AgentList, EntryDisabler};

    fn summary(id: &str) -> a206_core::AgentSummary {
        a206_core::AgentSummary {
            id: id.to_owned(),
            name: format!("Agent {id}"),
            function: a206_core::Function::Code,
            avatar: None,
            disabled: false,
            routes: vec![],
            capabilities: None,
            digest: String::new(),
        }
    }

    fn entry(level: AgentLevel, disabled: Option<EntryDisabler>) -> AgentEntry {
        AgentEntry { level, disabled }
    }

    #[test]
    fn the_editor_shows_each_agent_with_its_level_and_state() {
        fn root(agents: AgentList) -> Element {
            let draft = use_signal(|| {
                Some(NamedList::new(
                    "key".into(),
                    "Key".into(),
                    ListDraft::new(None, agents.clone()),
                ))
            });
            let known = Some(vec![summary("coder"), summary("helper")]);
            rsx! { AgentListEditor { draft, busy: false, onsave: move |_| {}, oncancel: move |_| {}, known, failure: None } }
        }
        let reason = uuid::Uuid::new_v4().to_string();
        let agents: AgentList = [
            ("coder".to_owned(), entry(AgentLevel::Lend, None)),
            (
                "tester".to_owned(),
                entry(
                    AgentLevel::Lease,
                    Some(EntryDisabler::Manager {
                        agent: "lead".into(),
                        reason: reason.clone(),
                    }),
                ),
            ),
        ]
        .into();
        let mut dom = VirtualDom::new_with_props(root, agents);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        for text in [
            "Remove coder",
            "Turn off coder",
            "Turn on tester",
            "Level for tester",
            reason.as_str(),
            "Save access list",
            // Known agents are named; only those not listed are offered.
            "Agent coder (coder)",
            "Agent helper (helper)",
        ] {
            assert!(html.contains(text), "{text}: {html}");
        }
        assert_eq!(html.matches("Agent coder (coder)").count(), 1, "{html}");
        // Nothing changed or ticked yet: nothing to add or save.
        assert_eq!(html.matches(" disabled=true").count(), 2, "{html}");
    }
}
