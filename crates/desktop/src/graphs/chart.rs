//! A decision graph drawn: a card for each step with the ways it goes on,
//! and a line from each way to the step it leads to.
use super::layout::{CARD, HEAD, Layout, Line, ROW, Step};
use crate::ui::{Colors, Pressable as _};
use a206_core::graphs::{GraphDraft, Node};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Background, Bounds, ClickEvent, FontWeight, Hsla, PathBuilder, Pixels, Point,
    SharedString, Window, canvas, div, point, px,
};
use std::rc::Rc;

/// Hears the name of the step that was clicked.
type OnPick = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// How round the lines turn.
const TURN: f32 = 6.;
/// The head of a line where it enters a step.
const HEAD_LONG: f32 = 7.;
const HEAD_WIDE: f32 = 4.;

/// What a step does, in a line under its name.
pub fn does(node: &Node) -> String {
    match node {
        Node::Tool { tool, .. } => format!("Runs {tool}"),
        Node::Finish { result } if result.is_empty() => "Finishes".to_owned(),
        Node::Finish { result } => format!("Finishes: {result}"),
        Node::HandBack { note } => format!("Back to the model: {note}"),
    }
}

/// Whether a run that took `path` went along `line`.
fn taken(line: &Line, path: &[String]) -> bool {
    path.windows(2)
        .any(|pair| pair[0] == line.from && pair[1] == line.to)
}

/// Draw `line` within a chart whose corner is `origin`.
fn paint(line: &Line, color: Hsla, wide: f32, origin: Point<Pixels>, window: &mut Window) {
    let at = |(x, y): (f32, f32)| point(origin.x + px(x), origin.y + px(y));
    let Some((&first, rest)) = line.points.split_first() else {
        return;
    };
    let Some(&end) = rest.last() else {
        return;
    };
    let mut path = PathBuilder::stroke(px(wide));
    if line.back {
        path = path.dash_array(&[px(5.), px(4.)]);
    }
    path.move_to(at(first));
    if line.back {
        // Along the corners, each a little rounded.
        for ends in line.points.windows(3) {
            let [before, corner, after] = [ends[0], ends[1], ends[2]];
            let toward = |(x, y): (f32, f32)| {
                let (dx, dy) = (x - corner.0, y - corner.1);
                let turn = TURN.min(dx.abs().max(dy.abs()) / 2.);
                let step = |d: f32| if d == 0. { 0. } else { d.signum() * turn };
                (corner.0 + step(dx), corner.1 + step(dy))
            };
            path.line_to(at(toward(before)));
            path.curve_to(at(toward(after)), at(corner));
        }
        path.line_to(at(end));
    } else {
        let mut from = first;
        for &to in rest {
            if from.1 == to.1 {
                path.line_to(at(to));
            } else {
                let middle = (from.0 + to.0) / 2.;
                path.cubic_bezier_to(at(to), at((middle, from.1)), at((middle, to.1)));
            }
            from = to;
        }
    }
    // A chart without a line is still a chart: its steps name each other.
    if let Ok(path) = path.build() {
        window.paint_path(path, Background::from(color));
    }
    let mut head = PathBuilder::fill();
    head.move_to(at(end));
    head.line_to(at((end.0 - HEAD_LONG, end.1 - HEAD_WIDE)));
    head.line_to(at((end.0 - HEAD_LONG, end.1 + HEAD_WIDE)));
    head.close();
    if let Ok(head) = head.build() {
        window.paint_path(head, Background::from(color));
    }
}

fn card(
    step: &Step,
    draft: &GraphDraft,
    chosen: bool,
    path: Option<&[String]>,
    on_pick: OnPick,
    cx: &App,
) -> AnyElement {
    let c = Colors::of(cx);
    let name = step.name.clone();
    let selector = format!("step:{name}");
    let passed = path.is_some_and(|path| path.contains(&name));
    let node = draft.nodes.get(&name);
    let color = match node {
        Some(Node::Finish { .. }) => c.success,
        Some(Node::HandBack { .. }) => c.warning,
        _ => c.accent,
    };
    let line = |text: String| {
        div()
            .h(px(ROW))
            .flex()
            .items_center()
            .child(div().truncate().child(text))
    };
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .absolute()
        .left(px(step.left))
        .top(px(step.top))
        .w(px(CARD))
        .h(px(step.height()))
        .rounded_md()
        .border_1()
        .border_color(if chosen || passed { c.accent } else { c.border })
        .bg(if chosen { c.accent_subtle } else { c.surface })
        // Not on the way of the run shown.
        .when(path.is_some() && !passed, |card| card.opacity(0.55))
        .overflow_hidden()
        .pressable(cx)
        .on_click(move |_: &ClickEvent, window, cx| on_pick(&name, window, cx))
        .child(
            div()
                .h(px(HEAD - 1.))
                .px_2p5()
                .flex()
                .flex_col()
                .justify_center()
                .border_l_4()
                .border_color(color)
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.text)
                        .child(step.name.clone()),
                )
                .children(node.map(|node| {
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(c.muted)
                        .child(does(node))
                })),
        )
        .child(
            div()
                .px_2p5()
                .text_xs()
                .text_color(c.muted)
                .children(step.ways.iter().map(|way| {
                    line(match way.to {
                        Some(_) => way.when.clone(),
                        None => format!("{}: back to the model", way.when),
                    })
                })),
        )
        .into_any_element()
}

/// `draft` as `layout` has it, with the step `chosen` and the way a run took
/// marked. `on_pick` hears which step was clicked.
pub fn chart(
    draft: &GraphDraft,
    layout: Rc<Layout>,
    chosen: Option<&str>,
    path: Option<&[String]>,
    on_pick: impl Fn(&str, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let c = Colors::of(cx);
    let on_pick: OnPick = Rc::new(on_pick);
    let cards: Vec<AnyElement> = layout
        .steps
        .iter()
        .map(|step| {
            let chosen = chosen == Some(step.name.as_str());
            card(step, draft, chosen, path, on_pick.clone(), cx)
        })
        .collect();
    let went = path.map(<[String]>::to_vec);
    let (width, height) = (px(layout.width), px(layout.height));
    let (plain, along) = (c.muted.opacity(0.7), c.accent);
    let lines = canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, (), window, _| {
            let went = |line: &&Line| went.as_ref().is_some_and(|path| taken(line, path));
            // Those a run took lie on top.
            for line in layout.lines.iter().filter(|line| !went(line)) {
                paint(line, plain, 1.25, bounds.origin, window);
            }
            for line in layout.lines.iter().filter(went) {
                paint(line, along, 2., bounds.origin, window);
            }
        },
    )
    .absolute()
    .size_full();
    div()
        .relative()
        .flex_none()
        .w(width)
        .h(height)
        .child(lines)
        .children(cards)
        .into_any_element()
}
