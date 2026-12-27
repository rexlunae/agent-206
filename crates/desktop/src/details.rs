//! A conversation's details, in a dialog: overview and context window bar,
//! usage and cost breakdown (including run, conversation, helpers, rates,
//! and API balance), coding-agent backend and capability grants, helpers,
//! instructions read, and conversation actions.
mod tools;

use crate::chat::timing::{self, Selected, balance, context_percent};
use crate::dialogs;
use crate::helpers::Helpers;
use crate::pages::Shell;
use crate::places::Place;
use crate::ui::{self, Colors};
use a206_core::{
    ApprovalMode, Capability, CodingBackend, Command, ErrorKind, ErrorReport, Id, Reply, Settings,
    Snapshot, Tally, Thread, ToolBudget, UsageTotal,
};
use future_css_gpui::components::{Button, ButtonSize, ButtonVariant};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{Disableable, WindowExt};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, FontWeight, SharedString, Window, div, px};
use std::collections::BTreeSet;
use std::ops::Add;
use tools::Tools;

/// Open the details of conversation `id`.
pub fn open(shell: &Shell, id: Id, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| Details::new(shell.clone(), id, window, cx));
    dialogs::open(window, cx, move |dialog, _, _| {
        dialog
            .title("Conversation details")
            .w(px(640.))
            .child(view.clone())
    });
}

struct Details {
    shell: Shell,
    id: Id,
    title: Entity<InputState>,
    budget_base: ToolBudget,
    budget_rounds: Entity<InputState>,
    budget_calls: Entity<InputState>,
    budget_tokens: Entity<InputState>,
    budget_saving: bool,
    budget_error: Option<ErrorReport>,
    tools: Entity<Tools>,
    helpers: Entity<Helpers>,
}

