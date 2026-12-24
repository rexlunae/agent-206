//! Installing an extension from the two files of its package: they are read
//! on this computer and sent to the gateway, which checks them again.
use super::details;
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use crate::ui;
use a206_core::{
    Command, ErrorKind, ErrorReport, MAX_EXTENSION_MANIFEST, MAX_EXTENSION_MODULE, Reply,
    words::bytes,
};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, PathPromptOptions, Window, div};
use std::io::Read;
use std::path::{Path, PathBuf};

pub fn open(shell: &Shell, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let form = cx.new(|cx| Install {
        shell,
        manifest: forms::line("", "plugin.toml", window, cx),
        module: forms::line("", "extension.wasm", window, cx),
        saving: Saving::default(),
    });
    let first = form.read(cx).manifest.clone();
    forms::open("Install an extension", 600., form, window, cx);
    first.update(cx, |first, cx| first.focus(window, cx));
}

struct Install {
    shell: Shell,
    manifest: Entity<InputState>,
    module: Entity<InputState>,
    saving: Saving,
}

fn unreadable(path: &Path, error: &std::io::Error) -> ErrorReport {
    ErrorReport::new(
        ErrorKind::Other,
        format!("{} could not be read", path.display()),
    )
    .caused_by(ErrorReport::capture(error, |_| None))
}

/// The bytes of the file at `path`, when it has at most `limit`.
fn read(path: &Path, limit: usize) -> Result<Vec<u8>, ErrorReport> {
    let limit_shown = limit as u64;
    let mut found = Vec::new();
    let about = std::fs::metadata(path).map_err(|error| unreadable(path, &error))?;
    // Opening a pipe would wait for whoever writes to it.
    if !about.is_file() {
        return Err(ErrorReport::new(
            ErrorKind::InvalidRequest,
            format!("{} is not a file", path.display()),
        ));
    }
    std::fs::File::open(path)
        .and_then(|file| file.take(limit_shown + 1).read_to_end(&mut found))
        .map_err(|error| unreadable(path, &error))?;
    if found.len() > limit {
        return Err(ErrorReport::new(
            ErrorKind::InvalidRequest,
            format!("{} is larger than {}", path.display(), bytes(limit_shown)),
        ));
    }
    Ok(found)
}

/// The command that installs the package of the files `manifest` and
/// `module`.
fn package(manifest: &Path, module: &Path) -> Result<Command, ErrorReport> {
    let text = String::from_utf8(read(manifest, MAX_EXTENSION_MANIFEST)?).map_err(|error| {
        ErrorReport::new(
            ErrorKind::InvalidRequest,
            format!("{} is not text", manifest.display()),
        )
        .caused_by(ErrorReport::capture(&error, |_| None))
    })?;
    Ok(Command::InstallExtension {
        manifest: text,
        module: read(module, MAX_EXTENSION_MODULE)?,
    })
}

/// Whether `path` ends in `.extension`, in any case.
fn is(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|found| found.eq_ignore_ascii_case(extension))
}

impl Install {
    /// Put the files the user picked where they belong.
    fn take(&mut self, picked: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        for (field, extension) in [(&self.manifest, "toml"), (&self.module, "wasm")] {
            if let Some(path) = picked.iter().find(|path| is(path, extension)) {
                let path = path.display().to_string();
                field.update(cx, |field, cx| field.set_value(path, window, cx));
            }
        }
        cx.notify();
    }

    fn pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            this.update_in(cx, |this, window, cx| match picked {
                Ok(Ok(Some(paths))) => this.take(&paths, window, cx),
                Ok(Err(error)) => {
                    tracing::warn!(%error, "the system file picker did not open");
                    this.saving.failure = Some(ErrorReport::new(
                        ErrorKind::Unavailable,
                        "the system’s file picker did not open; write the paths instead",
                    ));
                    cx.notify();
                }
                // Cancelled, or the picker went away with nothing chosen.
                Ok(Ok(None)) | Err(_) => {}
            })
            .ok();
        })
        .detach();
    }
}

