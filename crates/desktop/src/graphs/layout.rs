//! Where a decision graph's steps and the lines between them go: steps in
//! columns from left to right, each as far along as the longest way to it,
//! and the lines that go back to an earlier step below them all.
use a206_core::graphs::GraphDraft;
use a206_core::graphs::words::{Way, ways};
use std::collections::BTreeMap;

pub const CARD: f32 = 184.;
/// What a step says before the ways it goes on.
pub const HEAD: f32 = 52.;
/// One way a step goes on.
pub const ROW: f32 = 22.;
/// Below the last way.
pub const FOOT: f32 = 6.;
/// Between columns, where the lines turn.
const GUTTER: f32 = 48.;
/// Between steps in a column.
const GAP: f32 = 20.;
/// Where a line enters a step, below its top.
const ENTRY: f32 = 18.;
/// Between lines that go back.
const LANE: f32 = 12.;

pub struct Step {
    pub name: String,
    pub ways: Vec<Way>,
    pub left: f32,
    pub top: f32,
}

impl Step {
    pub fn height(&self) -> f32 {
        height(&self.ways)
    }
}

/// A line from one of a step's ways to the step it goes to.
pub struct Line {
    pub from: String,
    pub to: String,
    /// It goes back to an earlier step, or to its own.
    pub back: bool,
    /// The corners it passes, from the way it leaves to the step it enters.
    pub points: Vec<(f32, f32)>,
}

pub struct Layout {
    pub steps: Vec<Step>,
    pub lines: Vec<Line>,
    pub width: f32,
    pub height: f32,
}

fn height(ways: &[Way]) -> f32 {
    let rows = f32::from(u16::try_from(ways.len()).unwrap_or(u16::MAX));
    HEAD + rows * ROW + if ways.is_empty() { 0. } else { FOOT }
}

/// How far down a step its way `way` leaves.
fn port(way: usize) -> f32 {
    HEAD + (f32::from(u16::try_from(way).unwrap_or(u16::MAX)) + 0.5) * ROW
}

fn column_left(column: usize) -> f32 {
    f32::from(u16::try_from(column).unwrap_or(u16::MAX)) * (CARD + GUTTER)
}

/// One way that leads to a step.
struct Edge {
    from: usize,
    way: usize,
    to: usize,
    back: bool,
}

/// Every step from `at` on, in an order where each comes after the steps
/// that lead forward to it, reversed; marks the edges that go back.
fn walk(
    at: usize,
    leaving: &[Vec<usize>],
    edges: &mut [Edge],
    state: &mut [Visit],
    done: &mut Vec<usize>,
) {
    state[at] = Visit::Open;
    for &edge in &leaving[at] {
        let to = edges[edge].to;
        match state[to] {
            Visit::Open => edges[edge].back = true,
            Visit::New => walk(to, leaving, edges, state, done),
            Visit::Done => {}
        }
    }
    state[at] = Visit::Done;
    done.push(at);
}

#[derive(Clone, Copy, PartialEq)]
enum Visit {
    New,
    /// On the way walked now, so an edge to it goes back.
    Open,
    Done,
}

/// What stands in a column: a step, or a line that passes it by.
enum Slot {
    Step(usize),
    Passing(usize),
}