impl Details {
    fn new(shell: Shell, id: Id, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (current_title, current_budget) = {
            let snapshot = &shell.gateway.read(cx).snapshot;
            let thread = snapshot.thread(id);
            (
                thread.map(|t| t.title.clone()).unwrap_or_default(),
                thread.map(|t| t.tool_budget).unwrap_or_default(),
            )
        };
        let title = cx.new(|cx| InputState::new(window, cx).default_value(current_title));
        cx.subscribe(&title, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.rename(cx);
            }
        })
        .detach();
        let budget_rounds = cx
            .new(|cx| InputState::new(window, cx).default_value(current_budget.rounds.to_string()));
        let budget_calls = cx.new(|cx| {
            InputState::new(window, cx).default_value(current_budget.tool_calls.to_string())
        });
        let budget_tokens = cx.new(|cx| {
            InputState::new(window, cx).default_value(budget_tokens_text(current_budget.tokens))
        });
        for field in [&budget_rounds, &budget_calls, &budget_tokens] {
            cx.subscribe(field, |this, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } => this.save_budget(cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            })
            .detach();
        }
        cx.observe_in(&shell.gateway, window, |this, _, window, cx| {
            this.sync_from_snapshot(window, cx);
            cx.notify();
        })
        .detach();
        let helpers = cx.new(|cx| Helpers::new(shell.clone(), id, window, cx));
        let tools = cx.new(|cx| Tools::new(shell.clone(), id, window, cx));
        Self {
            shell,
            id,
            title,
            budget_base: current_budget,
            budget_rounds,
            budget_calls,
            budget_tokens,
            budget_saving: false,
            budget_error: None,
            tools,
            helpers,
        }
    }

    fn sync_from_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let current_budget = snapshot.thread(self.id).map(|t| t.tool_budget);
        if let Some(current) = current_budget {
            let parsed = self.parsed_budget(cx);
            if parsed == Some(self.budget_base) || parsed == Some(current) {
                self.reload_budget_fields(current, window, cx);
            }
        }
    }

    fn parsed_budget(&self, cx: &App) -> Option<ToolBudget> {
        ToolBudget::read(
            &self.budget_rounds.read(cx).value(),
            &self.budget_calls.read(cx).value(),
            &self.budget_tokens.read(cx).value(),
        )
    }

    fn reload_budget_fields(
        &mut self,
        budget: ToolBudget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.budget_base = budget;
        self.budget_error = None;
        self.budget_rounds.update(cx, |s, cx| {
            s.set_value(budget.rounds.to_string(), window, cx)
        });
        self.budget_calls.update(cx, |s, cx| {
            s.set_value(budget.tool_calls.to_string(), window, cx)
        });
        self.budget_tokens.update(cx, |s, cx| {
            s.set_value(budget_tokens_text(budget.tokens), window, cx)
        });
    }

    fn save_budget(&mut self, cx: &mut Context<Self>) {
        if self.budget_saving || !self.shell.gateway.read(cx).ready() {
            return;
        }
        let (current, staffed) = {
            let gateway = self.shell.gateway.read(cx);
            let Some(thread) = gateway.snapshot.thread(self.id) else {
                return;
            };
            (thread.tool_budget, thread.agent.is_some())
        };
        if staffed || self.budget_base != current {
            return;
        }
        let Some(budget) = self.parsed_budget(cx) else {
            return;
        };
        if budget == current {
            return;
        }
        self.budget_saving = true;
        self.budget_error = None;
        let expected = self.budget_base;
        let thread = self.id;
        let this = cx.entity().downgrade();
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.call(
                "Updating run limits",
                Command::UpdateToolBudget {
                    thread,
                    budget,
                    expected,
                },
                cx,
                move |_, result, cx| {
                    this.update(cx, |details, cx| {
                        details.budget_saving = false;
                        match result {
                            Ok(Reply::Ok) => {
                                // Wait for the refreshed snapshot (`current == budget`) to
                                // advance `budget_base`, so an intermediate stale snapshot
                                // cannot revert the user's edited fields.
                                details.budget_error = None;
                            }
                            Ok(_) => {
                                details.budget_error = Some(ErrorReport::new(
                                    ErrorKind::Protocol,
                                    "Unexpected run limit response.",
                                ));
                            }
                            Err(report) => details.budget_error = Some(report),
                        }
                        cx.notify();
                    })
                    .ok();
                },
            );
        });
        cx.notify();
    }

    fn rename(&mut self, cx: &mut Context<Self>) {
        let title = self.title.read(cx).value().trim().to_owned();
        if title.is_empty() {
            return;
        }
        let id = self.id;
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.send(
                "Renaming the conversation",
                Command::RenameThread { id, title },
                cx,
            );
        });
    }

    fn approval_menu(&self, thread: &Thread) -> gpui_kit::AnyElement {
        let gateway = self.shell.gateway.clone();
        let id = thread.id;
        let options = ApprovalMode::ALL
            .map(|mode| (mode, mode.label().into()))
            .into();
        ui::choice(
            "When it asks",
            &thread.approval_mode,
            options,
            move |mode, _, cx| {
                gateway.update(cx, |gateway, cx| {
                    let command = Command::SetApprovalMode { thread: id, mode };
                    gateway.send("Changing when it asks", command, cx);
                });
            },
        )
    }

    /// Whether backend and grant controls can be edited by the user.
    /// Delegated helpers inherit grants, staffed conversations use their
    /// agent's staffing, and active runs cannot change backend grants.
    fn permissions_editable(thread: &Thread) -> bool {
        !thread.state.is_active() && thread.parent.is_none() && thread.agent.is_none()
    }

    fn backend_menu(&self, thread: &Thread, snapshot: &Snapshot, cx: &App) -> gpui_kit::AnyElement {
        let current = match (thread.backend, thread.acp_agent.as_deref()) {
            (CodingBackend::Acp, Some(agent)) => format!("acp:{agent}"),
            (kind, _) => kind.label().to_owned(),
        };
        let current_label: SharedString = match (thread.backend, thread.acp_agent.as_deref()) {
            (CodingBackend::Acp, Some(agent)) => snapshot
                .settings
                .backends
                .iter()
                .filter_map(|b| b.agent.as_ref())
                .find(|a| a.id == agent)
                .map_or_else(|| agent.to_owned(), |a| a.label.clone())
                .into(),
            (kind, _) => kind.label().into(),
        };
        // A coding agent keeps files of its own, which nothing seals.
        let sealed = self.shell.gateway.read(cx).is_sealed();
        if sealed || !Self::permissions_editable(thread) {
            return ui::small(current_label, cx).into_any_element();
        }
        let mut options: Vec<(String, SharedString)> = CodingBackend::ALL
            .into_iter()
            .filter(|kind| {
                *kind == CodingBackend::Native
                    || (*kind != CodingBackend::Acp
                        && snapshot.settings.backends.iter().any(|b| b.kind == *kind))
                    || *kind == thread.backend
            })
            .filter(|kind| *kind != CodingBackend::Acp)
            .map(|kind| (kind.label().to_owned(), kind.label().into()))
            .collect();
        for agent in snapshot
            .settings
            .backends
            .iter()
            .filter_map(|b| b.agent.as_ref())
        {
            options.push((format!("acp:{}", agent.id), agent.label.clone().into()));
        }
        if thread.backend == CodingBackend::Acp && !options.iter().any(|(key, _)| *key == current) {
            let label = thread
                .acp_agent
                .clone()
                .unwrap_or_else(|| CodingBackend::Acp.label().to_owned());
            options.push((current.clone(), label.into()));
        }

        let gateway = self.shell.gateway.clone();
        let thread_snapshot = thread.clone();
        ui::choice(
            "Coding-agent backend",
            &current,
            options,
            move |picked, _, cx| {
                let id = thread_snapshot.id;
                let command = if let Some(agent) = picked.strip_prefix("acp:") {
                    Command::SetAcpAgent {
                        thread: id,
                        agent: agent.to_owned(),
                        capabilities: thread_snapshot.kept_on(CodingBackend::Acp),
                    }
                } else if let Some(backend) = CodingBackend::ALL
                    .into_iter()
                    .find(|kind| kind.label() == picked)
                {
                    Command::SetBackend {
                        thread: id,
                        backend,
                        capabilities: thread_snapshot.kept_on(backend),
                    }
                } else {
                    return;
                };
                gateway.update(cx, |gateway, cx| {
                    gateway.send("Changing the coding backend", command, cx);
                });
            },
        )
    }

    fn grants_section(&self, thread: &Thread, snapshot: &Snapshot, cx: &App) -> gpui_kit::Div {
        let c = Colors::of(cx);
        let editable = Self::permissions_editable(thread);
        let mut list = div().flex().flex_col().gap_1p5();
        for cap in thread.backend.grantable().iter().copied() {
            let needs_project = cap.toward_project() && thread.project.is_none();
            let ceiling_allows = thread.mode.ceiling().contains(&cap);
            let enabled = editable && !needs_project && ceiling_allows;
            let checked = thread.grant.capabilities.contains(&cap);
            let current_grants = thread.grant.capabilities.clone();
            let backend = thread.backend;
            let acp_agent = thread.acp_agent.clone();
            let id = thread.id;
            let has_project = thread.project.is_some();
            let ceiling = thread.mode.ceiling();
            let gateway = self.shell.gateway.clone();
            let label = cap.label();
            list = list.child(
                Checkbox::new(SharedString::from(format!("details-cap-{cap:?}")))
                    .label(label)
                    .checked(checked)
                    .disabled(!enabled)
                    .on_click(move |on, _, cx| {
                        let mut next: BTreeSet<Capability> = current_grants
                            .iter()
                            .copied()
                            .filter(|c| backend.grantable().contains(c))
                            .filter(|c| ceiling.contains(c))
                            .filter(|c| has_project || !c.toward_project())
                            .collect();
                        cap.toggle_in(&mut next, *on);
                        let command = match (backend, acp_agent.clone()) {
                            (CodingBackend::Acp, Some(agent)) => Command::SetAcpAgent {
                                thread: id,
                                agent,
                                capabilities: next,
                            },
                            (backend, _) => Command::SetBackend {
                                thread: id,
                                backend,
                                capabilities: next,
                            },
                        };
                        gateway.update(cx, |gateway, cx| {
                            gateway.send("Updating tool grants", command, cx);
                        });
                    }),
            );
        }

        let grantable_defaults: BTreeSet<Capability> = snapshot
            .settings
            .default_capabilities_for(thread.mode)
            .into_iter()
            .filter(|cap| thread.backend.grantable().contains(cap))
            .collect();
        let defaults: BTreeSet<Capability> = grantable_defaults
            .iter()
            .copied()
            .filter(|cap| thread.project.is_some() || !cap.toward_project())
            .collect();
        // Keep the button enabled for intentionally empty mode defaults so
        // users can reset existing grants; disable only when defaults require
        // a project that this conversation does not have.
        let defaults_need_project = !grantable_defaults.is_empty() && defaults.is_empty();
        let gateway_defaults = self.shell.gateway.clone();
        let backend = thread.backend;
        let acp_agent = thread.acp_agent.clone();
        let tid = thread.id;
        let apply_defaults = ui::button(
            "details-apply-mode-defaults",
            format!("Apply {} defaults", thread.mode.label()),
            ButtonVariant::Secondary,
            editable && !defaults_need_project,
            move |_, _, cx| {
                let command = match (backend, acp_agent.clone()) {
                    (CodingBackend::Acp, Some(agent)) => Command::SetAcpAgent {
                        thread: tid,
                        agent,
                        capabilities: defaults.clone(),
                    },
                    (backend, _) => Command::SetBackend {
                        thread: tid,
                        backend,
                        capabilities: defaults.clone(),
                    },
                };
                gateway_defaults.update(cx, |gateway, cx| {
                    gateway.send("Applying mode default grants", command, cx);
                });
            },
        );

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(list)
            .when(thread.project.is_none(), |col| {
                col.child(
                    div()
                        .text_xs()
                        .text_color(c.muted)
                        .child("Open a project conversation to grant workspace and git tools."),
                )
            })
            .child(div().flex().justify_start().child(apply_defaults))
    }

    fn budgets_section(
        &self,
        thread: &Thread,
        snapshot: &Snapshot,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let c = Colors::of(cx);
        let current = thread.tool_budget;
        let staffed = thread.agent.is_some();
        let inherited = effective_budget(&snapshot.threads, thread.id);
        let parsed = self.parsed_budget(cx);
        let stale = self.budget_base != current;
        let disabled = staffed || self.budget_saving || !ready;
        let can_save = !disabled && !stale && parsed.is_some() && parsed != Some(current);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(staffed, |col| {
                col.child(ui::small(
                    "Managed by this agent's staffing; edit run limits on the agent's project staffing.",
                    cx,
                ))
            })
            .children(inherited.filter(|budget| *budget != current).map(|budget| {
                let budget = budget_description(budget);
                ui::small(format!("With the limits of what started it: {budget}"), cx)
            }))
            .child(ui::field_row(
                "Model rounds",
                ui::filled(
                    "Budget model rounds",
                    Input::new(&self.budget_rounds)
                        .id("details-budget-rounds")
                        .aria_label("Model rounds")
                        .disabled(disabled),
                ),
                cx,
            ))
            .child(ui::field_row(
                "Tool calls",
                ui::filled(
                    "Budget tool calls",
                    Input::new(&self.budget_calls)
                        .id("details-budget-calls")
                        .aria_label("Tool calls")
                        .disabled(disabled),
                ),
                cx,
            ))
            .child(ui::field_row(
                "Token budget",
                ui::filled(
                    "Budget token limit",
                    Input::new(&self.budget_tokens)
                        .id("details-budget-tokens")
                        .aria_label("Token budget")
                        .disabled(disabled),
                ),
                cx,
            ))
            .when(parsed.is_none(), |col| {
                col.child(
                    div().text_xs().text_color(c.warning_text).child(format!(
                        "Enter whole numbers: 1–{} rounds, 0–{} calls, and a positive token budget or blank.",
                        ToolBudget::MAX,
                        ToolBudget::MAX
                    )),
                )
            })
            .when(stale, |col| {
                col.child(
                    div()
                        .text_xs()
                        .text_color(c.warning_text)
                        .child("Saved limits changed while you were editing. Reload before saving."),
                )
            })
            .when_some(self.budget_error.as_ref(), |col, report| {
                col.child(ui::problem("Run limit update error", report, cx))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::marked(
                        "Save limits",
                        Button::new("details-save-limits", "Save limits")
                            .variant(ButtonVariant::Primary)
                            .size(ButtonSize::Sm)
                            .disabled(!can_save)
                            .on_click(cx.listener(|this, _, _, cx| this.save_budget(cx))),
                    ))
                    .child(ui::marked(
                        "Reload saved limits",
                        Button::new("details-reload-limits", "Reload saved limits")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .disabled(disabled)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.reload_budget_fields(current, window, cx);
                                cx.notify();
                            })),
                    )),
            )
    }
}

