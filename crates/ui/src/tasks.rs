//! Occasional tasks, first-run setup and importing settings, are dialogs over
//! the page they were opened from, not pages in a menu. The shell shows the
//! one that is open; a page opens one where it applies, and setup opens
//! itself once a gateway answers and still needs setting up.
use crate::{State, route::Route};
use fc_dioxus::prelude::*;

/// A task that opens as a dialog.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Task {
    GetStarted,
    Import,
}

/// The task dialog open over the workspace, if any. The shell provides it.
#[derive(Clone, Copy)]
pub(crate) struct Tasks(pub(crate) Signal<Option<Task>>);
impl Tasks {
    /// The shell's tasks, when the calling component is inside it. A hook.
    pub(crate) fn listener() -> Option<Self> {
        try_use_context::<Self>()
    }
    /// The task dialog open now, read without subscribing.
    pub(crate) fn current(self) -> Option<Task> {
        *self.0.peek()
    }
    /// Whether a task dialog is open now. Read without subscribing.
    pub(crate) fn is_open(self) -> bool {
        self.current().is_some()
    }
    pub(crate) fn open(mut self, task: Task) {
        self.0.set(Some(task));
    }
}

/// Whether a command sent while `sent_from` was open may move to another
/// page once it is answered, with `now` open. Moving closes the open task,
/// so only one that sent the command, or none, gives way.
pub(crate) fn may_leave(sent_from: Option<Task>, now: Option<Task>) -> bool {
    now.is_none() || now == sent_from
}

/// Opens `task` from a button: does nothing outside the shell.
pub(crate) fn open(tasks: Option<Tasks>, task: Task) {
    if let Some(tasks) = tasks {
        tasks.open(task);
    }
}

/// The open task's dialog, and setup opening itself when it is needed.
#[component]
pub(crate) fn TaskDialog() -> Element {
    let Tasks(mut open) = use_context::<Tasks>();
    let state = use_context::<State>();
    let needs_setup = crate::use_snapshot(crate::welcome::needs_setup);
    // Once per run: closing it means "not now", and the workspace's own
    // banner and the palette reach it again.
    let mut offered = use_signal(|| false);
    use_effect(move || {
        // Read here, so the first snapshot and a gateway coming up wake it.
        let ready = (state.loaded)() && (state.connected)();
        if ready && needs_setup() && !*offered.peek() {
            offered.set(true);
            if open.peek().is_none() {
                open.set(Some(Task::GetStarted));
            }
        }
    });
    // Navigation from outside a task dialog closes it. Each task records the
    // page it opened over, so a task opened by moving to its page (an old
    // address) replaces the one before instead of being closed with it.
    let route = use_route::<Route>();
    let mut opened_at = use_signal(|| None::<(Task, Route)>);
    use_effect(use_reactive!(|route| {
        let recorded = opened_at.peek().clone();
        match (open(), recorded) {
            (Some(task), Some((at_task, at))) if at_task == task && at != route => {
                open.set(None);
                opened_at.set(None);
            }
            (Some(task), Some((at_task, _))) if at_task != task => {
                opened_at.set(Some((task, route)));
            }
            (Some(task), None) => opened_at.set(Some((task, route))),
            (None, Some(_)) => opened_at.set(None),
            _ => {}
        }
    }));
    let close = move |_| open.set(None);
    match open() {
        Some(Task::GetStarted) => rsx! { crate::welcome::GetStartedDialog { onclose: close } },
        Some(Task::Import) => rsx! { crate::imports::ImportDialog { onclose: close } },
        None => rsx! {},
    }
}

/// An old address of a task: opens the task over `over`, which takes its
/// place in history.
#[component]
pub(crate) fn OpenOver(task: Task, over: Route) -> Element {
    let tasks = Tasks::listener();
    let navigator = use_navigator();
    use_hook(move || {
        open(tasks, task);
        navigator.replace(over);
    });
    rsx! {}
}

#[cfg(test)]
mod tests {
    use super::{Task, may_leave};

    #[test]
    fn only_a_task_opened_meanwhile_holds_the_page() {
        // Nothing open: the new conversation opens.
        assert!(may_leave(None, None));
        // Get started sent it and is still open: it gives way, as before.
        assert!(may_leave(Some(Task::GetStarted), Some(Task::GetStarted)));
        // The sender closed itself meanwhile: nothing is in the way.
        assert!(may_leave(Some(Task::GetStarted), None));
        // Import opened while the command was out: it stays.
        assert!(!may_leave(None, Some(Task::Import)));
        assert!(!may_leave(Some(Task::GetStarted), Some(Task::Import)));
    }
}
