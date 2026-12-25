//! In-app vendor sign-in dialog for configured ACP coding agents.
//!
//! Launches the vendor's own sign-in program inside its OS sandbox through the
//! gateway, detects `https://` sign-in URLs (opening the first one in the
//! user's browser automatically on local gateways), streams selectable output,
//! forwards interactive replies (such as verification codes or Enter), and
//! keeps a selectable CLI command as a fallback.
use crate::forms;
use crate::gateway::{self, OwnedLogin};
use crate::pages::Shell;
use crate::terminal;
use crate::ui::{self, Colors, Tone};
use a206_core::acp_agents::AcpAgent;
use a206_core::{
    BackendLoginPhase, BackendLoginState, Command, ErrorKind, ErrorReport, Id, LoginInput, Reply,
};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{App, ClipboardItem, Context, Entity, SharedString, Task, Window, div, px};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const POLL_INTERVAL: Duration = Duration::from_millis(400);

/// Open the in-app vendor sign-in dialog for `agent`.
///
/// When `auto_start` is true (e.g. clicking the row's **Sign in** button),
/// launches the sandboxed sign-in session immediately. When false (e.g. right
/// after initial setup), opens ready with a one-click **Sign in now** button.
pub fn open(shell: &Shell, agent: &AcpAgent, auto_start: bool, window: &mut Window, cx: &mut App) {
    let report = shell.gateway.read(cx).report.as_ref();
    let info = report.and_then(|report| report.info.as_ref());
    let cli_command = terminal::command(
        info.map(|info| Path::new(&info.data_dir)),
        &format!("backend login {}", agent.id),
    );
    let title = SharedString::from(format!("Sign in to {}", agent.label));
    let view = cx.new(|cx| {
        SignInDialog::new(
            shell.clone(),
            agent.clone(),
            cli_command,
            auto_start,
            window,
            cx,
        )
    });
    let closing = view.clone();
    let rest = cx.focus_handle();
    let shown = rest.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let closing = closing.clone();
        dialog
            .title(title.clone())
            .w(px(580.))
            .on_ok(|_, _, _| false)
            .on_close(move |_, _, cx| {
                closing.update(cx, |view, cx| view.cancel_if_running(cx));
            })
            .child(div().track_focus(&shown).child(view.clone()))
    });
    rest.focus(window, cx);
}

struct SignInDialog {
    shell: Shell,
    agent: AcpAgent,
    cli_command: String,
    cli_field: Entity<TextareaState>,
    cli_copied: bool,
    show_cli: bool,
    state: Option<BackendLoginState>,
    active_session: Option<Id>,
    /// Shared ownership state tracked by `Gateway` so closing the dialog,
    /// closing the window, or quitting the app cancels only sessions started
    /// by this dialog (including while startup is still in flight).
    owned: Arc<Mutex<OwnedLogin>>,
    starting: bool,
    sending: bool,
    cancelling: bool,
    failure: Option<ErrorReport>,
    output_field: Entity<TextareaState>,
    last_output: String,
    input_field: Entity<InputState>,
    opened_urls: HashSet<String>,
    auto_opened_note: Option<String>,
    copied_url: Option<String>,
    _poll: Option<Task<()>>,
}

