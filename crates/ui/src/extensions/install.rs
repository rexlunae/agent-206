//! Installing a package the user picks from disk.
use crate::{call, error::ErrorNotice};
use a206_core::{
    Command, ErrorKind, ErrorReport, MAX_EXTENSION_MANIFEST, MAX_EXTENSION_MODULE, Reply,
};
use fc_dioxus::prelude::*;

/// Install a package the user picks: its `plugin.toml` and compiled module.
/// The gateway validates it again; it arrives disabled with nothing granted.
///
/// The dialog stays mounted while closed so closing it uses the platform's
/// native close path and restores focus to its opener; its body mounts only
/// while open so each open starts fresh.
#[component]
pub(super) fn InstallExtensionDialog(open: bool, onclose: EventHandler<()>) -> Element {
    let reading = use_signal(|| false);
    rsx! {
        Dialog {
            open,
            onclose: move |_| {
                if !reading() {
                    onclose.call(());
                }
            },
            title: rsx! { "Install an extension" },
            description: open.then(|| rsx! { "Choose its plugin.toml and compiled .wasm module together. It arrives disabled, with no permissions, until you review it." }),
            size: DialogSize::Md,
            close_label: name!("Close install extension"),
            footer: open.then(|| rsx! {
                Button {
                    variant: ButtonVariant::Ghost,
                    availability: Availability::enabled_when(!reading()),
                    onclick: move |_| onclose.call(()),
                    "Close"
                }
            }),
            if open {
                InstallExtensionBody { reading }
            }
        }
    }
}

#[component]
fn InstallExtensionBody(mut reading: Signal<bool>) -> Element {
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut installed = use_signal(|| None::<String>);
    // A keyed fragment replaces the native input after each choice, so
    // choosing the same files again emits a fresh change event.
    let mut version = use_signal(|| 0_u64);
    rsx! {
        Stack { gap: StackGap::S3,
            if let Some(report) = failure() {
                ErrorNotice { report, title: "Could not install the extension".to_string() }
            }
            if let Some(name) = installed() {
                Alert {
                    tone: AlertTone::Success,
                    title: rsx! { "Extension installed" },
                    "Installed {name}. Review its permissions on the Extensions tab before enabling it."
                }
            }
            Fieldset {
                legend: rsx! { "Extension files" },
                hint: rsx! { "Select one plugin.toml manifest and one .wasm module together." },
                Cluster {
                    for key in [version()] {
                        FileButton {
                            key: "{key}",
                            multiple: true,
                            accept: ".toml,.wasm",
                            availability: Availability::enabled_when(!reading()),
                            status: Some(rsx! {
                                if reading() {
                                    "Reading selected files…"
                                } else {
                                    "Choose plugin.toml + .wasm"
                                }
                            }),
                            onchange: move |event: FormEvent| {
                                let files = event.files();
                                if files.is_empty() { return; }
                                reading.set(true);
                                failure.set(None);
                                installed.set(None);
                                spawn(async move {
                                    let result = async {
                                        let command = package_command(&files).await?;
                                        match call(command).await? {
                                            Reply::Extension(summary) => Ok(summary.name),
                                            _ => Err(ErrorReport::new(ErrorKind::Protocol, "The gateway answered with the wrong kind of result")),
                                        }
                                    }.await;
                                    match result {
                                        Ok(name) => installed.set(Some(name)),
                                        Err(report) => failure.set(Some(report)),
                                    }
                                    reading.set(false);
                                    version.set(version().wrapping_add(1));
                                });
                            },
                            "Choose extension files"
                        }
                    }
                }
            }
            if reading() {
                Cluster { gap: ClusterGap::S2,
                    Spinner { size: SpinnerSize::Sm, label: SpinnerLabel::Decorative }
                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Validating and installing package…" }
                }
            }
        }
    }
}

/// The install command for exactly one `.toml` manifest and one `.wasm` module.
async fn package_command(files: &[dioxus::html::FileData]) -> Result<Command, ErrorReport> {
    let rejected = |message: &str| ErrorReport::new(ErrorKind::InvalidRequest, message);
    let pick = |extension: &str| {
        let mut matching = files
            .iter()
            .filter(|f| f.name().to_ascii_lowercase().ends_with(extension));
        match (matching.next(), matching.next()) {
            (Some(file), None) => Some(file),
            _ => None,
        }
    };
    let (Some(manifest), Some(module), 2) = (pick(".toml"), pick(".wasm"), files.len()) else {
        return Err(rejected("Choose one plugin.toml and one .wasm module"));
    };
    let unreadable = |error: dioxus::CapturedError| {
        ErrorReport::new(ErrorKind::Other, "Could not read the chosen file")
            .caused_by(ErrorReport::capture(&**error, |_| None))
    };
    let manifest = crate::files::read_bounded(manifest, MAX_EXTENSION_MANIFEST)
        .await
        .map_err(unreadable)?
        .ok_or_else(|| rejected("The manifest is larger than 64 KiB"))?;
    let manifest = String::from_utf8(manifest).map_err(|error| {
        rejected("The manifest is not UTF-8 text").caused_by(ErrorReport::capture(&error, |_| None))
    })?;
    let module = crate::files::read_bounded(module, MAX_EXTENSION_MODULE)
        .await
        .map_err(unreadable)?
        .ok_or_else(|| rejected("The module is larger than 3 MiB"))?;
    Ok(Command::InstallExtension { manifest, module })
}
