//! Default focus and default actions (spec GW-013 – GW-016): a dialog opens
//! with focus in its first field, Enter in a one-line field runs the dialog's
//! default action, and Escape cancels it. The behavior is one script per window,
//! `keyboard.js`, so every dialog has it without opting in, including ones
//! added later; a dialog names an action other than its only primary button
//! with `"data-a206-default-action": "true"`, and a field that handles Enter
//! itself sits in an element with `"data-a206-enter": "own"`.
use dioxus::prelude::*;

/// The window script that gives dialogs their default focus and action.
pub(crate) const SCRIPT: &str = include_str!("keyboard.js");

/// Install the script in this window once it has a document. Renderers
/// without one (the terminal, server rendering) have nothing to install into.
pub(crate) fn use_defaults() {
    use_effect(|| {
        // Running the script returns nothing to wait for; a renderer with no
        // script host refuses it, and has no dialogs to give focus to either.
        let _installed = document::eval(SCRIPT);
    });
}
