//! Building `joshua` on an engine's computer: with which GPU support, and
//! how far it is.
use super::{computer, engine};
use crate::gateway;
use crate::pages::Shell;
use crate::ui;
use a206_core::joshua::build::backend_names;
use a206_core::{Command, ErrorReport, Id, JoshuaBackend, JoshuaHostBackends, JoshuaInstanceState};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, ScrollHandle, Window, div, px};
use std::collections::BTreeSet;

pub fn open(shell: &Shell, id: Id, window: &mut Window, cx: &mut App) {
    let known = engine(shell, id, cx);
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let chosen = known.as_ref().and_then(|e| e.config.build_backends.clone());
        let host = known.as_ref().and_then(|e| e.host_backends.as_ref());
        let start = chosen.clone();
        Install {
            shell: shell.clone(),
            engine: id,
            choose: chosen.is_some(),
            backends: start
                .or_else(|| host.map(JoshuaHostBackends::recommended))
                .unwrap_or_default()
                .into_iter()
                .collect(),
            busy: false,
            failure: None,
            log: ScrollHandle::new(),
            lines: 0,
        }
    });
    let titled = shell.clone();
    ui::show(
        move |cx| {
            engine(&titled, id, cx).map_or_else(
                || "Install Joshua".into(),
                |engine| format!("Install Joshua on {}", computer(&engine.config)).into(),
            )
        },
        620.,
        view,
        window,
        cx,
    );
}

struct Install {
    shell: Shell,
    engine: Id,
    /// Whether the user picks the backends, rather than what the computer
    /// has.
    choose: bool,
    backends: BTreeSet<JoshuaBackend>,
    busy: bool,
    failure: Option<ErrorReport>,
    log: ScrollHandle,
    /// How many lines the log had when it was last drawn, to follow its end.
    lines: usize,
}

impl Install {
    fn wanted(&self) -> Option<Vec<JoshuaBackend>> {
        self.choose
            .then(|| self.backends.iter().copied().collect::<Vec<_>>())
    }

    /// Save which backends it is built with when that changed, then build it.
    fn start(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(engine) = engine(&self.shell, self.engine, cx) else {
            return;
        };
        self.busy = true;
        self.failure = None;
        let mut config = engine.config;
        let wanted = self.wanted();
        if config.build_backends == wanted {
            self.build(window, cx);
            return;
        }
        config.build_backends = wanted;
        let engine_id = self.engine;
        let this = cx.entity().downgrade();
        // Run the save -> install chain on the gateway entity so closing the
        // dialog while saving still triggers the build.
        self.shell.gateway.clone().update(cx, |gateway, cx| {
            let command = Command::SaveJoshuaInstance { config };
            gateway.call(
                "Saving the GPU support",
                command,
                cx,
                move |gateway, result, cx| {
                    if let Err(report) = result {
                        this.update(cx, |view, cx| {
                            view.busy = false;
                            view.failure = Some(report);
                            cx.notify();
                        })
                        .ok();
                        return;
                    }
                    let install = Command::InstallJoshua {
                        id: engine_id,
                        update: true,
                    };
                    gateway.call("Installing Joshua", install, cx, move |_, result, cx| {
                        this.update(cx, |view, cx| {
                            view.busy = false;
                            view.failure = result.err();
                            cx.notify();
                        })
                        .ok();
                    });
                },
            );
        });
        cx.notify();
    }

    fn build(&mut self, window: &Window, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        // Asked for by hand, so what is there is built again.
        let command = Command::InstallJoshua {
            id: self.engine,
            update: true,
        };
        gateway::change(
            &gateway,
            "Installing Joshua",
            command,
            window,
            cx,
            |this: &mut Self, result, _, _| {
                this.busy = false;
                this.failure = result.err();
            },
        );
        cx.notify();
    }

