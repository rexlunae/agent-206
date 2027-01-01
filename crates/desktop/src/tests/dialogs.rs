//! What the keyboard does in every dialog (GW-013 to GW-016), found by going
//! over the controls of every page.
use super::{every_place, open};
use crate::dialogs::{DEFAULT, FIELD, within};
use crate::places::Place;
use crate::sample::Sample;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{App, FocusHandle, TestAppContext, Window};

/// The controls Tab reaches, in order, with what the focus is `of` there.
fn stops<T>(
    window: &mut Window,
    cx: &mut App,
    of: impl Fn(&Window) -> Option<T>,
) -> Vec<(FocusHandle, T)> {
    let start = window.focused(cx);
    window.blur(cx);
    let mut stops: Vec<(FocusHandle, T)> = Vec::new();
    loop {
        window.focus_next(cx);
        let next = window.focused(cx).zip(of(window));
        let Some((at, what)) = next.filter(|(at, _)| stops.iter().all(|(seen, _)| seen != at))
        else {
            break;
        };
        stops.push((at, what));
    }
    if let Some(start) = start {
        window.focus(&start, cx);
    }
    stops
}

/// Where a dialog has the focus as it opens.
#[derive(Debug, PartialEq)]
enum Start {
    /// In its first field, or without one on its default action or on no
    /// control at all, where Enter does the same.
    Right,
    /// On another control: only a question may start on the one that does
    /// nothing.
    Question,
    Wrong(&'static str),
}

fn start(window: &mut Window, cx: &mut App) -> Start {
    if !within("Dialog", window) {
        return Start::Wrong("not in the dialog");
    }
    let start = window.focused(cx);
    let on_default = within(DEFAULT, window);
    let stops = stops(window, cx, |window| {
        let field = within(FIELD, window) || within("Input", window);
        Some(field && within("Dialog", window))
    });
    let starts = |(at, _): &&(FocusHandle, bool)| Some(at) == start.as_ref();
    match stops.iter().find(|(_, field)| *field) {
        Some(first) if starts(&first) => Start::Right,
        Some(_) => Start::Wrong("not in the first field"),
        None if on_default || !stops.iter().any(|stop| starts(&stop)) => Start::Right,
        None => Start::Question,
    }
}

/// Press every control of `places`, and check each dialog that opens; how
/// many did.
fn press_everything(places: &[Place], cx: &mut TestAppContext) -> usize {
    let mut driver = open(Sample::new(), places[0], cx);
    let mut pressed: Vec<FocusHandle> = Vec::new();
    let mut found = 0;
    for &place in places {
        for n in 0.. {
            // A page that was left has other controls in the same places.
            driver.go(place);
            // With what the page reads once it shows.
            driver.draw();
            let controls = driver
                .cx
                .update(|window, cx| stops(window, cx, |_| Some(())));
            let Some((control, ())) = controls.get(n) else {
                break;
            };
            // The sidebar and the title bar are the same on every page.
            if pressed.contains(control) {
                continue;
            }
            pressed.push(control.clone());
            driver.cx.update(|window, cx| window.focus(control, cx));
            driver.draw();
            driver.key("enter");
            // With what the dialog read as it opened.
            driver.draw();
            let started = driver
                .cx
                .update(|window, cx| window.has_active_dialog(cx).then(|| start(window, cx)));
            let Some(started) = started else {
                // A menu, perhaps.
                driver.press("escape");
                continue;
            };
            found += 1;
            let what = format!("the dialog of control {n} of {place:?}");
            match started {
                Start::Right => driver.press("escape"),
                Start::Question => {
                    driver.sent();
                    driver.key("enter");
                    assert_eq!(driver.sent(), [], "Enter agrees to {what}");
                }
                Start::Wrong(at) => panic!("the focus is {at} in {what}"),
            }
            driver.settle();
            driver.cx.update(|window, cx| {
                assert!(!window.has_active_dialog(cx), "{what} stays open");
                let back = window.focused(cx).as_ref() == Some(control);
                assert!(back, "the focus is lost after {what}");
            });
        }
    }
    found
}

#[gpui_kit::test]
fn a_click_beside_a_form_leaves_it_and_closes_the_search(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Projects, cx);
    let beside = |driver: &mut super::Driver| {
        let corner = gpui_kit::point(gpui_kit::px(4.), gpui_kit::px(400.));
        driver
            .cx
            .simulate_click(corner, gpui_kit::Modifiers::none());
        driver.settle();
        driver.cx.update(|window, cx| window.has_active_dialog(cx))
    };
    driver.click("New project");
    assert!(beside(&mut driver));
    driver.press("escape");
    driver.settle();
    driver.press("secondary-k");
    assert!(!beside(&mut driver));
}

/// The pages in `of` parts, so that they are gone over side by side.
fn part(n: usize, of: usize) -> Vec<Place> {
    every_place().into_iter().skip(n).step_by(of).collect()
}

macro_rules! parts {
    ($($name:ident: $n:literal,)*) => {
        const PARTS: usize = [$($n),*].len();
        $(
            #[gpui_kit::test]
            fn $name(cx: &mut TestAppContext) {
                let found = press_everything(&part($n, PARTS), cx);
                assert!(found > PARTS, "{found}");
            }
        )*
    };
}
parts! {
    dialogs_start_in_their_first_field_and_escape_leaves_them_1: 0,
    dialogs_start_in_their_first_field_and_escape_leaves_them_2: 1,
    dialogs_start_in_their_first_field_and_escape_leaves_them_3: 2,
    dialogs_start_in_their_first_field_and_escape_leaves_them_4: 3,
}
