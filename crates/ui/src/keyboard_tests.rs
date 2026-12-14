//! Default focus and default actions (spec GW-013 – GW-016), checked in
//! headless Chrome: each case renders real components, inserts them into a page
//! running `keyboard.js` the way the app's renderer does (after the script is
//! installed), opens its dialog modally, then reports where focus went and
//! which button an Enter in a field pressed.
//!
//! Chrome is required, as for the readable-text check (`CHROME_PATH`).
use crate::forms::FormDialog;
use crate::readable_tests::{chrome, result};
use fc_dioxus::prelude::*;
use std::path::Path;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq)]
enum Case {
    /// A form dialog that can submit, with two one-line fields.
    Form,
    /// The same form while its fields do not hold enough to submit.
    NotReady,
    /// A form whose first field takes several lines.
    Multiline,
    /// A field that handles Enter itself.
    OwnEnter,
    /// A dialog without fields, with Not now and a primary action.
    NoField,
    /// A dialog with two primary actions: none is the default.
    TwoPrimaries,
    /// A one-line field and its button in a group on a page, the field
    /// marked to take focus.
    PageGroup,
    /// A card on a page whose marked button is its default among others.
    MarkedAction,
    /// A form dialog holding a row with a field and a button, not marked as
    /// a group of its own: layout, so Enter there submits the form.
    Row,
    /// The same row marked as its own group.
    ScopedRow,
    /// The marked row while its button is disabled.
    ScopedRowDisabled,
    /// A step flow: its steps are buttons in the body beside the field, with
    /// Back and the step's action in the footer, and a chooser button beside
    /// the field.
    Wizard,
}

#[component]
fn Fixture(case: Case) -> Element {
    let mut first = use_signal(String::new);
    let second = use_signal(String::new);
    let field = |placeholder: &'static str, mut text: Signal<String>| {
        rsx! { Field { label: rsx! { "{placeholder}" },
            Input { value: ReadSignal::from(text), oninput: move |v| text.set(v), placeholder }
        } }
    };
    let form = |ready: bool, body: Element| {
        rsx! { FormDialog { title: "Add a thing".to_string(), submit: "Save".to_string(), ready,
            onsubmit: |_| {}, onclose: |()| {}, {body}
        } }
    };
    let row = |scoped: bool, enabled: bool| {
        let mut name = second;
        let input = rsx! { Input { value: ReadSignal::from(name), oninput: move |v| name.set(v), placeholder: "folder" } };
        let button = rsx! { Button { variant: ButtonVariant::Secondary, availability: Availability::enabled_when(enabled), "New folder" } };
        if scoped {
            rsx! { Cluster { "data-a206-default-scope": "true", {input} {button} } }
        } else {
            rsx! { Cluster { {input} {button} } }
        }
    };
    let body = match case {
        Case::Form => form(
            true,
            rsx! { {field("first", first)} {field("second", second)} },
        ),
        Case::NotReady => form(
            false,
            rsx! { {field("first", first)} {field("second", second)} },
        ),
        Case::Multiline => form(
            true,
            rsx! {
                Field { label: rsx! { "notes" },
                    Textarea { value: ReadSignal::from(first), oninput: move |v| first.set(v), placeholder: "notes" }
                }
                {field("second", second)}
            },
        ),
        Case::OwnEnter => form(
            true,
            rsx! {
                div { "data-a206-enter": "own", {field("first", first)} }
            },
        ),
        Case::NoField => rsx! { Dialog { open: true, onclose: |()| {}, title: rsx! { "Pair" },
            footer: rsx! {
                Button { variant: ButtonVariant::Ghost, "Not now" }
                Button { variant: ButtonVariant::Primary, "Pair gateway" }
            },
            p { "Pairing lets the gateway use credentials." }
        } },
        Case::TwoPrimaries => {
            rsx! { Dialog { open: true, onclose: |()| {}, title: rsx! { "Choose" },
                footer: rsx! {
                    Button { variant: ButtonVariant::Primary, "One" }
                    Button { variant: ButtonVariant::Primary, "Other" }
                },
                {field("first", first)}
            } }
        }
        Case::PageGroup => rsx! {
            Button { "Before" }
            div { "data-a206-default-scope": "true",
                Input { value: ReadSignal::from(first), oninput: move |v| first.set(v), placeholder: "first", "autofocus": "true" }
                Button { variant: ButtonVariant::Secondary, "Add" }
            }
        },
        Case::Row => form(true, rsx! { {field("first", first)} {row(false, true)} }),
        Case::ScopedRow => form(true, rsx! { {field("first", first)} {row(true, true)} }),
        Case::ScopedRowDisabled => form(true, rsx! { {field("first", first)} {row(true, false)} }),
        Case::Wizard => {
            rsx! { Dialog { open: true, onclose: |()| {}, title: rsx! { "Gateway setup" },
                footer: rsx! {
                    Button { variant: ButtonVariant::Secondary, "Back" }
                    Button { variant: ButtonVariant::Primary, "Check connection" }
                },
                Stack {
                    Cluster { Button { variant: ButtonVariant::Ghost, "Where it runs" } Button { variant: ButtonVariant::Ghost, "SSH address" } }
                    Cluster { {field("first", first)} Button { variant: ButtonVariant::Secondary, "Choose…" } }
                }
            } }
        }
        Case::MarkedAction => rsx! {
            Card { "data-a206-default-scope": "true",
                CardBody {
                    {field("first", first)}
                    // A button that opens a dialog is not an action on the field.
                    Cluster { Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog", "Set up two-factor" } }
                }
                CardFooter {
                    Button { variant: ButtonVariant::Primary, "data-a206-default-action": "true", "Unlock vault" }
                    Button { variant: ButtonVariant::Secondary, "Lock vault" }
                }
            }
        },
    };
    rsx! { FutureCss { stylesheets: Stylesheets::Inline, {body} } }
}

