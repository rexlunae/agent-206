//! The list of conversations: pinned ones first, then each group, then the
//! rest, each most recent first.
use super::{ChatArea, actions, state_of};
use crate::places::Place;
use crate::ui::{self, Colors, Tone};
use a206_core::{Id, Thread};
use future_css_gpui::IconName;
use future_css_gpui::components::{
    Button, ButtonSize, ButtonVariant, Icon, IconSize, Text, TextRole, TextTone,
};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::ContextMenuExt;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, SharedString, div, px};
use std::collections::{BTreeMap, BTreeSet};

/// Which conversations the list holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Show {
    /// All but the archived ones.
    #[default]
    All,
    Starred,
    Archived,
    Tag(String),
}

impl Show {
    fn holds(&self, thread: &Thread) -> bool {
        let of = &thread.annotations;
        match self {
            Self::All => !of.archived,
            Self::Starred => of.starred && !of.archived,
            Self::Archived => of.archived,
            Self::Tag(tag) => of.tags.contains(tag) && !of.archived,
        }
    }

    fn label(&self) -> SharedString {
        match self {
            Self::All => "All".into(),
            Self::Starred => "Starred".into(),
            Self::Archived => "Archived".into(),
            Self::Tag(tag) => format!("#{tag}").into(),
        }
    }
}

/// Top-level conversations, most recent first. Helpers a conversation
/// started show inside it.
fn by_recency(threads: &[Thread]) -> Vec<&Thread> {
    let mut list: Vec<&Thread> = threads.iter().filter(|t| t.parent.is_none()).collect();
    list.sort_by_key(|t| std::cmp::Reverse(t.effective_updated_at()));
    list
}

/// Top-level conversations that are not archived, most recent first.
pub fn recent(threads: &[Thread]) -> Vec<&Thread> {
    let mut list = by_recency(threads);
    list.retain(|thread| Show::All.holds(thread));
    list
}

/// Whether `thread`'s title, group or tags have `words`, in lower case.
fn matches(thread: &Thread, words: &str) -> bool {
    let of = &thread.annotations;
    [Some(&thread.title), of.group_id.as_ref()]
        .into_iter()
        .flatten()
        .chain(&of.tags)
        .any(|text| text.to_lowercase().contains(words))
}

/// The list in its parts, each under its heading. A list of one part needs
/// none.
fn parts<'a>(
    threads: &'a [Thread],
    pinned: &[Id],
    show: &Show,
    words: &str,
) -> Vec<(Option<SharedString>, Vec<&'a Thread>)> {
    let mut pins = vec![];
    let mut groups: BTreeMap<&str, Vec<&Thread>> = BTreeMap::new();
    let mut rest = vec![];
    for thread in by_recency(threads) {
        if !show.holds(thread) || !matches(thread, words) {
            continue;
        }
        if pinned.contains(&thread.id) {
            pins.push(thread);
        } else if let Some(group) = &thread.annotations.group_id {
            groups.entry(group).or_default().push(thread);
        } else {
            rest.push(thread);
        }
    }
    let mut parts = vec![(SharedString::from("Pinned"), pins)];
    parts.extend(
        groups
            .into_iter()
            .map(|(name, threads)| (SharedString::from(name.to_owned()), threads)),
    );
    parts.push(("Recent".into(), rest));
    parts.retain(|(_, threads)| !threads.is_empty());
    let plain = matches!(&parts[..], [(name, _)] if name == "Recent");
    parts
        .into_iter()
        .map(|(name, threads)| ((!plain).then_some(name), threads))
        .collect()
}

