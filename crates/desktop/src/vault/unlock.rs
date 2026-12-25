//! Unlocking the vault, with its password and, where it has two-factor, the
//! code of the user's app.
use super::confirm::refusal;
use super::{Kind, SecretLine, Vault, pair};
use crate::forms::{self, Form, Saving};
use crate::ui;
use a206_vault_channel::{Code, Request, Secret};
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, Window};

/// Open the dialog that unlocks the vault. `why` it is asked for, when the
/// user did not ask.
pub fn open(vault: &Entity<Vault>, why: Option<&'static str>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| Unlock {
        vault: vault.clone(),
        why,
        password: SecretLine::new(Kind::Password, window, cx),
        held: None,
        code: SecretLine::new(Kind::Code, window, cx),
        saving: Saving::default(),
    });
    forms::open("Unlock the vault", 420., form, window, cx);
}

struct Unlock {
    vault: Entity<Vault>,
    why: Option<&'static str>,
    password: SecretLine,
    /// The password, while the vault waits for a code to go with it.
    held: Option<Secret>,
    code: SecretLine,
    saving: Saving,
}

impl Form for Unlock {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([match self.held {
            None => (!self.password.is_empty(cx), "the password"),
            Some(_) => (!self.code.is_empty(cx), "a code"),
        }])
    }

    fn refused(&self) -> &'static str {
        "Not unlocked"
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(broker) = self.vault.read(cx).broker() else {
            return;
        };
        if std::mem::replace(&mut self.saving.busy, true) {
            return;
        }
        self.saving.failure = None;
        let (password, totp) = match self.held.take() {
            Some(password) => (password, Some(self.code.take(window, cx))),
            None => (self.password.take(window, cx), None),
        };
        let request = Request::Unlock {
            password: Secret::new(password.expose().to_owned()),
            totp,
            create: false,
        };
        cx.spawn_in(window, async move |form, cx| {
            let answer = broker.call(request).await;
            form.update_in(cx, |form, window, cx| {
                form.saving.busy = false;
                match answer {
                    Ok(_) => {
                        window.close_dialog(cx);
                        pair::after_opening(&form.vault, window, cx);
                    }
                    Err(failure) => {
                        let waits = failure.code == Code::TotpRequired;
                        // The password was right; the code was not.
                        if waits || matches!(failure.code, Code::TotpReplayed | Code::ClockDrift) {
                            form.held = Some(password);
                            form.code.focus(window, cx);
                        } else {
                            form.password.focus(window, cx);
                        }
                        form.saving.failure = (!waits).then(|| refusal(failure));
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

impl Render for Unlock {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = match self.held {
            None => self.password.field("Password", None, cx),
            Some(_) => {
                let hint = Some("The current one in your authenticator app.");
                self.code.field("Code", hint, cx)
            }
        };
        forms::fields()
            .children(self.why.map(|why| ui::muted(why, cx)))
            .child(field)
            .child(forms::footer(self, "Unlock", cx))
    }
}
