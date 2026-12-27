//! Forms in dialogs. A form stays open until the gateway saved it: a refusal
//! shows inside it, with everything the user wrote.
use crate::dialogs;
use crate::gateway::{self, Gateway};
use crate::ui::{self, Colors};
use a206_core::{Command, ErrorKind, ErrorReport, Reply, Settings};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, Entity, FontWeight, SharedString, Window, div, px};

/// A view that is a form.
pub trait Form: Render + Sized {
    /// What this window is doing about its last submission.
    fn saving(&mut self) -> &mut Saving;
    /// What it still lacks, such as "a name"; it is sent once that is
    /// nothing.
    fn needs(&self, _cx: &App) -> Vec<&'static str> {
        Vec::new()
    }
    /// What a refusal means, over its cause.
    fn refused(&self) -> &'static str {
        "Not saved"
    }
    /// Send what was written, which lacks nothing.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>);
}

/// Where a form's submission stands.
#[derive(Default)]
pub struct Saving {
    pub busy: bool,
    pub failure: Option<ErrorReport>,
}

fn submit<F: Form>(form: &mut F, window: &mut Window, cx: &mut Context<F>) {
    if form.needs(cx).is_empty() {
        form.submit(window, cx);
    }
}

/// Those of `parts` that are not there yet.
pub fn lacking(parts: impl IntoIterator<Item = (bool, &'static str)>) -> Vec<&'static str> {
    parts
        .into_iter()
        .filter(|(there, _)| !there)
        .map(|(_, what)| what)
        .collect()
}

/// Open `form` in a dialog. Enter in a one-line field submits it.
pub fn open<F: Form>(
    title: impl Into<SharedString>,
    width: f32,
    form: Entity<F>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = title.into();
    dialogs::open(window, cx, move |dialog, _, _| {
        let (entered, left) = (form.clone(), form.clone());
        dialog
            .title(title.clone())
            .w(px(width))
            // As its Cancel button, not while it is being saved.
            .on_cancel(move |_, _, cx| left.update(cx, |form, _| !form.saving().busy))
            .on_ok(move |_, window, cx| {
                entered.update(cx, |form, cx| submit(form, window, cx));
                // The form closes its dialog once it is saved.
                false
            })
            .child(form.clone())
    });
}

/// Send a form's `command`. The dialog closes when the gateway took it, and
/// `done` then gets the answer.
pub fn save<F: Form>(
    form: &mut F,
    gateway: &Entity<Gateway>,
    doing: &'static str,
    command: Command,
    window: &Window,
    cx: &mut Context<F>,
    done: impl FnOnce(&mut F, Reply, &mut Context<F>) + 'static,
) {
    let saving = form.saving();
    if std::mem::replace(&mut saving.busy, true) {
        return;
    }
    saving.failure = None;
    gateway::change(
        gateway,
        doing,
        command,
        window,
        cx,
        move |form, result, window, cx| {
            form.saving().busy = false;
            match result {
                Ok(reply) => {
                    window.close_dialog(cx);
                    done(form, reply, cx);
                }
                Err(report) => form.saving().failure = Some(report),
            }
        },
    );
    cx.notify();
}

/// Like [`save`], for a form whose answer is part of the gateway's settings:
/// `change` puts it into the latest ones, or says why it cannot.
pub fn save_settings<F: Form>(
    form: &mut F,
    gateway: &Entity<Gateway>,
    doing: &'static str,
    change: impl FnOnce(&mut Settings) -> Result<(), ErrorReport>,
    window: &Window,
    cx: &mut Context<F>,
    done: impl FnOnce(&mut F, Reply, &mut Context<F>) + 'static,
) {
    let mut settings = gateway.read(cx).settings().clone();
    if let Err(report) = change(&mut settings) {
        form.saving().failure = Some(report);
        cx.notify();
        return;
    }
    let command = Command::SaveSettings(Box::new(settings));
    save(form, gateway, doing, command, window, cx, done);
}

/// Put `after` into `list`: in place of `before` when a form edits that, or
/// at the end. Refused when what it edits is no longer there as it was shown.
pub fn put<T: PartialEq>(
    list: &mut Vec<T>,
    before: Option<&T>,
    after: T,
) -> Result<(), ErrorReport> {
    let Some(before) = before else {
        list.push(after);
        return Ok(());
    };
    let known = list.iter_mut().find(|known| *known == before);
    let known = known.ok_or_else(|| {
        ErrorReport::new(
            ErrorKind::Conflict,
            "it was changed elsewhere since this opened; close it and open it again",
        )
    })?;
    *known = after;
    Ok(())
}

/// Like [`save`], for a command it takes this computer's files to `make`,
/// which must not hold up the window.
pub fn save_made<F: Form>(
    form: &mut F,
    gateway: &Entity<Gateway>,
    doing: &'static str,
    make: impl FnOnce() -> Result<Command, ErrorReport> + Send + 'static,
    window: &Window,
    cx: &mut Context<F>,
    done: impl FnOnce(&mut F, Reply, &mut Context<F>) + 'static,
) {
    let saving = form.saving();
    if std::mem::replace(&mut saving.busy, true) {
        return;
    }
    saving.failure = None;
    let gateway = gateway.clone();
    let made = cx.background_spawn(async move { make() });
    cx.spawn_in(window, async move |form, cx| {
        let made = made.await;
        form.update_in(cx, |form, window, cx| {
            form.saving().busy = false;
            match made {
                Ok(command) => save(form, &gateway, doing, command, window, cx, done),
                Err(report) => form.saving().failure = Some(report),
            }
            cx.notify();
        })
        .ok();
    })
    .detach();
    cx.notify();
}

/// The end of a form: why it was refused, then what it still lacks, Cancel
/// and `verb`.
pub fn footer<F: Form>(
    form: &mut F,
    verb: &'static str,
    cx: &mut Context<F>,
) -> impl IntoElement + use<F> {
    footer_with(form, "Cancel", verb, cx)
}

/// Like [`footer`], for a form that `leave` leaves without undoing what is
/// done already.
pub fn footer_with<F: Form>(
    form: &mut F,
    leave: &'static str,
    verb: &'static str,
    cx: &mut Context<F>,
) -> impl IntoElement + use<F> {
    let leave = leaves(leave, form);
    foot(form, vec![leave], verb, cx)
}

/// Like [`footer`], for a step that `back` goes back from.
pub fn footer_after<F: Form>(
    form: &mut F,
    back: fn(&mut F, &mut Window, &mut Context<F>),
    verb: &'static str,
    cx: &mut Context<F>,
) -> impl IntoElement + use<F> {
    let idle = !form.saving().busy;
    let back = cx.listener(move |form, _, window, cx| back(form, window, cx));
    let back = ui::button("form", "Back", ButtonVariant::Ghost, idle, back);
    let leave = leaves("Cancel", form);
    foot(form, vec![back, leave], verb, cx)
}

/// The end of a form with nothing left to refuse or cancel.
pub fn finished<F: Form>(form: &mut F, cx: &mut Context<F>) -> impl IntoElement + use<F> {
    foot(form, Vec::new(), "Done", cx)
}

/// The button that closes the form.
fn leaves<F: Form>(label: &'static str, form: &mut F) -> AnyElement {
    let idle = !form.saving().busy;
    ui::button(
        "form",
        label,
        ButtonVariant::Ghost,
        idle,
        |_, window, cx| window.close_dialog(cx),
    )
}

fn foot<F: Form>(
    form: &mut F,
    others: Vec<AnyElement>,
    verb: &'static str,
    cx: &mut Context<F>,
) -> impl IntoElement + use<F> {
    let (busy, failure) = {
        let saving = form.saving();
        (saving.busy, saving.failure.clone())
    };
    let needs = form.needs(cx);
    let (ready, refused) = (needs.is_empty(), form.refused());
    div()
        .flex()
        .flex_col()
        .gap_2()
        .pt_2()
        .children(failure.map(|report| ui::problem(refused, &report, cx)))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().when(!ready, |row| {
                    let needs = a206_core::words::listed(&needs);
                    row.child(ui::small(format!("Needs {needs}"), cx))
                }))
                .children(others)
                .child(div().key_context(dialogs::DEFAULT).child(ui::button(
                    "form",
                    verb,
                    ButtonVariant::Primary,
                    ready && !busy,
                    cx.listener(|form, _, window, cx| submit(form, window, cx)),
                ))),
        )
}