impl ChatArea {
    pub(super) fn list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = Colors::of(cx);
        let gateway = self.shell.gateway.read(cx);
        let words = self.filter.read(cx).value().trim().to_lowercase();
        let (ready, loaded) = (gateway.ready(), gateway.loaded);
        let snapshot = gateway.snapshot.clone();
        let parts = parts(
            &snapshot.threads,
            &gateway.settings().pinned_threads,
            &self.show,
            &words,
        );
        let mut rows = div().flex().flex_col().py_1();
        if parts.is_empty() {
            rows = rows.child(div().p_4().text_sm().text_color(c.muted).child(if !loaded {
                "Waiting for the gateway"
            } else if !words.is_empty() || self.show != Show::All {
                "No conversations match"
            } else {
                "No conversations yet"
            }));
        }
        for (heading, threads) in parts {
            rows = rows.children(heading.map(|heading| group_heading(heading, cx)));
            for thread in threads {
                rows = rows.child(self.row(thread, cx));
            }
        }
        // What there is to choose from, and what is chosen even if the last
        // conversation with it is gone.
        let mut options = vec![Show::All, Show::Starred, Show::Archived];
        let tags: BTreeSet<&String> = snapshot
            .threads
            .iter()
            .flat_map(|thread| &thread.annotations.tags)
            .collect();
        options.extend(tags.into_iter().cloned().map(Show::Tag));
        if !options.contains(&self.show) {
            options.push(self.show.clone());
        }
        let options = options
            .into_iter()
            .map(|show| (show.clone(), show.label()))
            .collect();
        let this = cx.entity().downgrade();
        let show = ui::choice("Show", &self.show, options, move |show, _, cx| {
            this.update(cx, |chat, cx| {
                chat.show = show;
                cx.notify();
            })
            .ok();
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(280.))
            .h_full()
            .bg(c.surface)
            .border_r_1()
            .border_color(c.border_subtle)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(52.))
                    .flex_none()
                    .border_b_1()
                    .border_color(c.border_subtle)
                    .child(
                        div()
                            .flex_1()
                            .child(Text::new("Chat").role(TextRole::Heading5)),
                    )
                    .child(ui::marked(
                        "New chat",
                        Button::new("new-chat", "New chat")
                            .variant(ButtonVariant::Primary)
                            .size(ButtonSize::Sm)
                            .leading_icon(IconName::Plus)
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.new_chat(window, cx);
                            })),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .flex_none()
                    .child(ui::filled(
                        "Filter conversations",
                        Input::new(&self.filter)
                            .id("chat-filter")
                            .aria_label("Filter conversations")
                            .cleanable(true),
                    ))
                    .child(show),
            )
            .child(
                div()
                    .id("conversation-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(rows),
            )
    }

    fn row(&self, thread: &Thread, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let id = thread.id;
        let current = self.open == Some(id);
        let (icon, tone, state) = state_of(thread);
        let (state_color, detail) = if current {
            (c.nav_selected_text, c.nav_selected_text)
        } else {
            (tone.text(&c), c.subtle_text)
        };
        let when = match thread.effective_updated_at() {
            0 => String::new(),
            at => ui::ago(at),
        };
        let shell = self.shell.clone();
        let selector = format!("conversation:{}", thread.title);
        div()
            .id(SharedString::from(format!("thread-{id}")))
            .debug_selector(move || selector)
            .flex()
            .items_center()
            .gap_2()
            .mx_1()
            .px_2()
            .h(px(32.))
            .rounded_md()
            .cursor_pointer()
            .text_sm()
            .when(current, |row| {
                row.bg(c.nav_selected).text_color(c.nav_selected_text)
            })
            .when(!current, |row| row.hover(|row| row.bg(c.hover)))
            .child(
                Icon::new(SharedString::from(format!("thread-state-{id}")), icon)
                    .size(IconSize::Sm)
                    .color(state_color)
                    .label(ui::name(state)),
            )
            .child(ui::clipped(thread.title.clone()))
            .when(thread.annotations.starred, |row| {
                let color = if current {
                    c.nav_selected_text
                } else {
                    Tone::Warning.text(&c)
                };
                row.child(
                    Icon::new(
                        SharedString::from(format!("thread-star-{id}")),
                        IconName::Star,
                    )
                    .size(IconSize::Sm)
                    .color(color)
                    .label(ui::name("Starred")),
                )
            })
            .child(div().flex_none().text_xs().text_color(detail).child(when))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.shell.go(Place::Chat(Some(id)), window, cx);
            }))
            .context_menu(move |menu, _, cx| actions::menu(menu, &shell, id, cx))
            .into_any_element()
    }
}

fn group_heading(label: SharedString, cx: &App) -> impl IntoElement + use<> {
    div()
        .px_3()
        .pt_2()
        .pb_1()
        .child(
            Text::new(label)
                .role(TextRole::Overline)
                .tone(TextTone::Muted),
        )
        .text_color(Colors::of(cx).muted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Mode;

    fn thread(updated: u64, change: impl FnOnce(&mut Thread)) -> Thread {
        let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Chat);
        thread.updated_at = updated;
        change(&mut thread);
        thread
    }

    fn shown(parts: Vec<(Option<SharedString>, Vec<&Thread>)>) -> Vec<(String, Vec<Id>)> {
        parts
            .into_iter()
            .map(|(name, threads)| {
                let ids = threads.into_iter().map(|thread| thread.id).collect();
                (name.unwrap_or_default().to_string(), ids)
            })
            .collect()
    }

    #[test]
    fn the_list_is_in_parts_only_when_there_are_several() {
        let old = thread(1, |_| {});
        let new = thread(2, |_| {});
        let helper = thread(3, |t| t.parent = Some(old.id));
        let archived = thread(4, |t| t.annotations.archived = true);
        let mut threads = vec![old, new, helper, archived];
        let ids: Vec<Id> = threads.iter().map(|thread| thread.id).collect();
        let list = |threads: &[Thread], pinned: &[Id], show: Show, words: &str| {
            shown(parts(threads, pinned, &show, words))
        };
        assert_eq!(
            list(&threads, &[], Show::All, ""),
            [(String::new(), vec![ids[1], ids[0]])]
        );
        assert_eq!(
            list(&threads, &[], Show::Archived, ""),
            [(String::new(), vec![ids[3]])]
        );
        let group = Id::new_v4().to_string();
        threads[0].annotations.group_id = Some(group.clone());
        threads[1].annotations.tags = vec![Id::new_v4().to_string()];
        let tag = threads[1].annotations.tags[0].clone();
        assert_eq!(
            list(&threads, &[], Show::All, ""),
            [
                (group.clone(), vec![ids[0]]),
                ("Recent".to_owned(), vec![ids[1]])
            ]
        );
        assert_eq!(
            list(&threads, &[ids[0]], Show::All, &group),
            [("Pinned".to_owned(), vec![ids[0]])]
        );
        assert_eq!(
            list(&threads, &[], Show::Tag(tag), ""),
            [(String::new(), vec![ids[1]])]
        );
        assert_eq!(list(&threads, &[], Show::Starred, ""), []);
    }
}
