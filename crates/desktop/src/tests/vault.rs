//! Vault & security: what goes to the broker, when it asks who the user is,
//! and what a refusal leaves.
use super::{Driver, open, words};
use crate::places::{Place, Section};
use crate::sample::{Sample, SharedVault};
use a206_core::{ErrorKind, ErrorReport, GatewayPhase, GatewayReport};
use a206_runtime::vault::own::{self, LeaseState};
use a206_vault_channel::{AccessPolicy, AgentLevel, Code, Failure, Request};
use gpui_kit::TestAppContext;
use std::time::Duration;

const SECURITY: Place = Place::Settings(Section::Security);

/// The page on a vault that asks who the user is for every change, and the
/// vault.
fn security(cx: &mut TestAppContext) -> (Driver<'_>, SharedVault) {
    let sample = Sample::new();
    let vault = sample.vault.clone();
    vault.borrow_mut().once = true;
    (open(sample, SECURITY, cx), vault)
}

/// A sample whose vault is locked.
fn locked() -> (Sample, SharedVault) {
    let sample = Sample::new();
    let vault = sample.vault.clone();
    vault.borrow_mut().lock();
    (sample, vault)
}

/// Write the code of the user's app, a new one, and send it.
fn confirm(driver: &mut Driver<'_>, vault: &SharedVault) {
    assert!(
        driver.shows("Authenticator code"),
        "the vault asks who it is"
    );
    let code = words();
    {
        let mut vault = vault.borrow_mut();
        vault.code = code.clone();
        vault.used = false;
    }
    driver.paste(&code);
    driver.press("enter");
    driver.settle();
}

fn taken(vault: &SharedVault) -> Vec<Request> {
    std::mem::take(&mut vault.borrow_mut().taken)
}

/// The report of a running gateway that can use the vault, or cannot.
fn running(pid: u32, paired: bool) -> GatewayReport {
    let info = serde_json::json!({
        "version": words(),
        "protocol": 1,
        "build": a206_core::BUILD_ID,
        "pid": pid,
        "uptime_seconds": 1,
        "data_dir": "/tmp",
        "active_runs": 0,
        "active_downloads": 0,
        "vault_paired": paired,
    });
    let info = serde_json::from_value(info).unwrap();
    GatewayReport::new("Local".to_owned(), GatewayPhase::Running, Some(info), None)
}

impl Driver<'_> {
    fn reports(&mut self, report: GatewayReport) {
        self.gateway.update(self.cx, |gateway, cx| {
            gateway.take_report(report);
            cx.notify();
        });
        self.draw();
        // A dialog opens once the window is free, and shows a draw later.
        self.draw();
    }
}

#[gpui_kit::test]
fn a_change_waits_until_the_user_confirmed_it_is_them(cx: &mut TestAppContext) {
    let (mut driver, vault) = security(cx);
    driver.click("Use GitHub token");
    assert!(!vault.borrow().meta("github-token").unwrap().disabled);
    // Turning back changes nothing, and the switch works again.
    driver.press("escape");
    driver.settle();
    assert!(!driver.shows("Authenticator code"));
    assert!(taken(&vault).is_empty());
    driver.click("Use GitHub token");
    // A wrong code asks again; the field is empty by then.
    driver.paste(&words());
    driver.press("enter");
    assert!(driver.shows("Authenticator code"));
    confirm(&mut driver, &vault);
    assert!(vault.borrow().meta("github-token").unwrap().disabled);
    assert!(!driver.shows("Authenticator code"));
    // Without two-factor it takes the password.
    let password = words();
    {
        let mut vault = vault.borrow_mut();
        vault.code.clear();
        vault.password = password.clone();
        vault.status.totp_enrolled = Some(false);
    }
    driver.click("Refresh");
    driver.click("Agent access");
    driver.click("Vault password");
    driver.paste(&password);
    driver.press("enter");
    driver.settle();
    assert_eq!(vault.borrow().status.agent_access, Some(false));
}

