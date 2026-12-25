//! Every option of `joshua serve` that the engine form has no field of its
//! own for, as Joshua's option catalog lists them.
use crate::forms;
use crate::gateway::{self, Gateway};
use crate::ui::{self, Colors, Tone};
use a206_core::joshua::flags::{option_text, set_option_text, set_switch, switch_on};
use a206_core::{
    Command, ErrorReport, JoshuaFlag, JoshuaOptionCatalog, JoshuaOptionSpec, JoshuaValueKind, Reply,
};
use gpui_kit::component::Disableable as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, Entity, SharedString, Window, div, px};
use std::collections::HashMap;

/// What an option's value is written in.
#[derive(Clone)]
enum Written {
    Line(Entity<InputState>),
    Lines(Entity<TextareaState>),
}

pub struct Options {
    /// Whether the engine runs in this build, which may lack a feature.
    pub embedded: bool,
    pub flags: Vec<JoshuaFlag>,
    catalog: Option<Result<JoshuaOptionCatalog, ErrorReport>>,
    /// The heading whose options show.
    heading: Option<String>,
    find: Entity<InputState>,
    /// The fields made so far, by the option's name.
    written: HashMap<String, Written>,
}

impl Options {
    pub fn new(
        gateway: &Entity<Gateway>,
        flags: Vec<JoshuaFlag>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        gateway::read(
            gateway,
            Command::JoshuaOptions,
            cx,
            |options: &mut Self, result, _| {
                options.catalog = Some(match result {
                    Ok(Reply::JoshuaOptions(catalog)) => Ok(*catalog),
                    Ok(_) => Err(gateway::unexpected("the engine’s options")),
                    Err(report) => Err(report),
                });
            },
        );
        Self {
            embedded: false,
            flags,
            catalog: None,
            heading: None,
            find: forms::line("", "Find an option", window, cx),
            written: HashMap::new(),
        }
    }

