//! Dialogs. All of them open here, so that the keyboard starts in the first
//! field of each without the dialog asking for it.
use gpui_kit::component::WindowExt;
use gpui_kit::component::dialog::Dialog;
use gpui_kit::prelude::*;
use gpui_kit::{App, FocusHandle, Window, canvas, div};
use std::cell::Cell;
use std::rc::Rc;

/// The key context of a labelled control.
pub const FIELD: &str = "Field";
/// The key context of the button that does what a dialog is for.
pub const DEFAULT: &str = "DefaultAction";
/// The key context of where the focus rests until a dialog has a field.
const REST: &str = "Rest";
/// Key contexts a dialog and a text field have of their own.
const DIALOG: &str = "Dialog";
const TEXT: &str = "Input";
/// More controls than any dialog has.
const MAX_STOPS: usize = 500;

/// Open the dialog that `build` draws. Once it is there the focus goes to its
/// first field, else to its default action, else it rests on nothing in
/// particular, where Enter runs the dialog's `on_ok`. A focus the caller sets
/// afterwards stays.
pub fn open(
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
) {
    let rest = cx.focus_handle();
    let shown = rest.clone();
    let fresh = Rc::new(Cell::new(true));
    #[expect(clippy::disallowed_methods, reason = "the one place that may")]
    window.open_dialog(cx, move |dialog, window, cx| {
        let (rest, fresh) = (shown.clone(), fresh.clone());
        let drawn = canvas(
            |_, _, _| (),
            move |_, (), window, cx| {
                if fresh.replace(false) {
                    // The controls are there once this frame is.
                    window.defer(cx, move |window, cx| start(&rest, window, cx));
                }
            },
        );
        let first = div()
            .key_context(REST)
            .track_focus(&shown)
            .absolute()
            .size_0()
            .child(drawn);
        // A click beside it throws nothing away that was written in it.
        build(dialog.child(first).overlay_closable(false), window, cx)
    });
    rest.focus(window, cx);
}

/// Start the keyboard again in a dialog that had to read what it shows, now
/// that it draws it. A focus the user moved meanwhile stays.
pub fn filled(window: &Window, cx: &mut App) {
    window.defer(cx, |window, cx| {
        if within(REST, window)
            && let Some(rest) = window.focused(cx)
        {
            start(&rest, window, cx);
        }
    });
}

/// Whether the focus is within an element of key context `name`.
pub fn within(name: &str, window: &Window) -> bool {
    window
        .context_stack()
        .iter()
        .any(|context| context.contains(name))
}

/// Move the focus from `rest`, which comes first in a dialog, to where the
/// dialog starts.
fn start(rest: &FocusHandle, window: &mut Window, cx: &mut App) {
    if !rest.is_focused(window) {
        return;
    }
    let mut default = None;
    for _ in 0..MAX_STOPS {
        window.focus_next(cx);
        // Tab goes round the whole window here.
        if !within(DIALOG, window) {
            break;
        }
        if within(FIELD, window) || within(TEXT, window) {
            return;
        }
        if default.is_none() && within(DEFAULT, window) {
            default = window.focused(cx);
        }
    }
    default.as_ref().unwrap_or(rest).focus(window, cx);
}
