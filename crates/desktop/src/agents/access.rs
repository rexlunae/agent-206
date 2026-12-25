//! What an agent may do on a project, and within which limits: its staffing
//! there. Nothing is granted until it is ticked.
use crate::forms::{self, Form, Saving};
use crate::limits::{self, Limits};
use crate::pages::Shell;
use crate::ui::{self, Tone};
use a206_core::{Agent, Capability, Command, Id, Snapshot, Staffing};
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, SharedString, Window, div};
use std::collections::BTreeSet;

/// The projects `agent` works on by name, with its staffing on each.
pub fn projects(agent: &str, snapshot: &Snapshot) -> Vec<(SharedString, Staffing)> {
    snapshot
        .staffing
        .iter()
        .filter(|staffing| staffing.agent == agent)
        .map(|staffing| {
            let project = snapshot.projects.iter().find(|p| p.id == staffing.project);
            let name = project.map_or_else(
                || SharedString::from(staffing.project.to_string()),
                |project| project.name.clone().into(),
            );
            (name, staffing.clone())
        })
        .collect()
}

/// Open the form on `staffing`, or on a new project for `agent`.
pub fn open(
    shell: &Shell,
    agent: &Agent,
    staffing: Option<Staffing>,
    window: &mut Window,
    cx: &mut App,
) {
    let snapshot = shell.gateway.read(cx).snapshot.clone();
    let works_on = projects(agent.id(), &snapshot);
    let name = |id: Id| {
        works_on
            .iter()
            .find(|(_, s)| s.project == id)
            .map(|(name, _)| name.clone())
    };
    let agent_name = &agent.definition.name;
    let heading = match &staffing {
        Some(staffing) => format!(
            "{agent_name} on {}",
            name(staffing.project).unwrap_or_default()
        ),
        None => format!("Add {agent_name} to a project"),
    };
    let free: Vec<(Id, SharedString)> = snapshot
        .projects
        .iter()
        .filter(|project| name(project.id).is_none())
        .map(|project| (project.id, project.name.clone().into()))
        .collect();
    let Some(project) = staffing
        .as_ref()
        .map(|staffing| staffing.project)
        .or_else(|| free.first().map(|(id, _)| *id))
    else {
        return;
    };
    let ceiling: Vec<Capability> = agent
        .ceiling()
        .into_iter()
        .filter(|capability| capability.toward_project())
        .collect();
    let budget = staffing.as_ref().map(|s| s.budget).unwrap_or_default();
    let daily = staffing.as_ref().and_then(|s| s.daily_tokens);
    let form = cx.new(|cx| AccessForm {
        shell: shell.clone(),
        agent: agent.id().to_owned(),
        project,
        free,
        ceiling,
        // What acts beyond the project is granted on the agent: an older
        // record's grant of it counts for nothing and goes with this change.
        granted: staffing
            .iter()
            .flat_map(|staffing| &staffing.capabilities)
            .copied()
            .filter(|capability| capability.toward_project())
            .collect(),
        lead: staffing.as_ref().is_some_and(|staffing| staffing.default),
        limits: Limits::new(budget, window, cx),
        daily: forms::line(limits::written(daily), "No limit", window, cx),
        staffing,
        saving: Saving::default(),
    });
    forms::open(heading, 560., form, window, cx);
}

struct AccessForm {
    shell: Shell,
    agent: String,
    project: Id,
    /// The projects it does not work on yet.
    free: Vec<(Id, SharedString)>,
    /// What it could be granted on a project.
    ceiling: Vec<Capability>,
    granted: BTreeSet<Capability>,
    /// Whether it is, or becomes, the project's default agent.
    lead: bool,
    limits: Limits,
    daily: Entity<InputState>,
    /// The record edited, as it was when this opened.
    staffing: Option<Staffing>,
    saving: Saving,
}

/// A limit as typed: nothing means no limit.
fn limit(typed: &str) -> Result<Option<u64>, std::num::ParseIntError> {
    if typed.is_empty() {
        return Ok(None);
    }
    typed.parse().map(Some)
}

impl AccessForm {
    /// The record the form makes, unless a limit is not a number.
    fn staffing(&self, cx: &App) -> Option<Staffing> {
        Some(Staffing {
            agent: self.agent.clone(),
            project: self.project,
            capabilities: self.granted.clone(),
            tool_permissions: self
                .staffing
                .as_ref()
                .map(|staffing| staffing.tool_permissions.clone())
                .unwrap_or_default(),
            budget: self.limits.read(cx)?,
            daily_tokens: limit(&forms::written(&self.daily, cx)).ok()?,
            default: self.lead,
        })
    }
}

impl Form for AccessForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([(self.staffing(cx).is_some(), limits::NEEDED)])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(staffing) = self.staffing(cx) else {
            return;
        };
        let command = Command::SetStaffing {
            staffing,
            expected: self.staffing.clone(),
        };
        let gateway = self.shell.gateway.clone();
        forms::save(
            self,
            &gateway,
            "Saving the agent’s access",
            command,
            window,
            cx,
            |_, _, _| {},
        );
    }
}

impl Render for AccessForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let project = self.staffing.is_none().then(|| {
            let this = this.clone();
            let choice = ui::choice(
                "Project",
                &self.project,
                self.free.clone(),
                move |project, _, cx| {
                    this.update(cx, |form, cx| {
                        form.project = project;
                        cx.notify();
                    })
                    .ok();
                },
            );
            forms::beside(vec![("Project", choice)], cx)
        });
        let may = if self.ceiling.is_empty() {
            ui::muted("Its own access leaves nothing to grant here.", cx).into_any_element()
        } else {
            let this = this.clone();
            ui::checks(
                "may",
                self.ceiling.iter().map(|c| (*c, c.label())),
                &self.granted,
                move |capability, on, _, cx| {
                    this.update(cx, |form, cx| {
                        capability.toggle_in(&mut form.granted, on);
                        cx.notify();
                    })
                    .ok();
                },
            )
        };
        let was_lead = self.staffing.as_ref().is_some_and(|s| s.default);
        // The default moves only by making another agent the default.
        let lead = if was_lead {
            div()
                .flex()
                .child(ui::chip("Default agent", Tone::Success, cx))
                .into_any_element()
        } else {
            ui::check(
                "Make it the project’s default agent",
                self.lead,
                move |lead, _, cx| {
                    let lead = *lead;
                    this.update(cx, |form, cx| {
                        form.lead = lead;
                        cx.notify();
                    })
                    .ok();
                },
            )
        };
        let daily = forms::line_field("Tokens a day", None, &self.daily, cx);
        let limits = self.limits.row(cx).child(daily.flex_1().min_w_0());
        let verb = if self.staffing.is_some() {
            "Save"
        } else {
            "Add to project"
        };
        forms::fields()
            .children(project)
            .child(forms::field("What it may do here", None, may, cx))
            .child(limits)
            .child(ui::small(
                "Once it used its tokens for the day, it starts no more runs here until tomorrow.",
                cx,
            ))
            .child(lead)
            .child(forms::footer(self, verb, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_a_number_or_nothing() {
        assert_eq!(limit(""), Ok(None));
        assert_eq!(limit("5000"), Ok(Some(5000)));
        assert!(limit("lots").is_err());
        assert!(limit("-1").is_err());
    }
}
