//! Bringing over a whole RustyClaw vault where there is none yet: which file,
//! then its password. The file stays as it is.
use super::confirm::refusal;
use super::{Kind, SecretLine, Vault, pair};
use crate::forms::{self, Form, Saving};
use crate::ui;
use a206_core::{ErrorKind, ErrorReport};
use a206_vault_channel::panel::unexpected;
use a206_vault_channel::{Code, IMPORT_REVIEW_VERSION, ImportReview, Reply, Request};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, PathPromptOptions, SharedString, Window, div};
use std::path::Path;

pub fn open(vault: &Entity<Vault>, window: &mut Window, cx: &mut App) {
    open_on(vault, None, window, cx);
}

/// Like [`open`], for a vault that was found at `file`.
pub fn open_on(vault: &Entity<Vault>, file: Option<&Path>, window: &mut Window, cx: &mut App) {
    let file = file.map(|file| file.display().to_string());
    let form = cx.new(|cx| {
        cx.on_release(ImportForm::drop_review).detach();
        ImportForm {
            vault: vault.clone(),
            file: forms::line(
                file.unwrap_or_default(),
                "~/.rustyclaw/credentials/secrets.json",
                window,
                cx,
            ),
            review: None,
            password: SecretLine::new(Kind::Password, window, cx),
            code: SecretLine::new(Kind::Code, window, cx),
            saving: Saving::default(),
        }
    });
    forms::open("Import a RustyClaw vault", 480., form, window, cx);
}

struct ImportForm {
    vault: Entity<Vault>,
    file: Entity<InputState>,
    /// The file as the broker read it, which it holds until it is imported.
    review: Option<ImportReview>,
    password: SecretLine,
    code: SecretLine,
    saving: Saving,
}

impl ImportForm {
    /// The dialog is gone: the broker lets go of a file nobody imported.
    fn drop_review(&mut self, cx: &mut App) {
        let Some(broker) = self.vault.read(cx).broker() else {
            return;
        };
        if self.review.take().is_some() {
            cx.spawn(async move |_| {
                let version = IMPORT_REVIEW_VERSION;
                if let Err(failure) = broker.call(Request::CancelVaultImport { version }).await {
                    tracing::warn!(error = %failure.report, "could not cancel the vault import");
                }
            })
            .detach();
        }
    }

    fn pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            this.update_in(cx, |this, window, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.first() {
                        let path = path.display().to_string();
                        this.file
                            .update(cx, |file, cx| file.set_value(path, window, cx));
                    }
                }
                Ok(Err(error)) => {
                    tracing::warn!(%error, "the system file picker did not open");
                    this.saving.failure = Some(ErrorReport::new(
                        ErrorKind::Unavailable,
                        "the system’s file picker did not open; write the path instead",
                    ));
                    cx.notify();
                }
                // Cancelled, or the picker went away with nothing chosen.
                Ok(Ok(None)) | Err(_) => {}
            })
            .ok();
        })
        .detach();
    }
}

impl Form for ImportForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([match self.review {
            None => (!forms::written(&self.file, cx).is_empty(), "a file"),
            Some(_) => (!self.password.is_empty(cx), "its password"),
        }])
    }

    fn refused(&self) -> &'static str {
        "Not imported"
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(broker) = self.vault.read(cx).broker() else {
            return;
        };
        if std::mem::replace(&mut self.saving.busy, true) {
            return;
        }
        self.saving.failure = None;
        let version = IMPORT_REVIEW_VERSION;
        let request = match &self.review {
            None => Request::ReviewVaultImport {
                version,
                source: forms::written(&self.file, cx).into(),
            },
            Some(review) => Request::ApplyVaultImport {
                version,
                review: review.id,
                password: self.password.take(window, cx),
                totp: (!self.code.is_empty(cx)).then(|| self.code.take(window, cx)),
            },
        };
        cx.spawn_in(window, async move |form, cx| {
            let answer = broker.call(request).await;
            form.update_in(cx, |form, window, cx| {
                form.saving.busy = false;
                match answer {
                    Ok(Reply::VaultImportReview(review)) if review.version == version => {
                        form.review = Some(review);
                        form.password.focus(window, cx);
                    }
                    Ok(Reply::VaultImportApplied(applied))
                        if Some(&applied.review) == form.review.as_ref() =>
                    {
                        form.review = None;
                        window.close_dialog(cx);
                        pair::after_opening(&form.vault, window, cx);
                        // It is imported, but the record of it is not written.
                        if let Some(report) = applied.receipt_error {
                            form.vault.update(cx, |vault, cx| {
                                vault.tell("Writing down the import", report, cx);
                            });
                        }
                    }
                    Ok(_) => form.saving.failure = Some(unexpected().report),
                    Err(failure) => {
                        // Anything but a wrong password or code takes reading
                        // the file again.
                        if !matches!(
                            failure.code,
                            Code::TotpRequired
                                | Code::TotpReplayed
                                | Code::AuthenticationFailed
                                | Code::ClockDrift
                        ) {
                            form.review = None;
                        }
                        form.saving.failure = Some(refusal(failure));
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

impl Render for ImportForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let steps = ui::steps(
            &["File", "Password"],
            usize::from(self.review.is_some()),
            cx,
        );
        let (fields, verb) = match &self.review {
            None => {
                let pick = ui::button(
                    "import",
                    "Choose…",
                    ButtonVariant::Secondary,
                    true,
                    cx.listener(|form, _, window, cx| form.pick(window, cx)),
                );
                let fields = forms::fields()
                    .child(forms::line_field(
                        "RustyClaw vault file",
                        Some("The file stays as it is. Vaults locked with a key file cannot be imported yet."),
                        &self.file,
                        cx,
                    ))
                    .child(div().flex().child(pick));
                (fields, "Next")
            }
            Some(review) => {
                let file = review.source.display().to_string();
                let fields = forms::fields()
                    .child(ui::code(SharedString::from(file), cx))
                    .child(self.password.field(
                        "Its password",
                        Some("It becomes this vault’s password too."),
                        cx,
                    ))
                    .child(self.code.field(
                        "Its authenticator code",
                        Some("Only if it has two-factor."),
                        cx,
                    ));
                (fields, "Import")
            }
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(steps)
            .child(fields)
            .child(forms::footer(self, verb, cx))
    }
}
