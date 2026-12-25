//! Every `joshua serve` option of a Joshua instance, drawn from Joshua's own
//! option catalog (`Command::JoshuaOptions`), and the joshua cargo features a
//! build has. The options the instance form sets with fields of its own
//! ([`a206_core::MANAGED_JOSHUA_FLAGS`]) are left out here.

use a206_core::joshua::flags::{option_text, set_option_text, set_switch, switch_on};
use a206_core::{JoshuaFlag, JoshuaOptionCatalog, JoshuaOptionSpec, JoshuaValueKind};
use fc_dioxus::prelude::*;

/// Every option of the catalog, as controls that edit `flags`.
#[component]
pub(crate) fn ServeOptions(
    catalog: JoshuaOptionCatalog,
    flags: Signal<Vec<JoshuaFlag>>,
    /// An embedded instance runs this build, so a feature it lacks is
    /// unavailable; an external build is described by its own install.
    embedded: bool,
) -> Element {
    let groups = catalog.groups();
    rsx! {
        for (heading, options) in groups {
            Disclosure {
                key: "{heading}",
                summary: rsx! { "{heading}" },
                hint: rsx! { {set_count(&flags.read(), &options)} },
                Stack {
                    for spec in options {
                        ServeOption {
                            key: "{spec.name}",
                            available: !embedded || catalog.has(spec.feature.as_deref()),
                            unbuilt: if embedded {
                                spec.choices
                                    .iter()
                                    .filter(|c| !catalog.has(c.feature.as_deref()))
                                    .map(|c| c.name.clone())
                                    .collect()
                            } else {
                                Vec::new()
                            },
                            spec,
                            flags,
                        }
                    }
                }
            }
        }
    }
}

fn set_count(flags: &[JoshuaFlag], options: &[JoshuaOptionSpec]) -> String {
    let set = options
        .iter()
        .filter(|spec| flags.iter().any(|flag| flag.name == spec.name))
        .count();
    match set {
        0 => "All at Joshua's defaults".to_owned(),
        1 => "1 option set".to_owned(),
        n => format!("{n} options set"),
    }
}

/// One option's control.
#[component]
fn ServeOption(
    spec: JoshuaOptionSpec,
    flags: Signal<Vec<JoshuaFlag>>,
    /// The build has the feature the option needs.
    available: bool,
    /// Choices whose feature the build lacks.
    unbuilt: Vec<String>,
) -> Element {
    let name = spec.name.clone();
    let label = format!("--{name}");
    let help = spec.help.clone();
    let needs = (!available)
        .then(|| spec.feature.clone())
        .flatten()
        .map(|feature| format!(" Needs a Joshua built with the {feature} feature."));
    let hint = format!("{help}{}", needs.clone().unwrap_or_default());
    let availability = Availability::enabled_when(available);

    if spec.kind == JoshuaValueKind::Switch {
        let checked = use_memo({
            let name = name.clone();
            move || CheckState::from(switch_on(&flags.read(), &name))
        });
        return rsx! {
            Stack { gap: StackGap::S1,
                Checkbox {
                    label: rsx! { code { "{label}" } },
                    checked: ReadSignal::from(checked),
                    availability,
                    onchange: move |on: bool| set_switch(&mut flags.write(), &name, on),
                }
                Text { tone: TextTone::Muted, "{hint}" }
            }
        };
    }

    if !spec.choices.is_empty() && !spec.repeatable {
        let mut options = vec![SelectChoice::new("", spec.default_text())];
        options.extend(spec.choices.iter().map(|choice| {
            let mut text = choice.name.clone();
            if let Some(help) = &choice.help {
                text = format!("{text}: {help}");
            }
            if unbuilt.contains(&choice.name) {
                text.push_str(" (not in this build)");
            }
            SelectChoice::new(choice.name.clone(), text)
        }));
        let current = use_memo({
            let name = name.clone();
            move || Some(option_text(&flags.read(), &name))
        });
        let select_spec = spec.clone();
        return rsx! {
            Field {
                label: rsx! { code { "{label}" } },
                hint: rsx! { "{hint}" },
                Select {
                    label: name!("Joshua option"),
                    value: ReadSignal::from(current),
                    options,
                    availability,
                    onchange: move |value: String| set_option_text(&mut flags.write(), &select_spec, &value),
                }
            }
        };
    }

    let initial = option_text(&flags.peek(), &name);
    let placeholder = spec.default_text();
    let hint = match spec.uses_hint() {
        Some(uses) => format!("{hint} {uses}"),
        None => hint,
    };
    let multiline = spec.takes_lines();
    rsx! {
        Field {
            label: rsx! { code { "{label}" } },
            hint: rsx! { "{hint}" },
            if multiline {
                Textarea {
                    default_value: initial,
                    placeholder,
                    availability,
                    oninput: move |text: String| set_option_text(&mut flags.write(), &spec, &text),
                }
            } else {
                Input {
                    default_value: initial,
                    placeholder,
                    availability,
                    oninput: move |text: String| set_option_text(&mut flags.write(), &spec, &text),
                }
            }
        }
    }
}

/// The joshua cargo features: for an embedded instance, the ones this build
/// of Agent 206 has; for an external one, the ones installs build.
#[component]
pub(crate) fn JoshuaFeatures(catalog: JoshuaOptionCatalog, embedded: bool) -> Element {
    rsx! {
        Stack { gap: StackGap::S2,
            if embedded {
                Text { "This build of Agent 206 embeds Joshua {catalog.version} with these cargo features. Every backend that needs only a Rust toolchain is built in by default (Metal on macOS; Vulkan, SYCL and OpenCL elsewhere). CUDA needs the NVIDIA toolkit (nvcc) to build, so enable it with --features cuda when nvcc is installed." }
            } else {
                Text { "Installs and updates build every feature that needs only a Rust toolchain (pull, tls, distributed) and the GPU backends chosen above. The list shows what each feature adds." }
            }
            for feature in catalog.features {
                Cluster { key: "{feature.name}",
                    if embedded {
                        Badge {
                            tone: if feature.enabled { BadgeTone::Success } else { BadgeTone::Neutral },
                            if feature.enabled { "built in" } else { "not built" }
                        }
                    }
                    code { "{feature.name}" }
                    Text { "{feature.summary}" }
                    if let Some(needs) = feature.needs {
                        Text { tone: TextTone::Muted, "Needs {needs}." }
                    }
                }
            }
        }
    }
}
