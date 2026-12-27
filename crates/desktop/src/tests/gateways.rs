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
        |workspace: &Workspace, cx: &gpui_kit::App| workspace.shell.gateway.read(cx).name.clone();
    driver.workspace.read_with(driver.cx, gateway)
}

#[gpui_kit::test]
fn a_conversation_on_another_gateway_opens_there(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let entry = sample.profile.borrow().elsewhere["lab"].waiting[0].clone();
    let mut driver = open(sample, Place::Inbox, cx);
    driver.draw();
    assert!(driver.shows(label(format!("elsewhere:{}", entry.title))));
    // It is the last thing on the page, so Tab reaches it first backwards.
    driver.press("shift-tab");
    driver.key("enter");
    assert_eq!(shown(&mut driver).as_deref(), Some("lab"));
    let place = driver.workspace.read_with(driver.cx, |w, _| w.place);
    assert_eq!(place, Place::Chat(Some(entry.thread)));
    // The one before is one of the others now.
    let others = driver
        .workspace
        .read_with(driver.cx, |w, cx| w.shell.gateway.read(cx).others());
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
fn an_answer_about_another_address_is_no_answer(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let profile = sample.profile.clone();
    let (answer, held) = tokio::sync::oneshot::channel();
    profile.borrow_mut().held = Some(held);
    let trusted = profile.borrow().keys[0].fingerprint.clone();
    profile.borrow_mut().trusted.push(trusted);
    let mut driver = open(sample, Place::Settings(Section::Gateway), cx);
    driver.click("Add a gateway…");
    let name = words();
    driver.paste(&name);
    let [asked, meant] = [(); 2].map(|()| format!("ssh://me@{}.example.net", words()));
    driver.click("SSH address");
    driver.paste(&asked);
    driver.press("enter");
    driver.press("secondary-a");
    driver.paste(&meant);
    answer.send(()).unwrap();
    driver.draw();
    assert!(!driver.shows("Add gateway"));
    driver.click("Check connection");
    driver.click("Add gateway");
    let added = (name, GatewayTarget::Ssh { endpoint: meant });
    assert!(known(&profile).contains(&added));
}

#[gpui_kit::test]
fn a_name_taken_meanwhile_is_not_taken_over(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let profile = sample.profile.clone();
    let trusted = profile.borrow().keys[0].fingerprint.clone();
    profile.borrow_mut().trusted.push(trusted);
    let mut driver = open(sample, Place::Settings(Section::Gateway), cx);
    driver.click("Add a gateway…");
    let name = words();
    driver.paste(&name);
    driver.click("SSH address");
    driver.paste(&format!("ssh://me@{}.example.net", words()));
    driver.press("enter");
    let first = GatewayTarget::Ssh {
        endpoint: format!("ssh://me@{}.example.net", words()),
    };
    let mut elsewhere = profile.borrow_mut();
    let known_there = &mut elsewhere.connection.as_mut().unwrap().gateways;
    known_there.insert(name.clone(), first.clone());
    drop(elsewhere);
    driver.click("Add gateway");
    assert!(driver.shows("Add gateway"), "the dialog says why");
    assert!(known(&profile).contains(&(name, first)));
}

#[gpui_kit::test]
fn a_gateway_moves_only_when_the_window_can_follow(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let profile = sample.profile.clone();
    let before = known(&profile);
    let trusted = profile.borrow().keys[0].fingerprint.clone();
    profile.borrow_mut().trusted.push(trusted);
    let mut driver = open(sample, Place::Settings(Section::Gateway), cx);
    let restart =
        |busy| move |gateway: &mut Gateway, _: &mut gpui_kit::Context<Gateway>| gateway.busy = busy;
    driver.click("more:home");
    driver.click("menu:Change where it runs…");
    driver.click("Another computer");
    let host = format!("ssh://me@{}.example.net", words());
    driver.paste(&host);
    driver.press("enter");
    let restarts = restart(Some(a206_core::GatewayAction::Restart));
    driver.gateway.update(driver.cx, restarts);
    driver.click("Connect");
    assert_eq!(known(&profile), before);
    driver.gateway.update(driver.cx, restart(None));
    driver.click("Connect");
    assert_eq!(known(&profile)[0].1, GatewayTarget::Ssh { endpoint: host });
}

#[gpui_kit::test]
fn a_message_not_sent_is_there_again_after_another_gateway(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let place = Place::Chat(Some(sample.finished));
    let mut driver = open(sample, place, cx);
    let written = words();
    driver.paste(&written);
    let switch = |driver: &mut Driver, name: &'static str| {
        let workspace = driver.workspace.clone();
        driver.cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.switch(name, Place::Inbox, window, cx);
            });
        });
        driver.draw();
    };
    switch(&mut driver, "lab");
    // Back and forth again before the conversation is looked at.
    for name in ["home", "lab", "home"] {
        switch(&mut driver, name);
    }
    driver.go(place);
    let drafts = |workspace: &Workspace, cx: &gpui_kit::App| workspace.chat.read(cx).drafts(cx);
    let drafts = driver.workspace.read_with(driver.cx, drafts);
    assert_eq!(drafts.len(), 1);
    let Place::Chat(Some(id)) = place else {
        unreachable!()
    };
    assert_eq!(drafts[&id].text, written);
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

#[gpui_kit::test]
fn a_gateway_is_paired_once_its_fingerprint_was_compared(cx: &mut TestAppContext) {
    use base64::Engine as _;
    let kind = a206_core::peers::PEER_KEY_TYPE;
    let bytes = [Id::new_v4().into_bytes(), Id::new_v4().into_bytes()].concat();
    let mut blob = Vec::new();
    for part in [kind.as_bytes(), bytes.as_slice()] {
        blob.extend_from_slice(&u32::try_from(part.len()).unwrap().to_be_bytes());
        blob.extend_from_slice(part);
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(&blob);
    let key = format!("{kind} {encoded} me@lab");
    let (_, shown) = a206_core::peers::peer_key(&key).unwrap();
    let mut driver = open(Sample::new(), Place::Settings(Section::Gateway), cx);
    driver.click("Pair a gateway…");
    driver.paste("lab");
    driver.click("Its public key");
    driver.paste("ssh-rsa AAAA");
    let same = "The other gateway shows the same fingerprint";
    assert!(!driver.shows(same), "that is no key to compare");
    driver.press("secondary-a");
    driver.paste(&key);
    driver.click("Pair");
    assert_eq!(driver.sent(), [], "nobody compared it yet");
    driver.click(same);
    driver.click("Pair");
    let sent = driver.sent_once();
    let Command::PairPeer {
        name, fingerprint, ..
    } = sent
    else {
        panic!("{sent:?}");
    };
    assert_eq!((name.as_str(), fingerprint), ("lab", shown));
    driver.press("escape");
    driver.settle();
    driver.click("Unpair…");
    driver.confirm();
    let name = "laptop".to_owned();
    assert_eq!(driver.sent(), [Command::UnpairPeer { name }]);
}

#[gpui_kit::test]
fn a_gateway_from_before_pairing_is_not_asked_about_it(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Settings(Section::Gateway), cx);
    assert!(driver.shows("Pair a gateway…"));
    // It says which build it is, and of nothing that came with pairing.
    driver.gateway.clone().update(driver.cx, |gateway, cx| {
        let info = gateway.report.as_mut().and_then(|r| r.info.as_mut());
        let info = info.unwrap();
        assert!(info.build.is_some());
        info.model_sources = false;
        cx.notify();
    });
    driver.settle();
    assert!(!driver.shows("Pair a gateway…"));
    assert!(driver.shows("paired:unknown"), "it says what to do");
}
