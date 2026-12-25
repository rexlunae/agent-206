//! Editing the `joshua serve` flags of an instance from Joshua's own option
//! catalog. The options an instance has settings of its own for
//! ([`MANAGED_JOSHUA_FLAGS`]) are left out.
use super::{
    JoshuaFlag, JoshuaOptionCatalog, JoshuaOptionSpec, JoshuaValueKind, MANAGED_JOSHUA_FLAGS,
};

impl JoshuaOptionCatalog {
    /// The catalog's options a form shows, grouped by Joshua's help headings in
    /// the order each heading first appears, without the managed ones.
    pub fn groups(&self) -> Vec<(String, Vec<JoshuaOptionSpec>)> {
        let mut groups: Vec<(String, Vec<JoshuaOptionSpec>)> = Vec::new();
        for option in &self.options {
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

    /// Whether the described build has the feature an option or value needs.
    pub fn has(&self, feature: Option<&str>) -> bool {
        feature.is_none_or(|name| self.features.iter().any(|f| f.name == name && f.enabled))
    }
}

impl JoshuaOptionSpec {
    /// What Joshua does when the option is not set.
    pub fn default_text(&self) -> String {
        if self.defaults.is_empty() {
            "Joshua default".to_owned()
        } else {
            format!("Joshua default: {}", self.defaults.join(", "))
        }
    }

    /// Whether its value may take several lines: one use of it on each, or
    /// an inline chat template.
    pub fn takes_lines(&self) -> bool {
        self.repeatable || self.name == "chat-template"
    }

    /// How several uses are written, for an option that takes them.
    pub fn uses_hint(&self) -> Option<String> {
        self.repeatable.then(|| {
            if self.kind == JoshuaValueKind::Values {
                format!("One use per line: {}.", self.value_names.join(" "))
            } else {
                "One value per line.".to_owned()
            }
        })
    }
}

/// Whether the flags set a switch.
pub fn switch_on(flags: &[JoshuaFlag], name: &str) -> bool {
    flags.iter().any(|flag| flag.name == name)
}

/// Turn a switch on or off.
pub fn set_switch(flags: &mut Vec<JoshuaFlag>, name: &str, on: bool) {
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
pub fn option_text(flags: &[JoshuaFlag], name: &str) -> String {
    flags
        .iter()
        .filter(|flag| flag.name == name)
        .map(|flag| flag.values.join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Set a value option from the text its control holds. Empty text leaves
/// the option unset, so Joshua's default applies.
pub fn set_option_text(flags: &mut Vec<JoshuaFlag>, spec: &JoshuaOptionSpec, text: &str) {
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

#[cfg(test)]
mod tests {
    use super::super::{JoshuaChoice, JoshuaFeature};
    use super::*;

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
        let groups = catalog.groups();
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
            features: vec![JoshuaFeature {
                name: "tls".to_owned(),
                summary: String::new(),
                needs: None,
                enabled: false,
            }],
            ..Default::default()
        };
        assert!(catalog.has(None));
        assert!(!catalog.has(Some("tls")));
        assert!(!catalog.has(Some("unknown")));
        let choice = JoshuaChoice {
            name: "cuda".to_owned(),
            help: None,
            feature: Some("cuda".to_owned()),
        };
        assert!(!catalog.has(choice.feature.as_deref()));
    }
}