#[gpui_kit::test]
fn unlocking_takes_the_password_then_a_code(cx: &mut TestAppContext) {
    let (sample, vault) = locked();
    let mut driver = open(sample, SECURITY, cx);
    assert!(!driver.shows("Add a key…"), "it is locked");
    driver.click("Unlock…");
    driver.paste(&words());
    driver.press("enter");
    assert!(driver.shows("Password"), "that was not it");
    let (password, code) = {
        let vault = vault.borrow();
        (vault.password.clone(), vault.code.clone())
    };
    driver.paste(&password);
    driver.press("enter");
    assert!(driver.shows("Code"));
    // A used code leaves the password as it was given.
    vault.borrow_mut().used = true;
    driver.paste(&code);
    driver.press("enter");
    assert!(driver.shows("Code") && !vault.borrow().status.unlocked);
    vault.borrow_mut().used = false;
    driver.paste(&code);
    driver.press("enter");
    driver.settle();
    assert!(!driver.shows("Code"));
    assert!(vault.borrow().status.unlocked);
    assert_eq!(vault.borrow().status.gateway_paired, Some(true));
    assert!(driver.shows("Add a key…"));
    driver.click("Lock");
    assert!(!vault.borrow().status.unlocked);
    assert!(driver.shows("Unlock…"));
}

#[gpui_kit::test]
fn a_vault_is_created_with_two_factor_or_without(cx: &mut TestAppContext) {
    let (sample, vault) = locked();
    vault.borrow_mut().status.exists = false;
    let mut driver = open(sample, SECURITY, cx);
    driver.click("Create…");
    let password = words();
    driver.paste(&password);
    driver.click("Password again");
    driver.paste(&words());
    driver.press("enter");
    assert!(!vault.borrow().status.exists, "the two are not the same");
    driver.press("secondary-a");
    driver.paste(&password);
    driver.press("enter");
    assert!(vault.borrow().status.unlocked);
    assert_eq!(vault.borrow().password, password);
    // The second step waits for a code of the app. Leaving drops it.
    assert!(driver.shows("Code from the app"));
    driver.click("Skip");
    driver.settle();
    driver.settle();
    assert_eq!(vault.borrow().status.totp_enrolled, Some(false));
    assert!(matches!(taken(&vault).last(), Some(Request::CancelTotp)));

    driver.click("Set up…");
    driver.click("Type a key instead");
    driver.click("Code from the app");
    let code = vault.borrow().code.clone();
    driver.paste(&code);
    driver.press("enter");
    driver.settle();
    assert_eq!(vault.borrow().status.totp_enrolled, Some(true));
    assert!(
        !taken(&vault)
            .iter()
            .any(|r| matches!(r, Request::CancelTotp))
    );

    driver.click("Turn off…");
    driver.paste(&password);
    driver.click("Code from the app");
    vault.borrow_mut().used = false;
    driver.paste(&code);
    driver.press("enter");
    driver.settle();
    assert_eq!(vault.borrow().status.totp_enrolled, Some(false));
}

#[gpui_kit::test]
fn a_copied_key_leaves_the_clipboard(cx: &mut TestAppContext) {
    let (sample, vault) = locked();
    vault.borrow_mut().status.exists = false;
    let mut driver = open(sample, SECURITY, cx);
    driver.click("Create…");
    let password = words();
    driver.paste(&password);
    driver.click("Password again");
    driver.paste(&password);
    driver.press("enter");
    driver.click("Type a key instead");
    let clipboard = |driver: &Driver<'_>| {
        let item = driver.cx.read_from_clipboard();
        item.and_then(|item| item.text()).unwrap_or_default()
    };
    driver.click("Copy");
    let key = clipboard(&driver);
    assert!(!key.is_empty() && key != password);
    driver.cx.executor().advance_clock(Duration::from_secs(61));
    driver.settle();
    assert_eq!(clipboard(&driver), "", "a minute is enough to paste it");
    driver.click("Copy");
    assert_eq!(clipboard(&driver), key);
    driver.click("Skip");
    driver.settle();
    driver.settle();
    assert_eq!(clipboard(&driver), "", "nothing is left to paste it for");
}

