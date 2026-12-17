//! The instance dialog's section for serving an embedded Joshua to outside
//! tools (INT-113): where it listens and the names clients reach it by,
//! which APIs it serves, the vault
//! credential callers present and the certificate it serves HTTPS with.

use a206_core::{JoshuaApi, JoshuaExposure, JoshuaExposureTls};
use dioxus::prelude::*;
use fc_dioxus::prelude::*;

/// Where a new exposure listens unless the user says otherwise.
pub(crate) const DEFAULT_LISTEN: &str = "0.0.0.0:11500";

/// The section's fields, each its own signal like the rest of the dialog.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ExposureFields {
    on: Signal<bool>,
    listen: Signal<String>,
    names: Signal<String>,
    apis: Signal<Vec<JoshuaApi>>,
    credential: Signal<String>,
    tls: Signal<String>,
    cert: Signal<String>,
    key: Signal<String>,
}

/// The fields for an instance's current exposure, or a new one's defaults.
pub(crate) fn use_exposure_fields(initial: Option<&JoshuaExposure>) -> ExposureFields {
    let (cert, key) = match initial.map(|e| &e.tls) {
        Some(JoshuaExposureTls::Files { cert, key }) => (cert.clone(), key.clone()),
        _ => (String::new(), String::new()),
    };
    let tls = initial.map_or("generated", |e| tls_mode(&e.tls)).to_owned();
    let listen = initial.map_or_else(|| DEFAULT_LISTEN.to_owned(), |e| e.listen.clone());
    let apis = initial.map_or_else(|| JoshuaApi::COMPATIBLE.to_vec(), |e| e.apis.clone());
    let credential = initial.map(|e| e.credential.clone()).unwrap_or_default();
    let names = initial.map(|e| e.names.join(", ")).unwrap_or_default();
    ExposureFields {
        on: use_signal(|| initial.is_some()),
        listen: use_signal(|| listen),
        names: use_signal(|| names),
        apis: use_signal(|| apis),
        credential: use_signal(|| credential),
        tls: use_signal(|| tls),
        cert: use_signal(|| cert),
        key: use_signal(|| key),
    }
}

fn tls_mode(tls: &JoshuaExposureTls) -> &'static str {
    match tls {
        JoshuaExposureTls::Generated => "generated",
        JoshuaExposureTls::Files { .. } => "files",
        JoshuaExposureTls::Off => "off",
    }
}

