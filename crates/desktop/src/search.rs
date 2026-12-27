//! Search: one field that finds conversations, what was said in them, pages
//! and everything there is to do from here.
use crate::act::{Act, Now, Talk};
use crate::chat;
use crate::dialogs;
use crate::gateway::{self, unexpected};
use crate::menu;
use crate::pages::Shell;
use crate::places::{Place, RAIL, Section};
use crate::ui::{self, Colors, Shades as _, Tone};
use a206_core::search::{MAX_QUERY, MessageHit};
use a206_core::{Command, ErrorReport, Id, Reply, Role, Snapshot, find};
use future_css_gpui::IconName;
use future_css_gpui::components::{Icon, IconSize};
use gpui_kit::base::actions::Cancel;
use gpui_kit::component::command::{self, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::{IndexPath, WindowExt};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, FontWeight, HighlightStyle, SharedString, StyledText, Window,
    div, px,
};
use std::rc::Rc;
use std::time::Duration;

/// How long the user stops typing before the messages are searched: the
/// gateway reads every conversation for it.
const PAUSE: Duration = Duration::from_millis(200);

/// Most messages shown at once; a longer query finds the others.
const MOST_MESSAGES: u32 = 30;

/// Conversations offered before anything is typed.
const RECENT: usize = 5;

/// What choosing a result does.
#[derive(Debug, Clone)]
enum Goal {
    Do(Act),
    Message { thread: Id, message: Id },
}

#[derive(Debug, Clone)]
struct Found {
    icon: IconName,
    tone: Tone,
    title: SharedString,
    /// The part of the title that matched, for a message.
    matched: Option<std::ops::Range<usize>>,
    detail: Option<SharedString>,
    /// What else it answers to.
    also: &'static str,
    /// What kind of thing it is, or when it was.
    kind: SharedString,
    goal: Goal,
}

impl Found {
    fn act(act: Act, now: &Now, kind: &'static str) -> Self {
        Self {
            icon: now.icon(&act),
            tone: Tone::Neutral,
            title: now.label(&act),
            matched: None,
            detail: None,
            also: Now::also(&act),
            kind: kind.into(),
            goal: Goal::Do(act),
        }
    }

    fn conversation(thread: &a206_core::Thread, snapshot: &Snapshot) -> Self {
        let (icon, tone, _) = chat::state_of(thread);
        let mut projects = snapshot.projects.iter();
        let project = projects.find(|project| Some(project.id) == thread.project);
        let detail = match project {
            _ if thread.annotations.archived => Some("Archived".into()),
            _ if thread.parent.is_some() => Some("Helper".into()),
            project => project.map(|project| project.name.clone().into()),
        };
        let when = match thread.effective_updated_at() {
            0 => String::new(),
            at => ui::ago(at),
        };
        Self {
            icon,
            tone,
            title: thread.title.clone().into(),
            matched: None,
            detail,
            also: "",
            kind: when.into(),
            goal: Goal::Do(Act::Go(Place::Chat(Some(thread.id)))),
        }
    }

    fn message(hit: &MessageHit) -> Self {
        // One line, whatever the message is.
        let flat = |text: &str| text.replace(char::is_whitespace, " ");
        let (before, matched) = (flat(&hit.before), flat(&hit.matched));
        let at = before.len()..before.len() + matched.len();
        Self {
            icon: match hit.role {
                Role::User => IconName::User,
                _ => IconName::Sparkles,
            },
            tone: Tone::Neutral,
            title: format!("{before}{matched}{}", flat(&hit.after)).into(),
            matched: Some(at),
            detail: Some(hit.title.clone().into()),
            also: "",
            kind: ui::ago(hit.at).into(),
            goal: Goal::Message {
                thread: hit.thread,
                message: hit.message,
            },
        }
    }