/// The fields of a form, one under another.
pub fn fields() -> Div {
    div().flex().flex_col().gap_3()
}

/// A labelled control. `hint` says what the label cannot.
pub fn field(
    label: &'static str,
    hint: Option<&'static str>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    field_with(label.into(), hint.map(Into::into), control, cx)
}

/// Like [`field`], for a label that is not the app's own.
pub fn field_with(
    label: SharedString,
    hint: Option<SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    let c = Colors::of(cx);
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.text)
                .child(label),
        )
        .child(div().key_context(dialogs::FIELD).child(control))
        .children(hint.map(|hint| div().text_xs().text_color(c.muted).child(hint)))
}

/// A one-line field that starts as `value`. The form is drawn again as it
/// changes.
pub fn line<V: 'static>(
    value: impl Into<SharedString>,
    placeholder: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<InputState> {
    let value = value.into();
    let placeholder = placeholder.into();
    let field = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value)
    });
    cx.subscribe(&field, |_, _, _: &InputEvent, cx| cx.notify())
        .detach();
    field
}

/// A field of several lines, `rows` tall at first.
pub fn text<V: 'static>(
    value: impl Into<SharedString>,
    rows: usize,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<TextareaState> {
    let value = value.into();
    let field = cx.new(|cx| {
        TextareaState::new(window, cx)
            .auto_grow(rows, rows.max(12))
            .default_value(value)
    });
    cx.subscribe(&field, |_, _, _: &InputEvent, cx| cx.notify())
        .detach();
    field
}