pub fn lay_out(draft: &GraphDraft) -> Layout {
    let names: Vec<&String> = draft.nodes.keys().collect();
    let index: BTreeMap<&String, usize> = (0..).zip(&names).map(|(i, name)| (*name, i)).collect();
    let ways: Vec<Vec<Way>> = draft.nodes.values().map(ways).collect();
    let mut edges = Vec::new();
    let mut leaving = vec![vec![]; names.len()];
    for (from, ways) in ways.iter().enumerate() {
        for (way, leads) in ways.iter().enumerate() {
            let Some(&to) = leads.to.as_ref().and_then(|to| index.get(to)) else {
                continue;
            };
            leaving[from].push(edges.len());
            edges.push(Edge {
                from,
                way,
                to,
                back: false,
            });
        }
    }

    // The columns: each step one after the last that leads forward to it.
    let mut state = vec![Visit::New; names.len()];
    let mut order = Vec::new();
    let start = index.get(&draft.start).copied();
    // The gateway keeps no graph with a step out of reach.
    for at in start.into_iter().chain(0..names.len()) {
        if state[at] == Visit::New {
            let mut done = Vec::new();
            walk(at, &leaving, &mut edges, &mut state, &mut done);
            done.reverse();
            order.extend(done);
        }
    }
    let mut column = vec![0; names.len()];
    for &at in &order {
        for edge in leaving[at].iter().map(|&edge| &edges[edge]) {
            if !edge.back {
                column[edge.to] = column[edge.to].max(column[at] + 1);
            }
        }
    }

    // Top to bottom in each column, as near as can be to what leads there.
    let columns: usize = column.iter().max().map_or(0, |last| last + 1);
    let mut tops = vec![0.; names.len()];
    // Where each edge is as it leaves the column placed last, and the top a
    // step it leads to there would have beside it.
    let mut at_height = vec![0.; edges.len()];
    let mut beside = vec![0.; edges.len()];
    let mut passed: Vec<Vec<f32>> = vec![vec![]; edges.len()];
    let mut bottom = 0f32;
    for here in 0..columns {
        // Each with how high what leads there leaves, which orders them so
        // that lines cross little, and the top it would have.
        let mut slots: Vec<(f32, f32, Slot)> = Vec::new();
        for &at in order.iter().filter(|&&at| column[at] == here) {
            let leading = (0..edges.len()).filter(|&i| edges[i].to == at && !edges[i].back);
            let (mut height, mut top, mut count) = (0., 0., 0f32);
            for edge in leading {
                height += at_height[edge];
                top += beside[edge];
                count += 1.;
            }
            let count = count.max(1.);
            slots.push((height / count, top / count, Slot::Step(at)));
        }
        for (i, edge) in edges.iter().enumerate() {
            if !edge.back && column[edge.from] < here && column[edge.to] > here {
                slots.push((at_height[i], at_height[i], Slot::Passing(i)));
            }
        }
        slots.sort_by(|(a, ..), (b, ..)| a.total_cmp(b));
        let mut free = 0f32;
        for (_, wanted, slot) in slots {
            let top = wanted.max(free);
            match slot {
                Slot::Step(at) => {
                    tops[at] = top;
                    free = top + height(&ways[at]);
                    bottom = bottom.max(free);
                    free += GAP;
                    for &edge in &leaving[at] {
                        at_height[edge] = top + port(edges[edge].way);
                        beside[edge] = top;
                    }
                }
                Slot::Passing(edge) => {
                    at_height[edge] = top;
                    beside[edge] = top - ENTRY;
                    passed[edge].push(top);
                    bottom = bottom.max(top);
                    free = top + GAP;
                }
            }
        }
    }

    // Room for the lines that go back to turn beside the outer columns.
    let last = columns.saturating_sub(1);
    let around = |turns: &dyn Fn(&Edge) -> bool| match edges.iter().any(|e| e.back && turns(e)) {
        true => GUTTER / 2.,
        false => 0.,
    };
    let (before, after) = (
        around(&|edge| column[edge.to] == 0),
        around(&|edge| column[edge.from] == last),
    );
    let column_left = |column| before + column_left(column);

    let mut lane = 0f32;
    let lines = edges
        .iter()
        .zip(passed)
        .map(|(edge, passed)| {
            let from = column_left(column[edge.from]) + CARD;
            let leaves = (from, tops[edge.from] + port(edge.way));
            let enters = (column_left(column[edge.to]), tops[edge.to] + ENTRY);
            let mut points = vec![leaves];
            if edge.back {
                lane += 1.;
                let below = bottom + lane * LANE;
                // Beside the lines that turn in the middle of the gutter.
                let aside = GUTTER / 4. + (lane - 1.) * 4. % (GUTTER / 4.);
                points.push((from + aside, leaves.1));
                points.push((from + aside, below));
                points.push((enters.0 - aside, below));
                points.push((enters.0 - aside, enters.1));
            } else {
                for (past, height) in (1..).zip(passed) {
                    let left = column_left(column[edge.from] + past);
                    points.push((left, height));
                    points.push((left + CARD, height));
                }
            }
            points.push(enters);
            Line {
                from: names[edge.from].clone(),
                to: names[edge.to].clone(),
                back: edge.back,
                points,
            }
        })
        .collect();
    let steps = names
        .iter()
        .zip(ways)
        .enumerate()
        .map(|(at, (name, ways))| Step {
            name: (*name).clone(),
            ways,
            left: column_left(column[at]),
            top: tops[at],
        })
        .collect();
    Layout {
        steps,
        lines,
        width: column_left(last) + CARD + after,
        height: bottom + if lane > 0. { (lane + 1.) * LANE } else { 0. },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::graphs::{Branch, Condition, Node};

    /// A graph from each step's name and the steps it goes to; one that goes
    /// nowhere finishes.
    fn graph(steps: &[(&str, &[&str])]) -> GraphDraft {
        let nodes = steps.iter().map(|(name, to)| {
            let node = match to.split_last() {
                None => Node::Finish {
                    result: String::new(),
                },
                Some((last, rest)) => Node::Tool {
                    tool: "read_file".to_owned(),
                    arguments: Default::default(),
                    captures: vec![],
                    branches: rest
                        .iter()
                        .map(|to| Branch {
                            when: vec![Condition::Succeeded],
                            to: (*to).to_owned(),
                        })
                        .collect(),
                    otherwise: Some((*last).to_owned()),
                },
            };
            ((*name).to_owned(), node)
        });
        GraphDraft {
            name: "graph".to_owned(),
            description: String::new(),
            inputs: vec![],
            start: steps[0].0.to_owned(),
            nodes: nodes.collect(),
        }
    }

    fn step<'a>(layout: &'a Layout, name: &str) -> &'a Step {
        let mut steps = layout.steps.iter();
        steps.find(|step| step.name == name).unwrap()
    }

    #[test]
    fn steps_stand_after_everything_that_leads_to_them() {
        // `z` is reached at once and also the long way round.
        let layout = lay_out(&graph(&[
            ("a", &["z", "b"]),
            ("b", &["c"]),
            ("c", &["z", "b"]),
            ("z", &[]),
        ]));
        let left = |name| step(&layout, name).left;
        assert!(left("a") < left("b") && left("b") < left("c") && left("c") < left("z"));
        let back: Vec<_> = layout.lines.iter().filter(|line| line.back).collect();
        assert_eq!(back.len(), 1);
        assert_eq!((back[0].from.as_str(), back[0].to.as_str()), ("c", "b"));
        assert_eq!(layout.width, left("z") + CARD);
    }

    #[test]
    fn nothing_covers_anything_else() {
        let layout = lay_out(&graph(&[
            ("a", &["b", "c", "d", "end"]),
            ("b", &["b", "end"]),
            ("c", &["e", "a"]),
            ("d", &["e"]),
            ("e", &["end"]),
            ("end", &[]),
        ]));
        for (i, a) in layout.steps.iter().enumerate() {
            assert!(a.top >= 0. && a.top + a.height() <= layout.height);
            assert!(a.left >= 0. && a.left + CARD <= layout.width);
            for b in &layout.steps[i + 1..] {
                let apart =
                    a.left != b.left || a.top + a.height() <= b.top || b.top + b.height() <= a.top;
                assert!(apart, "{} covers {}", a.name, b.name);
            }
        }
        // A line that passes a column passes between its steps.
        for line in &layout.lines {
            let within = |&(x, y): &(f32, f32)| {
                (0. ..=layout.width).contains(&x) && (0. ..=layout.height).contains(&y)
            };
            assert!(line.points.iter().all(within));
            for ends in line.points.windows(2) {
                let [(left, y), (right, to)] = ends else {
                    continue;
                };
                if right - left < CARD || y != to {
                    continue;
                }
                for step in layout.steps.iter().filter(|step| step.left == *left) {
                    let hidden = *y > step.top && *y < step.top + step.height();
                    assert!(
                        !hidden,
                        "{} to {} runs into {}",
                        line.from, line.to, step.name
                    );
                }
            }
        }
    }

    #[test]
    fn a_straight_procedure_stands_in_a_row() {
        let layout = lay_out(&graph(&[("a", &["b"]), ("b", &["c"]), ("c", &[])]));
        assert!(layout.steps.iter().all(|step| step.top == 0.));
        assert!(layout.lines.iter().all(|line| line.points.len() == 2));
    }
}
