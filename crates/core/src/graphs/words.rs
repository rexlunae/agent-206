//! What the clients say about decision graphs: whose they are, which way a
//! step goes on, how a run ended (GRF-060).
use super::{
    Condition, GraphCounts, GraphOutcome, GraphOwner, GraphRun, GraphSummary, HandBack, Node,
};
use crate::words::Tone;
use crate::{Agents, Project};

/// Whose graphs a section shows.
pub fn owner_heading(owner: &GraphOwner, projects: &[Project], agents: Option<&Agents>) -> String {
    match owner {
        GraphOwner::Agent { agent: id } => {
            let agent = agents.and_then(|agents| agents.get(id));
            let name = agent.map_or(id.as_str(), |agent| agent.name.as_str());
            format!("Agent {name}")
        }
        GraphOwner::Project { project: id } => {
            match projects.iter().find(|project| project.id == *id) {
                Some(project) => {
                    format!("Project {}, conversations without an agent", project.name)
                }
                None => "A project that no longer exists".to_owned(),
            }
        }
        GraphOwner::Gateway => "Conversations without an agent or project".to_owned(),
    }
}

/// Graphs grouped by owner, in the order the gateway listed them.
pub fn by_owner(list: &[GraphSummary]) -> Vec<(GraphOwner, Vec<GraphSummary>)> {
    let mut groups: Vec<(GraphOwner, Vec<GraphSummary>)> = Vec::new();
    for graph in list {
        match groups.iter_mut().find(|(owner, _)| *owner == graph.owner) {
            Some((_, graphs)) => graphs.push(graph.clone()),
            None => groups.push((graph.owner.clone(), vec![graph.clone()])),
        }
    }
    groups
}

/// How a graph's runs ended: only the ways some of them did.
pub fn counted(counts: &GraphCounts) -> String {
    let said: Vec<String> = [
        (counts.completed, "finished"),
        (counts.handed_back, "handed back"),
        (counts.cancelled, "cancelled"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, how)| format!("{count} {how}"))
    .collect();
    if said.is_empty() {
        "Not run yet".to_owned()
    } else {
        said.join(", ")
    }
}

/// How a run ended.
pub fn outcome(outcome: &GraphOutcome) -> (Tone, String) {
    match outcome {
        GraphOutcome::Running => (Tone::Info, "Running".to_owned()),
        GraphOutcome::Completed { node } => (Tone::Success, format!("Finished at {node}")),
        GraphOutcome::HandedBack {
            why: HandBack::Node { node, note },
        } => (Tone::Warning, format!("Handed back at {node}: {note}")),
        GraphOutcome::HandedBack { why } => (Tone::Warning, format!("Handed back: {why}")),
        GraphOutcome::Cancelled => (Tone::Neutral, "Cancelled".to_owned()),
    }
}

/// Every step `run` came to, in order: the ones whose tools it ran, and the
/// one it ended at.
pub fn way_taken(run: &GraphRun) -> Vec<String> {
    let end = match &run.outcome {
        GraphOutcome::Completed { node }
        | GraphOutcome::HandedBack {
            why:
                HandBack::Node { node, .. }
                | HandBack::Unavailable { node, .. }
                | HandBack::NoValue { node, .. }
                | HandBack::TooLarge { node }
                | HandBack::Unsafe { node, .. },
        } => Some(node),
        // It stopped at the last step it ran.
        _ => None,
    };
    let end = end.filter(|end| run.path.last() != Some(end));
    run.path.iter().chain(end).cloned().collect()
}

fn condition(condition: &Condition) -> String {
    match condition {
        Condition::Succeeded => "it succeeded".to_owned(),
        Condition::Failed => "it failed".to_owned(),
        Condition::OutputContains { text } => format!("its output contains “{text}”"),
        Condition::OutputMatches { pattern } => format!("its output matches /{pattern}/"),
        Condition::Captured { name } => format!("{name} was captured"),
    }
}

