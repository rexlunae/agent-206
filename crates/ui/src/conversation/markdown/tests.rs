use super::*;
use uuid::Uuid;

fn render(source: &str) -> String {
    #[derive(Props, Clone, PartialEq)]
    struct Shown {
        source: String,
    }
    fn root(props: Shown) -> Element {
        rsx! { Prose { Markdown { source: props.source } } }
    }
    let mut dom = VirtualDom::new_with_props(
        root,
        Shown {
            source: source.to_owned(),
        },
    );
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn word() -> String {
    Uuid::new_v4().simple().to_string()
}

#[test]
fn blocks_and_inline_formatting_render_as_elements() {
    let [title, strong, em, struck, code, item, quote] = std::array::from_fn(|_| word());
    let html = render(&format!(
        "# {title}\n\n**{strong}** *{em}* ~~{struck}~~ `{code}`\n\n- {item}\n- two\n\n3. three\n\n> {quote}\n\n---\n"
    ));
    for expected in [
        format!("<h3>{title}</h3>"),
        format!("<strong>{strong}</strong>"),
        format!("<em>{em}</em>"),
        format!("<del>{struck}</del>"),
        format!("<code>{code}</code>"),
        format!("<li>{item}</li>"),
        "<ol start=\"3\">".to_owned(),
        "<blockquote>".to_owned(),
        "<hr/>".to_owned(),
    ] {
        assert!(html.contains(&expected), "{expected} in {html}");
    }
    assert!(!html.contains('#') && !html.contains("**"), "{html}");
}

#[test]
fn headings_sit_below_the_page_and_conversation_headings() {
    let html = render("# a\n\n## b\n\n### c\n\n#### d\n\n###### e");
    assert!(!html.contains("<h1") && !html.contains("<h2"), "{html}");
    for (level, text) in [(3, 'a'), (4, 'b'), (5, 'c'), (6, 'd'), (6, 'e')] {
        assert!(
            html.contains(&format!("<h{level}>{text}</h{level}>")),
            "{html}"
        );
    }
}

#[test]
fn line_breaks_in_a_paragraph_are_kept() {
    let [first, second] = std::array::from_fn(|_| word());
    let html = render(&format!("{first}\n{second}"));
    assert!(html.contains(&format!("{first}<br/>{second}")), "{html}");
}

#[test]
fn fenced_code_is_highlighted_in_a_named_code_block() {
    let name = word();
    let html = render(&format!("```rust\nfn {name}() {{}}\n```"));
    assert!(html.contains("data-fc-lang=\"rust\""), "{html}");
    assert!(html.contains("aria-label=\"rust code\""), "{html}");
    assert!(html.contains(&name), "{html}");
    // Highlighted: the keyword is its own token.
    assert!(html.contains(">fn</span>"), "{html}");
    assert!(!html.contains("```"), "{html}");
}

#[test]
fn an_unknown_language_shows_its_name_and_plain_text() {
    let lang = format!("x{}", word());
    let html = render(&format!("```{lang}\n<b>bold</b>\n```"));
    assert!(html.contains(&lang), "{html}");
    assert!(html.contains("&#60;b&#62;bold&#60;/b&#62;"), "{html}");
}

#[test]
fn a_code_block_still_streaming_shows_what_has_arrived() {
    let partial = word();
    let html = render(&format!("Here:\n\n```python\nprint('{partial}')"));
    assert!(html.contains("data-fc-lang=\"python\""), "{html}");
    assert!(html.contains(&partial), "{html}");
}

#[test]
fn tables_use_the_toolkit_table_with_their_header_as_columns() {
    let [left, right, cell, number] = std::array::from_fn(|_| word());
    let html = render(&format!(
        "| {left} | {right} |\n|---|--:|\n| **{cell}** | {number} |\n"
    ));
    assert!(html.contains("<table"), "{html}");
    assert!(
        html.contains(&format!("Table of {left}, {right}")),
        "{html}"
    );
    assert!(html.contains(&format!("<strong>{cell}</strong>")), "{html}");
    assert!(html.contains(&number), "{html}");
    assert!(!html.contains("|---"), "{html}");
}

#[test]
fn task_lists_say_whether_each_task_is_done() {
    let html = render("- [x] shipped\n- [ ] pending");
    assert!(html.contains("aria-label=\"Done\""), "{html}");
    assert!(html.contains("aria-label=\"Not done\""), "{html}");
}

#[test]
fn only_web_and_mail_links_are_followable() {
    let page = format!("https://example.invalid/{}", word());
    let html = render(&format!(
        "[web]({page}) [mail](mailto:someone@example.invalid) [script](javascript:alert(1)) [file](file:///etc/passwd) [route](/settings)"
    ));
    assert!(html.contains(&format!("href=\"{page}\"")), "{html}");
    assert!(
        html.contains("href=\"mailto:someone@example.invalid\""),
        "{html}"
    );
    assert!(html.contains("rel=\"noopener noreferrer\""), "{html}");
    for refused in ["javascript:", "file:", "/settings"] {
        assert!(
            !html.contains(&format!("href=\"{refused}")),
            "{refused}: {html}"
        );
    }
    for text in ["script", "file", "route"] {
        assert!(html.contains(text), "{text} still shows: {html}");
    }
}

#[test]
fn raw_html_shows_as_text_and_images_are_not_loaded() {
    let html = render(
        "<script>alert(1)</script>\n\nInline <img src=x onerror=alert(1)> here\n\n![a chart](https://example.invalid/c.png)",
    );
    assert!(
        !html.contains("<script") && !html.contains("<img"),
        "{html}"
    );
    assert!(html.contains("&#60;script&#62;"), "{html}");
    assert!(html.contains("Image: a chart"), "{html}");
    assert!(
        html.contains("href=\"https://example.invalid/c.png\""),
        "{html}"
    );
}

#[test]
fn every_rendering_passes_the_accessibility_check() {
    let html = render(
        "# Title\n\nText with [a link](https://example.invalid).\n\n```rust\nfn main() {}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n- [x] done\n",
    );
    let report = fc_dioxus::testing::audit(&html);
    assert_eq!(report.errors(), 0, "{report:?}\n{html}");
}

#[test]
fn an_image_inside_a_link_keeps_the_outer_link_alone() {
    let report = format!("https://example.invalid/{}", word());
    let html = render(&format!(
        "[![Build status](https://example.invalid/badge.svg)]({report})"
    ));
    assert_eq!(html.matches("<a ").count(), 1, "{html}");
    assert!(html.contains(&format!("href=\"{report}\"")), "{html}");
    assert!(!html.contains("badge.svg"), "{html}");
    assert!(html.contains("Image: Build status"), "{html}");
}
