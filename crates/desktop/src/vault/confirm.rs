//! "Confirm it is you": asked for before the vault changes something, with
//! the vault's password or a code of the user's authenticator app.
use super::{Kind, SecretLine, Vault};
use crate::forms::{self, Form, Saving};
use crate::ui;
use a206_core::{ErrorKind, ErrorReport};
use a206_vault_channel::{Code, Failure, Request};
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, Window};
use tokio::sync::oneshot;

/// Ask the user to confirm it is them who is `doing` this. The answer comes
/// once the vault believes them, and fails when they turn back.
pub fn open(
    vault: &Entity<Vault>,
    doing: &'static str,
    window: &mut Window,
    cx: &mut App,
) -> oneshot::Receiver<()> {
    let (confirmed, answer) = oneshot::channel();
    let by_code = vault.read(cx).has_code();
    let form = cx.new(|cx| Confirm {
        vault: vault.clone(),
        doing,
        by_code,
        secret: SecretLine::new(
            if by_code { Kind::Code } else { Kind::Password },
            window,
            cx,
        ),
        confirmed: Some(confirmed),
        saving: Saving::default(),
    });
    forms::open("Confirm it is you", 420., form, window, cx);
    answer
}

struct Confirm {
    vault: Entity<Vault>,
    doing: &'static str,
    /// It takes a code; otherwise the password.
    by_code: bool,
    secret: SecretLine,
    /// Dropped with the dialog, which tells the one who asked.
    confirmed: Option<oneshot::Sender<()>>,
    saving: Saving,
}

/// Why the vault did not take a password or code.
pub fn refusal(failure: Failure) -> ErrorReport {
    match failure.code {
        Code::TotpReplayed => ErrorReport::new(
            ErrorKind::InvalidRequest,
            "that code was already used; enter the next one from your app",
        )
        .caused_by(failure.report),
        _ => failure.report,
    }
}

impl Form for Confirm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let what = if self.by_code {
            "a code"
        } else {
            "the password"
        };
        forms::lacking([(!self.secret.is_empty(cx), what)])
    }

    fn refused(&self) -> &'static str {
        "Not confirmed"
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(broker) = self.vault.read(cx).broker() else {
            return;
        };
        if std::mem::replace(&mut self.saving.busy, true) {
            return;
        }
        self.saving.failure = None;
        let secret = Some(self.secret.take(window, cx));
        let (password, totp) = if self.by_code {
            (None, secret)
        } else {
            (secret, None)
        };
        cx.spawn_in(window, async move |form, cx| {
            let answer = broker.call(Request::StepUp { password, totp }).await;
            form.update_in(cx, |form, window, cx| {
                form.saving.busy = false;
                match answer {
                    Ok(_) => {
                        window.close_dialog(cx);
                        if let Some(confirmed) = form.confirmed.take() {
                            // Whoever asked may have closed meanwhile.
                            confirmed.send(()).ok();
                        }
                    }
                    Err(failure) => {
                        form.saving.failure = Some(refusal(failure));
                        // It may have been locked meanwhile.
                        form.vault.update(cx, Vault::look);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}

impl Render for Confirm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = if self.by_code {
            "Authenticator code"
        } else {
            "Vault password"
        };
        forms::fields()
            .child(ui::small(self.doing, cx))
            .child(self.secret.field(label, None, cx))
            .child(forms::footer(self, "Confirm", cx))
    }
}