impl SignInDialog {
    fn new(
        shell: Shell,
        agent: AcpAgent,
        cli_command: String,
        auto_start: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let local = shell.gateway.read(cx).local;
        let cli_field = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 4)
                .default_value(cli_command.clone())
        });
        let output_field = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(6, 12)
                .default_value("")
        });
        let input_field = forms::line("", "Paste code or reply…", window, cx);
        cx.subscribe_in(
            &input_field,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.send_input(window, cx);
                }
            },
        )
        .detach();
        let owned = Arc::new(Mutex::new(OwnedLogin::default()));
        let line = shell.gateway.read(cx).line();
        gateway::track_owned_login(line, owned.clone(), cx);
        let mut dialog = Self {
            shell,
            agent,
            cli_command,
            cli_field,
            cli_copied: false,
            show_cli: !local,
            state: None,
            active_session: None,
            owned,
            starting: false,
            sending: false,
            cancelling: false,
            failure: None,
            output_field,
            last_output: String::new(),
            input_field,
            opened_urls: HashSet::new(),
            auto_opened_note: None,
            copied_url: None,
            _poll: None,
        };
        if auto_start {
            dialog.start(window, cx);
        }
        dialog
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.starting {
            return;
        }
        self.starting = true;
        self.sending = false;
        self.cancelling = false;
        self.failure = None;
        self.auto_opened_note = None;
        self.copied_url = None;
        self.opened_urls.clear();
        self._poll = None;
        let agent = self.agent.id.clone();
        let owned = self.owned.clone();
        let (start_tx, start_rx) = tokio::sync::oneshot::channel();
        if let Ok(mut guard) = owned.lock() {
            guard.closed = false;
            guard.session = None;
            guard.pending_start = Some(start_rx);
        }
        let view = cx.entity().downgrade();
        let handle = window.window_handle();
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.call(
                "Starting agent sign-in",
                Command::StartBackendLogin { agent },
                cx,
                move |gateway, result, cx| {
                    let newly_started = match &result {
                        Ok(Reply::BackendLogin(state))
                            if state.phase == BackendLoginPhase::Running && !state.existing =>
                        {
                            Some(state.session)
                        }
                        _ => None,
                    };
                    let was_closed = if let Ok(mut guard) = owned.lock() {
                        guard.pending_start = None;
                        if guard.closed {
                            true
                        } else {
                            guard.session = newly_started;
                            false
                        }
                    } else {
                        true
                    };
                    if was_closed {
                        // If app quit is awaiting `start_rx`, hand it the new
                        // session ID to cancel; otherwise (dialog close while
                        // app stays open) cancel immediately via `gateway`.
                        if let Err(Some(session)) = start_tx.send(newly_started) {
                            gateway.call(
                                "Cancelling agent sign-in",
                                Command::CancelBackendLogin { session },
                                cx,
                                |_, _, _| {},
                            );
                        }
                        return;
                    }
                    // Receiver is only awaited if the app is quitting; ignoring
                    // a dropped receiver is expected during normal startup.
                    start_tx.send(None).ok();
                    cx.defer(move |cx| {
                        handle
                            .update(cx, |_, window, cx| {
                                view.update(cx, |this, cx| {
                                    this.starting = false;
                                    match result {
                                        Ok(Reply::BackendLogin(state)) => {
                                            this.apply_state(state, window, cx);
                                        }
                                        Ok(_) => {
                                            this.failure =
                                                Some(gateway::unexpected("agent sign-in"));
                                            cx.notify();
                                        }
                                        Err(report) => {
                                            if report.kind == ErrorKind::Unavailable {
                                                this.show_cli = true;
                                            }
                                            this.failure = Some(report);
                                            cx.notify();
                                        }
                                    }
                                })
                                .ok();
                            })
                            .ok();
                    });
                },
            );
        });
        cx.notify();
    }

    fn apply_state(
        &mut self,
        state: BackendLoginState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if state.output != self.last_output {
            self.last_output = state.output.clone();
            let text = self.last_output.clone();
            self.output_field.update(cx, |field, cx| {
                field.set_value(text, window, cx);
            });
        }
        let local = self.shell.gateway.read(cx).local;
        if local
            && self.opened_urls.is_empty()
            && let Some(first_url) = state.urls.iter().find(|url| self.agent.host_allowed(url))
        {
            self.opened_urls.insert(first_url.clone());
            cx.open_url(first_url);
            self.auto_opened_note = Some("Opened the sign-in page in your browser.".to_owned());
        }
        let running = state.phase == BackendLoginPhase::Running;
        let session = state.session;
        self.active_session = running.then_some(session);
        self.failure = state.error.clone();
        self.state = Some(state);
        if running {
            self.ensure_polling(session, window, cx);
        } else {
            self._poll = None;
            self.cancelling = false;
            if let Ok(mut guard) = self.owned.lock() {
                guard.session = None;
            }
        }
        cx.notify();
    }

    fn ensure_polling(&mut self, session: Id, window: &mut Window, cx: &mut Context<Self>) {
        if self._poll.is_some() {
            return;
        }
        let line = self.shell.gateway.read(cx).line();
        self._poll = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let still_same = this
                    .read_with(cx, |view, _| view.active_session == Some(session))
                    .unwrap_or(false);
                if !still_same {
                    break;
                }
                let reply = line.ask(Command::BackendLoginStatus { session }).await;
                let keep_going = this
                    .update_in(cx, |view, window, cx| {
                        if view.active_session != Some(session) {
                            return false;
                        }
                        match reply {
                            Ok(Reply::BackendLogin(state)) => {
                                let running = state.phase == BackendLoginPhase::Running;
                                view.apply_state(state, window, cx);
                                running
                            }
                            Ok(_) => {
                                view.failure = Some(gateway::unexpected("agent sign-in status"));
                                view.active_session = None;
                                view._poll = None;
                                cx.notify();
                                false
                            }
                            Err(report) => {
                                view.failure = Some(report);
                                view.active_session = None;
                                view._poll = None;
                                cx.notify();
                                false
                            }
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn send_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_session else {
            return;
        };
        if self.sending {
            return;
        }
        let text = self.input_field.read(cx).value().to_string();
        if text.is_empty() {
            return;
        }
        self.input_field
            .update(cx, |field, cx| field.set_value("", window, cx));
        // Terminals transmit carriage return (\r) for Enter; the PTY translates
        // it to \n for line-oriented readers while raw-key readers expect \r.
        self.send_raw(session, LoginInput::new(format!("{text}\r")), window, cx);
    }

    fn send_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_session else {
            return;
        };
        if self.sending {
            return;
        }
        self.send_raw(session, LoginInput::new("\r"), window, cx);
    }

    fn send_raw(
        &mut self,
        session: Id,
        input: LoginInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sending = true;
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Sending sign-in reply",
            Command::SendBackendLoginInput { session, input },
            window,
            cx,
            |this, result, window, cx| {
                this.sending = false;
                match result {
                    Ok(Reply::BackendLogin(state)) => this.apply_state(state, window, cx),
                    Ok(_) => this.failure = Some(gateway::unexpected("sign-in reply")),
                    Err(report) => this.failure = Some(report),
                }
            },
        );
        cx.notify();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_session else {
            return;
        };
        if self.cancelling {
            return;
        }
        self.cancelling = true;
        self._poll = None;
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Cancelling agent sign-in",
            Command::CancelBackendLogin { session },
            window,
            cx,
            |this, result, window, cx| {
                this.cancelling = false;
                match result {
                    Ok(Reply::BackendLogin(state)) => this.apply_state(state, window, cx),
                    Ok(_) => {
                        this.active_session = None;
                        this.failure = Some(gateway::unexpected("cancel sign-in"));
                    }
                    Err(report) => {
                        this.active_session = None;
                        this.failure = Some(report);
                    }
                }
            },
        );
        cx.notify();
    }

    fn cancel_if_running(&mut self, cx: &mut Context<Self>) {
        self._poll = None;
        self.active_session = None;
        let session = self.owned.lock().ok().and_then(|mut guard| {
            guard.closed = true;
            guard.pending_start = None;
            guard.session.take()
        });
        let Some(session) = session else {
            return;
        };
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.call(
                "Cancelling agent sign-in",
                Command::CancelBackendLogin { session },
                cx,
                |_, _, _| {},
            );
        });
    }

    fn phase(&self) -> Option<BackendLoginPhase> {
        self.state.as_ref().map(|state| state.phase)
    }
}

