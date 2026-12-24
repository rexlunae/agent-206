//! Columns of cards side by side, which move between columns by dragging.
use crate::ui::{self, Colors, Pressable as _, Shades as _, Tone};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Div, ElementId, FontWeight, Global, Point, SharedString, Window, div,
    px,
};
use std::rc::Rc;

/// A card that can be dragged: what it stands for, and how it looks on the
/// way.
pub struct Dragged<T> {
    pub value: T,
    pub title: SharedString,
}

/// What is being dragged, so every lane can show whether it takes it. It
/// outlives the drag: read it only while there is one.
struct Carried<T>(T);
impl<T: 'static> Global for Carried<T> {}

/// The card under the pointer while it is dragged.
struct Ghost {
    title: SharedString,
}

impl Render for Ghost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        div()
            .max_w(px(240.))
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(c.accent)
            .bg(c.surface)
            .text_color(c.text)
            .text_sm()
            .shadow_lg()
            .child(self.title.clone())
    }
}

/// `card` on a board: it opens with a click and moves by dragging.
pub fn draggable<T: Clone + 'static>(
    id: impl Into<ElementId>,
    label: String,
    card: Div,
    dragged: Dragged<T>,
    on_open: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let c = Colors::of(cx);
    card.id(id)
        .debug_selector(move || label)
        .pressable(cx)
        .hover(move |card| card.border_color(c.accent))
        .on_drag(dragged, |dragged, _: Point<_>, _, cx| {
            let title = dragged.title.clone();
            cx.set_global(Carried(dragged.value.clone()));
            cx.new(|_| Ghost { title })
        })
        .on_click(move |_, window, cx| on_open(window, cx))
        .into_any_element()
}

/// What dropping a card does.
pub type Dropped<T> = Rc<dyn Fn(&T, &mut Window, &mut App)>;

/// One column. It takes a dragged card when `takes` says so and `drop` then
/// does what the move means.
pub struct Lane<T> {
    pub title: SharedString,
    pub tone: Tone,
    pub cards: Vec<AnyElement>,
    pub takes: Rc<dyn Fn(&T) -> bool>,
    pub drop: Dropped<T>,
}

impl<T: 'static> Lane<T> {
    fn draw(self, cx: &App) -> AnyElement {
        let c = Colors::of(cx);
        let Self {
            title,
            tone,
            cards,
            takes,
            drop,
        } = self;
        let count = cards.len();
        let carried = cx
            .has_active_drag()
            .then(|| cx.try_global::<Carried<T>>())
            .flatten();
        let welcome = carried.map(|carried| takes(&carried.0));
        let over = takes.clone();
        let selector = format!("lane:{title}");
        let empty = cards.is_empty();
        div()
            .id(SharedString::from(format!("lane-{title}")))
            .debug_selector(move || selector)
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(196.))
            .h_full()
            .rounded_lg()
            .border_1()
            .border_color(match welcome {
                Some(true) => c.accent,
                Some(false) | None => c.border_subtle,
            })
            .bg(c.subtle)
            .when(welcome == Some(false), |lane| lane.opacity(0.5))
            .drag_over::<Dragged<T>>(move |style, dragged, _, _| {
                if over(&dragged.value) {
                    style.bg(c.accent_subtle)
                } else {
                    style
                }
            })
            // Not `can_drop`: gpui leaves the dragged card on the screen when
            // that refuses a drop.
            .on_drop(move |dragged: &Dragged<T>, window, cx| {
                if takes(&dragged.value) {
                    drop(&dragged.value, window, cx);
                }
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(38.))
                    .flex_none()
                    .text_sm()
                    .text_color(c.text)
                    .child(div().size(px(8.)).rounded_full().bg(tone.fill(&c)))
                    .child(ui::clipped(title).font_weight(FontWeight::SEMIBOLD))
                    .child(ui::small(count.to_string(), cx)),
            )
            .child(
                div()
                    .id("cards")
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_2()
                    .pb_2()
                    .flex_1()
                    .min_h(px(if empty { 40. } else { 0. }))
                    .overflow_y_scroll()
                    .children(cards),
            )
            .into_any_element()
    }
}

/// `lanes` side by side; the row scrolls when the window is narrow.
pub fn board<T: 'static>(id: &'static str, lanes: Vec<Lane<T>>, cx: &App) -> AnyElement {
    let lanes: Vec<_> = lanes.into_iter().map(|lane| lane.draw(cx)).collect();
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .flex()
        .gap_3()
        .px_5()
        .pb_4()
        .overflow_x_scroll()
        .children(lanes)
        .into_any_element()
}
