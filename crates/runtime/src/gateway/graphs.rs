//! Decision graphs as the gateway keeps them (docs/spec/graphs.md): saving,
//! reading and deleting for agents (through [`GraphDesk`]) and for the user
//! (through commands). Running is the run engine's (`run::graph_run`).
use super::{Gateway, GatewayError, Result};
use crate::graph;
use a206_core::{
    Id,
    graphs::{
        Graph, GraphAuthor, GraphCounts, GraphDetail, GraphDraft, GraphOwner, GraphSummary,
        MAX_GRAPHS, Replaces,
    },
};

/// The graph tools' view of the gateway: each call acts for the owner of
/// the conversation it comes from (GRF-010).
#[derive(Clone)]
pub struct GraphDesk {
    /// The gateway without its tool hosts, so holding it forms no cycle.
    base: Gateway,
}

impl Gateway {
    /// The graph tools' view of this gateway.
    pub fn graph_desk(&self) -> GraphDesk {
        let mut base = self.clone();
        base.tool_hosts = Default::default();
        base.delegation = Default::default();
        GraphDesk { base }
    }

    /// Whose graphs a conversation sees (GRF-010): its agent's (a helper's
    /// nearest agent), else its project's, else the gateway's.
    pub(super) fn graph_owner(&self, thread: Id) -> Result<GraphOwner> {
        let scope = self.scope(thread)?;
        if let Some(agent) = scope.agent {
            return Ok(GraphOwner::Agent { agent });
        }
        let project = self.lock()?.thread(thread)?.project;
        Ok(match project {
            Some(project) => GraphOwner::Project { project },
            None => GraphOwner::Gateway,
        })
    }

    /// Save `draft` for `owner` (GRF-011): a new graph starts enabled; a
    /// replaced one keeps its enabled state, counts and runs and raises its
    /// revision. A save that `replaces` something else than what is stored
    /// changes nothing; one that does not say replaces whatever there is.
    fn save_graph(
        &self,
        owner: GraphOwner,
        draft: GraphDraft,
        author: GraphAuthor,
        replaces: Option<Replaces>,
    ) -> Result<Graph> {
        graph::validate(&draft)?;
        let agents = match &owner {
            GraphOwner::Agent { .. } => Some(self.state_dir(a206_core::agents::DIRECTORY)?),
            _ => None,
        };
        let mut store = self.lock()?;
        // Only an agent that exists keeps graphs, checked under the lock an
        // agent's deletion holds: graphs under an absent agent's id are only
        // ever a deleted one's, which its successor never gets (GRF-010).
        // A missing agent is NotFound; an unreadable one keeps its cause.
        if let (GraphOwner::Agent { agent }, Some(agents)) = (&owner, &agents) {
            crate::agents::find(agents, agent)?;
        }
        let previous = store.graph(&owner, &draft.name)?;
        let refusal = match (replaces, &previous) {
            (Some(Replaces::Nothing), Some(_)) => {
                Some("a graph of that name exists already; choose another name")
            }
            (Some(Replaces::Graph { .. }), None) => {
                Some("the graph was deleted since it was opened")
            }
            (Some(Replaces::Graph { id, .. }), Some(found)) if id != found.id => {
                Some("the graph was deleted, and another made under its name; open that one")
            }
            (Some(Replaces::Graph { revision, .. }), Some(found)) if revision != found.revision => {
                Some("the graph changed since it was opened; open it again")
            }
            _ => None,
        };
        if let Some(refusal) = refusal {
            return Err(GatewayError::Conflict(refusal));
        }
        if previous.is_none() && store.graph_count(&owner)? >= MAX_GRAPHS {
            return Err(GatewayError::Conflict(
                "this owner already keeps 64 graphs; delete one first",
            ));
        }
        let (id, revision, enabled, counts) = match previous {
            Some(previous) => (
                previous.id,
                previous.revision + 1,
                previous.enabled,
                previous.counts,
            ),
            None => (Id::new_v4(), 1, true, GraphCounts::default()),
        };
        let graph = Graph {
            id,
            owner,
            draft,
            revision,
            enabled,
            author,
            saved_at: crate::provider::now(),
            counts,
        };
        store.put_graph(&graph)?;
        Ok(graph)
    }

    fn graph_record(&self, owner: &GraphOwner, name: &str) -> Result<GraphDetail> {
        let store = self.lock()?;
        let graph = store
            .graph(owner, name)?
            .ok_or(GatewayError::NotFound("no graph of that name"))?;
        let runs = store.graph_runs(owner, name)?;
        Ok(GraphDetail { graph, runs })
    }

    /// Every graph, or `owner`'s (GRF-060).
    pub(super) fn graph_summaries(&self, owner: Option<&GraphOwner>) -> Result<Vec<GraphSummary>> {
        Ok(self
            .lock()?
            .graphs(owner)?
            .iter()
            .map(GraphSummary::from)
            .collect())
    }

    /// A graph and its runs, for the user.
    pub(super) fn graph_for_user(&self, owner: &GraphOwner, name: &str) -> Result<GraphDetail> {
        self.graph_record(owner, name)
    }

    /// Enable or disable a graph; only the user does (GRF-012).
    pub(super) fn set_graph_enabled(
        &self,
        owner: &GraphOwner,
        name: &str,
        enabled: bool,
    ) -> Result<Graph> {
        let mut store = self.lock()?;
        let mut graph = store
            .graph(owner, name)?
            .ok_or(GatewayError::NotFound("no graph of that name"))?;
        graph.enabled = enabled;
        store.put_graph(&graph)?;
        Ok(graph)
    }

    /// Delete a graph and its runs, for the user or the owner's agent.
    pub(super) fn delete_graph(&self, owner: &GraphOwner, name: &str) -> Result<()> {
        if !self.lock()?.delete_graph(owner, name)? {
            return Err(GatewayError::NotFound("no graph of that name"));
        }
        Ok(())
    }
}

impl GraphDesk {
    /// Whose graphs `conversation` sees.
    pub fn owner(&self, conversation: Id) -> Result<GraphOwner> {
        self.base.graph_owner(conversation)
    }

    /// Save a graph as the conversation's model (GRF-050).
    pub fn save(&self, conversation: Id, draft: GraphDraft) -> Result<Graph> {
        let owner = self.owner(conversation)?;
        self.base.save_graph(
            owner,
            draft,
            GraphAuthor::Conversation {
                thread: conversation,
            },
            None,
        )
    }

    /// The conversation's owner's graphs.
    pub fn list(&self, conversation: Id) -> Result<Vec<GraphSummary>> {
        let owner = self.owner(conversation)?;
        self.base.graph_summaries(Some(&owner))
    }

    /// One of the conversation's owner's graphs, with its runs.
    pub fn show(&self, conversation: Id, name: &str) -> Result<GraphDetail> {
        let owner = self.owner(conversation)?;
        self.base.graph_record(&owner, name)
    }

    /// Delete one of the conversation's owner's graphs.
    pub fn delete(&self, conversation: Id, name: &str) -> Result<()> {
        let owner = self.owner(conversation)?;
        self.base.delete_graph(&owner, name)
    }
}

/// The user saves graphs too, through the same checks.
impl Gateway {
    pub(super) fn save_graph_as_user(
        &self,
        owner: GraphOwner,
        draft: GraphDraft,
        replaces: Option<Replaces>,
    ) -> Result<Graph> {
        self.save_graph(owner, draft, GraphAuthor::User, replaces)
    }
}