impl ExposureFields {
    /// The exposure the fields describe; `None` when it is switched off.
    pub(crate) fn value(&self) -> Option<JoshuaExposure> {
        exposure(
            (self.on)(),
            &self.listen.read(),
            &self.names.read(),
            &self.apis.read(),
            &self.credential.read(),
            &self.tls.read(),
            &self.cert.read(),
            &self.key.read(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn exposure(
    on: bool,
    listen: &str,
    names: &str,
    apis: &[JoshuaApi],
    credential: &str,
    tls: &str,
    cert: &str,
    key: &str,
) -> Option<JoshuaExposure> {
    on.then(|| JoshuaExposure {
        listen: listen.trim().to_owned(),
        names: names
            .split([',', ' '])
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
        // In the order Joshua lists them, whatever order they were ticked in.
        apis: JoshuaApi::ALL
            .into_iter()
            .filter(|api| apis.contains(api))
            .collect(),
        credential: credential.trim().to_owned(),
        tls: match tls {
            "files" => JoshuaExposureTls::Files {
                cert: cert.trim().to_owned(),
                key: key.trim().to_owned(),
            },
            "off" => JoshuaExposureTls::Off,
            _ => JoshuaExposureTls::Generated,
        },
    })
}

/// One API family's box.
#[component]
fn ApiChoice(api: JoshuaApi, apis: Signal<Vec<JoshuaApi>>) -> Element {
    let mut apis = apis;
    let checked = use_memo(move || CheckState::from(apis.read().contains(&api)));
    let label = if api.changes_server() {
        format!("{} (lets callers change the server)", api.label())
    } else {
        api.label().to_owned()
    };
    rsx! {
        Checkbox {
            label: rsx! { "{label}" },
            checked: ReadSignal::from(checked),
            onchange: move |on: bool| {
                let mut chosen = apis.write();
                chosen.retain(|a| *a != api);
                if on {
                    chosen.push(api);
                }
            },
        }
    }
}

/// The section itself. Outside tools can reach only an embedded engine
/// this way, so an external one gets a line saying so instead.
#[component]
pub(crate) fn ExposureSection(fields: ExposureFields, embedded: bool, invalid: bool) -> Element {
    let ExposureFields {
        mut on,
        mut listen,
        mut names,
        apis,
        mut credential,
        mut tls,
        mut cert,
        mut key,
    } = fields;
    let on_state = use_memo(move || CheckState::from(on()));
    let tls_value = use_memo(move || Some(tls()));
    let problem = fields.value().and_then(|value| value.validate().err());
    let origin = fields.value().and_then(|value| value.origin().ok());
    let tls_options = vec![
        SelectChoice::new("generated", "HTTPS, self-signed certificate"),
        SelectChoice::new("files", "HTTPS, my certificate files"),
        SelectChoice::new("off", "Plain HTTP (loopback address only)"),
    ];
    rsx! {
        Disclosure {
            summary: rsx! { "Serve to outside tools" },
            hint: rsx! { "Let other programs use this engine's OpenAI, Anthropic, Ollama and llama.cpp APIs" },
            Stack {
                if !embedded {
                    Text { tone: TextTone::Muted, "Only an embedded engine is served from Agent 206. An external joshua serve has its own --addr and --api-key options." }
                    // Kept while it is on, so an engine switched away from
                    // embedded can still turn it off and save.
                    if on() {
                        Checkbox {
                            label: rsx! { "Serve this engine to outside tools" },
                            checked: ReadSignal::from(on_state),
                            onchange: move |v: bool| on.set(v),
                        }
                    }
                } else {
                    Checkbox {
                        label: rsx! { "Serve this engine to outside tools" },
                        checked: ReadSignal::from(on_state),
                        onchange: move |v: bool| on.set(v),
                    }
                    if on() {
                        Text { tone: TextTone::Muted, "Callers send the key as Authorization: Bearer or x-api-key. The vault checks it; Agent 206 never holds its value. Changes apply on the next start." }
                        Field {
                            label: rsx! { "Listen address" },
                            hint: rsx! { "host:port; 0.0.0.0 serves every network this computer is on." },
                            Input {
                                value: ReadSignal::from(listen),
                                invalid: invalid && problem.is_some(),
                                placeholder: DEFAULT_LISTEN,
                                oninput: move |v| listen.set(v),
                            }
                        }
                        Field {
                            label: rsx! { "Names outside tools use" },
                            hint: rsx! { "Host names or IP addresses of this computer, separated by commas. The certificate covers each; the first is the address shown to tools. Needed for 0.0.0.0." },
                            Input {
                                value: ReadSignal::from(names),
                                invalid: invalid && problem.is_some(),
                                placeholder: "workstation.local, 192.168.1.20",
                                oninput: move |v| names.set(v),
                            }
                        }
                        Field {
                            label: rsx! { "Vault credential callers present" },
                            hint: rsx! {
                                match &origin {
                                    Some(origin) => rsx! { "An API key or token in the vault, bound to {origin}." },
                                    None => rsx! { "An API key or token in the vault, bound to this address." },
                                }
                            },
                            Input {
                                value: ReadSignal::from(credential),
                                placeholder: "Vault credential name",
                                oninput: move |v| credential.set(v),
                            }
                        }
                        Field { label: rsx! { "Connection" },
                            Select {
                                label: name!("How outside tools connect"),
                                value: ReadSignal::from(tls_value),
                                options: tls_options,
                                onchange: move |v| tls.set(v),
                            }
                        }
                        if tls() == "files" {
                            Field { label: rsx! { "Certificate chain (PEM file)" },
                                Input {
                                    value: ReadSignal::from(cert),
                                    oninput: move |v| cert.set(v),
                                }
                            }
                            Field { label: rsx! { "Private key (PEM file)" },
                                Input {
                                    value: ReadSignal::from(key),
                                    oninput: move |v| key.set(v),
                                }
                            }
                        }
                        Text { "APIs served" }
                        for api in JoshuaApi::ALL {
                            ApiChoice { key: "{api:?}", api, apis }
                        }
                        if let Some(problem) = problem {
                            Text { tone: if invalid { TextTone::Danger } else { TextTone::Muted }, "{problem}" }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fields_make_the_exposure_they_show() {
        assert_eq!(exposure(false, "x", "", &[], "", "generated", "", ""), None);
        let made = exposure(
            true,
            " 0.0.0.0:11500 ",
            " box.local, 192.168.1.20 ",
            &[JoshuaApi::Ollama, JoshuaApi::OpenAi],
            " tools ",
            "files",
            " /c.pem ",
            "/k.pem",
        )
        .unwrap();
        assert_eq!(made.listen, "0.0.0.0:11500");
        assert_eq!(made.apis, [JoshuaApi::OpenAi, JoshuaApi::Ollama]);
        assert_eq!(made.credential, "tools");
        assert_eq!(
            made.tls,
            JoshuaExposureTls::Files {
                cert: "/c.pem".into(),
                key: "/k.pem".into()
            }
        );
        assert_eq!(made.names, ["box.local", "192.168.1.20"]);
        assert_eq!(made.origin().unwrap(), "https://box.local:11500");
        let plain = exposure(
            true,
            "0.0.0.0:1",
            "box.local",
            &[JoshuaApi::OpenAi],
            "k",
            "off",
            "",
            "",
        )
        .unwrap();
        assert!(plain.validate().is_err());
    }

    #[test]
    fn the_section_shows_the_address_to_bind_and_every_api() {
        #[component]
        fn Host(embedded: bool) -> Element {
            let initial = JoshuaExposure {
                listen: "0.0.0.0:11500".into(),
                apis: vec![JoshuaApi::OpenAi],
                credential: "outside-tools".into(),
                tls: JoshuaExposureTls::Generated,
                names: vec!["box.local".into()],
            };
            let fields = use_exposure_fields(Some(&initial));
            rsx! {
                FutureCss {
                    stylesheets: Stylesheets::Inline,
                    ExposureSection { fields, embedded, invalid: false }
                }
            }
        }
        let render = |embedded| {
            let mut dom = VirtualDom::new_with_props(Host, HostProps { embedded });
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        };
        let html = render(true);
        for shown in [
            "Serve to outside tools",
            "bound to https://box.local:11500",
            "box.local",
            "OpenAI",
            "Ollama",
            "Model management (lets callers change the server)",
            "HTTPS, self-signed certificate",
        ] {
            assert!(html.contains(shown), "{shown} missing: {html}");
        }
        let external = render(false);
        assert!(external.contains("Only an embedded engine"), "{external}");
        assert!(!external.contains("Listen address"), "{external}");
        // Still switched on, so the switch stays to turn it off.
        assert!(
            external.contains("Serve this engine to outside tools"),
            "{external}"
        );
    }
}
