//! Which agents hold a credential, at which level, and adding many at once
//! (AUTH-096). The broker checks the list it replaces is the one shown here.
use super::*;
use a206_vault_channel::{AgentEntry, AgentLevel, AgentList, EntryDisabler, panel_carries};
use std::collections::BTreeSet;

/// A credential's access list as read, and the user's changes to it.
#[derive(Clone, PartialEq)]
pub(super) struct ListDraft {
    pub(super) name: String,
    pub(super) label: String,
    incarnation: Option<String>,
    read: AgentList,
    agents: AgentList,
    /// Agents of the gateway ticked to add.
    adding: BTreeSet<String>,
    /// The level they are added at.
    level: AgentLevel,
    /// Entries off when read, and never removed since: turned back off,
    /// they keep whoever had turned them off.
    kept: BTreeSet<String>,
}
impl ListDraft {
    pub(super) fn new(
        name: String,
        label: String,
        incarnation: Option<String>,
        agents: AgentList,
    ) -> Self {
        let read_off = agents
            .iter()
            .filter(|(_, entry)| entry.disabled.is_some())
            .map(|(agent, _)| agent.clone())
            .collect();
        Self {
            name,
            label,
            incarnation,
            read: agents.clone(),
            agents,
            adding: BTreeSet::new(),
            level: AgentLevel::Use,
            kept: read_off,
        }
    }
    /// Turn `agent`'s entry on, or off. An entry off when read and turned
    /// back off keeps whoever turned it off, so a manager may still turn on
    /// what it paused (AUTH-098); any other is turned off by the user.
    fn switch(&mut self, agent: &str) {
        let was = self
            .kept
            .contains(agent)
            .then(|| {
                self.read
                    .get(agent)
                    .and_then(|entry| entry.disabled.clone())
            })
            .flatten();
        if let Some(entry) = self.agents.get_mut(agent) {
            entry.disabled = match entry.disabled {
                Some(_) => None,
                None => Some(was.unwrap_or(EntryDisabler::User)),
            };
        }
    }
    /// Take `agent` off the list; added again, it starts afresh.
    fn remove(&mut self, agent: &str) {
        self.agents.remove(agent);
        self.kept.remove(agent);
    }
    /// What saving asks the broker to do.
    fn task(&self) -> Task {
        Task::SetAgentList {
            name: self.name.clone(),
            incarnation: self.incarnation.clone(),
            expected: self.read.clone(),
            agents: self.agents.clone(),
        }
    }
    /// Add every ticked agent at the chosen level, enabled. An agent already
    /// listed keeps its entry.
    fn add_ticked(&mut self) {
        for agent in std::mem::take(&mut self.adding) {
            self.agents.entry(agent).or_insert(AgentEntry {
                level: self.level,
                disabled: None,
            });
        }
    }
}

const LEVELS: [AgentLevel; 3] = [AgentLevel::Use, AgentLevel::Lease, AgentLevel::Lend];

