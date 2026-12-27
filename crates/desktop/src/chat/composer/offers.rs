//! What can finish the message being written, listed above it while it is
//! typed: commands with what they take, approved skills, and the project's
//! files after an `@`. The arrows choose, Tab writes the choice, Enter does
//! it and Escape closes the list.
use super::*;
use crate::gateway::unexpected;
use a206_core::slash::{self, Completion, Unchanged};
use gpui_kit::Div;
use gpui_kit::component::input::{Enter, Escape, IndentInline, MoveDown, MoveUp};

#[derive(Debug, Clone, PartialEq)]
enum Offer {
    /// Attach the folder the draft names whole.
    Folder(String),
    Path(PathSuggestion),
    Slash(Completion),
}

/// The list, as the user left it.
#[derive(Default)]
pub(super) struct Offers {
    /// The one Tab and Enter take.
    at: usize,
    /// Closed with Escape, until what was written has nothing to offer.
    closed: bool,
    scroll: ScrollHandle,
    /// Active trailing `@path` mention being completed via `Command::SuggestPaths`.
    partial: Option<String>,
    paths: Vec<PathSuggestion>,
    seq: u64,
    /// A command is being written.
    command: bool,
    /// The approved skills that can still be used, as the gateway said when
    /// that began.
    unchanged: Unchanged,
}

impl Offers {
    /// The skills a message to `thread` can call for.
    pub(super) fn skills(&self, thread: &Thread, snapshot: &Snapshot) -> Skills {
        slash::skills(thread, snapshot, &self.unchanged)
    }
}

impl Composer {
    /// The message was changed.
    pub(super) fn written(&mut self, cx: &mut Context<Self>) {
        self.refused = None;
        self.sync_paths(cx);
        self.sync_skills(cx);
        self.offers.at = 0;
        self.offers.scroll.scroll_to_item(0);
        if self.every_offer(cx).is_empty() {
            self.offers.closed = false;
        }
        cx.notify();
    }