impl Form for Install {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let written = |field| !forms::written(field, cx).is_empty();
        forms::lacking([
            (written(&self.manifest), "a manifest"),
            (written(&self.module), "a module"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = |field| PathBuf::from(forms::written(field, cx));
        let (manifest, module) = (path(&self.manifest), path(&self.module));
        let gateway = self.shell.gateway.clone();
        let handle = window.window_handle();
        forms::save_made(
            self,
            &gateway,
            "Installing the extension",
            move || package(&manifest, &module),
            window,
            cx,
            move |this, reply, cx| {
                let Reply::Extension(installed) = reply else {
                    return;
                };
                // It arrives off and without permissions: those are what the
                // user looks at next.
                let shell = this.shell.clone();
                cx.defer(move |cx| {
                    handle
                        .update(cx, |_, window, cx| {
                            details::open(&shell, &installed, window, cx);
                        })
                        .ok();
                });
            },
        );
    }
}

impl Render for Install {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let choose = ui::button(
            "install",
            "Choose both files…",
            ButtonVariant::Secondary,
            true,
            cx.listener(|this, _, window, cx| this.pick(window, cx)),
        );
        forms::fields()
            .child(div().flex().child(choose))
            .child(forms::line_field(
                "Manifest (plugin.toml)",
                None,
                &self.manifest,
                cx,
            ))
            .child(forms::line_field("Module (.wasm)", None, &self.module, cx))
            .child(ui::small(
                "It arrives off, without permissions, for you to review.",
                cx,
            ))
            .child(forms::footer(self, "Install", cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Id;

    /// A folder that goes away with the test.
    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            let path = std::env::temp_dir().join(Id::new_v4().to_string());
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn file(&self, name: &str, holds: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, holds).unwrap();
            path
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn a_package_is_its_two_files_as_they_are() {
        let folder = Folder::new();
        let text = format!("id = \"{}\"\n", Id::new_v4());
        let code = Id::new_v4().into_bytes().to_vec();
        let manifest = folder.file("plugin.toml", text.as_bytes());
        let module = folder.file("a.wasm", &code);
        assert_eq!(
            package(&manifest, &module).unwrap(),
            Command::InstallExtension {
                manifest: text,
                module: code,
            }
        );
        let missing = folder.0.join("b.wasm");
        let refused = package(&manifest, &missing).unwrap_err();
        assert!(refused.message.contains("b.wasm"), "{refused:?}");
        // The module in the manifest's place is no text.
        let binary = folder.file("c.toml", &[0xff, 0xfe]);
        assert_eq!(
            package(&binary, &module).unwrap_err().kind,
            ErrorKind::InvalidRequest
        );
    }

    /// Only a file is opened: a pipe nobody writes to would never answer.
    #[cfg(unix)]
    #[test]
    fn what_is_not_a_file_is_not_opened() {
        let folder = Folder::new();
        let pipe = folder.0.join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        for path in [&pipe, &folder.0] {
            let refused = read(path, 64).unwrap_err();
            assert_eq!(refused.kind, ErrorKind::InvalidRequest, "{refused:?}");
        }
    }

    #[test]
    fn a_file_too_large_to_send_is_refused_by_its_size() {
        let folder = Folder::new();
        let limit = 64;
        let whole = folder.file("whole", &vec![b'a'; limit]);
        assert_eq!(read(&whole, limit).unwrap().len(), limit);
        let more = folder.file("more", &vec![b'a'; limit + 1]);
        let refused = read(&more, limit).unwrap_err();
        assert!(refused.message.contains("64 B"), "{refused:?}");
    }

    #[test]
    fn picked_files_are_told_apart_by_their_ending() {
        assert!(is(Path::new("/a/plugin.TOML"), "toml"));
        assert!(is(Path::new("b.wasm"), "wasm"));
        assert!(!is(Path::new("wasm"), "wasm"));
    }
}