    /// The field the value of `spec` is written in.
    fn field(
        &mut self,
        spec: &JoshuaOptionSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Written {
        if let Some(written) = self.written.get(&spec.name) {
            return written.clone();
        }
        let text = option_text(&self.flags, &spec.name);
        let hint = spec.default_text();
        let edited = spec.clone();
        let written = if spec.takes_lines() {
            let field = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 8)
                    .placeholder(hint)
                    .default_value(text)
            });
            cx.subscribe(&field, move |options, field, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = field.read(cx).value().to_string();
                    set_option_text(&mut options.flags, &edited, &text);
                    cx.notify();
                }
            })
            .detach();
            Written::Lines(field)
        } else {
            let field = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(text)
            });
            cx.subscribe(&field, move |options, field, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = field.read(cx).value().to_string();
                    set_option_text(&mut options.flags, &edited, &text);
                    cx.notify();
                }
            })
            .detach();
            Written::Line(field)
        };
        self.written.insert(spec.name.clone(), written.clone());
        written
    }

    fn option(
        &mut self,
        spec: &JoshuaOptionSpec,
        catalog: &JoshuaOptionCatalog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let label: SharedString = format!("--{}", spec.name).into();
        let is_set = self.flags.iter().any(|flag| flag.name == spec.name);
        let lacks = |feature: Option<&str>| self.embedded && !catalog.has(feature);
        let missing = spec.feature.as_deref().filter(|name| lacks(Some(name)));
        // One that is set can still be taken back.
        let unusable = missing.is_some() && !is_set;
        let control = if unusable || spec.kind == JoshuaValueKind::Switch {
            None
        } else if !spec.choices.is_empty() && !spec.repeatable {
            let mut offered: Vec<(String, SharedString)> =
                vec![(String::new(), spec.default_text().into())];
            for choice in &spec.choices {
                let mut words = choice.name.clone();
                if let Some(help) = &choice.help {
                    words = format!("{words}: {help}");
                }
                if lacks(choice.feature.as_deref()) {
                    words.push_str(" (not in this build)");
                }
                offered.push((choice.name.clone(), words.into()));
            }
            let (this, edited) = (cx.entity().downgrade(), spec.clone());
            let current = option_text(&self.flags, &spec.name);
            let menu = ui::choice(label.clone(), &current, offered, move |picked, _, cx| {
                this.update(cx, |options, cx| {
                    set_option_text(&mut options.flags, &edited, &picked);
                    cx.notify();
                })
                .ok();
            });
            Some(div().flex().child(menu).into_any_element())
        } else {
            Some(match self.field(spec, window, cx) {
                Written::Line(field) => {
                    ui::filled(label.clone(), Input::new(&field).aria_label(label.clone()))
                }
                Written::Lines(field) => {
                    let field = Textarea::new(&field).aria_label(label.clone());
                    // Enter adds a line here; it must not submit the form.
                    ui::filled(label.clone(), ui::sends_on_enter().child(field))
                }
            })
        };
        let title: AnyElement = if spec.kind == JoshuaValueKind::Switch {
            let name = spec.name.clone();
            let ticked = Checkbox::new(label.clone())
                .label(label.clone())
                .checked(switch_on(&self.flags, &spec.name))
                .disabled(unusable)
                .on_click(cx.listener(move |options, on: &bool, _, cx| {
                    set_switch(&mut options.flags, &name, *on);
                    cx.notify();
                }));
            ui::marked(label, ticked)
        } else {
            div().child(label).into_any_element()
        };
        let mut help = spec.help.clone();
        if let Some(uses) = spec.uses_hint() {
            help = format!("{help} {uses}");
        }
        let missing = missing.map(|feature| {
            let words = format!("Needs a build with {feature}, which this one lacks.");
            ui::small(words, cx)
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .text_sm()
            .child(title)
            .child(ui::small(help, cx))
            .children(missing)
            .children(control)
    }

    /// The headings, each with how many of its options are set.
    fn headings(
        &self,
        groups: &[(String, Vec<JoshuaOptionSpec>)],
        shown: Option<&String>,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut column = div().flex().flex_col().w(px(190.)).flex_none();
        for (heading, options) in groups {
            let set = options
                .iter()
                .filter(|spec| self.flags.iter().any(|flag| flag.name == spec.name))
                .count();
            let (selector, picked) = (format!("options:{heading}"), heading.clone());
            column = column.child(
                ui::list_row(selector.clone(), shown == Some(heading), cx)
                    .debug_selector(move || selector)
                    .child(ui::clipped(heading.clone()))
                    .when(set > 0, |row| {
                        row.child(ui::chip(format!("{set} set"), Tone::Accent, cx))
                    })
                    .on_click(cx.listener(move |options, _: &ClickEvent, window, cx| {
                        options.heading = Some(picked.clone());
                        options
                            .find
                            .update(cx, |find, cx| find.set_value("", window, cx));
                        cx.notify();
                    })),
            );
        }
        column
    }
}

/// What the build has and lacks, in one line each.
fn build(catalog: &JoshuaOptionCatalog, cx: &App) -> Div {
    let named = |enabled: bool| {
        let features = catalog.features.iter().filter(|f| f.enabled == enabled);
        let names: Vec<&str> = features.map(|feature| feature.name.as_str()).collect();
        names.join(", ")
    };
    let (has, lacks) = (named(true), named(false));
    div()
        .flex()
        .flex_col()
        .child(ui::small(
            format!("Joshua {}, built with {has}.", catalog.version),
            cx,
        ))
        .when(!lacks.is_empty(), |lines| {
            lines.child(ui::small(format!("Not in this build: {lacks}."), cx))
        })
}

impl Render for Options {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let catalog = match &self.catalog {
            None => return div().child(ui::muted("Reading the engine’s options…", cx)),
            Some(Err(report)) => {
                let what = "The engine’s options could not be read";
                return div().child(ui::problem(what, report, cx));
            }
            Some(Ok(catalog)) => catalog.clone(),
        };
        let groups = catalog.groups();
        let wanted = forms::written(&self.find, cx).to_lowercase();
        let first = groups.first().map(|(heading, _)| heading.clone());
        let shown = self.heading.clone().or(first);
        let shown = shown.filter(|_| wanted.is_empty());
        let options: Vec<JoshuaOptionSpec> = if wanted.is_empty() {
            let group = groups
                .iter()
                .find(|(heading, _)| Some(heading) == shown.as_ref());
            group.map(|(_, all)| all.clone()).unwrap_or_default()
        } else {
            let fits = |spec: &&JoshuaOptionSpec| {
                let words = [&spec.name, &spec.help];
                words
                    .iter()
                    .any(|text| text.to_lowercase().contains(&wanted))
            };
            let all = groups.iter().flat_map(|(_, all)| all);
            all.filter(fits).cloned().collect()
        };
        let none = options.is_empty();
        let rows: Vec<Div> = options
            .iter()
            .map(|spec| self.option(spec, &catalog, window, cx))
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .children(self.embedded.then(|| build(&catalog, cx)))
            .child(ui::filled(
                "Find an option",
                Input::new(&self.find).aria_label("Find an option"),
            ))
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(self.headings(&groups, shown.as_ref(), cx))
                    .child(
                        div()
                            .id("engine-options")
                            .flex_1()
                            .min_w_0()
                            .h(px(360.))
                            .overflow_y_scroll()
                            .pl_4()
                            .border_l_1()
                            .border_color(c.border_subtle)
                            .flex()
                            .flex_col()
                            .gap_4()
                            .when(none, |list| {
                                list.child(ui::muted("No option is called that.", cx))
                            })
                            .children(rows),
                    ),
            )
    }
}
