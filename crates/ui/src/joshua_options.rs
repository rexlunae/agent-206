//! Every `joshua serve` option of a Joshua instance, drawn from Joshua's own
//! option catalog (`Command::JoshuaOptions`), and the joshua cargo features a
//! build has. The options the instance form sets with fields of its own
//! ([`MANAGED_JOSHUA_FLAGS`]) are left out here.

use a206_core::{
    JoshuaFlag, JoshuaOptionCatalog, JoshuaOptionSpec, JoshuaValueKind, MANAGED_JOSHUA_FLAGS,
};
use fc_dioxus::prelude::*;

/// The catalog's options a form shows, grouped by Joshua's help headings in
/// the order each heading first appears, without the managed ones.
pub(crate) fn option_groups(catalog: &JoshuaOptionCatalog) -> Vec<(String, Vec<JoshuaOptionSpec>)> {
    let mut groups: Vec<(String, Vec<JoshuaOptionSpec>)> = Vec::new();
    for option in &catalog.options {
        if MANAGED_JOSHUA_FLAGS.contains(&option.name.as_str()) {
            continue;
        }
        let heading = option.heading.clone().unwrap_or_else(|| "Other".to_owned());
        match groups.iter_mut().find(|(name, _)| *name == heading) {
            Some((_, options)) => options.push(option.clone()),
            None => groups.push((heading, vec![option.clone()])),
        }
    }
    groups
}

/// Whether the flags set a switch.
pub(crate) fn switch_on(flags: &[JoshuaFlag], name: &str) -> bool {
    flags.iter().any(|flag| flag.name == name)
}

/// Turn a switch on or off.
pub(crate) fn set_switch(flags: &mut Vec<JoshuaFlag>, name: &str, on: bool) {
    replace(
        flags,
        name,
        on.then(|| JoshuaFlag {
            name: name.to_owned(),
            values: Vec::new(),
        }),
    );
}