fn effective_budget(threads: &[Thread], id: Id) -> Option<ToolBudget> {
    let mut next = Some(id);
    let mut seen = BTreeSet::new();
    let mut budget: Option<ToolBudget> = None;
    while let Some(id) = next {
        if !seen.insert(id) {
            return None;
        }
        let thread = threads.iter().find(|t| t.id == id)?;
        budget = Some(budget.map_or(thread.tool_budget, |b| b.intersect(thread.tool_budget)));
        next = thread.parent;
    }
    budget
}

fn budget_tokens_text(limit: Option<u64>) -> String {
    limit.map(|n| n.to_string()).unwrap_or_default()
}

fn budget_description(budget: ToolBudget) -> String {
    format!(
        "{} model rounds · {} tool calls · {}",
        budget.rounds,
        budget.tool_calls,
        budget
            .tokens
            .map(|n| format!("{n} tokens"))
            .unwrap_or_else(|| "no token budget set".into())
    )
}

fn section_heading(title: &'static str, cx: &App) -> gpui_kit::Div {
    let c = Colors::of(cx);
    div()
        .pt_2()
        .border_t_1()
        .border_color(c.border_subtle)
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c.muted)
        .child(title)
}

impl Render for Details {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let gateway = self.shell.gateway.read(cx);
        let snapshot = gateway.snapshot.clone();
        let Some(full_thread) = snapshot.thread(self.id) else {
            return div().child(ui::muted("This conversation is gone.", cx));
        };
        let speed = timing::latest_rate(full_thread).map(timing::rate);
        let thread = crate::chat::conversation::without_messages(full_thread);
        let selected = Selected::of(&snapshot, &thread);
        let model_info = selected.model;
        let model = crate::chat::composer::answers_with(&thread, &snapshot)
            .unwrap_or_else(|| "None chosen".to_owned());
        let used_input = thread.usage.as_ref().and_then(|u| u.input_tokens);
        let ctx_limit = model_info.and_then(|m| m.context_limit);
        let out_limit = model_info.and_then(|m| m.output_limit);
        let ctx_pct = context_percent(used_input, ctx_limit);
        let context = crate::chat::composer::context_words(&thread, &snapshot)
            .unwrap_or_else(|| "Unknown".to_owned());