    /// A frame for the message's field, with the keys of the list.
    pub(super) fn offer_keys(&self, cx: &mut Context<Self>) -> Div {
        div()
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.step(1, cx)))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.step(-1, cx)))
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                if !this.offered(cx).is_empty() {
                    this.offers.closed = true;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                let offer = this.chosen(cx);
                // Once it is all there, Tab goes on to the next control.
                if let Some(offer) = offer.filter(|offer| this.adds(offer, cx)) {
                    this.take(offer, false, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, enter: &Enter, window, cx| {
                if let Some(offer) = this.chosen(cx).filter(|_| !enter.shift) {
                    this.take(offer, true, window, cx);
                    cx.stop_propagation();
                }
            }))
    }

    /// Everything that could finish what is written.
    fn every_offer(&self, cx: &App) -> Vec<Offer> {
        let gateway = self.shell.gateway.read(cx);
        let Some(thread) = gateway.snapshot.thread(self.thread) else {
            return Vec::new();
        };
        let draft = self.text.read(cx).value();
        let skills = self.offers.skills(thread, &gateway.snapshot);
        let commands = slash::completions(&draft, thread, &gateway.snapshot, &skills);
        if !commands.is_empty() {
            return commands.into_iter().map(Offer::Slash).collect();
        }
        // Nothing can be attached to a message for a response that runs.
        let partial = self.offers.partial.as_ref();
        let Some(partial) = partial.filter(|_| !thread.state.is_active()) else {
            return Vec::new();
        };
        let folder = partial
            .ends_with('/')
            .then(|| Offer::Folder(partial.clone()));
        let paths = self.offers.paths.iter().cloned().map(Offer::Path);
        folder.into_iter().chain(paths).collect()
    }

    /// What the list shows.
    fn offered(&self, cx: &App) -> Vec<Offer> {
        if self.offers.closed {
            return Vec::new();
        }
        self.every_offer(cx)
    }

    fn chosen(&self, cx: &App) -> Option<Offer> {
        let mut offered = self.offered(cx);
        (self.offers.at < offered.len()).then(|| offered.swap_remove(self.offers.at))
    }

    /// Whether writing `offer` changes the message.
    fn adds(&self, offer: &Offer, cx: &App) -> bool {
        match offer {
            Offer::Slash(found) => self.text.read(cx).value() != found.text,
            Offer::Folder(_) | Offer::Path(_) => true,
        }
    }

    /// Go `by` rows down the list. Without one the arrows move the caret.
    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let count = self.offered(cx).len();
        if count == 0 {
            return;
        }
        let at = self.offers.at.min(count - 1);
        self.offers.at = at.wrapping_add_signed(by + count as isize) % count;
        self.offers.scroll.scroll_to_item(self.offers.at);
        cx.stop_propagation();
        cx.notify();
    }

    /// Write `offer`, and with `run` do it when that is all there is to it.
    fn take(&mut self, offer: Offer, run: bool, window: &mut Window, cx: &mut Context<Self>) {
        match offer {
            Offer::Folder(folder) => self.attach_mentioned(folder, window, cx),
            Offer::Path(found) if found.kind == PathKind::Directory => {
                let draft = self.text.read(cx).value();
                let opened = replace_mention(&draft, &mention_of(&found.path));
                self.put(opened, window, cx);
            }
            Offer::Path(found) => self.attach_mentioned(found.path, window, cx),
            Offer::Slash(found) => {
                self.put(found.text, window, cx);
                if run && found.whole {
                    self.submit(window, cx);
                }
            }
        }
    }

    /// Have the field hold `text`, as if it had been typed.
    pub(super) fn put(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.text
            .update(cx, |state, cx| ui::write(state, text, window, cx));
        self.written(cx);
    }

    /// Attach the `path` that the `@` at the end of the message named.
    fn attach_mentioned(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.text.read(cx).value().to_string();
        let rest = replace_mention(&draft, "").trim_end().to_owned();
        self.attach_named(path, draft, rest, window, cx);
    }

    /// Attach the gateway's `path`, which `draft` named, and leave `rest` of
    /// the message. The draft comes back when nothing was attached.
    pub(super) fn attach_named(
        &mut self,
        path: String,
        draft: String,
        rest: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let restore = Some((window.window_handle(), rest.clone(), draft));
        self.put(rest, window, cx);
        self.stage_paths(vec![path], true, restore, cx);
    }

    /// Ask, as the user begins to write a command, which approved skills are
    /// unchanged.
    fn sync_skills(&mut self, cx: &mut Context<Self>) {
        let command = self.text.read(cx).value().starts_with('/');
        let begins = command && !self.offers.command;
        self.offers.command = command;
        let gateway = self.shell.gateway.read(cx);
        let Some(thread) = gateway.snapshot.thread(self.thread) else {
            return;
        };
        if !begins || !gateway.ready() {
            return;
        }
        for question in Unchanged::questions(thread, &gateway.snapshot) {
            let line = gateway.line();
            cx.spawn(async move |this, cx| {
                let answer = match line.ask(question.clone()).await {
                    Ok(answer) => answer,
                    Err(error) => {
                        tracing::warn!(%error, "the skills were not read");
                        return;
                    }
                };
                this.update(cx, |composer, cx| {
                    composer.offers.unchanged.keep(&question, answer);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    fn sync_paths(&mut self, cx: &mut Context<Self>) {
        let draft = self.text.read(cx).value().to_owned();
        let next = mentioned(&draft).map(str::to_owned);
        if next == self.offers.partial {
            return;
        }
        self.offers.partial = next.clone();
        self.offers.seq = self.offers.seq.wrapping_add(1);
        let Some(partial) = next else {
            self.offers.paths.clear();
            return;
        };
        if !self.shell.gateway.read(cx).ready() {
            self.offers.paths.clear();
            return;
        }
        let seq = self.offers.seq;
        let thread = self.thread;
        let this = cx.entity().downgrade();
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.call(
                "Finding paths",
                Command::SuggestPaths { thread, partial },
                cx,
                move |_, result, cx| {
                    this.update(cx, |composer, cx| {
                        if composer.offers.seq != seq {
                            return;
                        }
                        let found = match result {
                            Ok(Reply::PathSuggestions(found)) => Ok(found),
                            Ok(_) => Err(unexpected("paths")),
                            Err(error) => Err(error),
                        };
                        composer.offers.paths = found.unwrap_or_else(|error| {
                            tracing::warn!(%error, "no paths were suggested");
                            Vec::new()
                        });
                        cx.notify();
                    })
                    .ok();
                },
            );
        });
    }

    /// The list, above the message.
    pub(super) fn offers_list(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let offered = self.offered(cx);
        if offered.is_empty() {
            return None;
        }
        let c = Colors::of(cx);
        let at = self.offers.at.min(offered.len() - 1);
        let mut paths = 0..;
        let rows = offered.into_iter().enumerate().map(|(index, offer)| {
            let (selector, name, about) = match &offer {
                Offer::Folder(folder) => (
                    "Attach folder".to_owned(),
                    format!("Attach {folder}"),
                    "Folder · attach text files".to_owned(),
                ),
                Offer::Path(found) => {
                    let about = match found.kind {
                        PathKind::Directory => "Folder · open",
                        _ => "File · attach",
                    };
                    let number = paths.next().unwrap_or_default();
                    let selector = format!("path-suggestion-{number}");
                    (selector, found.path.clone(), about.to_owned())
                }
                Offer::Slash(found) => (
                    format!("offer:{}", found.label),
                    found.label.clone(),
                    found.about.clone(),
                ),
            };
            div()
                .id(("offer", index))
                .debug_selector(move || selector)
                .px_2()
                .py_1()
                .rounded_sm()
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .text_xs()
                .text_color(c.text)
                .cursor_pointer()
                .hover(|row| row.bg(c.hover))
                .when(index == at, |row| row.bg(c.accent_subtle))
                .child(div().flex_none().child(name))
                .child(div().min_w_0().truncate().text_color(c.muted).child(about))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.take(offer.clone(), true, window, cx);
                }))
        });
        let list = div()
            .id("offers")
            .track_scroll(&self.offers.scroll)
            .max_h(px(220.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_0p5()
            .children(rows);
        let frame = div()
            .mx_2()
            .mt_2()
            .p_1()
            .rounded_md()
            .border_1()
            .border_color(c.border_subtle)
            .bg(c.surface)
            // The field keeps the focus while the mouse chooses.
            .capture_any_mouse_down(|_, window, _| window.prevent_default());
        Some(frame.child(list).into_any_element())
    }
}

/// Where the `@` that ends the draft starts, and the path it holds so far.
/// A path with spaces is written `@"Project Notes/`, its quote left open
/// while it is being completed.
fn mention(draft: &str) -> Option<(usize, &str)> {
    let at_word = |index: usize| {
        draft[..index]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace)
    };
    if let Some(index) = draft.rfind("@\"")
        && at_word(index)
        && !draft[index + 2..].contains('"')
    {
        return Some((index, &draft[index + 2..]));
    }
    if draft.ends_with(char::is_whitespace) {
        return None;
    }
    let start = draft
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(index, c)| index + c.len_utf8());
    draft[start..].strip_prefix('@').map(|path| (start, path))
}

/// The path an `@` at the end of the draft is completing, if any.
fn mentioned(draft: &str) -> Option<&str> {
    mention(draft).map(|(_, path)| path)
}

/// The draft with its trailing `@` mention replaced by `with`.
fn replace_mention(draft: &str, with: &str) -> String {
    let start = mention(draft).map_or(draft.len(), |(start, _)| start);
    format!("{}{with}", &draft[..start])
}

/// `path` as a mention to keep completing: quoted when it holds spaces.
fn mention_of(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}")
    } else {
        format!("@{path}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_mention_parses_plain_and_quoted_paths() {
        assert_eq!(mentioned("look at @src/ma"), Some("src/ma"));
        assert_eq!(mentioned("@"), Some(""));
        assert_eq!(mentioned("look at @src "), None);
        assert_eq!(mentioned("mail me@example"), None);
        assert_eq!(
            replace_mention("look at @src/ma", "@src/main/"),
            "look at @src/main/"
        );
        let opened = replace_mention("Review @Pro", &mention_of("Project Notes/"));
        assert_eq!(opened, "Review @\"Project Notes/");
        assert_eq!(mentioned(&opened), Some("Project Notes/"));
        assert_eq!(replace_mention(&opened, "").trim_end(), "Review");
    }
}
