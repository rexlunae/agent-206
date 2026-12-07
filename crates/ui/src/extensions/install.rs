//! Installing a package the user picks from disk.
use crate::{call, error::ErrorNotice};
use a206_core::{
    Command, ErrorKind, ErrorReport, MAX_EXTENSION_MANIFEST, MAX_EXTENSION_MODULE, Reply,
};
use fc_dioxus::prelude::*;

/// Install a package the user picks: its `plugin.toml` and compiled module.
/// The gateway validates it again; it arrives disabled with nothing granted.
#[component]
pub(super) fn InstallExtension() -> Element {
    let mut reading = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut installed = use_signal(|| None::<String>);
    // A keyed fragment replaces the native input after each choice, so
    // choosing the same files again emits a fresh change event.
    let mut version = use_signal(|| 0_u64);
    rsx! { Card {
        CardHeader {
            CardTitle { "Install an extension" }
            CardSubtitle { "Choose its plugin.toml and compiled .wasm module together. It arrives disabled, with no permissions, until you review it below." }
        }
        CardBody {
            if let Some(report) = failure() { ErrorNotice { report, title: "Could not install the extension".to_string() } }
            if let Some(name) = installed() { Text { tone: TextTone::Muted, "Installed {name}. Review its permissions below before enabling it." } }
            for key in [version()] {
                input { key: "{key}", r#type: "file", multiple: true, accept: ".toml,.wasm", aria_label: "Choose an extension's plugin.toml and .wasm module", disabled: reading(),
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
                    }
                }
            }
        }
    } }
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