        let total = &thread.usage_total;
        let last_req = thread
            .usage
            .as_ref()
            .and_then(|u| in_out(u.input_tokens, u.output_tokens));
        let this_run = thread
            .run_usage
            .as_ref()
            .and_then(|u| in_out(u.input_tokens, u.output_tokens));
        let run_cost = thread
            .run_usage
            .as_ref()
            .and_then(|u| u.cost)
            .map(|v| format!("{v:.6}"));
        let tokens = tokens_used(total);
        let conv_costs = costs(total, &snapshot.settings);
        let balance = balance(selected.catalog).unwrap_or_else(|| "Unknown".to_owned());
        let input_rate = model_info
            .and_then(|m| m.input_cost_per_token)
            .map(|v| format!("{:.4} / 1M", v * 1_000_000.0));
        let output_rate = model_info
            .and_then(|m| m.output_cost_per_token)
            .map(|v| format!("{:.4} / 1M", v * 1_000_000.0));

        let has_helpers = snapshot.threads.iter().any(|t| t.parent == Some(thread.id));
        let family_usage = has_helpers.then(|| {
            let family = UsageTotal::with_subagents(&snapshot.threads, thread.id);
            (tokens_used(&family), costs(&family, &snapshot.settings))
        });

        let project = thread
            .project
            .and_then(|p| snapshot.projects.iter().find(|x| x.id == p))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "None".to_owned());
        let id = self.id;
        let source = thread.forked_from.and_then(|(source, _)| {
            let source = snapshot.thread(source)?;
            Some((source.id, source.title.clone()))
        });
        let instructions: Vec<String> = thread
            .instructions
            .iter()
            .map(|file| format!("{} ({:?})", file.path, file.status))
            .collect();

        let ready = gateway.ready();
        let backend_menu = self.backend_menu(&thread, &snapshot, cx);
        let grants = self.grants_section(&thread, &snapshot, cx);
        let budgets = (thread.backend == CodingBackend::Native)
            .then(|| self.budgets_section(&thread, &snapshot, ready, cx));
        let tool_permissions = (thread.backend == CodingBackend::Native).then(|| {
            let tools = self.tools.clone();
            let summary = SharedString::from(tools.read(cx).summary());
            let open = ui::button(
                "tool-permissions",
                "Tool permissions…",
                ButtonVariant::Secondary,
                true,
                move |_, window, cx| Tools::open(&tools, window, cx),
            );
            let line = div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .child(ui::clipped(summary))
                .child(open);
            ui::field_row("Tools", line, cx)
        });

        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::field_row(
                "Title",
                div()
                    .w_full()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.title)))
                    .child(
                        Button::new("rename", "Rename")
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _, _, cx| this.rename(cx))),
                    ),
                cx,
            ))
            .child(ui::field_row("Model", SharedString::from(model), cx))
            .child(ui::field_row("Mode", thread.mode.label(), cx))
            .when(thread.backend == CodingBackend::Native, |col| {
                col.child(ui::field_row("Approvals", self.approval_menu(&thread), cx))
            })
            .child(ui::field_row("Project", SharedString::from(project), cx))
            .children(ctx_pct.map(|pct| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        Progress::new("details-context-progress")
                            .accessibility_label("Context window used")
                            .value(pct),
                    )
                    .child(ui::small(
                        format!("{pct:.1}% of the context window used ({context})"),
                        cx,
                    ))
            }))
            .child(section_heading("Usage and cost", cx))
            .child(ui::field_row("Context", SharedString::from(context), cx))
            .children(
                ctx_limit
                    .map(|l| ui::field_row("Context limit", SharedString::from(grouped(l)), cx)),
            )
            .children(
                out_limit
                    .map(|l| ui::field_row("Output limit", SharedString::from(grouped(l)), cx)),
            )
            .children(last_req.map(|v| ui::field_row("Last request", SharedString::from(v), cx)))
            .children(this_run.map(|v| ui::field_row("This run", SharedString::from(v), cx)))
            .children(run_cost.map(|v| ui::field_row("Run cost", SharedString::from(v), cx)))
            .child(ui::field_row(
                "Conversation",
                SharedString::from(tokens),
                cx,
            ))
            .child(ui::field_row(
                "Conversation cost",
                SharedString::from(conv_costs),
                cx,
            ))
            .children(family_usage.map(|(fam_tokens, fam_cost)| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(ui::field_row(
                        "With helpers",
                        SharedString::from(fam_tokens),
                        cx,
                    ))
                    .child(ui::field_row(
                        "Cost with helpers",
                        SharedString::from(fam_cost),
                        cx,
                    ))
            }))
            .children(speed.map(|s| ui::field_row("Latest speed", SharedString::from(s), cx)))
            .children(input_rate.map(|r| ui::field_row("Input rate", SharedString::from(r), cx)))
            .children(output_rate.map(|r| ui::field_row("Output rate", SharedString::from(r), cx)))
            .child(ui::field_row(
                "Account balance",
                SharedString::from(balance),
                cx,
            ))
            .child(section_heading("Engine and grants", cx))
            .child(ui::field_row("Backend", backend_menu, cx))
            .child(ui::field_row("Tool grants", grants, cx))
            .children(tool_permissions)
            .children(budgets.map(|b| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(section_heading("Run limits", cx))
                    .child(b)
            }))
            .child(section_heading("Helpers", cx))
            .child(self.helpers.clone())
            .when(!instructions.is_empty(), |column| {
                column
                    .child(section_heading("Instructions", cx))
                    .child(ui::field_row(
                        "Instructions read",
                        div().flex().flex_col().children(
                            instructions
                                .into_iter()
                                .map(|line| div().text_xs().child(line)),
                        ),
                        cx,
                    ))
            })
            .children(source.map(|(source, title)| {
                let open = cx.listener(move |this, _, window, cx| {
                    window.close_all_dialogs(cx);
                    this.shell.go(Place::Chat(Some(source)), window, cx);
                });
                let link = Button::new("forked-from", title)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .on_click(open);
                ui::field_row("Forked from", link, cx)
            }));

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(body)
            .child(div().h(px(1.)).bg(c.border_subtle))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("compact", "Compact now")
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.shell.gateway.update(cx, |gateway, cx| {
                                    gateway.send(
                                        "Compacting",
                                        Command::CompactThread { thread: id },
                                        cx,
                                    );
                                });
                            })),
                    )
                    .child(div().flex_1())
                    .child(ui::button(
                        id,
                        "Delete",
                        ButtonVariant::Danger,
                        true,
                        cx.listener(move |this, _, window, cx| {
                            crate::chat::delete(&this.shell, id, window, cx);
                        }),
                    )),
            )
    }
}

