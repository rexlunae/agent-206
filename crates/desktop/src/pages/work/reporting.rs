//! Who works under whom: the coordinator's conversation and every one
//! delegated beneath it.
use super::Work;
use crate::places::Place;
use crate::ui::{self, Colors, Pressable as _, Shades as _, Tone};
use a206_core::operations::roster;
use a206_core::teams::TeamRole;
use a206_core::{Id, Project, Snapshot, Thread};
use future_css_gpui::IconName;
use future_css_gpui::components::{EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClickEvent, Context, FontWeight, SharedString, div, px};

/// `roster` with how deep each conversation is under `manager`, each after
/// the one it reports to.
fn tree<'a>(roster: &[&'a Thread], manager: Id) -> Vec<(&'a Thread, usize)> {
    let mut rows = vec![];
    let mut next: Vec<(Id, usize)> = vec![(manager, 0)];
    while let Some((id, depth)) = next.pop() {
        // A ring of parents ends where it began.
        if rows
            .iter()
            .any(|(thread, _): &(&Thread, _)| thread.id == id)
        {
            continue;
        }
        if let Some(thread) = roster.iter().find(|thread| thread.id == id) {
            rows.push((*thread, depth));
            let below = roster.iter().rev().filter(|t| t.parent == Some(id));
            next.extend(below.map(|thread| (thread.id, depth + 1)));
        }
    }
    rows
}

impl Work {
    pub(super) fn reporting(
        &self,
        snapshot: &Snapshot,
        project: &Project,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = Colors::of(cx);
        let roster = roster(&snapshot.threads, project);
        let rows = tree(&roster, project.manager);
        if rows.is_empty() {
            return div()
                .p_5()
                .child(
                    EmptyState::new("reporting-empty", "The coordinator’s conversation is gone")
                        .icon(IconName::User),
                )
                .into_any_element();
        }
        let mut column = div().flex().flex_col().gap_0p5();
        for (thread, depth) in rows {
            let id = thread.id;
            let (icon, tone, state) = crate::chat::state_of(thread);
            let indent = px(24. * f32::from(u8::try_from(depth.min(8)).unwrap_or(8)));
            let agent = thread.works_as.as_ref().or(thread.agent.as_ref());
            let role = match agent {
                Some(agent) => Some(agent.name.clone()),
                None => thread.profile.as_ref().map(|profile| profile.name.clone()),
            };
            let team = thread.team.as_ref().map(|team| match team.role {
                TeamRole::Coordinator => format!("{} · leads", team.name),
                TeamRole::Member => team.name.clone(),
            });
            column = column.child(
                ui::row(format!("reporting-{id}"), cx)
                    .pressable(cx)
                    .pl(px(8.) + indent)
                    .child(
                        Icon::new(SharedString::from(format!("reporting-icon-{id}")), icon)
                            .size(IconSize::Sm)
                            .color(tone.text(&c))
                            .decorative(),
                    )
                    .child(
                        ui::clipped(thread.title.clone())
                            .when(depth == 0, |title| title.font_weight(FontWeight::SEMIBOLD)),
                    )
                    .when(depth == 0, |row| {
                        row.child(ui::chip("Coordinator", Tone::Accent, cx))
                    })
                    .children(role.map(|role| ui::chip(role, Tone::Info, cx)))
                    .children(team.map(|team| ui::chip(team, Tone::Neutral, cx)))
                    .child(ui::status_pill(state, tone, cx))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.shell.go(Place::Chat(Some(id)), window, cx);
                    })),
            );
        }
        div()
            .id("reporting-tree")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_5()
            .pb_5()
            .child(column)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Mode;

    #[test]
    fn each_conversation_follows_the_one_it_reports_to() {
        let thread = |parent| {
            let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Code);
            thread.parent = parent;
            thread
        };
        let top = thread(None);
        let first = thread(Some(top.id));
        let second = thread(Some(top.id));
        let below = thread(Some(first.id));
        let stray = thread(Some(Id::new_v4()));
        let all = [&stray, &below, &second, &top, &first];
        let rows: Vec<_> = tree(&all, top.id)
            .into_iter()
            .map(|(thread, depth)| (thread.id, depth))
            .collect();
        assert_eq!(rows.len(), 4, "a stray has no place in the tree");
        assert_eq!(rows[0], (top.id, 0));
        let at = |id| rows.iter().position(|(row, _)| *row == id).unwrap();
        assert_eq!(at(below.id), at(first.id) + 1);
        assert_eq!(rows[at(below.id)].1, 2);
        assert_eq!(rows[at(second.id)].1, 1);
    }
}
