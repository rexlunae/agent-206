//! Making an environment, and changing how it looks and when it locks.
use super::{icon, tone, unlock};
use crate::forms::{self, Form, Saving};
use crate::ui::{self, Colors, Pressable as _, Shades as _};
use crate::vault::{Vault, confirmed};
use a206_core::{ErrorKind, ErrorReport};
use a206_runtime::environments::{
    Answer, Ask, COLORS, DEFAULT_LOCK_MINUTES, EnvironmentDraft, EnvironmentRecord, ICONS,
    MAX_ENVIRONMENT_NAME, lock_minutes, same_name,
};
use future_css_gpui::components::{Icon, IconSize};
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, Entity, Window, div, px};

/// Make an environment, and open it once the user confirmed it is them.
pub fn create(vault: &Entity<Vault>, window: &mut Window, cx: &mut App) {
    open("New environment", vault, None, window, cx);
}

/// Change the environment `known`.
pub fn edit(vault: &Entity<Vault>, known: &EnvironmentRecord, window: &mut Window, cx: &mut App) {
    open("Edit environment", vault, Some(known.clone()), window, cx);
}

fn open(
    title: &'static str,
    vault: &Entity<Vault>,
    known: Option<EnvironmentRecord>,
    window: &mut Window,
    cx: &mut App,
) {
    let draft = known.as_ref().map(|known| known.draft.clone());
    let draft = draft.unwrap_or_else(|| EnvironmentDraft {
        name: String::new(),
        icon: ICONS[0].0.to_owned(),
        color: COLORS[0].0.to_owned(),
        lock_minutes: DEFAULT_LOCK_MINUTES,
    });
    let form = cx.new(|cx| EnvironmentForm {
        vault: vault.clone(),
        known,
        name: forms::line(draft.name, "Research", window, cx),
        minutes: forms::line(draft.lock_minutes.to_string(), "", window, cx),
        icon: draft.icon,
        color: draft.color,
        saving: Saving::default(),
    });
    forms::open(title, 460., form, window, cx);
}

struct EnvironmentForm {
    vault: Entity<Vault>,
    /// The one it changes.
    known: Option<EnvironmentRecord>,
    name: Entity<InputState>,
    icon: String,
    color: String,
    minutes: Entity<InputState>,
    saving: Saving,
}

impl EnvironmentForm {
    /// Whether another environment has the name that is written.
    fn is_taken(&self, cx: &App) -> bool {
        let name = forms::written(&self.name, cx);
        let known = self.vault.read(cx).environments.as_ref();
        let mut all = known.into_iter().flatten().flat_map(|all| all.iter());
        all.any(|other| {
            Some(other.record.id) != self.known.as_ref().map(|known| known.id)
                && same_name(&other.record.draft.name, &name)
        })
    }

    fn save(&mut self, record: EnvironmentRecord, window: &Window, cx: &mut Context<Self>) {
        let ask = Ask::Change(record.id, record.draft);
        let ask = crate::vault::Ask::Environments(ask);
        let vault = self.vault.clone();
        let doing = "Changing the environment";
        crate::vault::save(self, &vault, doing, ask, window, cx, |_, _, _, _| {});
    }

    /// Make the environment, then unlock it and open its window. Once it is
    /// made the dialog has done its part: what fails then is told in the
    /// window's banner, and the list has the environment to open.
    fn create(&mut self, draft: EnvironmentDraft, window: &Window, cx: &mut Context<Self>) {
        let Some(broker) = self.vault.read(cx).broker() else {
            return;
        };
        if std::mem::replace(&mut self.saving.busy, true) {
            return;
        }
        self.saving.failure = None;
        let vault = self.vault.downgrade();
        cx.spawn_in(window, async move |form, cx| {
            let ask = || broker.environments(Ask::Create(draft.clone()));
            let made = confirmed(&vault, "Creating the environment", ask, cx).await;
            let id = match made {
                Some(Ok(Answer::Kept(record))) => Ok(record.id),
                Some(Ok(_)) => Err(Some(ErrorReport::new(
                    ErrorKind::Protocol,
                    "the vault answered something unexpected",
                ))),
                Some(Err(failure)) => Err(Some(failure.report)),
                // The user turned back: what they wrote stays.
                None => Err(None),
            };
            form.update_in(cx, |form, window, cx| {
                form.saving.busy = false;
                match &id {
                    Ok(_) => window.close_dialog(cx),
                    Err(report) => form.saving.failure = report.clone(),
                }
                cx.notify();
            })
            .ok();
            let Ok(id) = id else { return };
            let unlocked = unlock(&vault, id, cx).await;
            vault
                .update(cx, |vault, cx| {
                    vault.look(cx);
                    match unlocked {
                        Some(Err(report)) => vault.tell("Unlocking the environment", report, cx),
                        // Its window asks again.
                        Some(Ok(())) | None => super::open_window(vault, id, cx),
                    }
                })
                .ok();
        })
        .detach();
        cx.notify();
    }
}

