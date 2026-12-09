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
pub(crate) struct Tasks {
    pub(crate) open: Signal<Option<Task>>,
    /// Counts openings, so one opening can be told from a later one of the
    /// same task.
    openings: Signal<u64>,
}

/// One opening of a task dialog.
pub(crate) type Opening = (Task, u64);

impl Tasks {
    pub(crate) fn new() -> Self {
        Self {
            open: Signal::new(None),
            openings: Signal::new(0),
        }
    }
    /// The shell's tasks, when the calling component is inside it. A hook.
    pub(crate) fn listener() -> Option<Self> {
        try_use_context::<Self>()
    }
    /// The opening shown now, read without subscribing.
    pub(crate) fn current(self) -> Option<Opening> {
        let task = (*self.open.peek())?;
        Some((task, *self.openings.peek()))
    }
    /// Opens `task` directly, incrementing the opening counter. Callers inside
    /// `Shell` should go through [`Self::open`] so sibling overlays close too.
    pub(crate) fn open_direct(mut self, task: Task) {
        *self.openings.write() += 1;
        self.open.set(Some(task));
    }
    pub(crate) fn open(self, task: Task) {
        if let Some(overlays) = try_consume_context::<crate::overlays::Overlays>() {
            overlays.open_task(task);
        } else {
            self.open_direct(task);
        }
    }
    pub(crate) fn close(mut self) {
        self.open.set(None);
    }
}

/// Whether a command sent while `sent_from` was open may move to another
/// page once it is answered, with `now` open. Moving closes the open task,
/// so only the opening that sent the command, or none, gives way.
pub(crate) fn may_leave(sent_from: Option<Opening>, now: Option<Opening>) -> bool {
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
    let tasks = use_context::<Tasks>();
    let mut open = tasks.open;
    let state = use_context::<State>();
    let needs_setup = crate::use_snapshot(crate::welcome::needs_setup);
    let overlays = crate::overlays::Overlays::listener();
    // Once per run: closing it means "not now", and the workspace's own
    // banner and the palette reach it again.
    let mut offered = use_signal(|| false);
    use_effect(move || {
        // Read here, so the first snapshot and a gateway coming up wake it.
        let ready = (state.loaded)() && (state.connected)();
        if ready && needs_setup() && !*offered.peek() {
            offered.set(true);
            let another_open = overlays.is_some_and(|o| o.any_modal_open());
            if open.peek().is_none() && !another_open {
                tasks.open(Task::GetStarted);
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
    let close = move |_| tasks.close();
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
    fn only_the_opening_that_sent_a_command_gives_way() {
        let setup = Some((Task::GetStarted, 1));
        // Nothing open: the new conversation opens.
        assert!(may_leave(None, None));
        // Get started sent it and is still open: it gives way, as before.
        assert!(may_leave(setup, setup));
        // The sender closed itself meanwhile: nothing is in the way.
        assert!(may_leave(setup, None));
        // Import opened while the command was out: it stays.
        assert!(!may_leave(None, Some((Task::Import, 1))));
        assert!(!may_leave(setup, Some((Task::Import, 2))));
        // Get started closed and opened again meanwhile: the new opening stays.
        assert!(!may_leave(setup, Some((Task::GetStarted, 2))));
    }
}
