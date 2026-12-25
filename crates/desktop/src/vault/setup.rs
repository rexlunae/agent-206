//! Setting the vault up, one step after another: its password, then an
//! authenticator app. The second step is also how an existing vault gets
//! two-factor, and [`remove`] is how it loses it.
use super::confirm::refusal;
use super::{Ask, Broker, Kind, SecretLine, Vault, change, pair, save, secret};
use crate::forms::{self, Form, Saving};
use crate::ui;
use a206_core::{ErrorKind, ErrorReport};
use a206_vault_channel::panel::unexpected;
use a206_vault_channel::{Code, Reply, Request, Secret};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{App, Bounds, Context, Div, Entity, Window, canvas, div, fill, point, px, size};
use qrcode::{Color, QrCode};
use std::rc::Rc;
use zeroize::Zeroizing;

/// The name the app shows the vault's codes under.
const ACCOUNT: &str = "agent206";
/// How large one square of the picture is drawn.
const SQUARE: f32 = 4.;
/// The blank squares around it that a camera needs.
const MARGIN: usize = 4;

/// Create the vault, then offer two-factor.
pub fn create(vault: &Entity<Vault>, window: &mut Window, cx: &mut App) {
    open("Set up the vault", vault, Step::Password, window, cx);
}

/// Give the vault two-factor.
pub fn enroll(vault: &Entity<Vault>, window: &mut Window, cx: &mut App) {
    open("Set up two-factor", vault, Step::App, window, cx);
}

fn open(title: &'static str, vault: &Entity<Vault>, step: Step, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| {
        cx.on_release(|form: &mut Setup, cx| {
            form.drop_enrollment(cx);
            if let Some(copied) = &form.copied {
                secret::forget_copy(copied, cx);
            }
        })
        .detach();
        let mut form = Setup {
            vault: vault.clone(),
            creates: step == Step::Password,
            step,
            password: SecretLine::new(Kind::NewPassword, window, cx),
            again: SecretLine::new(Kind::NewPassword, window, cx),
            enrollment: None,
            code: SecretLine::new(Kind::Code, window, cx),
            by_hand: false,
            copied: None,
            saving: Saving::default(),
        };
        if step == Step::App {
            form.begin(window, cx);
        }
        form
    });
    forms::open(title, 460., form, window, cx);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Password,
    App,
}

/// What the user's app is to remember, until a code proves that it does.
struct Enrollment {
    /// As a picture the app scans.
    picture: Result<Picture, ErrorReport>,
    /// To type in instead.
    key: Secret,
}

struct Setup {
    vault: Entity<Vault>,
    /// It started with creating the vault.
    creates: bool,
    step: Step,
    password: SecretLine,
    again: SecretLine,
    enrollment: Option<Enrollment>,
    code: SecretLine,
    /// Show the key to type in.
    by_hand: bool,
    /// The key they copied, to take off the clipboard as this closes.
    copied: Option<Secret>,
    saving: Saving,
}

impl Setup {
    /// The dialog is gone: the broker forgets an enrollment nobody finished.
    fn drop_enrollment(&mut self, cx: &mut App) {
        let Some(broker) = self.vault.read(cx).broker() else {
            return;
        };
        if self.enrollment.take().is_some() {
            cx.spawn(async move |_| {
                if let Err(failure) = broker.call(Request::CancelTotp).await {
                    tracing::warn!(error = %failure.report, "could not cancel the enrollment");
                }
            })
            .detach();
        }
    }