#[gpui_kit::test]
fn a_key_is_added_under_a_name_made_of_its_label(cx: &mut TestAppContext) {
    let (mut driver, vault) = security(cx);
    driver.click("Add a key…");
    driver.paste("Search key (work)");
    let key = words();
    driver.click("Key");
    driver.paste(&format!(" {key}\n"));
    driver.click("May be sent to");
    driver.paste("https://api.example.com\n\nhttps://example.com");
    driver.click("Add");
    confirm(&mut driver, &vault);
    let sent = taken(&vault);
    let [
        Request::AddApiKey {
            name,
            label,
            destinations,
            value,
            ..
        },
    ] = &sent[..]
    else {
        panic!("{sent:?}");
    };
    assert_eq!(
        (name.as_str(), label.as_str()),
        ("search-key-work", "Search key (work)")
    );
    assert_eq!(
        destinations[..],
        ["https://api.example.com", "https://example.com"]
    );
    assert_eq!(value.expose(), key);
    assert!(driver.shows("credential:search-key-work"));

    // A refused one stays open with everything but the key.
    vault.borrow_mut().status.step_up_active = true;
    vault.borrow_mut().refuses = Some(Failure {
        code: Code::Other,
        report: ErrorReport::new(ErrorKind::Conflict, "taken"),
    });
    driver.click("Add a key…");
    driver.paste("Search key");
    driver.click("May be sent to");
    driver.paste("https://example.com");
    driver.click("Key");
    driver.paste(&words());
    driver.press("enter");
    assert!(taken(&vault).is_empty());
    driver.press("enter");
    assert!(taken(&vault).is_empty(), "the key is to be written again");
    driver.paste(&words());
    vault.borrow_mut().status.step_up_active = true;
    driver.press("enter");
    driver.settle();
    assert!(vault.borrow().meta("search-key").is_some());
}

#[gpui_kit::test]
fn rules_change_what_differs_and_go_on_after_a_refusal(cx: &mut TestAppContext) {
    let (mut driver, vault) = security(cx);
    driver.click("credential:tracker-token");
    driver.click("Rules…");
    driver.click("Skills");
    driver.press("secondary-a");
    driver.paste("release-notes\n\" padded \"");
    driver.click("May be sent to");
    driver.press("secondary-a");
    driver.paste("https://example.com");
    driver.click("Save");
    // The addresses go first, and the policy after them.
    confirm(&mut driver, &vault);
    let meta = |vault: &SharedVault| vault.borrow().meta("tracker-token").unwrap().clone();
    let before = meta(&vault);
    assert_eq!(before.destinations, ["https://example.com"]);
    assert_eq!(
        before.policy,
        AccessPolicy::SkillOnly(vec!["release-notes".into()])
    );
    // Turning back leaves the rest to save.
    driver.press("escape");
    driver.settle();
    taken(&vault);
    driver.click("Save");
    confirm(&mut driver, &vault);
    let listed = vec!["release-notes".to_owned(), " padded ".to_owned()];
    assert_eq!(meta(&vault).policy, AccessPolicy::SkillOnly(listed.clone()));
    let sent = taken(&vault);
    assert!(
        matches!(&sent[..], [Request::SetCredentialPolicy { .. }]),
        "{sent:?}"
    );
    // Another kind of policy, and back: what it listed is still there.
    driver.click("Rules…");
    driver.click("Agents may use it");
    driver.click("menu:Without asking");
    assert!(!driver.shows("Skills"));
    driver.click("Agents may use it");
    driver.click("menu:Only in listed skills");
    driver.click("Save");
    assert!(taken(&vault).is_empty(), "nothing differs");
    driver.click("Agents may use it");
    driver.click("menu:Without asking");
    driver.click("Save");
    confirm(&mut driver, &vault);
    assert_eq!(meta(&vault).policy, AccessPolicy::Always);
}