    fn row(&self, grouped: bool, cx: &App) -> AnyElement {
        let c = Colors::of(cx);
        let selector = format!("found:{}", self.title);
        let title = match &self.matched {
            None => div().child(self.title.clone()),
            Some(at) => {
                let strong = HighlightStyle {
                    font_weight: Some(FontWeight::BOLD),
                    color: Some(c.accent_text),
                    ..Default::default()
                };
                let text = StyledText::new(self.title.clone());
                div().child(text.with_highlights([(at.clone(), strong)]))
            }
        };
        let keys = match &self.goal {
            Goal::Do(act) => menu::keys(act),
            Goal::Message { .. } => None,
        };
        // Under a heading that says what they are, only a shortcut is news.
        let last = match keys {
            Some(keys) => Some(keys),
            None if grouped && self.is_act() => None,
            None => Some(self.kind.clone()),
        };
        div()
            .debug_selector(move || selector)
            .w_full()
            .flex()
            .items_center()
            .gap_3()
            .child(
                Icon::new("found", self.icon)
                    .size(IconSize::Sm)
                    .color(self.tone.text(&c))
                    .decorative(),
            )
            .child(title.flex_1().min_w_0().truncate())
            .children(self.detail.clone().map(|detail| {
                div()
                    .flex_none()
                    .max_w(px(180.))
                    .truncate()
                    .text_xs()
                    .text_color(c.muted)
                    .child(detail)
            }))
            .children(last.map(|last| {
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(c.subtle_text)
                    .child(last)
            }))
            .into_any_element()
    }

    fn is_act(&self) -> bool {
        !matches!(
            self.goal,
            Goal::Message { .. } | Goal::Do(Act::Go(Place::Chat(Some(_))))
        )
    }

    fn rank(&self, query: &str) -> Option<u8> {
        let about = [
            Some(self.also),
            self.detail.as_deref(),
            self.is_act().then(|| self.kind.as_ref()),
        ];
        find::rank(&self.title, about.into_iter().flatten(), query)
    }
}

/// Everything there is to find but messages, in its groups.
#[derive(Clone)]
struct Offered {
    conversations: Vec<Found>,
    talk: Vec<Found>,
    acts: Vec<Found>,
    pages: Vec<Found>,
}

impl Offered {
    /// What to offer on page `here`, with the conversation `open`.
    fn on(here: Place, open: Option<Id>, now: &Now, snapshot: &Snapshot) -> Self {
        let mut threads: Vec<_> = snapshot.threads.iter().collect();
        threads.retain(|thread| Some(thread.id) != open);
        // The archived ones and helpers are looked for by name.
        let last = |t: &a206_core::Thread| t.annotations.archived || t.parent.is_some();
        threads.sort_by_key(|t| (last(t), std::cmp::Reverse(t.effective_updated_at())));
        let rail = RAIL.iter().flat_map(|group| group.places.iter().copied());
        let rail = rail.map(|place| (place, "Page"));
        let sections = Section::ALL.map(|section| (Place::Settings(section), "Settings"));
        let has = |place: Place| now.allows(&Act::Go(place));
        let is_here = |place: Place| match (place, here) {
            (Place::Settings(section), Place::Settings(shown)) => section == shown,
            _ => place.is_current(here),
        };
        let (talk, acts): (Vec<_>, Vec<_>) = now
            .acts()
            .into_iter()
            .partition(|act| matches!(act, Act::Talk(_)));
        let act = |act| Found::act(act, now, "Action");
        Self {
            conversations: threads
                .into_iter()
                .map(|thread| Found::conversation(thread, snapshot))
                .collect(),
            talk: talk.into_iter().map(act).collect(),
            acts: acts.into_iter().map(act).collect(),
            pages: rail
                .chain(sections)
                .filter(|(place, _)| has(*place) && !is_here(*place))
                .map(|(place, kind)| Found::act(Act::Go(place), now, kind))
                .collect(),
        }
    }

