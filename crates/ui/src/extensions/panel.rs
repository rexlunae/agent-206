//! Extension panels: typed descriptions rendered with the app's own
//! components, never extension markup.
use a206_core::extension::{Node, Tone};
use fc_dioxus::prelude::*;

/// Render panel nodes with fc-dioxus components. Text is always text.
#[component]
pub(super) fn Nodes(nodes: Vec<Node>, onpress: EventHandler<String>) -> Element {
    rsx! {
        Stack { gap: StackGap::S3,
            for (index, node) in nodes.into_iter().enumerate() {
                match node {
                    Node::Heading { text } => rsx! { h3 { key: "{index}", "{text}" } },
                    Node::Text { text } => rsx! { p { key: "{index}", "{text}" } },
                    Node::Code { text } => rsx! { CodeBlock { key: "{index}", source: CodeSource::Plain(text) } },
                    Node::Badge { text, tone } => rsx! { Cluster { key: "{index}", Badge { tone: badge_tone(tone), "{text}" } } },
                    Node::Fields { rows } => rsx! { DescriptionList { key: "{index}",
                        for (row, field) in rows.into_iter().enumerate() {
                            DescriptionItem { key: "{row}", term: rsx! { "{field.label}" }, "{field.value}" }
                        }
                    } },
                    Node::List { items } => rsx! { List { key: "{index}", divided: true,
                        for (row, item) in items.into_iter().enumerate() {
                            ListItem { key: "{row}", headline: rsx! { "{item}" } }
                        }
                    } },
                    Node::Button { id, label } => rsx! { Cluster { key: "{index}", Button { variant: ButtonVariant::Secondary, onclick: move |_| onpress.call(id.clone()), "{label}" } } },
                    Node::Section { title, nodes } => rsx! { section { key: "{index}", class: "a206-extension-section",
                        Stack { gap: StackGap::S2,
                            if let Some(title) = title { h4 { "{title}" } }
                            Nodes { nodes, onpress }
                        }
                    } },
                }
            }
        }
    }
}

fn badge_tone(tone: Tone) -> BadgeTone {
    match tone {
        Tone::Neutral => BadgeTone::Neutral,
        Tone::Accent => BadgeTone::Accent,
        Tone::Success => BadgeTone::Success,
        Tone::Warning => BadgeTone::Warning,
        Tone::Danger => BadgeTone::Danger,
    }
}