pub(super) fn level_label(level: AgentLevel) -> &'static str {
    match level {
        AgentLevel::Use => "Use",
        AgentLevel::Lease => "Lease only",
        AgentLevel::Lend => "Use and lend",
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

/// Whether an entry is on, and who turned it off.
pub(super) fn entry_state(entry: &AgentEntry) -> String {
    match &entry.disabled {
        None => "Enabled".to_owned(),
        Some(EntryDisabler::User) => "Turned off by you".to_owned(),
        Some(EntryDisabler::Manager { agent, reason }) => {
            format!("Turned off by its manager {agent}: {reason}")
        }
    }
}

/// One line per change the draft makes to the list it read, for the
/// confirmation before saving.
pub(super) fn changes(read: &AgentList, agents: &AgentList) -> Vec<String> {
    let mut lines = vec![];
    for (agent, entry) in agents {
        match read.get(agent) {
            None => lines.push(format!("Add {agent} ({})", level_label(entry.level))),
            Some(was) if was.level != entry.level => lines.push(format!(
                "{agent}: {} instead of {}",
                level_label(entry.level),
                level_label(was.level)
            )),
            Some(_) => {}
        }
        if let Some(was) = read.get(agent)
            && was.disabled != entry.disabled
        {
            lines.push(match (&was.disabled, &entry.disabled) {
                (None, Some(_)) => format!("Turn off {agent}"),
                (Some(_), None) => format!("Turn on {agent}"),
                // Who turned it off decides who may turn it on (AUTH-098).
                _ => format!(
                    "{agent}: {} instead of {}",
                    entry_state(entry),
                    entry_state(was)
                ),
            });
        }
    }
    for agent in read.keys().filter(|agent| !agents.contains_key(*agent)) {
        lines.push(format!("Remove {agent}"));
    }
    lines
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
                }) => self
                    .agent_list
                    .set(Some(ListDraft::new(name, label, incarnation, agents))),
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
    draft: Signal<Option<ListDraft>>,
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
    mut draft: Signal<Option<ListDraft>>,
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
    let changed = current.agents != current.read;
    let fits = panel_carries(&current.agents);
    let gateway_agents = known.clone().unwrap_or_default();
    let name_of = |id: &str| {
        gateway_agents
            .iter()
            .find(|agent| agent.id == id)
            .map(|agent| agent.name.clone())
    };
    let addable: Vec<_> = gateway_agents
        .iter()
        .filter(|agent| !current.agents.contains_key(&agent.id))
        .cloned()
        .collect();
    let rows: Vec<TableRow> = current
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
                                        && let Some(entry) = draft.agents.get_mut(&agent)
                                    {
                                        entry.level = level;
                                    }
                                }
                            },
                            for level in LEVELS {
                                option { value: level_key(level), selected: level == entry.level, "{level_label(level)}" }
                            }
                        }
                    }),
                    TableCell::text(entry_state(entry)),
                    TableCell::rich(agent, rsx! {
                        Button { variant: ButtonVariant::Ghost, availability: available.clone(),
                            onclick: {
                                let agent = agent.clone();
                                move |_| { if let Some(draft) = draft.write().as_mut() { draft.switch(&agent); } }
                            },
                            if entry.disabled.is_some() { "Turn on {agent}" } else { "Turn off {agent}" }
                        }
                        Button { variant: ButtonVariant::Ghost, availability: available.clone(),
                            onclick: {
                                let agent = agent.clone();
                                move |_| { if let Some(draft) = draft.write().as_mut() { draft.remove(&agent); } }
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
                            options: LEVELS.into_iter().map(|level| SelectChoice::new(level_key(level), level_label(level))).collect(),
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

    fn summary(id: &str) -> a206_core::AgentSummary {
        a206_core::AgentSummary {
            id: id.to_owned(),
            name: format!("Agent {id}"),
            function: a206_core::Function::Code,
            avatar: None,
            disabled: false,
            digest: String::new(),
        }
    }

    fn entry(level: AgentLevel, disabled: Option<EntryDisabler>) -> AgentEntry {
        AgentEntry { level, disabled }
    }

    #[test]
    fn ticked_agents_are_added_at_once_and_listed_ones_keep_their_entry() {
        let kept = entry(AgentLevel::Lend, Some(EntryDisabler::User));
        let mut draft = ListDraft::new(
            "n".into(),
            "l".into(),
            Some("i".into()),
            [("lead".to_owned(), kept.clone())].into(),
        );
        draft.level = AgentLevel::Lease;
        draft.adding = ["lead", "coder", "tester"].map(str::to_owned).into();
        draft.add_ticked();
        assert!(draft.adding.is_empty());
        assert_eq!(draft.agents["lead"], kept);
        for agent in ["coder", "tester"] {
            assert_eq!(draft.agents[agent], entry(AgentLevel::Lease, None));
        }
        // Saving names the list read, so a change since is refused.
        let Task::SetAgentList {
            incarnation,
            expected,
            agents,
            ..
        } = draft.task()
        else {
            panic!()
        };
        assert_eq!(incarnation.as_deref(), Some("i"));
        assert_eq!(expected.len(), 1);
        assert_eq!(agents.len(), 3);
    }

    #[test]
    fn changes_name_every_addition_level_switch_and_removal() {
        let read: AgentList = [
            ("a".to_owned(), entry(AgentLevel::Use, None)),
            ("b".to_owned(), entry(AgentLevel::Use, None)),
            ("c".to_owned(), entry(AgentLevel::Lend, None)),
        ]
        .into();
        let mut agents = read.clone();
        agents.remove("b");
        agents.insert("d".into(), entry(AgentLevel::Lease, None));
        agents.get_mut("c").unwrap().level = AgentLevel::Use;
        agents.get_mut("a").unwrap().disabled = Some(EntryDisabler::User);
        assert_eq!(
            changes(&read, &agents),
            vec![
                "Turn off a".to_owned(),
                "c: Use instead of Use and lend".to_owned(),
                "Add d (Lease only)".to_owned(),
                "Remove b".to_owned(),
            ]
        );
    }

    #[test]
    fn the_editor_shows_each_agent_with_its_level_and_state() {
        fn root(agents: AgentList) -> Element {
            let draft = use_signal(|| {
                Some(ListDraft::new(
                    "key".into(),
                    "Key".into(),
                    None,
                    agents.clone(),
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

    #[test]
    fn a_paused_entry_switched_back_off_stays_the_managers_until_removed() {
        let pause = Some(EntryDisabler::Manager {
            agent: "lead".into(),
            reason: "checking".into(),
        });
        let read: AgentList = [("tester".to_owned(), entry(AgentLevel::Use, pause.clone()))].into();
        let mut draft = ListDraft::new("n".into(), "l".into(), None, read.clone());
        draft.switch("tester");
        assert_eq!(draft.agents["tester"].disabled, None);
        draft.switch("tester");
        assert_eq!(draft.agents["tester"].disabled, pause);
        assert_eq!(draft.agents, read);
        // Removed and added again, it is a new entry the user turns off.
        draft.remove("tester");
        draft.adding.insert("tester".into());
        draft.add_ticked();
        draft.switch("tester");
        assert_eq!(draft.agents["tester"].disabled, Some(EntryDisabler::User));
        assert_ne!(draft.agents, read);
    }

    #[test]
    fn a_manager_pause_replaced_by_the_users_is_named() {
        let paused = entry(
            AgentLevel::Use,
            Some(EntryDisabler::Manager {
                agent: "lead".into(),
                reason: "checking".into(),
            }),
        );
        let read: AgentList = [("tester".to_owned(), paused)].into();
        let mut agents = read.clone();
        agents.get_mut("tester").unwrap().disabled = Some(EntryDisabler::User);
        assert_eq!(
            changes(&read, &agents),
            vec![
                "tester: Turned off by you instead of Turned off by its manager lead: checking"
                    .to_owned()
            ]
        );
    }

    #[test]
    fn a_manager_turning_an_entry_off_is_named_with_its_reason() {
        let reason = uuid::Uuid::new_v4().to_string();
        let state = entry_state(&entry(
            AgentLevel::Use,
            Some(EntryDisabler::Manager {
                agent: "lead".into(),
                reason: reason.clone(),
            }),
        ));
        assert!(state.contains("lead") && state.contains(&reason), "{state}");
        assert_eq!(entry_state(&entry(AgentLevel::Use, None)), "Enabled");
    }
}
