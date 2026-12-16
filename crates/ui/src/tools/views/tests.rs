use super::*;
use serde_json::json;
use uuid::Uuid;

fn word() -> String {
    Uuid::new_v4().simple().to_string()
}

fn call(tool: &str, arguments: Value, output: Option<String>) -> ToolCall {
    let mut call: ToolCall = serde_json::from_value(json!({
        "id": word(),
        "tool": tool,
        "arguments": arguments.to_string(),
        "digest": word(),
        "state": "succeeded",
    }))
    .unwrap();
    call.output = output;
    call
}

fn render(call: ToolCall) -> String {
    #[derive(Props, Clone, PartialEq)]
    struct Shown {
        call: ToolCall,
    }
    fn root(props: Shown) -> Element {
        rsx! { ToolView { call: props.call } }
    }
    let mut dom = VirtualDom::new_with_props(root, Shown { call });
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

#[test]
fn the_names_are_the_ones_the_gateway_offers() {
    assert_eq!(
        WEB_SEARCH,
        a206_runtime::extension_tools::tool_name("agent206.web", a206_runtime::search_tool::SEARCH)
    );
    assert_eq!(
        a206_core::tools::current_tool_name(a206_runtime::search_tool::SEARCH),
        WEB_SEARCH
    );
    for (name, tool) in [
        (EDIT_FILE, "edit_text_file"),
        (WRITE_FILE, "write_text_file"),
        (APPLY_PATCH, "apply_patch"),
    ] {
        assert_eq!(
            name,
            a206_runtime::extension_tools::tool_name("agent206.workspace", tool)
        );
    }
}

#[test]
fn a_search_lists_the_pages_it_found_as_numbered_sources() {
    let [title, path] = std::array::from_fn(|_| word());
    let page = format!("https://www.example.invalid/{path}");
    let output = json!({
        "service": word(),
        "query": word(),
        "results": [
            {"title": title, "url": page, "snippet": word()},
            {"title": word(), "url": "javascript:alert(1)"},
            {"url": "https://other.invalid/"},
        ],
    });
    let html = render(call(WEB_SEARCH, json!({}), Some(output.to_string())));
    assert!(
        html.contains("aria-label=\"Pages the search found\""),
        "{html}"
    );
    assert!(html.contains(&format!("href=\"{page}\"")), "{html}");
    assert!(html.contains(&title), "{html}");
    assert!(
        html.contains("example.invalid<"),
        "domain without www: {html}"
    );
    // A page without a title is named by its address.
    assert!(html.contains(">https://other.invalid/<"), "{html}");
    assert!(!html.contains("javascript:"), "{html}");
    let at = |needle: &str| html.find(needle).unwrap();
    assert!(
        at(&title) < at(">https://other.invalid/<"),
        "in order: {html}"
    );
    assert_eq!(fc_dioxus::testing::audit(&html).errors(), 0, "{html}");
}

#[test]
fn a_search_result_in_another_shape_shows_no_sources() {
    for output in [
        None,
        Some("[reduced]".to_owned()),
        Some(json!({"results": []}).to_string()),
    ] {
        assert_eq!(render(call(WEB_SEARCH, json!({}), output)), "");
    }
}

#[test]
fn a_file_edit_shows_its_change_as_a_diff() {
    let [path, kept, old, new] = std::array::from_fn(|_| word());
    let html = render(call(
        EDIT_FILE,
        json!({"path": path, "old_text": format!("{kept}\n{old}\n"), "new_text": format!("{kept}\n{new}\n")}),
        None,
    ));
    assert!(html.contains(&format!("Changes to {path}")), "{html}");
    for text in [&kept, &old, &new] {
        assert!(html.contains(text.as_str()), "{html}");
    }
    assert!(html.contains("data-fc-diff"), "{html}");
}

#[test]
fn a_written_file_shows_its_contents_highlighted_by_its_extension() {
    let name = word();
    let html = render(call(
        WRITE_FILE,
        json!({"path": format!("src/{name}.rs"), "text": format!("fn {name}() {{}}\n")}),
        None,
    ));
    assert!(
        html.contains(&format!("Contents written to src/{name}.rs")),
        "{html}"
    );
    assert!(html.contains("data-fc-lang=\"rs\""), "{html}");
    let plain = render(call(
        WRITE_FILE,
        json!({"path": "notes", "text": name}),
        None,
    ));
    assert!(!plain.contains("data-fc-lang"), "{plain}");
}

#[test]
fn a_patch_shows_each_hunk_it_changes() {
    let [first, second, removed, added, dashes] = std::array::from_fn(|_| word());
    let patch = format!(
        "diff --git a/{first} b/{first}\n--- a/{first}\n+++ b/{first}\n@@ -1,3 +1,2 @@\n same\n-{removed}\n+{added}\n--- {dashes}\n\
         --- a/{second}\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n"
    );
    let hunks = patch_files(&patch);
    assert_eq!(hunks.len(), 2, "{hunks:?}");
    assert_eq!(
        (hunks[0].path.as_str(), hunks[0].line),
        (first.as_str(), Some(1))
    );
    assert_eq!(hunks[0].before, format!("same\n{removed}\n-- {dashes}\n"));
    assert_eq!(hunks[0].after, format!("same\n{added}\n"));
    assert_eq!(hunks[1].path, second);
    assert_eq!(
        (hunks[1].before.as_str(), hunks[1].after.as_str()),
        ("gone\n", "")
    );
    let html = render(call(APPLY_PATCH, json!({"patch": patch}), None));
    assert!(
        html.contains(&format!("Changes to {first} at line 1")),
        "{html}"
    );
    assert!(
        html.contains(&format!("Changes to {second} at line 1")),
        "{html}"
    );
}

#[test]
fn a_line_moved_between_hunks_still_shows_both_changes() {
    let moved = word();
    let patch =
        format!("--- a/f\n+++ b/f\n@@ -2,1 +1,0 @@\n-{moved}\n@@ -40,0 +40,1 @@\n+{moved}\n");
    let hunks = patch_files(&patch);
    assert_eq!(hunks.len(), 2, "{hunks:?}");
    assert_eq!(hunks[0].line, Some(2));
    assert_eq!(hunks[1].line, Some(40));
}

#[test]
fn a_change_to_the_final_newline_is_a_change() {
    let added = "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-hello\n\\ No newline at end of file\n+hello\n";
    let hunks = patch_files(added);
    assert_eq!(hunks.len(), 1, "{hunks:?}");
    assert_eq!(
        (hunks[0].before.as_str(), hunks[0].after.as_str()),
        ("hello", "hello\n")
    );
    let removed = "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-hello\n+hello\n\\ No newline at end of file\n";
    let hunks = patch_files(removed);
    assert_eq!(
        (hunks[0].before.as_str(), hunks[0].after.as_str()),
        ("hello\n", "hello")
    );
    // Unchanged on both sides: the marker after a context line leaves no change.
    let neither = "--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n-a\n+b\n end\n\\ No newline at end of file\n";
    assert_eq!(patch_files(neither)[0].after, "b\nend");
}

#[test]
fn hunk_headers_give_their_start_and_line_counts() {
    assert_eq!(hunk_header("@@ -3,4 +3,5 @@ fn x"), Some((3, (4, 5))));
    assert_eq!(hunk_header("@@ -3 +3 @@"), Some((3, (1, 1))));
    assert_eq!(hunk_header("@@ nonsense"), None);
}

/// APP-030: an agent's suggestion to open a place renders a link to the
/// route that shows it.
#[test]
fn an_opening_links_to_the_place() {
    let why = word();
    let html = render(call(
        a206_core::app::OPEN,
        json!({"place": "settings.security", "why": why}),
        Some("{}".into()),
    ));
    assert!(html.contains(&why), "{html}");
    assert!(html.contains("href=\"/settings/security\""), "{html}");
    assert!(html.contains("Open Security"), "{html}");
    assert!(!html.contains("Only you can change this"), "{html}");
}

/// APP-031: a request shows what the agent proposes, says only the user
/// changes it there, and offers nothing that applies it.
#[test]
fn a_request_shows_the_proposal_and_opens_the_place() {
    let (details, directory) = (word(), format!("/opt/{}", word()));
    let html = render(call(
        a206_core::app::REQUEST,
        json!({
            "place": "settings.tools",
            "why": word(),
            "changes": [{"setting": "program_directories", "value": [directory]}],
            "details": details,
        }),
        Some("{}".into()),
    ));
    assert!(html.contains("Only you can change this"), "{html}");
    assert!(html.contains(&directory), "{html}");
    assert!(html.contains(&details), "{html}");
    assert!(html.contains("href=\"/settings/tools\""), "{html}");
    assert!(!html.contains("<button"), "{html}");
}

#[test]
fn a_refused_or_malformed_app_call_shows_no_card() {
    let mut refused = call(
        a206_core::app::OPEN,
        json!({"place": "settings.security", "why": word()}),
        None,
    );
    refused.state = ToolCallState::Failed;
    assert!(!render(refused).contains("href"));
    for arguments in [
        json!({"place": word(), "why": word()}),
        json!({"place": "conversation", "why": word()}),
        json!({"place": "settings.security"}),
    ] {
        let html = render(call(a206_core::app::OPEN, arguments.clone(), None));
        assert!(!html.contains("href"), "{arguments}: {html}");
    }
}

/// APP-010: the theme names agents may choose are exactly the toolkit's.
#[test]
fn agent_theme_names_are_the_toolkits() {
    let designs: Vec<&str> = Design::ALL.iter().map(|d| d.as_str()).collect();
    let palettes: Vec<&str> = Palette::ALL.iter().map(|p| p.as_str()).collect();
    fn sorted<'a>(names: &[&'a str]) -> Vec<&'a str> {
        let mut names = names.to_vec();
        names.sort_unstable();
        names
    }
    assert_eq!(sorted(&designs), sorted(a206_core::app::THEME_DESIGNS));
    assert_eq!(sorted(&palettes), sorted(a206_core::app::THEME_PALETTES));
}