/// A one-line field under its label, which also names it.
pub fn line_field(
    label: &'static str,
    hint: Option<&'static str>,
    state: &Entity<InputState>,
    cx: &App,
) -> Div {
    let input = Input::new(state).aria_label(label);
    field(label, hint, ui::filled(label, input), cx)
}

/// A field of several lines under its label.
pub fn text_field(
    label: &'static str,
    hint: Option<&'static str>,
    state: &Entity<TextareaState>,
    cx: &App,
) -> Div {
    let input = Textarea::new(state).aria_label(label);
    // Enter adds a line here; it must not also submit the dialog.
    let input = ui::text_frame().child(input);
    field(label, hint, ui::filled(label, input), cx)
}

/// `name`, or with a number after it when that is taken.
pub fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_owned();
    }
    (2..)
        .map(|again: u32| format!("{name}-{again}"))
        .find(|name| !taken(name))
        .unwrap_or_else(|| name.to_owned())
}

/// What was written in `state`, without the space around it.
pub fn written(state: &Entity<InputState>, cx: &App) -> String {
    state.read(cx).value().trim().to_owned()
}

/// What was written in the field of several lines `state`.
pub fn written_text(state: &Entity<TextareaState>, cx: &App) -> String {
    state.read(cx).value().trim().to_owned()
}

/// The text in `state` to the last space: its indentation may mean something,
/// and text nobody changed must be saved as it was.
pub fn whole_text(state: &Entity<TextareaState>, cx: &App) -> String {
    state.read(cx).value().to_string()
}

/// A list of `(label, control)` side by side, wrapping where they must.
pub fn beside(controls: Vec<(&'static str, AnyElement)>, cx: &App) -> Div {
    let mut row = div().flex().flex_wrap().gap_4();
    for (label, control) in controls {
        row = row.child(field(label, None, div().flex().child(control), cx));
    }
    row
}

/// One question whose answer goes to the gateway.
pub struct Question {
    pub title: SharedString,
    pub label: &'static str,
    pub hint: Option<&'static str>,
    /// What the button that sends the answer says.
    pub verb: &'static str,
    /// What the window is doing meanwhile, for a refusal.
    pub doing: &'static str,
    /// What the field starts as.
    pub written: String,
}

/// Ask `question` in a dialog and send the command its answer makes.
pub fn ask(
    question: Question,
    gateway: &Entity<Gateway>,
    window: &mut Window,
    cx: &mut App,
    command: impl Fn(String) -> Command + 'static,
) {
    let gateway = gateway.clone();
    let title = question.title.clone();
    let form = cx.new(|cx| {
        let answer = text(question.written.clone(), 3, window, cx);
        Ask {
            gateway,
            answer,
            question,
            command: Box::new(command),
            saving: Saving::default(),
        }
    });
    open(title, 480., form, window, cx);
}

struct Ask {
    gateway: Entity<Gateway>,
    question: Question,
    answer: Entity<TextareaState>,
    command: Box<dyn Fn(String) -> Command>,
    saving: Saving,
}

impl Form for Ask {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        lacking([(!written_text(&self.answer, cx).is_empty(), "a few words")])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let command = (self.command)(written_text(&self.answer, cx));
        let (gateway, doing) = (self.gateway.clone(), self.question.doing);
        save(self, &gateway, doing, command, window, cx, |_, _, _| {});
    }
}

impl Render for Ask {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (label, hint, verb) = (self.question.label, self.question.hint, self.question.verb);
        fields()
            .child(text_field(label, hint, &self.answer, cx))
            .child(footer(self, verb, cx))
    }
}
