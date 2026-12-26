//! The list of conversations: pinned ones first, then each group, then the
//! rest, each most recent first.
use super::{ChatArea, SearchState, actions, state_of};
use crate::places::Place;
use crate::ui::{self, Colors, Pressable as _, Shades as _, Tone};
use a206_core::{Id, MessageHit, Role, Thread};
use future_css_gpui::IconName;
use future_css_gpui::components::{Button, ButtonSize, ButtonVariant, Icon, IconSize};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::ContextMenuExt;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClickEvent, Context, FontWeight, SharedString, div};
use std::collections::{BTreeMap, BTreeSet};

fn hit_role(role: &Role) -> &'static str {
    match role {
        Role::User => "You",
        Role::Assistant => "Agent",
        Role::System => "System",
        Role::Tool => "Tool",
    }
}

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
        if !matches!(self.search_state, SearchState::Idle) {
            rows = rows.child(self.search_results(cx));
        }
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
            rows = rows.children(heading.map(ui::list_heading));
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
        let new_chat = ui::marked(
            "New chat",
            Button::new("new-chat", "New chat")
                .variant(ButtonVariant::Primary)
                .size(ButtonSize::Sm)
                .leading_icon(IconName::Plus)
                .disabled(!ready)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.new_chat(window, cx);
                })),
        );
        let filter = Input::new(&self.filter)
            .id("chat-filter")
            .aria_label("Filter conversations")
            .cleanable(true);
        let search_has_text = !self.search.read(cx).value().trim().is_empty();
        let searching = matches!(self.search_state, SearchState::Searching(_));
        let search_input = Input::new(&self.search)
            .id("chat-message-search")
            .aria_label("Search messages")
            .cleanable(true);
        let search_btn = ui::marked(
            "Search",
            Button::new("chat-search-submit", "Search")
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .disabled(!ready || !search_has_text || searching)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.run_search(cx);
                })),
        );
        let tools = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .px_3()
            .py_2()
            .flex_none()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::filled("Filter conversations", filter))
                    .child(show),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(ui::filled("Search messages", search_input))
                    .child(search_btn),
            )
            .into_any_element();
        ui::list_pane(
            "conversation-list",
            "Chat",
            Some(new_chat),
            Some(tools),
            rows,
            cx,
        )
    }

    fn search_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let clear = ui::marked(
            "Clear search",
            Button::new("chat-search-clear", "Clear")
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.search
                        .update(cx, |state, cx| state.set_value("", window, cx));
                    this.clear_search(cx);
                })),
        );
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .py_1()
            .child(ui::list_heading("Message search"))
            .child(clear);

        let mut box_div = div()
            .flex()
            .flex_col()
            .gap_1()
            .pb_2()
            .mb_1()
            .border_b_1()
            .border_color(c.border_subtle)
            .child(header);

        match &self.search_state {
            SearchState::Idle => {}
            SearchState::Searching(query) => {
                box_div = box_div.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(c.muted)
                        .child(format!("Searching for “{query}”…")),
                );
            }
            SearchState::Failed(report) => {
                box_div = box_div.child(
                    div()
                        .px_3()
                        .child(ui::problem("Could not search messages", report, cx)),
                );
            }
            SearchState::Hits { query, hits } => {
                let count = hits.len();
                let summary = if count == 0 {
                    format!("No messages contain “{query}”.")
                } else if u32::try_from(count).is_ok_and(|n| n >= a206_core::search::MAX_HITS) {
                    format!("Showing the newest {count} matching messages.")
                } else if count == 1 {
                    "1 matching message.".to_owned()
                } else {
                    format!("{count} matching messages.")
                };
                box_div = box_div.child(
                    div()
                        .px_3()
                        .text_xs()
                        .text_color(c.muted)
                        .child(summary),
                );
                for (index, hit) in hits.iter().enumerate() {
                    box_div = box_div.child(self.hit_row(index, hit, cx));
                }
            }
        }
        box_div.into_any_element()
    }

    fn hit_row(&self, index: usize, hit: &MessageHit, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let thread_id = hit.thread;
        let msg_id = hit.message;
        let selector = format!("search-hit-{index}");
        div()
            .id(SharedString::from(format!("search-hit-{msg_id}")))
            .debug_selector(move || selector)
            .mx_2()
            .px_2p5()
            .py_1p5()
            .rounded_md()
            .flex()
            .flex_col()
            .gap_0p5()
            .pressable(cx)
            .hover(|row| row.bg(c.hover))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child(
                        Icon::new(
                            SharedString::from(format!("search-hit-icon-{msg_id}")),
                            IconName::Search,
                        )
                        .size(IconSize::Sm)
                        .color(c.muted)
                        .decorative(),
                    )
                    .child(ui::clipped(hit.title.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .text_xs()
                    .text_color(c.muted)
                    .child(format!("{}: {}", hit_role(&hit.role), hit.before))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.accent_text)
                            .child(hit.matched.clone()),
                    )
                    .child(hit.after.clone()),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.open_hit(thread_id, msg_id, window, cx);
            }))
            .into_any_element()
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
        ui::list_row(format!("thread-{id}"), current, cx)
            .debug_selector(move || selector)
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