    /// What `query` finds, under headings: everything, in its groups, while
    /// nothing is typed, and otherwise the best match first.
    fn find(&self, query: &str) -> Vec<(Option<&'static str>, Vec<Found>)> {
        if query.trim().is_empty() {
            let recent = self.conversations.iter().take(RECENT).cloned().collect();
            // What the conversation's own controls do is left to typing.
            let mut talk = self.talk.clone();
            talk.retain(|found| {
                matches!(
                    found.goal,
                    Goal::Do(Act::Talk(
                        Talk::Stop | Talk::Pause | Talk::Resume | Talk::Compact | Talk::Details
                    ))
                )
            });
            let mut groups = vec![
                (Some("Recent conversations"), recent),
                (Some("This conversation"), talk),
                (Some("Actions"), self.acts.clone()),
                (Some("Pages"), self.pages.clone()),
            ];
            groups.retain(|(_, found)| !found.is_empty());
            return groups;
        }
        let all = [&self.talk, &self.acts, &self.pages, &self.conversations];
        let all = all.into_iter().flatten().cloned().collect();
        let found = find::filter(all, query, Found::rank);
        if found.is_empty() {
            return vec![];
        }
        vec![(None, found)]
    }
}

struct Search {
    shell: Shell,
    /// As it was when the dialog opened, so nothing moves under the pointer.
    offered: Offered,
    field: Entity<CommandState>,
    query: String,
    groups: Rc<Vec<(Option<&'static str>, Vec<Found>)>>,
    messages: Messages,
    /// Counts what was typed: an answer to an earlier query is dropped.
    asked: u64,
}

/// What the gateway found in the messages.
enum Messages {
    /// Nothing is asked of it.
    None,
    Reading,
    Read(Vec<MessageHit>),
    Failed(ErrorReport),
}

pub fn open(
    shell: &Shell,
    now: Now,
    here: Place,
    talk: Option<Id>,
    window: &mut Window,
    cx: &mut App,
) {
    let offered = Offered::on(here, talk, &now, &shell.gateway.read(cx).snapshot);
    let view = cx.new(|cx| {
        let mut search = Search {
            shell: shell.clone(),
            offered,
            field: cx.new(|cx| CommandState::new(window, cx)),
            query: String::new(),
            groups: Rc::default(),
            messages: Messages::None,
            asked: 0,
        };
        search.find();
        search
    });
    dialogs::open(window, cx, move |dialog, _, _| {
        dialog
            .w(px(640.))
            .p_0()
            .margin_top(px(96.))
            .close_button(false)
            .overlay_closable(true)
            .child(view.clone())
    });
}

impl Search {
    /// Bring what is shown up to date with the query and what was read.
    fn find(&mut self) {
        let mut groups = self.offered.find(&self.query);
        if let Messages::Read(hits) = &self.messages
            && !hits.is_empty()
        {
            let hits = hits.iter().map(Found::message).collect();
            groups.push((Some("Messages"), hits));
        }
        self.groups = Rc::new(groups);
    }

    fn ask(&mut self, query: &str, cx: &mut Context<Self>) {
        query.clone_into(&mut self.query);
        self.asked += 1;
        let asked = self.asked;
        let query: String = query.trim().chars().take(MAX_QUERY).collect();
        if query.is_empty() || !self.shell.gateway.read(cx).ready() {
            self.messages = Messages::None;
        } else {
            self.messages = Messages::Reading;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(PAUSE).await;
                this.update(cx, |this, cx| this.read(asked, query, cx)).ok();
            })
            .detach();
        }
        self.find();
        cx.notify();
    }

    fn read(&mut self, asked: u64, query: String, cx: &mut Context<Self>) {
        if self.asked != asked {
            return;
        }
        let limit = MOST_MESSAGES;
        let command = Command::SearchMessages { query, limit };
        let gateway = self.shell.gateway.clone();
        gateway::read(&gateway, command, cx, move |this, result, _| {
            if this.asked != asked {
                return;
            }
            this.messages = match result {
                Ok(Reply::Messages(hits)) => Messages::Read(hits),
                Ok(_) => Messages::Failed(unexpected("the messages")),
                Err(report) => Messages::Failed(report),
            };
            this.find();
        });
    }

    fn choose(&mut self, at: IndexPath, window: &mut Window, cx: &mut Context<Self>) {
        let mut groups = self.groups.iter();
        let found = groups
            .nth(at.section)
            .and_then(|(_, found)| found.get(at.row));
        let Some(goal) = found.map(|found| found.goal.clone()) else {
            return;
        };
        window.close_dialog(cx);
        match goal {
            Goal::Do(act) => self.shell.act(act, window, cx),
            Goal::Message { thread, message } => self.shell.reveal(thread, message, window, cx),
        }
    }
}