fn in_out(input: Option<u64>, output: Option<u64>) -> Option<String> {
    let parts: Vec<_> = [(input, "in"), (output, "out")]
        .into_iter()
        .filter_map(|(count, side)| count.map(|count| format!("{} {side}", grouped(count))))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// A summed figure, as far as it was reported.
enum Reported<T> {
    /// The whole of what was used.
    Exactly(T),
    /// Some requests did not report it.
    AtLeast(T),
}

/// What was reported of a summed figure, if anything was.
fn reported<T>(total: &UsageTotal, tally: &Tally<T>) -> Option<Reported<T>>
where
    T: Copy + Default + PartialEq + Add<Output = T>,
{
    match total.exact(tally) {
        Some(_) if total.reports == 0 => None,
        Some(sum) => Some(Reported::Exactly(sum)),
        None => tally.at_least().map(Reported::AtLeast),
    }
}

/// Every digit of `n`, in groups of three.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut words = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            words.push(',');
        }
        words.push(digit);
    }
    words
}

/// The tokens a conversation used, as far as its providers said.
fn tokens_used(total: &UsageTotal) -> String {
    let words = |tally| match reported(total, tally) {
        Some(Reported::Exactly(sum)) => Some(grouped(sum)),
        Some(Reported::AtLeast(sum)) => Some(format!("at least {}", grouped(sum))),
        None => None,
    };
    let (sent, received) = (words(&total.input_tokens), words(&total.output_tokens));
    if sent.is_none() && received.is_none() {
        return "Unknown".to_owned();
    }
    let unknown = || "unknown".to_owned();
    format!(
        "{} in · {} out",
        sent.unwrap_or_else(unknown),
        received.unwrap_or_else(unknown)
    )
}