/// Where focus went once the case was in the page, and what each Enter, in
/// the fields named, pressed.
struct Seen {
    focus: String,
    pressed: Vec<String>,
}

/// Run `case` in Chrome. With `next_step`, the open dialog's body is then
/// replaced by that markup, as a step flow's next step replaces its fields,
/// and focus is read after that.
fn run(
    chrome: &Path,
    dir: &Path,
    name: &str,
    case: Case,
    enter_in: &[&str],
    next_step: Option<&str>,
) -> Seen {
    let mut dom = VirtualDom::new_with_props(Fixture, FixtureProps { case });
    dom.rebuild_in_place();
    let markup = dioxus_ssr::render(&dom);
    let fields = serde_json::to_string(enter_in).unwrap();
    let next_step = serde_json::to_string(&next_step).unwrap();
    let page = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"></head><body>\
         <div id=\"frame\" tabindex=\"-1\"></div>\
         <template id=\"case\">{markup}</template>\
         <script>{script}</script>\
         <script>addEventListener('load', () => {{\
           const pressed = [];\
           document.addEventListener('click', e => pressed.push(e.target.closest('button')?.textContent.trim() ?? ''), true);\
           document.getElementById('frame').focus();\
           document.body.append(document.getElementById('case').content.cloneNode(true));\
           for (const d of document.querySelectorAll('dialog')) {{ d.removeAttribute('open'); d.showModal(); }}\
           const step = {next_step};\
           setTimeout(() => {{\
             if (step !== null) document.querySelector('dialog .fc-dialog__body').innerHTML = step;\
           }}, 0);\
           setTimeout(() => {{\
             const a = document.activeElement;\
             const focus = !a || a === document.body || a.id === 'frame' ? 'nothing'\
               : a.placeholder ? 'field ' + a.placeholder\
               : a.matches('.fc-dialog__close') ? 'close button'\
               : a.tagName.toLowerCase() + ' ' + a.textContent.trim();\
             const results = [];\
             for (const field of {fields}) {{\
               const before = pressed.length;\
               const node = document.querySelector('[placeholder=\"' + field + '\"]');\
               node.focus();\
               node.dispatchEvent(new KeyboardEvent('keydown', {{ key: 'Enter', bubbles: true, cancelable: true }}));\
               results.push(pressed.slice(before).join(',') || 'nothing');\
             }}\
             const out = document.createElement('pre'); out.id = 'keyboard-result'; out.hidden = true;\
             out.textContent = JSON.stringify({{ focus, pressed: results }});\
             document.body.append(out);\
           }}, 0);\
         }});</script></body></html>",
        script = crate::keyboard::SCRIPT,
    );
    let file = dir.join(format!("{name}.html"));
    std::fs::write(&file, page).unwrap();
    let value = result(chrome, &file, dir, "keyboard-result", name);
    Seen {
        focus: value["focus"].as_str().unwrap_or_default().to_owned(),
        pressed: value["pressed"]
            .as_array()
            .map(|all| {
                all.iter()
                    .map(|one| one.as_str().unwrap_or_default().to_owned())
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// A case's name, the fields Enter is pressed in, where focus goes and what
/// each Enter presses.
type Expectation = (
    &'static str,
    Case,
    &'static [&'static str],
    &'static str,
    &'static [&'static str],
);

#[test]
fn dialogs_and_groups_take_focus_and_run_their_default_action_on_enter() {
    let chrome = chrome();
    let dir = std::env::temp_dir().join(format!("a206-keyboard-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    // (case, field Enter is pressed in, where focus goes, what each Enter presses)
    let cases: [Expectation; 12] = [
        (
            "form",
            Case::Form,
            &["first", "second"],
            "field first",
            &["Save", "Save"],
        ),
        (
            "not-ready",
            Case::NotReady,
            &["second"],
            "field first",
            &["nothing"],
        ),
        (
            "multiline",
            Case::Multiline,
            &["second"],
            "field notes",
            &["Save"],
        ),
        (
            "own-enter",
            Case::OwnEnter,
            &["first"],
            "field first",
            &["nothing"],
        ),
        ("no-field", Case::NoField, &[], "button Pair gateway", &[]),
        (
            "two-primaries",
            Case::TwoPrimaries,
            &["first"],
            "field first",
            &["nothing"],
        ),
        (
            "page-group",
            Case::PageGroup,
            &["first"],
            "field first",
            &["Add"],
        ),
        (
            "marked-action",
            Case::MarkedAction,
            &["first"],
            "nothing",
            &["Unlock vault"],
        ),
        (
            "row",
            Case::Row,
            &["first", "folder"],
            "field first",
            // Unmarked, the row is part of the form: a sub-form is marked.
            &["Save", "Save"],
        ),
        (
            "scoped-row",
            Case::ScopedRow,
            &["first", "folder"],
            "field first",
            &["Save", "New folder"],
        ),
        (
            "wizard",
            Case::Wizard,
            &["first"],
            "field first",
            &["Check connection"],
        ),
        (
            "scoped-row-disabled",
            Case::ScopedRowDisabled,
            &["folder"],
            "field first",
            &["nothing"],
        ),
    ];
    let mut failures = Vec::new();
    for (name, case, fields, focus, pressed) in cases {
        let seen = run(&chrome, &dir, name, case, fields, None);
        if seen.focus != focus {
            failures.push(format!(
                "{name}: focus on {:?}, expected {focus:?}",
                seen.focus
            ));
        }
        if seen.pressed != pressed {
            failures.push(format!(
                "{name}: Enter pressed {:?}, expected {pressed:?}",
                seen.pressed
            ));
        }
    }
    if failures.is_empty() {
        std::fs::remove_dir_all(&dir).ok();
    }
    assert!(
        failures.is_empty(),
        "keyboard defaults (pages in {}):\n{}",
        dir.display(),
        failures.join("\n")
    );
}

/// Enter in a multi-line field adds a line; it never submits.
#[test]
fn enter_in_a_multiline_field_submits_nothing() {
    let chrome = chrome();
    let dir = std::env::temp_dir().join(format!("a206-keyboard-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let seen = run(&chrome, &dir, "notes", Case::Multiline, &["notes"], None);
    assert_eq!(seen.pressed, ["nothing"]);
    std::fs::remove_dir_all(&dir).ok();
}

/// A step flow's next step, replacing the dialog's content with new fields,
/// starts in its first field, though focus was on the previous step's button.
#[test]
fn a_dialogs_next_step_starts_in_its_first_field() {
    let chrome = chrome();
    let dir = std::env::temp_dir().join(format!("a206-keyboard-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let step = "<label>SSH endpoint <input placeholder=\"address\"></label>";
    let seen = run(
        &chrome,
        &dir,
        "step",
        Case::NoField,
        &["address"],
        Some(step),
    );
    assert_eq!(seen.focus, "field address");
    // Enter there presses the step's action.
    assert_eq!(seen.pressed, ["Pair gateway"]);
    std::fs::remove_dir_all(&dir).ok();
}
