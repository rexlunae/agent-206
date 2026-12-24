//! Activity: what happened on the gateway, newest first, from its journal.
use super::Shell;
use crate::gateway::{self, Fresh};
use crate::ui::{self, Colors, Shades as _, Tone};
use a206_core::journal::Journal;
use a206_core::words::{ago, event_words};
use a206_core::{
    ActivityPage, Command, ErrorReport, Event, EventKind, MAX_ACTIVITY, Reply, RunState,
};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClickEvent, Context, SharedString, Window, div};

pub struct Activity {
    shell: Shell,
    /// The newest page, until it joins the journal.
    newest: Fresh<ActivityPage>,
    /// `None` until the first page came.
    journal: Option<Journal>,
    /// Whether older events are being read, and why that last failed.
    reading_older: bool,
    failure: Option<ErrorReport>,
}

fn page(reply: Reply) -> Result<ActivityPage, ErrorReport> {
    match reply {
        Reply::Activity(page) => Ok(page),
        _ => Err(gateway::unexpected("activity")),
    }
}

impl Activity {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            newest: Fresh::default(),
            journal: None,
            reading_older: false,
            failure: None,
        }
    }

    fn read_older(&mut self, cx: &mut Context<Self>) {
        let Some(before) = self.journal.as_ref().and_then(Journal::bottom) else {
            return;
        };
        if std::mem::replace(&mut self.reading_older, true) {
            return;
        }
        let command = Command::Activity {
            before: Some(before),
            limit: MAX_ACTIVITY,
        };
        let gateway = self.shell.gateway.clone();
        gateway::read(&gateway, command, cx, move |this, result, _| {
            this.reading_older = false;
            match result.and_then(page) {
                Ok(page) => {
                    this.failure = None;
                    if let Some(journal) = &mut this.journal {
                        journal.extend(before, page);
                    }
                }
                Err(report) => this.failure = Some(report),
            }
        });
        cx.notify();
    }

    fn row(&self, event: &Event, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let words = event_words(&event.kind, snapshot);
        let place = words
            .place
            .filter(|(place, id)| Shell::can_show(*place, id.as_deref()));
        let (icon, tone) = look(&event.kind);
        ui::row(format!("activity-{}", event.sequence), cx)
            .child(
                Icon::new(
                    SharedString::from(format!("activity-icon-{}", event.sequence)),
                    icon,
                )
                .size(IconSize::Sm)
                .color(tone.text(&c))
                .decorative(),
            )
            .child(ui::clipped(words.text))
            .child(ui::small(ago(now, event.at), cx).flex_none())
            .when_some(place, |row, (place, id)| {
                row.cursor_pointer().on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        this.shell.show(place, id.as_deref(), window, cx);
                    },
                ))
            })
            .into_any_element()
    }
}

/// An event's icon and color: red for what failed, yellow for what waited on
/// the user, green for what was finished or settled.
fn look(kind: &EventKind) -> (IconName, Tone) {
    match kind {
        EventKind::ThreadChanged { .. } => (IconName::Sparkles, Tone::Neutral),
        EventKind::ThreadCreated { .. } => (IconName::Plus, Tone::Accent),
        EventKind::ExtensionChanged { .. } => (IconName::Sparkles, Tone::Accent),
        EventKind::ThreadRenamed { .. } => (IconName::Edit, Tone::Neutral),
        EventKind::ThreadDeleted { .. } => (IconName::Trash, Tone::Neutral),
        EventKind::RunEnded { state, .. } => match state {
            RunState::Failed => (IconName::Error, Tone::Danger),
            RunState::Cancelled => (IconName::Close, Tone::Neutral),
            RunState::Complete => (IconName::Check, Tone::Success),
            RunState::Idle | RunState::Running | RunState::Cancelling => {
                (IconName::Info, Tone::Info)
            }
        },
        EventKind::BackendActivity { .. }
        | EventKind::JoshuaChanged { .. }
        | EventKind::JoshuaRemoved { .. } => (IconName::Terminal, Tone::Neutral),
        EventKind::ApprovalRequested { .. } => (IconName::Bell, Tone::Warning),
        EventKind::PromptRequested { .. } | EventKind::AppRequested { .. } => {
            (IconName::Help, Tone::Warning)
        }
        EventKind::ApprovalResolved { .. }
        | EventKind::PromptResolved { .. }
        | EventKind::AppRequestSettled { .. } => (IconName::Check, Tone::Success),
        EventKind::GoalChanged { .. } | EventKind::WorkItemChanged { .. } => {
            (IconName::Edit, Tone::Accent)
        }
        EventKind::CatalogChanged { .. } => (IconName::Refresh, Tone::Neutral),
        EventKind::DownloadChanged(_) => (IconName::Download, Tone::Info),
        EventKind::SettingsChanged => (IconName::Settings, Tone::Neutral),
        EventKind::ProjectChanged { .. } => (IconName::Folder, Tone::Accent),
        EventKind::MessengerChanged { .. } => (IconName::Mail, Tone::Neutral),
        EventKind::McpServerChanged { .. } => (IconName::Code, Tone::Neutral),
        EventKind::JobChanged { .. } => (IconName::Calendar, Tone::Neutral),
        EventKind::GraphChanged { .. } => (IconName::GitBranch, Tone::Neutral),
    }
}

impl Render for Activity {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.newest,
            |_| Command::Activity {
                before: None,
                limit: MAX_ACTIVITY,
            },
            page,
            cx,
        );
        if let Some(page) = self.newest.value.take() {
            self.journal.get_or_insert_default().refresh(page);
        }
        let failure = self.newest.failure.clone().or_else(|| self.failure.clone());
        let mut body = div().flex().flex_col().gap_3();
        if let Some(report) = &failure {
            body = body.child(ui::problem("Activity was not read", report, cx));
        }
        let journal = self.journal.clone();
        body = match journal {
            None if failure.is_some() => body,
            None => body.child(ui::muted("Reading activity…", cx)),
            Some(journal) if journal.events.is_empty() => body.child(
                EmptyState::new("activity-empty", "Nothing has happened yet").icon(IconName::Clock),
            ),
            Some(journal) => {
                let now = ui::now();
                let rows: Vec<_> = journal
                    .events
                    .iter()
                    .map(|event| self.row(event, now, cx))
                    .collect();
                body.child(div().flex().flex_col().children(rows))
                    .when(journal.more, |body| {
                        body.child(div().flex().child(ui::button(
                            "activity",
                            "Show older",
                            ButtonVariant::Secondary,
                            !self.reading_older,
                            cx.listener(|this, _, _, cx| this.read_older(cx)),
                        )))
                    })
            }
        };
        ui::page(
            "activity-page",
            IconName::Clock,
            "Activity",
            div(),
            body,
            cx,
        )
    }
}
