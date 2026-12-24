//! The form that writes a graph's definition, as JSON.
use crate::forms::{self, Form, Saving};
use crate::gateway::{self, Fresh};
use crate::pages::Shell;
use crate::ui::{self, Colors};
use a206_core::graphs::{
    Branch, Condition, Graph, GraphDraft, GraphInput, GraphOwner, Node, Replaces,
};
use a206_core::{Agents, Command, Snapshot};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, SharedString, Window, div};

/// Open the form on `graph`, or on an example to start from.
pub fn open(shell: &Shell, graph: Option<&Graph>, window: &mut Window, cx: &mut App) {
    let draft = graph.map(|graph| &graph.draft);
    let title = draft.map_or_else(
        || SharedString::from("New graph"),
        |draft| format!("Edit {}", draft.name).into(),
    );
    let owner = graph.map_or(GraphOwner::Gateway, |graph| graph.owner.clone());
    let edits = graph.map(|graph| {
        let (id, revision) = (graph.id, graph.revision);
        (graph.draft.name.clone(), Replaces::Graph { id, revision })
    });
    // The shapes of a draft always make JSON; an empty field says otherwise.
    let written = serde_json::to_string_pretty(draft.unwrap_or(&example())).unwrap_or_default();
    let shell = shell.clone();
    let form = cx.new(|cx| GraphForm {
        shell,
        owner,
        edits,
        agents: Fresh::default(),
        definition: forms::text(written, 20, window, cx),
        saving: Saving::default(),
    });
    let field = form.read(cx).definition.clone();
    forms::open(title, 720., form, window, cx);
    field.update(cx, |field, cx| field.focus(window, cx));
}

/// Two steps to write over: one that runs a tool, and the end.
fn example() -> GraphDraft {
    let check = Node::Tool {
        tool: String::new(),
        arguments: Default::default(),
        captures: vec![],
        branches: vec![Branch {
            when: vec![Condition::Succeeded],
            to: "done".to_owned(),
        }],
        otherwise: None,
    };
    let done = Node::Finish {
        result: "{{first.output}}".to_owned(),
    };
    GraphDraft {
        name: String::new(),
        description: String::new(),
        inputs: vec![GraphInput {
            name: "path".to_owned(),
            description: String::new(),
            required: true,
        }],
        start: "first".to_owned(),
        nodes: [("first".to_owned(), check), ("done".to_owned(), done)].into(),
    }
}

struct GraphForm {
    shell: Shell,
    owner: GraphOwner,
    /// The name of the graph edited, and that graph as the save must still
    /// find it.
    edits: Option<(String, Replaces)>,
    agents: Fresh<Agents>,
    definition: Entity<TextareaState>,
    saving: Saving,
}

impl GraphForm {
    fn draft(&self, cx: &App) -> Result<GraphDraft, serde_json::Error> {
        serde_json::from_str(&forms::whole_text(&self.definition, cx))
    }

    /// Whose the graph can be.
    fn owners(&self, snapshot: &Snapshot) -> Vec<(GraphOwner, SharedString)> {
        let agents = self.agents.value.iter().flat_map(|agents| &agents.agents);
        let agents = agents.map(|agent| {
            let owner = GraphOwner::Agent {
                agent: agent.id.clone(),
            };
            (owner, agent.name.clone().into())
        });
        let projects = snapshot.projects.iter().map(|project| {
            let label = format!("Conversations without an agent in {}", project.name);
            let owner = GraphOwner::Project {
                project: project.id,
            };
            (owner, label.into())
        });
        let rest = (
            GraphOwner::Gateway,
            "Conversations without an agent or project".into(),
        );
        agents.chain(projects).chain([rest]).collect()
    }
}

impl Form for GraphForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let draft = self.draft(cx);
        let named = draft.as_ref().is_ok_and(|draft| !draft.name.is_empty());
        forms::lacking([
            (draft.is_ok(), "a definition it can read"),
            (draft.is_err() || named, "a name"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(draft) = self.draft(cx) else {
            return;
        };
        let edited = self.edits.as_ref().filter(|(name, _)| *name == draft.name);
        let command = Command::SaveGraphOver {
            owner: self.owner.clone(),
            // A new name must be free.
            replaces: edited.map_or(Replaces::Nothing, |(_, graph)| *graph),
            draft,
        };
        let gateway = self.shell.gateway.clone();
        let doing = "Saving the graph";
        forms::save(self, &gateway, doing, command, window, cx, |_, _, _| {});
    }
}

impl Render for GraphForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |form| &mut form.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        let snapshot = gateway.read(cx).snapshot.clone();
        let c = Colors::of(cx);
        let owner = self.edits.is_none().then(|| {
            let this = cx.entity().downgrade();
            let choice = ui::choice(
                "For",
                &self.owner,
                self.owners(&snapshot),
                move |owner, _, cx| {
                    this.update(cx, |form, cx| {
                        form.owner = owner;
                        cx.notify();
                    })
                    .ok();
                },
            );
            forms::field("For", None, div().flex().child(choice), cx)
        });
        let draft = self.draft(cx);
        let renamed = match (&self.edits, &draft) {
            (Some((name, _)), Ok(draft)) if *name != draft.name => {
                Some("With another name it is saved as a second graph.")
            }
            _ => None,
        };
        let definition = ui::filled(
            "Definition",
            Textarea::new(&self.definition)
                .font_family(ui::mono(cx))
                .aria_label("Definition"),
        );
        forms::fields()
            .children(owner)
            .child(forms::field("Definition (JSON)", None, definition, cx))
            .children(
                draft
                    .err()
                    .map(|error| ui::small(error.to_string(), cx).text_color(c.danger_text)),
            )
            .children(renamed.map(|note| ui::small(note, cx)))
            .child(forms::footer(self, "Save", cx))
    }
}