    fn create(&mut self, broker: Broker, window: &mut Window, cx: &mut Context<Self>) {
        self.saving.busy = true;
        self.saving.failure = None;
        let request = Request::Unlock {
            password: self.password.take(window, cx),
            totp: None,
            create: true,
        };
        // Nothing keeps the second one either.
        drop(self.again.take(window, cx));
        cx.spawn_in(window, async move |form, cx| {
            let answer = broker.call(request).await;
            form.update_in(cx, |form, window, cx| {
                form.saving.busy = false;
                match answer {
                    Ok(_) => {
                        form.step = Step::App;
                        pair::after_opening(&form.vault, window, cx);
                        form.begin(window, cx);
                    }
                    Err(failure) => {
                        form.saving.failure = Some(failure.report);
                        form.password.focus(window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Have the broker make a new secret for the app.
    fn begin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.saving.busy = true;
        self.saving.failure = None;
        let ask = Ask::of(|| Request::BeginTotp {
            account: ACCOUNT.to_owned(),
        });
        let vault = self.vault.clone();
        change(
            &vault,
            "Setting up two-factor",
            ask,
            window,
            cx,
            |form, answer, window, cx| {
                form.saving.busy = false;
                match answer {
                    Some(Ok(Reply::TotpEnrollment {
                        otpauth_url,
                        manual_key,
                        ..
                    })) => {
                        form.enrollment = Some(Enrollment {
                            picture: Picture::of(otpauth_url.expose()),
                            key: manual_key,
                        });
                        form.code.focus(window, cx);
                    }
                    Some(Ok(_)) => form.saving.failure = Some(unexpected().report),
                    Some(Err(failure)) => form.saving.failure = Some(failure.report),
                    // They did not confirm it is them.
                    None => window.close_dialog(cx),
                }
            },
        );
    }

    fn finish(&mut self, broker: Broker, window: &mut Window, cx: &mut Context<Self>) {
        self.saving.busy = true;
        self.saving.failure = None;
        let code = self.code.take(window, cx);
        cx.spawn_in(window, async move |form, cx| {
            let answer = broker.call(Request::ConfirmTotp { code }).await;
            form.update_in(cx, |form, window, cx| {
                form.saving.busy = false;
                match answer {
                    Ok(_) => {
                        form.enrollment = None;
                        window.close_dialog(cx);
                        form.vault.update(cx, Vault::changed);
                    }
                    Err(failure) => {
                        // Any other failure ended the enrollment.
                        if !matches!(
                            failure.code,
                            Code::AuthenticationFailed | Code::ClockDrift | Code::TotpReplayed
                        ) {
                            form.enrollment = None;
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

    fn passwords(&self, cx: &App) -> Div {
        let differs = !self.again.is_empty(cx) && !self.password.matches(&self.again, cx);
        forms::fields()
            .child(self.password.field(
                "New password",
                Some("It encrypts everything in the vault. Nobody can recover it."),
                cx,
            ))
            .child(self.again.field(
                "Password again",
                differs.then_some("The two are not the same."),
                cx,
            ))
    }

    fn app(&self, cx: &mut Context<Self>) -> Div {
        let mut body = forms::fields().child(ui::muted(
            "Unlocking the vault and changing what it holds will then also ask for a code.",
            cx,
        ));
        let Some(enrollment) = &self.enrollment else {
            return body;
        };
        let by_hand = self.by_hand || enrollment.picture.is_err();
        body = body.child(div().text_sm().child(if by_hand {
            "Add a time-based account with this key to your authenticator app."
        } else {
            "Scan this with your authenticator app."
        }));
        body = match &enrollment.picture {
            Err(report) => body.child(ui::problem("No picture to scan", report, cx)),
            Ok(picture) if !by_hand => {
                body.child(div().flex().justify_center().child(picture.draw()))
            }
            Ok(_) => body,
        };
        body = if by_hand {
            let copy = ui::button(
                "setup",
                "Copy",
                ButtonVariant::Secondary,
                true,
                cx.listener(|form, _, _, cx| {
                    if let Some(enrollment) = &form.enrollment {
                        secret::copy(&enrollment.key, cx);
                        let key = enrollment.key.expose().to_owned();
                        form.copied = Some(Secret::new(key));
                    }
                }),
            );
            body.child(ui::code(enrollment.key.expose().to_owned(), cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(copy)
                        .child(ui::small("Cleared from the clipboard after a minute.", cx)),
                )
        } else {
            body.child(div().flex().justify_center().child(ui::button(
                "setup",
                "Type a key instead",
                ButtonVariant::Ghost,
                true,
                cx.listener(|form, _, _, cx| {
                    form.by_hand = true;
                    cx.notify();
                }),
            )))
        };
        body.child(self.code.field("Code from the app", None, cx))
    }
}

impl Form for Setup {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        match self.step {
            Step::Password => {
                let written = !self.password.is_empty(cx);
                let same = self.password.matches(&self.again, cx);
                forms::lacking([
                    (written, "a password"),
                    (!written || same, "the same password twice"),
                ])
            }
            Step::App => forms::lacking([(
                self.enrollment.is_some() && !self.code.is_empty(cx),
                "a code",
            )]),
        }
    }

    fn refused(&self) -> &'static str {
        match self.step {
            Step::Password => "Not created",
            Step::App => "Two-factor is not on",
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(broker) = self.vault.read(cx).broker() else {
            return;
        };
        if self.saving.busy {
            return;
        }
        match self.step {
            Step::Password => self.create(broker, window, cx),
            Step::App => self.finish(broker, window, cx),
        }
    }
}

impl Render for Setup {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let steps = ["Password", "Authenticator app"];
        let steps = self
            .creates
            .then(|| ui::steps(&steps, usize::from(self.step == Step::App), cx));
        let (body, verb, leave) = match self.step {
            Step::Password => (self.passwords(cx), "Create vault", "Cancel"),
            // The vault is there already.
            Step::App if self.creates => (self.app(cx), "Turn on", "Skip"),
            Step::App => (self.app(cx), "Turn on", "Cancel"),
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .children(steps)
            .child(body)
            .child(forms::footer_with(self, leave, verb, cx))
    }
}

/// A square picture of dark and light squares that an authenticator app
/// scans. It says the secret, so it is wiped like one.
struct Picture {
    dark: Rc<Zeroizing<Vec<bool>>>,
    /// How many squares a side has, without the margin.
    side: usize,
}

impl Picture {
    fn of(text: &str) -> Result<Self, ErrorReport> {
        let code = QrCode::new(text.as_bytes()).map_err(|error| {
            // The cause names a limit, never the text.
            ErrorReport::new(ErrorKind::Internal, "could not draw the code to scan")
                .caused_by(ErrorReport::new(ErrorKind::Internal, error.to_string()))
        })?;
        let side = code.width();
        let dark = code.into_colors().into_iter().map(|c| c == Color::Dark);
        Ok(Self {
            dark: Rc::new(Zeroizing::new(dark.collect())),
            side,
        })
    }

    fn draw(&self) -> impl IntoElement + use<> {
        let (dark, side) = (self.dark.clone(), self.side);
        let square = px(SQUARE);
        let whole = px(SQUARE * (side + 2 * MARGIN) as f32);
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                // Black on white in every theme: a camera needs the contrast.
                window.paint_quad(fill(bounds, gpui_kit::white()));
                let mut place = 0;
                while place < dark.len() {
                    let (row, start) = (place / side, place % side);
                    let run = dark[place..(row + 1) * side].iter();
                    let run = run.take_while(|dark| **dark).count();
                    if run > 0 {
                        let corner = point(
                            square * (start + MARGIN) as f32,
                            square * (row + MARGIN) as f32,
                        );
                        let bar = size(square * run as f32, square);
                        let bar = Bounds::new(bounds.origin + corner, bar);
                        window.paint_quad(fill(bar, gpui_kit::black()));
                    }
                    place += run.max(1);
                }
            },
        )
        .size(whole)
    }
}

/// Take two-factor off the vault again.
pub fn remove(vault: &Entity<Vault>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| Remove {
        vault: vault.clone(),
        password: SecretLine::new(Kind::Password, window, cx),
        code: SecretLine::new(Kind::Code, window, cx),
        saving: Saving::default(),
    });
    forms::open("Turn off two-factor?", 420., form, window, cx);
}

struct Remove {
    vault: Entity<Vault>,
    password: SecretLine,
    code: SecretLine,
    saving: Saving,
}

impl Form for Remove {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([
            (!self.password.is_empty(cx), "the password"),
            (!self.code.is_empty(cx), "a code"),
        ])
    }

    fn refused(&self) -> &'static str {
        "Two-factor is still on"
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = self.password.take(window, cx);
        let code = self.code.take(window, cx);
        let ask = Ask::of(move || Request::RemoveTotp {
            password: Secret::new(password.expose().to_owned()),
            code: Secret::new(code.expose().to_owned()),
        });
        let vault = self.vault.clone();
        save(
            self,
            &vault,
            "Turning off two-factor",
            ask,
            window,
            cx,
            |_, _, _, _| {},
        );
    }
}

impl Render for Remove {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        forms::fields()
            .child(ui::muted(
                "The password alone then unlocks the vault. Signing in to the web client from another computer needs two-factor.",
                cx,
            ))
            .child(self.password.field("Password", None, cx))
            .child(self.code.field("Code from the app", None, cx))
            .child(forms::footer(self, "Turn off", cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_says_the_whole_text() {
        let seed = a206_core::Id::new_v4().simple().to_string();
        let text = format!("otpauth://totp/Agent%20206:{ACCOUNT}?secret={seed}&issuer=Agent%20206");
        let picture = Picture::of(&text).unwrap();
        let side = picture.side + 2 * MARGIN;
        let scale = SQUARE as usize;
        let dark = |at: usize| {
            (at / scale)
                .checked_sub(MARGIN)
                .filter(|at| *at < picture.side)
        };
        let mut image =
            rqrr::PreparedImage::prepare_from_bitmap(side * scale, side * scale, |x, y| {
                let (x, y) = (dark(x), dark(y));
                x.zip(y)
                    .is_some_and(|(x, y)| picture.dark[y * picture.side + x])
            });
        let grids = image.detect_grids();
        assert_eq!(grids.len(), 1);
        assert_eq!(grids[0].decode().unwrap().1, text);
    }

    #[test]
    fn a_text_too_long_to_draw_is_not_repeated() {
        let text = a206_core::Id::new_v4().to_string().repeat(1000);
        let report = Picture::of(&text).err().unwrap();
        assert!(!format!("{report:#}").contains(&text[..36]));
    }
}
