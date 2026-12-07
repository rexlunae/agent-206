use super::*;
use uuid::Uuid;

#[test]
fn a_listing_failure_is_kept_whole() {
    let report = ErrorReport::new(ErrorKind::Storage, Uuid::new_v4().to_string());
    assert_eq!(decode(Reply::Error(report.clone())).unwrap_err(), report);
    assert_eq!(decode(Reply::Ok).unwrap_err().kind, ErrorKind::Protocol);
    assert_eq!(
        decode(Reply::AgentTeams(AgentTeams::default())).unwrap(),
        AgentTeams::default()
    );
}

#[test]
fn an_existing_team_keeps_its_id_and_lists_a_missing_member_for_removal() {
    let profile = |id: &str| a206_core::AgentProfile {
        id: id.to_owned(),
        name: format!("{id} name"),
        description: None,
        mode: None,
        model: None,
        connection: None,
        capabilities: None,
        instructions: String::new(),
        digest: String::new(),
    };
    let team = AgentTeam {
        id: "research".into(),
        name: "Research".into(),
        description: None,
        coordinator: "lead".into(),
        members: vec!["gone".into(), "helper".into()],
        instructions: String::new(),
        digest: "d".into(),
    };
    #[component]
    fn Host(team: AgentTeam, profiles: AgentProfiles) -> Element {
        rsx! { TeamEditor { initial: Some(team), profiles, onclose: |_| {}, onsaved: |_| {} } }
    }
    let profiles = AgentProfiles {
        profiles: vec![profile("lead"), profile("helper")],
        problems: vec![],
    };
    let mut dom = VirtualDom::new_with_props(Host, HostProps { team, profiles });
    dom.rebuild_in_place();
    let html = dioxus_ssr::render(&dom);
    assert!(html.contains("Edit agent team"), "{html}");
    assert!(html.contains("<code>research</code>"), "{html}");
    assert!(html.contains("helper name · helper"), "{html}");
    assert!(html.contains("gone · unavailable"), "{html}");
    // The coordinator is not offered as its own member.
    assert!(!html.contains("lead name · lead"), "{html}");
}