impl Form for EnvironmentForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let name = forms::written(&self.name, cx);
        let long = name.chars().count() > MAX_ENVIRONMENT_NAME;
        let minutes = lock_minutes(&forms::written(&self.minutes, cx));
        forms::lacking([
            (!name.is_empty(), "a name"),
            (!long, "a shorter name"),
            (!self.is_taken(cx), "a name no other has"),
            (minutes.is_ok(), "1 to 240 minutes"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(lock_minutes) = lock_minutes(&forms::written(&self.minutes, cx)) else {
            return;
        };
        let draft = EnvironmentDraft {
            name: forms::written(&self.name, cx),
            icon: self.icon.clone(),
            color: self.color.clone(),
            lock_minutes,
        };
        match self.known.clone() {
            Some(known) => self.save(EnvironmentRecord { draft, ..known }, window, cx),
            None => self.create(draft, window, cx),
        }
    }
}

/// One look to choose, with `shown` to see it by.
fn look(
    name: &'static str,
    chosen: bool,
    shown: impl IntoElement,
    pick: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let c = Colors::of(cx);
    div()
        .id(name)
        .debug_selector(move || name.to_owned())
        .flex()
        .items_center()
        .justify_center()
        .size(px(34.))
        .rounded_md()
        .border_2()
        .border_color(if chosen { c.accent } else { c.border_subtle })
        .pressable(cx)
        .aria_label(name)
        .aria_toggled(chosen.into())
        .hover(|look| look.bg(c.hover))
        .child(shown)
        .on_click(pick)
        .into_any_element()
}

fn looks(all: impl IntoIterator<Item = AnyElement>) -> Div {
    div().flex().gap_2().children(all)
}

impl Render for EnvironmentForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let ink = tone(&self.color).text(&c);
        let icons = ICONS.map(|(name, label)| {
            let shown = Icon::new(name, icon(name)).size(IconSize::Sm).color(ink);
            let pick = cx.listener(move |form, _: &ClickEvent, _, cx| {
                form.icon = name.to_owned();
                cx.notify();
            });
            look(label, self.icon == name, shown.decorative(), pick, cx)
        });
        let colors = COLORS.map(|(name, label)| {
            let shown = div().size(px(16.)).rounded_full();
            let shown = shown.bg(tone(name).fill(&c));
            let pick = cx.listener(move |form, _: &ClickEvent, _, cx| {
                form.color = name.to_owned();
                cx.notify();
            });
            look(label, tone(&self.color) == tone(name), shown, pick, cx)
        });
        let verb = match self.known {
            Some(_) => "Save",
            None => "Create and open",
        };
        forms::fields()
            .child(forms::line_field("Name", None, &self.name, cx))
            .child(forms::field("Icon", None, looks(icons), cx))
            .child(forms::field("Color", None, looks(colors), cx))
            .child(forms::line_field(
                "Minutes until it locks",
                Some("Counted from the last time you type, click or scroll in it."),
                &self.minutes,
                cx,
            ))
            .children(self.known.is_none().then(|| {
                ui::small(
                    "Encrypted in a vault of its own. Your vault keeps its key.",
                    cx,
                )
            }))
            .child(forms::footer(self, verb, cx))
    }
}