    fn support(&self, engine: &JoshuaInstanceState, cx: &mut Context<Self>) -> Div {
        let host = engine.host_backends.as_ref();
        let found = match host {
            Some(host) => format!(
                "What this computer has: {}",
                backend_names(&host.recommended())
            ),
            None => "What this computer has, found when it is installed".to_owned(),
        };
        let this = cx.entity().downgrade();
        let how = ui::choice(
            "GPU support",
            &self.choose,
            vec![(false, found.into()), (true, "Let me choose".into())],
            move |choose, _, cx| {
                this.update(cx, |install, cx| {
                    install.choose = choose;
                    cx.notify();
                })
                .ok();
            },
        );
        let mut control = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().flex().child(how));
        if self.choose {
            let this = cx.entity().downgrade();
            let options = JoshuaBackend::ALL.map(|backend| {
                let label = if backend.experimental() {
                    format!("{} (experimental)", backend.label())
                } else {
                    backend.label().to_owned()
                };
                (backend, label)
            });
            control = control
                .child(ui::checks(
                    "Backend",
                    options,
                    &self.backends,
                    move |backend, on, _, cx| {
                        this.update(cx, |install, cx| {
                            if on {
                                install.backends.insert(backend);
                            } else {
                                install.backends.remove(&backend);
                            }
                            cx.notify();
                        })
                        .ok();
                    },
                ))
                .when(self.backends.is_empty(), |column| {
                    column.child(ui::small("It will run on the CPU only.", cx))
                });
        }
        let missing = host.filter(|host| !host.missing_toolkit.is_empty());
        let missing = missing.map(|host| {
            format!(
                "It has a GPU for {}, but not the toolkit that builds for it.",
                backend_names(&host.missing_toolkit)
            )
        });
        crate::forms::field_with("GPU support".into(), missing.map(Into::into), control, cx)
    }
}

impl Render for Install {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(engine) = engine(&self.shell, self.engine, cx) else {
            return div().child(ui::muted("This engine was removed.", cx));
        };
        let running = engine.deploy_running;
        let there = engine.installed_version.is_some();
        let ready = self.shell.gateway.read(cx).ready();
        if engine.deploy_log.len() != self.lines {
            self.lines = engine.deploy_log.len();
            self.log.scroll_to_bottom();
        }
        let installed = match (&engine.installed_version, engine.built_backends()) {
            (None, _) => "Not found".to_owned(),
            (Some(version), Some(built)) => format!("{version}, for {}", backend_names(&built)),
            (Some(version), None) => format!("{version}, not built by Agent 206"),
        };
        let log = (!engine.deploy_log.is_empty()).then(|| {
            let lines = engine.deploy_log.iter().cloned();
            div()
                .id("install-log")
                .track_scroll(&self.log)
                .h(px(220.))
                .overflow_y_scroll()
                .child(ui::code(lines.collect::<Vec<_>>().join("\n"), cx))
        });
        let verb = match (running, there) {
            (true, _) => "Installing…",
            (false, true) => "Reinstall",
            (false, false) => "Install",
        };
        let buttons = div()
            .flex()
            .justify_end()
            .gap_2()
            .child(ui::button(
                "install",
                "Close",
                ButtonVariant::Ghost,
                true,
                |_, window, cx| window.close_dialog(cx),
            ))
            .child(ui::button(
                "install",
                verb,
                ButtonVariant::Primary,
                ready && !running && !self.busy,
                cx.listener(|install, _, window, cx| install.start(window, cx)),
            ));
        let build = "Building takes a few minutes and goes on when this is closed.";
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::field_row("Installed", installed, cx))
            .children(
                engine
                    .commit_summary()
                    .map(|commit| ui::field_row("Built from commit", commit, cx)),
            )
            .children((!running).then(|| self.support(&engine, cx)))
            .child(ui::small(build, cx))
            .children(log)
            .children(
                self.failure
                    .as_ref()
                    .map(|report| ui::problem("It was not started", report, cx)),
            )
            .child(buttons)
    }
}
