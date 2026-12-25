//! Fields for what only the vault may know.
use crate::forms;
use crate::ui;
use a206_vault_channel::Secret;
use gpui_kit::component::input::{Input, InputContentType, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{App, ClipboardItem, Context, Div, Entity, Focusable as _, Window};
use std::time::Duration;

/// What a [`SecretLine`] asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The password of a vault there is.
    Password,
    /// A password being chosen.
    NewPassword,
    /// The code an authenticator app shows, which works once.
    Code,
    /// A key or token to store.
    Key,
}

/// How long a secret stays on the clipboard.
const COPIED_FOR: Duration = Duration::from_secs(60);

/// Put `secret` on the clipboard for a minute.
pub fn copy(secret: &Secret, cx: &mut App) {
    let text = secret.expose().to_owned();
    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
    let secret = Secret::new(text);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(COPIED_FOR).await;
        cx.update(|cx| forget_copy(&secret, cx));
    })
    .detach();
}

/// Take `secret` off the clipboard, unless something else was copied since.
pub fn forget_copy(secret: &Secret, cx: &mut App) {
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    if copied.is_some_and(|copied| copied == secret.expose()) {
        cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    }
}

/// A line for a secret. It shows dots and cannot be copied from, except for a
/// code. What was written is taken out as it is sent, so that a form never
/// keeps it: after a refusal it is written again.
pub struct SecretLine {
    kind: Kind,
    state: Entity<InputState>,
}

impl SecretLine {
    pub fn new<V: 'static>(kind: Kind, window: &mut Window, cx: &mut Context<V>) -> Self {
        let state = cx.new(|cx| InputState::new(window, cx).masked(kind != Kind::Code));
        cx.subscribe(&state, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        Self { kind, state }
    }

    pub fn is_empty(&self, cx: &App) -> bool {
        self.state.read(cx).value().trim().is_empty()
    }

    /// Whether both say the same.
    pub fn matches(&self, other: &Self, cx: &App) -> bool {
        self.state.read(cx).value() == other.state.read(cx).value()
    }

    /// Take what was written. The field is a new one from here on: the old
    /// one remembers what it held, to undo with.
    pub fn take<V: 'static>(&mut self, window: &mut Window, cx: &mut Context<V>) -> Secret {
        let state = self.state.read(cx);
        let written = state.value().to_string();
        let focused = state.focus_handle(cx).contains_focused(window, cx);
        *self = Self::new(self.kind, window, cx);
        if focused {
            self.focus(window, cx);
        }
        Secret::new(match self.kind {
            Kind::Code | Kind::Key => written.trim().to_owned(),
            // Blanks around it may be part of it.
            Kind::Password | Kind::NewPassword => written,
        })
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }

    /// The field under its label.
    pub fn field(&self, label: &'static str, hint: Option<&'static str>, cx: &App) -> Div {
        let mut input = Input::new(&self.state).aria_label(label);
        input = match self.kind {
            Kind::Password => input.content_type(InputContentType::Password),
            Kind::NewPassword => input.content_type(InputContentType::NewPassword),
            Kind::Code => input.content_type(InputContentType::OneTimeCode),
            // Not a password of the user's, so nothing offers to fill it in.
            Kind::Key => input,
        };
        if self.kind != Kind::Code {
            input = input.mask_toggle();
        }
        forms::field(label, hint, ui::filled(label, input), cx)
    }
}