/// The text a value option's control shows: its value, or for a
/// repeatable option one use per line (a use of several values, such as
/// `--lora-scaled FNAME SCALE`, space-separated).
pub(crate) fn option_text(flags: &[JoshuaFlag], name: &str) -> String {
    flags
        .iter()
        .filter(|flag| flag.name == name)
        .map(|flag| flag.values.join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Set a value option from the text its control holds. Empty text leaves
/// the option unset, so Joshua's default applies.
pub(crate) fn set_option_text(flags: &mut Vec<JoshuaFlag>, spec: &JoshuaOptionSpec, text: &str) {
    let uses: Vec<JoshuaFlag> = if spec.repeatable {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| JoshuaFlag {
                name: spec.name.clone(),
                values: if spec.kind == JoshuaValueKind::Values {
                    line.split_whitespace().map(str::to_owned).collect()
                } else {
                    vec![line.to_owned()]
                },
            })
            .collect()
    } else {
        // A single value keeps its inner line breaks (an inline chat
        // template), only the ends are trimmed.
        let value = text.trim();
        if value.is_empty() {
            Vec::new()
        } else {
            vec![JoshuaFlag {
                name: spec.name.clone(),
                values: vec![value.to_owned()],
            }]
        }
    };
    replace_all(flags, &spec.name, uses);
}

fn replace(flags: &mut Vec<JoshuaFlag>, name: &str, with: Option<JoshuaFlag>) {
    replace_all(flags, name, with.into_iter().collect());
}

/// Replace every use of `name` with `uses`, where the first one was (or at
/// the end), keeping the other flags in their order.
fn replace_all(flags: &mut Vec<JoshuaFlag>, name: &str, uses: Vec<JoshuaFlag>) {
    let at = flags
        .iter()
        .position(|flag| flag.name == name)
        .unwrap_or(flags.len());
    flags.retain(|flag| flag.name != name);
    let at = at.min(flags.len());
    flags.splice(at..at, uses);
}

/// What Joshua does when an option is not set, for its placeholder.
fn default_text(spec: &JoshuaOptionSpec) -> String {
    if spec.defaults.is_empty() {
        "Joshua default".to_owned()
    } else {
        format!("Joshua default: {}", spec.defaults.join(", "))
    }
}

/// Whether the described build has the feature an option or value needs.
fn built(catalog: &JoshuaOptionCatalog, feature: Option<&str>) -> bool {
    feature.is_none_or(|name| catalog.features.iter().any(|f| f.name == name && f.enabled))
}

/// Every option of the catalog, as controls that edit `flags`.
#[component]
pub(crate) fn ServeOptions(
    catalog: JoshuaOptionCatalog,
    flags: Signal<Vec<JoshuaFlag>>,
    /// An embedded instance runs this build, so a feature it lacks is
    /// unavailable; an external build is described by its own install.
    embedded: bool,
) -> Element {
    let groups = option_groups(&catalog);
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
                            available: !embedded || built(&catalog, spec.feature.as_deref()),
                            unbuilt: if embedded {
                                spec.choices
                                    .iter()
                                    .filter(|c| !built(&catalog, c.feature.as_deref()))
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
        let mut options = vec![SelectChoice::new("", default_text(&spec))];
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
    let placeholder = default_text(&spec);
    let hint = if spec.repeatable {
        let per_line = if spec.kind == JoshuaValueKind::Values {
            format!(" One use per line: {}.", spec.value_names.join(" "))
        } else {
            " One value per line.".to_owned()
        };
        format!("{hint}{per_line}")
    } else {
        hint
    };
    let multiline = spec.repeatable || name == "chat-template";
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

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::JoshuaChoice;

    fn spec(name: &str, kind: JoshuaValueKind, repeatable: bool) -> JoshuaOptionSpec {
        JoshuaOptionSpec {
            name: name.to_owned(),
            heading: Some("Heading".to_owned()),
            help: "Help".to_owned(),
            long_help: None,
            kind,
            values_per_use: usize::from(kind != JoshuaValueKind::Switch)
                * if kind == JoshuaValueKind::Values {
                    2
                } else {
                    1
                },
            repeatable,
            delimiter: None,
            value_names: Vec::new(),
            choices: Vec::new(),
            defaults: Vec::new(),
            env: None,
            feature: None,
        }
    }

    fn flag(name: &str, values: &[&str]) -> JoshuaFlag {
        JoshuaFlag {
            name: name.to_owned(),
            values: values.iter().map(|v| (*v).to_owned()).collect(),
        }
    }

    #[test]
    fn groups_follow_joshua_headings_and_leave_managed_flags_out() {
        let with_heading = |name: &str, heading: &str| JoshuaOptionSpec {
            heading: Some(heading.to_owned()),
            ..spec(name, JoshuaValueKind::Value, false)
        };
        let catalog = JoshuaOptionCatalog {
            options: vec![
                with_heading("model-dir", "Server"),
                with_heading("n-ctx", "Model"),
                with_heading("huge-pages", "Memory"),
                with_heading("temp", "Sampling defaults"),
                with_heading("mlock-hot-weights", "Memory"),
            ],
            ..Default::default()
        };
        let groups = option_groups(&catalog);
        let names: Vec<(&str, Vec<&str>)> = groups
            .iter()
            .map(|(h, o)| (h.as_str(), o.iter().map(|s| s.name.as_str()).collect()))
            .collect();
        assert_eq!(
            names,
            [
                ("Memory", vec!["huge-pages", "mlock-hot-weights"]),
                ("Sampling defaults", vec!["temp"]),
            ]
        );
    }

    #[test]
    fn controls_edit_their_own_flag_and_keep_the_others_in_order() {
        let mut flags = vec![
            flag("mmap", &[]),
            flag("temp", &["0.7"]),
            flag("mtp", &["2"]),
        ];
        let temp = spec("temp", JoshuaValueKind::Value, false);
        assert_eq!(option_text(&flags, "temp"), "0.7");
        set_option_text(&mut flags, &temp, " 0.2 ");
        assert_eq!(flags[1], flag("temp", &["0.2"]));
        set_option_text(&mut flags, &temp, "  ");
        assert_eq!(flags, [flag("mmap", &[]), flag("mtp", &["2"])]);

        set_switch(&mut flags, "mmap", false);
        assert!(!switch_on(&flags, "mmap"));
        set_switch(&mut flags, "lazy-weights", true);
        assert_eq!(flags.last(), Some(&flag("lazy-weights", &[])));

        // Repeatable options take one use per line; several values per use
        // are space-separated.
        let lora = spec("lora", JoshuaValueKind::Value, true);
        set_option_text(&mut flags, &lora, "a.gguf\n\n b.gguf \n");
        let scaled = spec("lora-scaled", JoshuaValueKind::Values, true);
        set_option_text(&mut flags, &scaled, "c.gguf 0.5\nd.gguf 1");
        assert_eq!(option_text(&flags, "lora"), "a.gguf\nb.gguf");
        assert_eq!(option_text(&flags, "lora-scaled"), "c.gguf 0.5\nd.gguf 1");
        assert_eq!(
            flags
                .iter()
                .filter(|f| f.name == "lora-scaled")
                .collect::<Vec<_>>(),
            [
                &flag("lora-scaled", &["c.gguf", "0.5"]),
                &flag("lora-scaled", &["d.gguf", "1"])
            ]
        );
        // An inline template keeps its line breaks.
        let template = spec("chat-template", JoshuaValueKind::Value, false);
        set_option_text(&mut flags, &template, "{{ a }}\n{{ b }}\n");
        assert_eq!(option_text(&flags, "chat-template"), "{{ a }}\n{{ b }}");
    }

    #[test]
    fn an_option_needs_its_feature_in_the_build() {
        let catalog = JoshuaOptionCatalog {
            features: vec![a206_core::JoshuaFeature {
                name: "tls".to_owned(),
                summary: String::new(),
                needs: None,
                enabled: false,
            }],
            ..Default::default()
        };
        assert!(built(&catalog, None));
        assert!(!built(&catalog, Some("tls")));
        assert!(!built(&catalog, Some("unknown")));
        let choice = JoshuaChoice {
            name: "cuda".to_owned(),
            help: None,
            feature: Some("cuda".to_owned()),
        };
        assert!(!built(&catalog, choice.feature.as_deref()));
    }
}