impl Render for SignInDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let local = self.shell.gateway.read(cx).local;
        let phase = self.phase();
        let running = phase == Some(BackendLoginPhase::Running);
        let urls = self
            .state
            .as_ref()
            .map(|state| state.urls.clone())
            .unwrap_or_default();

        let (pill_label, pill_tone) = match (self.starting, phase) {
            (true, _) => ("Starting…", Tone::Info),
            (_, Some(BackendLoginPhase::Running)) => ("Waiting for sign-in", Tone::Info),
            (_, Some(BackendLoginPhase::Succeeded)) => ("Signed in", Tone::Success),
            (_, Some(BackendLoginPhase::Failed)) => ("Sign-in failed", Tone::Danger),
            (_, Some(BackendLoginPhase::Cancelled)) => ("Cancelled", Tone::Neutral),
            (false, None) if self.failure.is_some() => ("Could not start", Tone::Danger),
            (false, None) => ("Ready", Tone::Neutral),
        };

        let summary = match phase {
            Some(BackendLoginPhase::Succeeded) => format!(
                "{} finished signing in and is ready to use in conversations.",
                self.agent.label
            ),
            Some(BackendLoginPhase::Cancelled) => {
                "Sign-in was cancelled before it finished.".to_owned()
            }
            Some(BackendLoginPhase::Failed) => {
                "The vendor’s sign-in program did not complete. Check the output below or run it in a terminal.".to_owned()
            }
            _ => "Runs the vendor’s own sign-in inside its isolated profile. Agent 206 never reads or stores the vendor’s credentials.".to_owned(),
        };

        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::status_pill(pill_label, pill_tone, cx)),
            )
            .child(div().text_sm().child(summary));

        if let Some(note) = &self.auto_opened_note {
            body = body.child(ui::small(note.clone(), cx));
        }

        if !local && running {
            body = body.child(ui::small(
                "Connected to a remote gateway: browser sign-in pages that redirect to localhost must be opened on the gateway’s computer. Device-code flows work here.",
                cx,
            ));
        }

        if !urls.is_empty() {
            let mut box_div = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(c.border_subtle)
                .bg(c.subtle)
                .child(ui::small("Vendor sign-in page", cx));
            for (index, url) in urls.iter().enumerate() {
                let open_url = url.clone();
                let copy_url = url.clone();
                let copy_label = if self.copied_url.as_deref() == Some(url.as_str()) {
                    "Copied"
                } else {
                    "Copy link"
                };
                let open_id = if index == 0 {
                    "sign-in-open-browser".to_owned()
                } else {
                    format!("sign-in-open-browser-{index}")
                };
                let copy_id = if index == 0 {
                    "sign-in-copy-link".to_owned()
                } else {
                    format!("sign-in-copy-link-{index}")
                };
                let trusted_host = self.agent.host_allowed(url);
                box_div = box_div.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_family(ui::mono(cx))
                                .truncate()
                                .child(url.clone()),
                        )
                        .when(!trusted_host, |item| {
                            item.child(ui::small(
                                "This link is outside the agent’s configured vendor hosts; verify it before opening.",
                                cx,
                            ))
                        })
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(ui::button(
                                    SharedString::from(open_id),
                                    "Open in browser",
                                    if trusted_host {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Secondary
                                    },
                                    true,
                                    move |_, _, cx| cx.open_url(&open_url),
                                ))
                                .child(ui::button(
                                    SharedString::from(copy_id),
                                    copy_label,
                                    ButtonVariant::Secondary,
                                    true,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_url.clone(),
                                        ));
                                        this.copied_url = Some(copy_url.clone());
                                        cx.notify();
                                    }),
                                )),
                        ),
                );
            }
            body = body.child(box_div);
        }

        if let Some(report) = &self.failure {
            body = body.child(ui::problem("Sign-in error", report, cx));
        }

        if !self.last_output.is_empty() || running {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(ui::small("Sign-in output", cx))
                    .child(
                        ui::sends_on_enter().child(
                            Textarea::new(&self.output_field)
                                .readonly(true)
                                .aria_label("Sign-in output")
                                .font_family(ui::mono(cx)),
                        ),
                    ),
            );
        }

        if running {
            let can_send = !self.sending && !self.input_field.read(cx).value().is_empty();
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::sends_on_enter().flex_1().min_w_0().child(ui::filled(
                            "Sign-in reply",
                            Input::new(&self.input_field)
                                .mask_toggle()
                                .aria_label("Sign-in reply"),
                        )),
                    )
                    .child(ui::button(
                        "sign-in-send",
                        "Send",
                        ButtonVariant::Primary,
                        can_send,
                        cx.listener(|this, _, window, cx| this.send_input(window, cx)),
                    ))
                    .child(ui::button(
                        "sign-in-enter",
                        "Send Enter",
                        ButtonVariant::Secondary,
                        !self.sending,
                        cx.listener(|this, _, window, cx| this.send_enter(window, cx)),
                    )),
            );
        }

        let toggle_label = if self.show_cli {
            "Hide terminal command"
        } else {
            "Run in terminal instead"
        };
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().flex().child(ui::button(
                    "sign-in-toggle-cli",
                    toggle_label,
                    ButtonVariant::Ghost,
                    true,
                    cx.listener(|this, _, _, cx| {
                        this.show_cli = !this.show_cli;
                        cx.notify();
                    }),
                )))
                .when(self.show_cli, |section| {
                    let copy_label = if self.cli_copied { "Copied" } else { "Copy" };
                    section
                        .child(ui::small(
                            "Run this in a terminal on the gateway’s computer if the agent needs a full-screen terminal menu:",
                            cx,
                        ))
                        .child(terminal::command_box(&self.cli_field, cx))
                        .child(div().flex().justify_end().child(ui::button(
                            "sign-in-cli-copy",
                            copy_label,
                            ButtonVariant::Secondary,
                            true,
                            cx.listener(|this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    this.cli_command.clone(),
                                ));
                                this.cli_copied = true;
                                cx.notify();
                            }),
                        )))
                }),
        );

        let mut footer = div().flex().justify_end().gap_2();
        if running {
            footer = footer.child(ui::button(
                "sign-in-cancel",
                if self.cancelling {
                    "Cancelling…"
                } else {
                    "Cancel"
                },
                ButtonVariant::Secondary,
                !self.cancelling,
                cx.listener(|this, _, window, cx| this.cancel(window, cx)),
            ));
        } else if phase == Some(BackendLoginPhase::Succeeded) {
            footer = footer.child(ui::button(
                "sign-in-done",
                "Done",
                ButtonVariant::Primary,
                true,
                |_, window, cx| window.close_dialog(cx),
            ));
        } else if !self.starting {
            let start_label = if phase.is_none() && self.failure.is_none() {
                "Sign in now"
            } else {
                "Try again"
            };
            footer = footer
                .child(ui::button(
                    "sign-in-start",
                    start_label,
                    ButtonVariant::Primary,
                    true,
                    cx.listener(|this, _, window, cx| this.start(window, cx)),
                ))
                .child(ui::button(
                    "sign-in-close",
                    "Close",
                    ButtonVariant::Secondary,
                    true,
                    |_, window, cx| window.close_dialog(cx),
                ));
        }

        body.child(footer)
    }
}
