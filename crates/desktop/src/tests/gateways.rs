//! Other gateways, setting one up and health checks.
use super::*;
use crate::gateways::SharedProfile;
use a206_core::GatewayTarget;

fn known(profile: &SharedProfile) -> Vec<(String, GatewayTarget)> {
    let profile = profile.borrow();
    let all = profile.connection.iter().flat_map(|known| known.all());
    all.map(|(name, target)| (name.to_owned(), target.clone()))
        .collect()
}

/// What tests find a view by, made at runtime.
fn label(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

fn shown(driver: &mut Driver) -> Option<String> {
    let gateway =
        |workspace: &Workspace, cx: &gpui_kit::App| workspace.gateway.read(cx).name.clone();
    driver.workspace.read_with(driver.cx, gateway)
}

#[gpui_kit::test]
fn a_conversation_on_another_gateway_opens_there(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let entry = sample.profile.borrow().elsewhere["lab"].waiting[0].clone();
    let mut driver = open(sample, Place::Inbox, cx);
    driver.draw();
    driver.click(label(format!("elsewhere:{}", entry.title)));
    assert_eq!(shown(&mut driver).as_deref(), Some("lab"));
    let place = driver.workspace.read_with(driver.cx, |w, _| w.place);
    assert_eq!(place, Place::Chat(Some(entry.thread)));
    // The one before is one of the others now.
    let others = driver
        .workspace
        .read_with(driver.cx, |w, cx| w.gateway.read(cx).others());
    assert_eq!(others, ["home", "attic"]);
}

#[gpui_kit::test]
fn a_gateway_that_goes_away_keeps_what_it_showed_marked_as_old(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let profile = sample.profile.clone();
    let waits = profile.borrow().elsewhere["lab"].waiting[0].title.clone();
    let waits = label(format!("elsewhere:{waits}"));
    let mut driver = open(sample, Place::Running, cx);
    driver.draw();
    let old = "lab: Not reached: may be out of date";
    assert!(driver.shows(waits) && !driver.shows(old));
    // One that never answered holds back neither this one nor the window's.
    assert!(driver.shows("attic: Not reached"));
    profile.borrow_mut().elsewhere.clear();
    driver
        .cx
        .executor()
        .advance_clock(std::time::Duration::from_secs(20));
    driver.draw();
    assert!(driver.shows(waits) && driver.shows(old));
    // Reading them asked nothing of the window's own gateway.
    assert_eq!(driver.sent(), vec![]);
}

#[gpui_kit::test]
fn a_gateway_that_waits_to_restart_is_not_left(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Settings(Section::Gateway), cx);
    driver.gateway.update(driver.cx, |gateway, _| {
        gateway.busy = Some(a206_core::GatewayAction::Restart);
    });
    driver.click("Switch");
    assert_eq!(shown(&mut driver).as_deref(), Some("home"));
    let failure = |gateway: &Gateway, _: &gpui_kit::App| gateway.failure.clone();
    let failure = driver.gateway.read_with(driver.cx, failure);
    assert_eq!(failure.map(|f| f.report.kind), Some(ErrorKind::Conflict));
}

#[gpui_kit::test]
fn an_unknown_host_is_added_only_once_its_key_was_compared(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let profile = sample.profile.clone();
    let key = profile.borrow().keys[0].fingerprint.clone();
    let before = known(&profile);
    let mut driver = open(sample, Place::Settings(Section::Gateway), cx);
    driver.click("Add a gateway…");
    // A name that is taken is no name.
    driver.paste("lab");
    let host = format!("ssh://me@{}.example.net", words());
    driver.click("SSH address");
    driver.paste(&host);
    driver.press("enter");
    assert!(!driver.shows("Trust this key"));
    driver.click("Name");
    driver.press("secondary-a");
    let name = words();
    driver.paste(&name);
    driver.click("Check connection");
    driver.click("Trust this key");
    assert_eq!(profile.borrow().trusted, Vec::<String>::new());
    driver.click(label(format!("key:{key}")));
    driver.click("Trust this key");
    assert_eq!(profile.borrow().trusted, [key]);
    assert_eq!(known(&profile), before);
    driver.press("enter");
    let added = (name, GatewayTarget::Ssh { endpoint: host });
    assert!(known(&profile).contains(&added));
    assert_eq!(known(&profile).len(), before.len() + 1);
    // The window stays where it is.
    assert_eq!(shown(&mut driver).as_deref(), Some("home"));
}

#[gpui_kit::test]
fn the_first_gateway_is_asked_for_and_then_shown(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let profile = sample.profile.clone();
    profile.borrow_mut().connection = None;
    let mut gateway = sample.gateway();
    gateway.link = Link::NotSetUp(None);
    gateway.loaded = false;
    gateway.target = None;
    let mut driver = open_on(gateway, Place::Home, cx);
    driver.draw();
    assert!(driver.shows("Another computer"));
    driver.press("enter");
    let name = a206_core::DEFAULT_GATEWAY_NAME.to_owned();
    assert_eq!(known(&profile), [(name.clone(), GatewayTarget::Local)]);
    assert_eq!(shown(&mut driver), Some(name));
}

#[gpui_kit::test]
fn the_default_changes_and_a_gateway_is_removed_after_a_question(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let profile = sample.profile.clone();
    let mut driver = open(sample, Place::Settings(Section::Gateway), cx);
    driver.click("more:lab");
    driver.click("menu:Open new windows on it");
    assert_eq!(known(&profile)[0].0, "lab");
    driver.click("more:attic");
    driver.click("menu:Remove…");
    assert_eq!(known(&profile).len(), 3);
    driver.confirm();
    let names: Vec<String> = known(&profile).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["lab", "home"]);
}

#[gpui_kit::test]
fn a_repair_is_made_when_asked_and_checked_again(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let profile = sample.profile.clone();
    let mut driver = open(sample, Place::Settings(Section::Gateway), cx);
    assert!(!driver.shows("Repair"));
    driver.click("Check");
    assert_eq!(profile.borrow().health.repairs.len(), 1);
    driver.click("Repair");
    assert!(profile.borrow().health.repairs.is_empty());
    assert_eq!(driver.sent(), vec![]);
}