/// What a conversation cost by provider. Each provider reports an amount in
/// units of its own, so no currency is named and none are added up.
fn costs(total: &UsageTotal, settings: &Settings) -> String {
    let costs: Vec<String> = total
        .costs
        .iter()
        .filter_map(|cost| {
            let amount = match reported(total, &cost.cost)? {
                Reported::Exactly(sum) => format!("{sum:.6}"),
                // Rounded down, or it would claim more than was reported.
                Reported::AtLeast(sum) => {
                    format!("at least {:.6}", (sum * 1e6).floor() / 1e6)
                }
            };
            let provider = settings
                .providers
                .iter()
                .find(|provider| provider.id == cost.provider)
                .map_or("a removed provider", |provider| provider.label.as_str());
            Some(format!("{amount} in {provider}’s units"))
        })
        .collect();
    if costs.is_empty() {
        "Unknown".to_owned()
    } else {
        costs.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Usage;

    fn usage(input: Option<u64>, output: Option<u64>, cost: Option<f64>) -> Usage {
        Usage {
            input_tokens: input,
            output_tokens: output,
            cost,
        }
    }

    #[test]
    fn a_figure_nobody_reported_is_unknown_and_a_partial_one_a_lower_bound() {
        let settings = Settings::default();
        let provider = Id::new_v4();
        let mut total = UsageTotal::started();
        assert_eq!(tokens_used(&total), "Unknown");
        total.record(provider, &usage(None, None, None));
        assert_eq!(tokens_used(&total), "Unknown");
        assert_eq!(costs(&total, &settings), "Unknown");
        total.record(provider, &usage(Some(400), None, Some(0.25)));
        assert_eq!(tokens_used(&total), "at least 400 in · unknown out");
        assert_eq!(
            costs(&total, &settings),
            "at least 0.250000 in a removed provider’s units"
        );
        // One provider's silence says nothing about another's.
        total.record(Id::new_v4(), &usage(Some(1), Some(1), None));
        assert_eq!(
            costs(&total, &settings),
            "at least 0.250000 in a removed provider’s units"
        );
        let mut total = UsageTotal::started();
        total.record(provider, &usage(Some(400), Some(20), None));
        assert_eq!(tokens_used(&total), "400 in · 20 out");
        // A lower bound is never above what was reported, and nothing used is
        // a report of its own.
        let mut total = UsageTotal::started();
        total.record(provider, &usage(None, None, None));
        total.record(
            provider,
            &usage(Some(1_234_560), Some(0), Some(0.000_001_9)),
        );
        assert_eq!(
            tokens_used(&total),
            "at least 1,234,560 in · at least 0 out"
        );
        assert_eq!(
            costs(&total, &settings),
            "at least 0.000001 in a removed provider’s units"
        );
        let free = Id::new_v4();
        let mut total = UsageTotal::default();
        total.record(free, &usage(None, None, Some(0.0)));
        assert_eq!(
            costs(&total, &settings),
            "at least 0.000000 in a removed provider’s units"
        );
    }
}