#[gpui_kit::test]
fn who_holds_a_credential_is_saved_as_one_list(cx: &mut TestAppContext) {
    let (mut driver, vault) = security(cx);
    driver.click("credential:github-token");
    driver.click("Agents…");
    driver.click("Add agents");
    driver.click("menu:Ivo");
    driver.click("Rae: may");
    driver.click("menu:Lease only");
    driver.click("Rae: on");
    assert!(taken(&vault).is_empty(), "not before it is saved");
    driver.click("Save");
    confirm(&mut driver, &vault);
    let holders = vault.borrow().holders("github-token").unwrap().clone();
    let holders: Vec<_> = holders
        .iter()
        .map(|(id, entry)| (id.as_str(), entry.level, entry.disabled.is_some()))
        .collect();
    assert_eq!(
        holders,
        [
            ("ivo", AgentLevel::Use, false),
            ("rae", AgentLevel::Lease, true)
        ]
    );
    let sent = taken(&vault);
    let [Request::SetAgentList { expected, .. }] = &sent[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(expected.len(), 1, "what was read, to notice another change");
}

#[gpui_kit::test]
fn deleting_asks_first_and_closes_the_details(cx: &mut TestAppContext) {
    let (mut driver, vault) = security(cx);
    driver.click("credential:github-token");
    driver.click("Delete…");
    driver.confirm();
    driver.settle();
    confirm(&mut driver, &vault);
    assert!(vault.borrow().meta("github-token").is_none());
    assert!(!driver.shows("Delete…"));
    assert!(!driver.shows("credential:github-token"));
}

#[gpui_kit::test]
fn a_vault_is_imported_where_there_is_none(cx: &mut TestAppContext) {
    let (sample, vault) = locked();
    vault.borrow_mut().status.exists = false;
    let mut driver = open(sample, SECURITY, cx);
    driver.click("Import from RustyClaw…");
    driver.click("RustyClaw vault file");
    driver.paste("/tmp/secrets.json");
    driver.press("enter");
    let (password, code) = {
        let vault = vault.borrow();
        (vault.password.clone(), vault.code.clone())
    };
    // It has two-factor, which the first try finds out.
    driver.paste(&password);
    driver.press("enter");
    assert!(!vault.borrow().status.exists);
    driver.click("Its password");
    driver.paste(&password);
    driver.click("Its authenticator code");
    driver.paste(&code);
    driver.press("enter");
    driver.settle();
    assert!(vault.borrow().status.unlocked);
    assert!(driver.shows("Add a key…"));
}

#[gpui_kit::test]
fn a_gateway_without_the_vault_is_asked_about_once(cx: &mut TestAppContext) {
    let (sample, vault) = locked();
    let mut driver = open(sample, Place::Home, cx);
    let asks = |driver: &mut Driver<'_>| driver.shows("Password");
    driver.reports(running(1, false));
    assert!(asks(&mut driver), "a gateway that just started");
    driver.press("escape");
    driver.settle();
    driver.reports(running(1, false));
    assert!(!asks(&mut driver), "the user said no");
    // Another process asks again. One that loses the vault does not: the
    // user locked it.
    driver.reports(running(2, true));
    driver.reports(running(2, false));
    assert!(!asks(&mut driver));
    driver.reports(running(3, false));
    assert!(asks(&mut driver));
    driver.press("escape");
    driver.settle();
    // An unlocked vault only has to be paired.
    {
        let mut vault = vault.borrow_mut();
        vault.status.unlocked = true;
        vault.status.step_up_active = true;
    }
    driver.go(SECURITY);
    driver.click("Refresh");
    driver.reports(running(4, false));
    assert!(!asks(&mut driver));
    driver.click("Pair");
    driver.settle();
    assert!(matches!(taken(&vault)[..], [Request::PairGateway]));
}

fn owned(vault: &SharedVault) -> Vec<own::Ask> {
    std::mem::take(&mut vault.borrow_mut().owned)
}

#[gpui_kit::test]
fn a_value_shows_for_a_minute_to_who_confirmed_it_is_them(cx: &mut TestAppContext) {
    let (mut driver, vault) = security(cx);
    driver.click("credential:github-token");
    driver.click("Show…");
    // Turning back shows nothing, and it can be asked for again.
    driver.press("escape");
    driver.settle();
    assert!(!driver.shows("value:Value"));
    driver.click("Show…");
    confirm(&mut driver, &vault);
    assert!(driver.shows("value:Value"));
    let asked = owned(&vault);
    assert_eq!(asked, [own::Ask::Reveal("github-token".to_owned())]);
    driver.click("Copy value");
    let copied = driver.cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied, Some(vault.borrow().value.clone()));
    driver.cx.executor().advance_clock(Duration::from_secs(61));
    driver.settle();
    assert!(!driver.shows("value:Value") && driver.shows("Show…"));
    let copied = driver.cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.unwrap_or_default(), "");
    // It goes with the lock, and at once when the user hides it.
    for hides in ["Hide", "locked"] {
        driver.click("Show…");
        confirm(&mut driver, &vault);
        assert!(driver.shows("value:Value"), "{hides}");
        if hides == "Hide" {
            driver.click("Hide");
        } else {
            vault.borrow_mut().lock();
            driver.cx.executor().advance_clock(Duration::from_secs(3));
            driver.settle();
        }
        assert!(!driver.shows("value:Value"), "{hides}");
    }
}