/// One way a step goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Way {
    /// When it is taken: "if it succeeded", "otherwise", or "then" when
    /// nothing is asked.
    pub when: String,
    /// The step it goes to; back to the model without one.
    pub to: Option<String>,
}

/// The ways `node` goes on, in the order they are tried. Only tool steps
/// go on.
pub fn ways(node: &Node) -> Vec<Way> {
    let Node::Tool {
        branches,
        otherwise,
        ..
    } = node
    else {
        return vec![];
    };
    // With a branch that asks nothing, no result is left over to hand back.
    let always = branches.iter().any(|branch| branch.when.is_empty());
    let rest = (!always || otherwise.is_some()).then(|| Way {
        when: "otherwise".to_owned(),
        to: otherwise.clone(),
    });
    let branches = branches.iter().map(|branch| {
        let when: Vec<String> = branch.when.iter().map(condition).collect();
        Way {
            when: match when.is_empty() {
                true => "then".to_owned(),
                false => format!("if {}", when.join(" and ")),
            },
            to: Some(branch.to.clone()),
        }
    });
    branches.chain(rest).collect()
}

#[cfg(test)]
mod tests {
    use super::super::Branch;
    use super::*;

    #[test]
    fn only_the_ways_runs_ended_are_counted() {
        let mut counts = GraphCounts::default();
        assert_eq!(counted(&counts), "Not run yet");
        counts.completed = 2;
        counts.cancelled = 1;
        assert_eq!(counted(&counts), "2 finished, 1 cancelled");
    }

    #[test]
    fn the_way_a_run_took_ends_where_it_ended() {
        let [first, last] = [(); 2].map(|()| uuid::Uuid::new_v4().simple().to_string());
        let run = |outcome| GraphRun {
            id: uuid::Uuid::new_v4(),
            thread: uuid::Uuid::new_v4(),
            revision: 1,
            started_at: 0,
            ended_at: None,
            outcome,
            path: vec![first.clone()],
        };
        let node = last.clone();
        let finished = run(GraphOutcome::Completed { node });
        assert_eq!(way_taken(&finished), [first.clone(), last]);
        let node = first.clone();
        let stopped = run(GraphOutcome::HandedBack {
            why: HandBack::NoBranch { node },
        });
        assert_eq!(way_taken(&stopped), std::slice::from_ref(&first));
        assert_eq!(way_taken(&run(GraphOutcome::Running)), [first]);
    }

    #[test]
    fn a_step_says_every_way_it_goes_on() {
        let [next, last, text] = [(); 3].map(|()| uuid::Uuid::new_v4().simple().to_string());
        let mut node = Node::Tool {
            tool: "read_file".to_owned(),
            arguments: Default::default(),
            captures: vec![],
            branches: vec![
                Branch {
                    when: vec![
                        Condition::Succeeded,
                        Condition::OutputContains { text: text.clone() },
                    ],
                    to: next.clone(),
                },
                Branch {
                    when: vec![],
                    to: last.clone(),
                },
            ],
            otherwise: None,
        };
        let said: Vec<_> = ways(&node)
            .into_iter()
            .map(|way| (way.when, way.to))
            .collect();
        let both = format!("if it succeeded and its output contains “{text}”");
        assert_eq!(
            said,
            [(both, Some(next)), ("then".to_owned(), Some(last.clone())),]
        );
        if let Node::Tool { otherwise, .. } = &mut node {
            *otherwise = Some(last.clone());
        }
        assert_eq!(ways(&node).pop().unwrap().to, Some(last));
        if let Node::Tool {
            branches,
            otherwise,
            ..
        } = &mut node
        {
            branches.pop();
            *otherwise = None;
        }
        assert_eq!(ways(&node).pop().unwrap().to, None, "back to the model");
        let finish = Node::Finish { result: text };
        assert_eq!(ways(&finish), []);
    }
}