impl Render for Search {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let grouped = self.query.trim().is_empty();
        let groups = self.groups.iter().map(|(heading, found)| {
            let items = found.iter().cloned().map(|found| {
                let label = found.title.clone();
                CommandItem::new()
                    .label(label)
                    .child(move |_, cx| found.row(grouped, cx))
            });
            let group = CommandGroup::new().items(items);
            match heading {
                Some(heading) => group.label(*heading),
                None => group,
            }
        });
        let mut list = command::Command::new(&self.field)
            .filterable(false)
            .bordered(false)
            .placeholder("Search conversations, messages, pages and actions")
            .max_h(px(440.))
            .on_query({
                let this = cx.entity().downgrade();
                move |query, _, cx| {
                    this.update(cx, |this, cx| this.ask(query, cx)).ok();
                }
            })
            .on_confirm({
                let this = cx.entity().downgrade();
                move |at, window, cx| {
                    this.update(cx, |this, cx| this.choose(at, window, cx)).ok();
                }
            });
        for group in groups {
            list = list.group(group);
        }
        let nothing = match &self.messages {
            Messages::Reading => "Searching messages…",
            _ => "Nothing found",
        };
        list = list.empty(move |_, _, cx| {
            div()
                .py_6()
                .flex()
                .justify_center()
                .child(ui::muted(nothing, cx))
        });
        let failure = match &self.messages {
            Messages::Failed(report) => Some(ui::problem("Messages were not searched", report, cx)),
            _ => None,
        };
        div()
            // The field would first clear itself; Escape closes every dialog.
            .capture_action(|_: &Cancel, window, cx| {
                cx.stop_propagation();
                window.close_dialog(cx);
            })
            .child(list)
            .children(failure.map(|failure| div().px_3().pb_3().child(failure)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{Mode, Thread};

    #[test]
    fn a_hit_is_one_line_with_its_match_marked() {
        let words = || Id::new_v4().simple().to_string();
        let (before, matched, after) = (words(), format!("{} {}", words(), words()), words());
        let hit = MessageHit {
            thread: Id::new_v4(),
            title: words(),
            message: Id::new_v4(),
            role: Role::User,
            at: ui::now(),
            before: format!("{before}\n\n"),
            matched: matched.clone(),
            after: format!("\t{after}"),
        };
        let found = Found::message(&hit);
        assert_eq!(found.title, format!("{before}  {matched} {after}"));
        assert_eq!(&found.title[found.matched.unwrap()], matched);
    }

    #[test]
    fn a_conversation_is_found_by_its_title_after_better_matches() {
        let mut snapshot = Snapshot::default();
        let word = format!("z{}", Id::new_v4().simple());
        let titles = [format!("On {word}"), word.clone(), "Other".to_owned()];
        for (at, title) in titles.iter().enumerate() {
            let mut thread = Thread::new(title.clone(), Mode::Chat);
            thread.updated_at = at as u64;
            snapshot.threads.push(thread);
        }
        let offered = Offered {
            conversations: snapshot
                .threads
                .iter()
                .map(|thread| Found::conversation(thread, &snapshot))
                .collect(),
            talk: vec![],
            acts: vec![],
            pages: vec![],
        };
        let found = offered.find(&word);
        let [(None, found)] = &found[..] else {
            panic!("one list without a heading");
        };
        let found: Vec<_> = found.iter().map(|found| found.title.to_string()).collect();
        assert_eq!(found, [titles[1].clone(), titles[0].clone()]);
        assert!(offered.find(&Id::new_v4().simple().to_string()).is_empty());
    }
}