#[gpui_kit::test]
fn a_login_shows_each_part_by_its_name(cx: &mut TestAppContext) {
    let (mut driver, vault) = security(cx);
    driver.click("credential:billing-login");
    driver.click("Show…");
    confirm(&mut driver, &vault);
    assert!(driver.shows("value:Username") && driver.shows("value:Password"));
    driver.click("Copy password");
    let copied = driver.cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied, Some(vault.borrow().value.clone()));
}

#[gpui_kit::test]
fn a_credential_changes_hands(cx: &mut TestAppContext) {
    let (mut driver, vault) = security(cx);
    let give = |owner: Option<&str>| own::Ask::Give {
        credential: "github-token".to_owned(),
        owner: owner.map(str::to_owned),
    };
    driver.click("credential:github-token");
    driver.click("Owner");
    driver.click("menu:Ivo");
    assert!(!driver.shows("Authenticator code"), "it asks first");
    driver.confirm();
    driver.settle();
    confirm(&mut driver, &vault);
    assert_eq!(owned(&vault), [give(Some("ivo"))]);
    // Taking it back needs no warning.
    driver.click("Owner");
    driver.click("menu:You");
    confirm(&mut driver, &vault);
    assert_eq!(owned(&vault), [give(None)]);
}

#[gpui_kit::test]
fn what_an_agent_wants_to_lend_waits_in_the_inbox(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let vault = sample.vault.clone();
    vault.borrow_mut().once = true;
    let lease = vault.borrow().leases[0].id;
    let mut driver = open(sample, Place::Inbox, cx);
    driver.settle();
    driver.click("Allow");
    confirm(&mut driver, &vault);
    let decide = |approve| own::Ask::Decide { lease, approve };
    assert_eq!(owned(&vault), [decide(true)]);
    assert!(!driver.shows("Allow"), "it is answered");

    // Refusing gives nobody anything, so the vault does not ask who it is.
    vault.borrow_mut().leases[0].state = LeaseState::Pending;
    driver.cx.executor().advance_clock(Duration::from_secs(3));
    driver.settle();
    assert!(driver.shows("Allow"));
    driver.go(SECURITY);
    driver.click("lease:github-token");
    driver.click("Deny");
    driver.settle();
    assert_eq!(owned(&vault), [decide(false)]);
    assert!(!driver.shows("Deny"));
}

#[gpui_kit::test]
fn a_ticket_and_an_agent_show_what_was_lent(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Inbox, cx);
    driver.settle();
    driver.click("Open ticket");
    driver.settle();
    assert!(driver.shows("lease:github-token") && driver.shows("lease:deploy-key"));
    driver.press("escape");
    driver.settle();
    driver.go(Place::Agents);
    driver.click("agent:Ivo");
    driver.settle();
    assert!(driver.shows("lease:github-token"));
}

#[gpui_kit::test]
fn what_is_lent_is_ended_from_the_vault(cx: &mut TestAppContext) {
    let (mut driver, vault) = security(cx);
    let lease = vault.borrow().leases[1].id;
    // The keyboard reaches it too: from the button above the list, by Tab.
    driver.click("Add a key…");
    driver.press("escape");
    driver.settle();
    let opened = (0..30).any(|_| {
        driver.press("tab");
        driver.key("enter");
        driver.settle();
        let opened = driver.shows("End now");
        if !opened {
            driver.press("escape");
            driver.settle();
        }
        opened
    });
    assert!(opened, "no Tab stop opens what is lent");
    driver.click("End now");
    driver.settle();
    assert_eq!(owned(&vault), [own::Ask::Revoke(lease)]);
    assert!(!driver.shows("End now"), "it ended");
    driver.press("escape");
    driver.settle();
    assert!(!driver.shows("lease:deploy-key"));
    driver.click("Show 1 ended");
    assert!(driver.shows("lease:deploy-key"));
}
