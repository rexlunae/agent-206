//! The edges of the sidebar and of the lists beside the pages.
use super::{Driver, open};
use crate::places::{Place, Section};
use crate::sample::Sample;
use gpui_kit::{Modifiers, MouseButton, TestAppContext, point, px, size};

fn width(driver: &mut Driver, column: &'static str) -> f32 {
    let edge = driver.cx.debug_bounds(column).unwrap();
    let left = if column == "edge:Sidebar" {
        px(0.)
    } else {
        driver.cx.debug_bounds("sidebar").unwrap().right()
    };
    (edge.right() - left).into()
}

fn drag(driver: &mut Driver, column: &'static str, by: f32) {
    let from = driver.cx.debug_bounds(column).unwrap().center();
    let none = Modifiers::none();
    driver.cx.simulate_mouse_down(from, MouseButton::Left, none);
    for part in [0.5, 1.] {
        let to = from + point(px(by * part), px(0.));
        driver.cx.simulate_mouse_move(to, MouseButton::Left, none);
        driver.draw();
    }
    let to = from + point(px(by), px(0.));
    driver.cx.simulate_mouse_up(to, MouseButton::Left, none);
    driver.draw();
}

#[gpui_kit::test]
fn an_edge_is_dragged_and_each_list_keeps_its_own_width(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Settings(Section::General), cx);
    let (sidebar, settings) = ("edge:Sidebar", "edge:Settings");
    let before = [width(&mut driver, sidebar), width(&mut driver, settings)];
    drag(&mut driver, settings, 60.);
    let wider = width(&mut driver, settings);
    assert!((wider - before[1] - 60.).abs() <= 3., "{wider}");
    assert!((width(&mut driver, sidebar) - before[0]).abs() < 0.1);
    drag(&mut driver, sidebar, 40.);
    assert!((width(&mut driver, sidebar) - before[0] - 40.).abs() <= 3.);
    assert!((width(&mut driver, settings) - wider).abs() < 0.1);

    driver.go(Place::Chat(None));
    assert!((width(&mut driver, "edge:Chat") - before[1]).abs() < 0.1);
    driver.go(Place::Settings(Section::General));
    assert!((width(&mut driver, settings) - wider).abs() < 0.1);
}

#[gpui_kit::test]
fn the_keyboard_moves_an_edge_as_far_as_it_goes(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Settings(Section::General), cx);
    let settings = "edge:Settings";
    let usual = width(&mut driver, settings);
    // The edge is the first stop after its list.
    let at = driver.cx.debug_bounds(settings).unwrap().center();
    driver.cx.simulate_click(at, Modifiers::none());
    for _ in 0..200 {
        driver.press("tab right");
        if (width(&mut driver, settings) - usual).abs() > 0.1 {
            break;
        }
    }
    assert!((width(&mut driver, settings) - usual - 8.).abs() < 0.1);
    driver.press("shift-right");
    assert!((width(&mut driver, settings) - usual - 48.).abs() < 0.1);
    driver.press("home");
    let least = width(&mut driver, settings);
    driver.press("left");
    assert!((width(&mut driver, settings) - least).abs() < 0.1);
    driver.press("end");
    let most = width(&mut driver, settings);
    assert!(least < usual && usual < most);
    driver.press("enter");
    assert!((width(&mut driver, settings) - usual).abs() < 0.1);
}

#[gpui_kit::test]
fn a_page_keeps_its_room_in_the_narrowest_window(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Settings(Section::General), cx);
    drag(&mut driver, "edge:Sidebar", 900.);
    drag(&mut driver, "edge:Settings", 900.);
    driver.cx.simulate_resize(size(px(720.), px(480.)));
    driver.draw();
    let end = driver.cx.debug_bounds("edge:Settings").unwrap().right();
    assert!(px(720.) - end >= px(320.), "the page starts at {end:?}");
}
