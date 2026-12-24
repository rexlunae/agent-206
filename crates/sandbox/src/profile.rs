//! The mount namespace and Landlock allowlist for one runtime launch.
use crate::{Access, Network, Rule, SPEC_VERSION, SandboxError, Spec};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// Credential stores and agent configuration under `$HOME` that stay hidden
/// even when a granted project contains them.
pub const HIDDEN_HOME_PATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".config/gcloud",
    ".codex",
    ".claude",
    ".agent206",
    "Library/Keychains",
];

/// [`HIDDEN_HOME_PATHS`] under the user's home. A symlinked home resolves to
/// the canonical paths the grants are compared with; a home that cannot be
/// resolved is still hidden at its literal path.
pub fn hidden_home_paths() -> Vec<PathBuf> {
    std::env::var_os("HOME")
        .map(|home| std::fs::canonicalize(&home).unwrap_or_else(|_| PathBuf::from(home)))
        .map(|home| {
            HIDDEN_HOME_PATHS
                .iter()
                .map(|suffix| home.join(suffix))
                .collect()
        })
        .unwrap_or_default()
}

/// The directories to put on `PATH` for `programs` (see [`Profile::programs`]),
/// in order: each one's `bin` where it has one, otherwise the directory itself.
pub fn program_search_path(programs: &[PathBuf]) -> Vec<PathBuf> {
    programs
        .iter()
        .map(|program| {
            let bin = program.join("bin");
            if bin.is_dir() { bin } else { program.clone() }
        })
        .collect()
}

/// System directories mounted read-only; symbolic links (merged `/usr`) are
/// recreated as links instead.
const SYSTEM_MOUNTS: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32",
];
/// Shared libraries and data a runtime may read; programs there stay unexecutable.
const SYSTEM_READ: &[&str] = &[
    "/usr/lib",
    "/usr/lib32",
    "/usr/lib64",
    "/usr/libx32",
    "/usr/share",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
];
/// Dynamic linker configuration and the time zone, nothing else from `/etc`.
const SYSTEM_ETC: &[&str] = &[
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/localtime",
];
/// Name resolution and certificates for a runtime granted the host network.
/// These are bound and allowed at their own paths, even when they are links.
const NETWORK_ETC: &[&str] = &[
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/nsswitch.conf",
    "/etc/host.conf",
    "/etc/gai.conf",
    "/etc/services",
    "/etc/protocols",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/pki",
];
/// The system trust store, for a runtime that makes its own TLS connections
/// through a tunnel.
const TRUST_ETC: &[&str] = &["/etc/ssl", "/etc/ca-certificates", "/etc/pki"];
/// Extra configuration that system tools expect once Execute is granted.
const EXECUTE_ETC: &[&str] = &["/etc/alternatives", "/etc/passwd", "/etc/group"];
/// Directories whose programs the Execute capability allows.
const EXECUTE_DIRECTORIES: &[&str] = &["/usr/bin", "/bin"];
const READ_DEVICES: &[&str] = &["/dev/zero", "/dev/random", "/dev/urandom"];

/// One runtime launch. All paths are canonical host paths; the sandbox mounts
/// each one at the same path, so the Landlock rules name the same locations.
#[derive(Debug, Clone)]
pub struct Profile<'a> {
    /// This executable, which runs as the helper inside the sandbox.
    pub helper: &'a Path,
    /// The runtime, inside `root`.
    pub executable: &'a Path,
    /// The runtime's installation, readable and executable.
    pub root: &'a Path,
    /// Private, writable home, temporary and working directories.
    pub scratch: &'a Path,
    /// A further private, writable directory that outlives the run, such as
    /// an agent's own sign-in profile. The same rules as `scratch` apply.
    pub home: Option<&'a Path>,
    /// The helper's sockets, inside `scratch` but read-only to the runtime.
    pub control: &'a Path,
    /// The granted project and whether it is writable.
    pub workspace: Option<(&'a Path, bool)>,
    /// Additional user-granted folders mounted at their canonical host paths
    /// and whether each is writable. Read/write only — never executable.
    pub folders: &'a [(PathBuf, bool)],
    /// Whether programs in `/usr/bin` and `/bin` may run.
    pub execute: bool,
    /// Further directories the user chose whose programs may run, mounted
    /// read-only. None may overlap a writable workspace or lie inside a
    /// hidden path.
    pub programs: &'a [PathBuf],
    /// Paths that stay invisible even inside a granted directory.
    pub hidden: &'a [PathBuf],
    pub cwd: &'a Path,
    pub network: NetworkAccess,
    /// Pass the runtime's stderr to the gateway once it starts, after
    /// bubblewrap's own diagnostics; otherwise it is discarded.
    pub stderr: bool,
    /// The pseudo-terminal device the runtime's stdin and stdout are, which
    /// becomes its controlling terminal; its stderr goes there too. Only
    /// this terminal and `/dev/tty` are added to what it may open.
    pub terminal: Option<&'a Path>,
}

/// The network a runtime may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkAccess {
    /// None at all.
    None,
    /// Only its credential proxy on this loopback port.
    Proxy(u16),
    /// Only a tunnel proxy on this loopback port, through which the runtime
    /// makes its own TLS connections: as `Proxy`, with the system trust
    /// store readable.
    Tunnel(u16),
    /// The host's network, which only the user can grant.
    Host,
}

impl Profile<'_> {
    /// The files under `/etc` its network needs: name resolution and
    /// certificates for the host network, certificates for a tunnel.
    fn network_etc(&self) -> &'static [&'static str] {
        match self.network {
            NetworkAccess::Host => NETWORK_ETC,
            NetworkAccess::Tunnel(_) => TRUST_ETC,
            NetworkAccess::None | NetworkAccess::Proxy(_) => &[],
        }
    }
    pub fn proxy_socket(&self) -> PathBuf {
        self.control.join("proxy.sock")
    }
    pub fn status_socket(&self) -> PathBuf {
        self.control.join("status.sock")
    }

    /// The Landlock allowlist. Optional system paths that do not exist are
    /// left out; everything named by the profile must exist.
    pub fn rules(&self) -> Result<Vec<Rule>, SandboxError> {
        let mut rules = Vec::new();
        let mut add = |path: PathBuf, access| {
            if !rules
                .iter()
                .any(|rule: &Rule| rule.path == path && rule.access == access)
            {
                rules.push(Rule { path, access });
            }
        };
        for path in SYSTEM_READ.iter().chain(SYSTEM_ETC) {
            if let Some(path) = existing(Path::new(path))? {
                add(path, Access::Read);
            }
        }
        add(PathBuf::from("/proc"), Access::Read);
        add(PathBuf::from("/dev/null"), Access::Device);
        if self.terminal.is_some() {
            // Its own controlling terminal; bubblewrap's `/dev` has no other.
            add(PathBuf::from("/dev/tty"), Access::Terminal);
        }
        for device in READ_DEVICES {
            add(PathBuf::from(device), Access::Read);
        }
        add(self.root.to_path_buf(), Access::Execute);
        let loader =
            crate::interpreter(self.executable).map_err(|source| SandboxError::Inspect {
                path: self.executable.to_path_buf(),
                source,
            })?;
        if let Some(loader) = loader {
            let loader = existing(&loader)?.ok_or_else(|| SandboxError::Inspect {
                path: loader.clone(),
                source: std::io::ErrorKind::NotFound.into(),
            })?;
            add(loader, Access::Execute);
        }
        add(self.scratch.to_path_buf(), Access::Write);
        if let Some(home) = self.home {
            add(home.to_path_buf(), Access::Write);
        }
        if let Some((workspace, writable)) = self.workspace {
            add(
                workspace.to_path_buf(),
                if writable {
                    Access::Write
                } else {
                    Access::Read
                },
            );
        }
        for (folder, writable) in self.folders {
            add(
                folder.clone(),
                if *writable {
                    Access::Write
                } else {
                    Access::Read
                },
            );
        }
        for program in self.programs {
            add(program.clone(), Access::Execute);
        }
        for path in self.network_etc() {
            let path = Path::new(path);
            match std::fs::metadata(path) {
                Ok(_) => add(path.to_path_buf(), Access::Read),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(inspect(path, source)),
            }
        }
        if self.execute {
            for path in EXECUTE_DIRECTORIES.iter() {
                if let Some(path) = existing(Path::new(path))? {
                    add(path, Access::Execute);
                }
            }
            for path in EXECUTE_ETC {
                if let Some(path) = existing(Path::new(path))? {
                    add(path, Access::Read);
                }
            }
        }
        Ok(rules)
    }

    /// Refuses granted folders that overlap `/proc`, the sandbox's private
    /// scratch/home/control directories, or lie inside a hidden path.
    pub fn check_folders(&self) -> Result<(), SandboxError> {
        let reserved = [Path::new("/proc"), self.scratch, self.control]
            .into_iter()
            .chain(self.home);
        let reserved: Vec<&Path> = reserved.collect();
        for (folder, _) in self.folders {
            if let Some(hidden) = self.hidden.iter().find(|hidden| folder.starts_with(hidden)) {
                return Err(SandboxError::HiddenFolder {
                    folder: folder.clone(),
                    hidden: hidden.clone(),
                });
            }
            if let Some(reserved) = reserved
                .iter()
                .find(|reserved| folder.starts_with(reserved) || reserved.starts_with(folder))
            {
                return Err(SandboxError::ReservedFolder {
                    folder: folder.clone(),
                    reserved: reserved.to_path_buf(),
                });
            }
        }
        Ok(())
    }

    /// Refuses program directories that would expose a hidden path or
    /// overlap the private `/proc` view or a writable directory: the private
    /// scratch directory, a writable workspace, or a writable granted folder.
    /// Execute applies to everything beneath a program directory, so one
    /// containing a writable directory would run whatever the command writes
    /// there, and one inside it could be rewritten.
    pub fn check_programs(&self) -> Result<(), SandboxError> {
        self.check_folders()?;
        let private_proc = Path::new("/proc");
        let writable = std::iter::once(self.scratch)
            .chain(self.home)
            .chain(
                self.workspace
                    .filter(|(_, write)| *write)
                    .map(|(workspace, _)| workspace),
            )
            .chain(
                self.folders
                    .iter()
                    .filter(|(_, write)| *write)
                    .map(|(folder, _)| folder.as_path()),
            );
        let writable: Vec<&Path> = writable.collect();
        for program in self.programs {
            if program.starts_with(private_proc) || private_proc.starts_with(program) {
                return Err(SandboxError::PrivateProcProgramDirectory {
                    directory: program.clone(),
                });
            }
            if let Some(hidden) = self
                .hidden
                .iter()
                .find(|hidden| program.starts_with(hidden))
            {
                return Err(SandboxError::HiddenProgramDirectory {
                    directory: program.clone(),
                    hidden: hidden.clone(),
                });
            }
            if let Some(writable) = writable
                .iter()
                .find(|writable| program.starts_with(writable) || writable.starts_with(program))
            {
                return Err(SandboxError::WritableProgramDirectory {
                    directory: program.clone(),
                    writable: writable.to_path_buf(),
                });
            }
        }
        Ok(())
    }

    /// The helper's specification.
    pub fn spec(&self) -> Result<Spec, SandboxError> {
        self.check_programs()?;
        Ok(Spec {
            version: SPEC_VERSION,
            executable: self.executable.to_path_buf(),
            network: match self.network {
                NetworkAccess::None => Network::None,
                NetworkAccess::Proxy(port) | NetworkAccess::Tunnel(port) => {
                    Network::Proxy(crate::Proxy {
                        port,
                        socket: self.proxy_socket(),
                    })
                }
                NetworkAccess::Host => Network::Host,
            },
            status: self.status_socket(),
            stderr: self.stderr,
            terminal: self.terminal.is_some(),
            rules: self.rules()?,
        })
    }

    /// Bubblewrap's arguments up to and including the helper invocation.
    /// Arguments appended to the returned command go to the runtime.
    pub fn arguments(&self) -> Result<Vec<OsString>, SandboxError> {
        self.check_programs()?;
        let mut args: Vec<OsString> = [
            "--unshare-all",
            "--die-with-parent",
            // A new session keeps the runtime off any controlling terminal.
            "--new-session",
            "--cap-drop",
            "ALL",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        if self.network == NetworkAccess::Host {
            args.push("--share-net".into());
        }
        let bind = |args: &mut Vec<OsString>, option: &str, path: &Path| {
            args.extend([option.into(), path.into(), path.into()]);
        };
        for path in SYSTEM_MOUNTS {
            let path = Path::new(path);
            match std::fs::symlink_metadata(path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    let target =
                        std::fs::read_link(path).map_err(|source| inspect(path, source))?;
                    args.extend(["--symlink".into(), target.into(), path.into()]);
                }
                Ok(metadata) if metadata.is_dir() => bind(&mut args, "--ro-bind", path),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(inspect(path, source)),
            }
        }
        let etc = SYSTEM_ETC
            .iter()
            .chain(if self.execute { EXECUTE_ETC } else { &[] });
        for path in etc.chain(self.network_etc()) {
            bind(&mut args, "--ro-bind-try", Path::new(path));
        }
        // First, so the grants below stay visible inside a broader one.
        for program in self.programs {
            bind(&mut args, "--ro-bind", program);
        }
        bind(&mut args, "--ro-bind", self.root);
        bind(&mut args, "--ro-bind", self.helper);
        bind(&mut args, "--bind", self.scratch);
        if let Some(home) = self.home {
            bind(&mut args, "--bind", home);
        }
        bind(&mut args, "--ro-bind", self.control);
        let mut writable: Vec<&Path> = std::iter::once(self.scratch).chain(self.home).collect();
        // Normalize folder grants before mounting: deduplicate (keeping
        // writable), and omit read-only child mounts covered by a writable
        // ancestor so Bubblewrap never blocks writes authorized by the parent.
        let mut normalized_folders: Vec<(&Path, bool)> = Vec::new();
        for (folder, write) in self.folders {
            let folder = folder.as_path();
            if let Some((_, existing_write)) = normalized_folders
                .iter_mut()
                .find(|(existing, _)| *existing == folder)
            {
                *existing_write |= *write;
            } else {
                normalized_folders.push((folder, *write));
            }
        }
        let writable_folders: Vec<&Path> = normalized_folders
            .iter()
            .filter(|(_, write)| *write)
            .map(|(path, _)| *path)
            .collect();
        normalized_folders.retain(|(path, write)| {
            *write
                || !writable_folders
                    .iter()
                    .any(|parent| *parent != *path && path.starts_with(parent))
        });
        // Mount workspace and normalized granted folders shortest-first so a
        // nested child grant is never shadowed by a parent mount.
        let mut grants: Vec<(&Path, bool)> = self
            .workspace
            .into_iter()
            .chain(normalized_folders)
            .collect();
        grants.sort_by_key(|(path, _)| path.components().count());
        for (path, write) in &grants {
            bind(&mut args, if *write { "--bind" } else { "--ro-bind" }, path);
            if *write {
                writable.push(*path);
            }
        }
        let mounted: Vec<&Path> = [self.root, self.scratch]
            .into_iter()
            .chain(self.home)
            .chain(grants.iter().map(|(path, _)| *path))
            .chain(self.programs.iter().map(PathBuf::as_path))
            .collect();
        for hidden in self.hidden {
            if !mounted.iter().any(|base| hidden.starts_with(base)) {
                continue;
            }
            match std::fs::symlink_metadata(hidden) {
                // An empty directory nobody may enter replaces it.
                Ok(metadata) if metadata.is_dir() => args.extend([
                    "--perms".into(),
                    "0000".into(),
                    "--tmpfs".into(),
                    hidden.into(),
                ]),
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound
                        && !writable.iter().any(|base| hidden.starts_with(base)) => {}
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(inspect(hidden, error));
                }
                // A file cannot be covered, and a missing path inside a writable
                // grant could be created by the runtime.
                Ok(_) | Err(_) => {
                    return Err(SandboxError::Exposed {
                        path: hidden.clone(),
                    });
                }
            }
        }
        args.extend(["--chdir".into(), self.cwd.into(), "--".into()]);
        args.extend([
            self.helper.into(),
            crate::HELPER_COMMAND.into(),
            self.spec()?.encode()?.into(),
        ]);
        Ok(args)
    }

    /// The bubblewrap command that runs the helper, which starts the runtime.
    #[cfg(not(target_os = "macos"))]
    pub fn command(&self) -> Result<std::process::Command, SandboxError> {
        std::fs::metadata(crate::BUBBLEWRAP).map_err(SandboxError::Bubblewrap)?;
        let mut command = std::process::Command::new(crate::BUBBLEWRAP);
        command.args(self.arguments()?);
        Ok(command)
    }

    /// The `sandbox-exec` command that starts the runtime under this
    /// profile's Seatbelt policy, in `cwd`. Without `stderr` the runtime's
    /// stderr is discarded, as the Linux helper does. With a `terminal` the
    /// command starts its own session, so it must not be put in a process
    /// group first.
    #[cfg(target_os = "macos")]
    pub fn command(&self) -> Result<std::process::Command, SandboxError> {
        std::fs::metadata(crate::SANDBOX_EXEC).map_err(SandboxError::SandboxExec)?;
        // `sandbox-exec` replaces itself with the runtime, so a terminal must
        // already be the controlling one: this executable's launcher makes
        // it so, then becomes `sandbox-exec`.
        let mut command = match self.terminal {
            Some(_) => {
                let mut command = std::process::Command::new(self.helper);
                command.args([crate::TERMINAL_COMMAND, crate::SANDBOX_EXEC]);
                command
            }
            None => std::process::Command::new(crate::SANDBOX_EXEC),
        };
        command
            .arg("-p")
            .arg(self.seatbelt()?)
            .arg(self.executable)
            .current_dir(self.cwd);
        if !self.stderr {
            command.stderr(std::process::Stdio::null());
        }
        Ok(command)
    }
}

/// The canonical form of an optional system path, or `None` when absent.
fn existing(path: &Path) -> Result<Option<PathBuf>, SandboxError> {
    match std::fs::canonicalize(path) {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(inspect(path, source)),
    }
}

fn inspect(path: &Path, source: std::io::Error) -> SandboxError {
    SandboxError::Inspect {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Layout {
        _directory: tempfile::TempDir,
        root: PathBuf,
        executable: PathBuf,
        scratch: PathBuf,
        control: PathBuf,
        project: PathBuf,
    }

    fn layout() -> Layout {
        let directory = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(directory.path()).unwrap();
        let root = base.join(uuid::Uuid::new_v4().to_string());
        let scratch = base.join(uuid::Uuid::new_v4().to_string());
        let control = scratch.join("control");
        let project = base.join(uuid::Uuid::new_v4().to_string());
        for path in [&root, &control, &project] {
            std::fs::create_dir_all(path).unwrap();
        }
        let executable = root.join("runtime");
        std::fs::write(&executable, "#!/bin/sh\n").unwrap();
        Layout {
            _directory: directory,
            root,
            executable,
            scratch,
            control,
            project,
        }
    }

    impl Layout {
        fn profile<'a>(
            &'a self,
            workspace: Option<(&'a Path, bool)>,
            hidden: &'a [PathBuf],
            execute: bool,
        ) -> Profile<'a> {
            Profile {
                helper: &self.executable,
                executable: &self.executable,
                root: &self.root,
                scratch: &self.scratch,
                home: None,
                control: &self.control,
                workspace,
                folders: &[],
                execute,
                programs: &[],
                hidden,
                cwd: &self.scratch,
                network: NetworkAccess::Proxy(1),
                stderr: false,
                terminal: None,
            }
        }
    }

    fn access(rules: &[Rule], path: &Path) -> Vec<Access> {
        rules
            .iter()
            .filter(|rule| rule.path == path)
            .map(|rule| rule.access)
            .collect()
    }

    #[test]
    fn grants_follow_capabilities() {
        let layout = layout();
        let read = layout
            .profile(Some((&layout.project, false)), &[], false)
            .rules()
            .unwrap();
        assert_eq!(access(&read, &layout.project), [Access::Read]);
        assert_eq!(access(&read, &layout.root), [Access::Execute]);
        assert_eq!(access(&read, &layout.scratch), [Access::Write]);
        assert!(
            read.iter()
                .all(|rule| rule.access != Access::Execute || rule.path == layout.root)
        );
        let write = layout
            .profile(Some((&layout.project, true)), &[], true)
            .rules()
            .unwrap();
        assert_eq!(access(&write, &layout.project), [Access::Write]);
        let bin = std::fs::canonicalize("/usr/bin").unwrap();
        assert_eq!(access(&write, &bin), [Access::Execute]);
        let none = layout.profile(None, &[], false).rules().unwrap();
        assert!(access(&none, &layout.project).is_empty());
        assert!(access(&none, &bin).is_empty());
    }

    #[test]
    fn only_a_terminal_session_may_open_its_controlling_terminal() {
        let layout = layout();
        let tty = Path::new("/dev/tty");
        let piped = layout.profile(None, &[], true);
        assert!(access(&piped.rules().unwrap(), tty).is_empty());
        assert!(!piped.spec().unwrap().terminal);
        let device = layout.scratch.join("pts");
        let terminal = Profile {
            terminal: Some(&device),
            ..piped
        };
        assert_eq!(access(&terminal.rules().unwrap(), tty), [Access::Terminal]);
        // The device itself is not mounted on Linux; the inherited copy is used.
        assert!(access(&terminal.rules().unwrap(), &device).is_empty());
        assert!(terminal.spec().unwrap().terminal);
    }

    #[test]
    fn arguments_mount_only_grants_and_cover_hidden_paths() {
        let layout = layout();
        let hidden = vec![layout.project.join("state")];
        std::fs::create_dir(&hidden[0]).unwrap();
        let args = layout
            .profile(Some((&layout.project, false)), &hidden, false)
            .arguments()
            .unwrap();
        let position = |needle: &Path| args.iter().position(|arg| arg == needle.as_os_str());
        let project = position(&layout.project).unwrap();
        assert_eq!(args[project - 1], "--ro-bind");
        let state = position(&hidden[0]).unwrap();
        assert!(
            state > project,
            "the cover must follow the grant it hides within"
        );
        assert_eq!(args[state - 1], "--tmpfs");
        assert_eq!(args[state - 3], "--perms");
        assert!(args.iter().any(|arg| arg == "--unshare-all"));
        assert!(!args.iter().any(|arg| arg == "--share-net"));
        let spec = crate::Spec::decode(args.last().unwrap().to_str().unwrap()).unwrap();
        assert_eq!(
            spec.network,
            Network::Proxy(crate::Proxy {
                port: 1,
                socket: layout.control.join("proxy.sock")
            })
        );
        let none = layout.profile(None, &hidden, false).arguments().unwrap();
        assert!(!none.iter().any(|arg| arg == layout.project.as_os_str()));
        assert!(!none.iter().any(|arg| arg == hidden[0].as_os_str()));
    }

    #[test]
    fn refuses_hidden_paths_it_cannot_cover() {
        let layout = layout();
        let missing = vec![layout.project.join(uuid::Uuid::new_v4().to_string())];
        assert!(matches!(
            layout
                .profile(Some((&layout.project, true)), &missing, false)
                .arguments(),
            Err(SandboxError::Exposed { .. })
        ));
        // A path that does not exist in a read-only grant cannot be created.
        layout
            .profile(Some((&layout.project, false)), &missing, false)
            .arguments()
            .unwrap();
        let file = vec![layout.project.join("file")];
        std::fs::write(&file[0], "").unwrap();
        assert!(matches!(
            layout
                .profile(Some((&layout.project, false)), &file, false)
                .arguments(),
            Err(SandboxError::Exposed { .. })
        ));
    }

    #[test]
    fn spec_round_trips_and_rejects_other_versions() {
        let layout = layout();
        let spec = layout.profile(None, &[], false).spec().unwrap();
        assert_eq!(Spec::decode(&spec.encode().unwrap()).unwrap(), spec);
        let other = Spec {
            version: SPEC_VERSION + 1,
            ..spec
        };
        assert!(matches!(
            Spec::decode(&other.encode().unwrap()),
            Err(SandboxError::Version { .. })
        ));
        assert!(matches!(Spec::decode("!"), Err(SandboxError::Base64(_))));
        assert!(matches!(Spec::decode("AAAA"), Err(SandboxError::Decode(_))));
    }

    #[test]
    fn a_single_executable_without_a_proxy_gets_no_network_and_no_directory() {
        let layout = layout();
        let profile = Profile {
            root: &layout.executable,
            network: NetworkAccess::None,
            ..layout.profile(None, &[], false)
        };
        let rules = profile.rules().unwrap();
        assert_eq!(access(&rules, &layout.executable), [Access::Execute]);
        assert!(access(&rules, &layout.root).is_empty());
        let args = profile.arguments().unwrap();
        assert!(!args.iter().any(|arg| arg == layout.root.as_os_str()));
        let spec = crate::Spec::decode(args.last().unwrap().to_str().unwrap()).unwrap();
        assert_eq!(spec.network, Network::None);
        assert!(!args.iter().any(|arg| arg == "--share-net"));
    }

    #[test]
    fn only_a_host_network_grant_shares_the_network() {
        let layout = layout();
        let profile = Profile {
            network: NetworkAccess::Host,
            ..layout.profile(None, &[], false)
        };
        let args = profile.arguments().unwrap();
        assert!(args.iter().any(|arg| arg == "--share-net"));
        let spec = crate::Spec::decode(args.last().unwrap().to_str().unwrap()).unwrap();
        assert_eq!(spec.network, Network::Host);
        assert!(
            !args
                .iter()
                .any(|arg| arg == layout.control.join("proxy.sock").as_os_str())
        );
    }

    #[test]
    fn program_directories_are_mounted_read_only_and_executable() {
        let layout = layout();
        let tools = layout.root.with_file_name(uuid::Uuid::new_v4().to_string());
        let state = tools.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let hidden = vec![state.clone()];
        let programs = vec![tools.clone()];
        let profile = Profile {
            programs: &programs,
            ..layout.profile(Some((&layout.project, true)), &hidden, false)
        };
        assert_eq!(access(&profile.rules().unwrap(), &tools), [Access::Execute]);
        let args = profile.arguments().unwrap();
        let position = |needle: &Path| args.iter().position(|arg| arg == needle.as_os_str());
        let mount = position(&tools).unwrap();
        assert_eq!(args[mount - 1], "--ro-bind");
        // Grant mounts follow, so a broader program directory cannot hide them.
        assert!(mount < position(&layout.root).unwrap());
        // A hidden directory inside it is covered like one inside a grant.
        let cover = position(&state).unwrap();
        assert!(cover > mount);
        assert_eq!(args[cover - 1], "--tmpfs");
        let without = layout
            .profile(Some((&layout.project, true)), &hidden, false)
            .arguments()
            .unwrap();
        assert!(!without.iter().any(|arg| arg == tools.as_os_str()));
    }

    #[test]
    fn program_directories_may_not_expose_hidden_or_writable_paths() {
        let layout = layout();
        let hidden = vec![layout.root.with_file_name(uuid::Uuid::new_v4().to_string())];
        let inside = vec![hidden[0].join("bin")];
        let profile = Profile {
            programs: &inside,
            ..layout.profile(None, &hidden, false)
        };
        assert!(matches!(
            profile.arguments(),
            Err(SandboxError::HiddenProgramDirectory { .. })
        ));
        assert!(matches!(
            profile.spec(),
            Err(SandboxError::HiddenProgramDirectory { .. })
        ));
        let within = vec![layout.project.join("bin")];
        let around = vec![layout.project.parent().unwrap().to_path_buf()];
        for programs in [&within, &around] {
            let writable = Profile {
                programs,
                ..layout.profile(Some((&layout.project, true)), &[], false)
            };
            assert!(matches!(
                writable.arguments(),
                Err(SandboxError::WritableProgramDirectory { .. })
            ));
        }
        // Nor one around the scratch directory, which is always writable.
        let scratch = vec![layout.scratch.parent().unwrap().to_path_buf()];
        assert!(matches!(
            Profile {
                programs: &scratch,
                ..layout.profile(None, &[], false)
            }
            .arguments(),
            Err(SandboxError::WritableProgramDirectory { .. })
        ));
        // A read-only workspace cannot rewrite them.
        std::fs::create_dir(&within[0]).unwrap();
        Profile {
            programs: &within,
            ..layout.profile(Some((&layout.project, false)), &[], false)
        }
        .arguments()
        .unwrap();
    }

    #[test]
    fn program_directories_may_not_overlap_private_proc() {
        let layout = layout();
        for program in [
            PathBuf::from("/proc"),
            PathBuf::from("/proc/1"),
            PathBuf::from("/"),
        ] {
            assert!(matches!(
                Profile {
                    programs: std::slice::from_ref(&program),
                    ..layout.profile(None, &[], false)
                }
                .check_programs(),
                Err(SandboxError::PrivateProcProgramDirectory { .. })
            ));
        }
    }

    #[test]
    fn granted_folders_follow_read_write_order_and_hidden_rules() {
        let layout = layout();
        let parent = layout.root.with_file_name(uuid::Uuid::new_v4().to_string());
        let child = parent.join("child");
        let hidden_dir = child.join("secret");
        std::fs::create_dir_all(&hidden_dir).unwrap();
        let hidden = vec![hidden_dir.clone()];
        let folders = vec![(child.clone(), true), (parent.clone(), false)];
        let profile = Profile {
            folders: &folders,
            ..layout.profile(None, &hidden, false)
        };
        let rules = profile.rules().unwrap();
        assert_eq!(access(&rules, &parent), [Access::Read]);
        assert_eq!(access(&rules, &child), [Access::Write]);
        assert!(
            rules
                .iter()
                .all(|rule| rule.access != Access::Execute || rule.path == layout.root)
        );
        let args = profile.arguments().unwrap();
        let position = |needle: &Path| args.iter().position(|arg| arg == needle.as_os_str());
        let parent_pos = position(&parent).unwrap();
        let child_pos = position(&child).unwrap();
        let hidden_pos = position(&hidden_dir).unwrap();
        assert_eq!(args[parent_pos - 1], "--ro-bind");
        assert_eq!(args[child_pos - 1], "--bind");
        assert!(
            parent_pos < child_pos,
            "ancestor grant must mount before nested child grant"
        );
        assert!(
            hidden_pos > child_pos,
            "hidden directory mask must follow the grant it hides within"
        );
        assert_eq!(args[hidden_pos - 1], "--tmpfs");

        // Missing hidden path inside a writable granted folder is refused.
        let missing = vec![child.join(uuid::Uuid::new_v4().to_string())];
        assert!(matches!(
            Profile {
                folders: &folders,
                ..layout.profile(None, &missing, false)
            }
            .arguments(),
            Err(SandboxError::Exposed { .. })
        ));

        // Program directory overlapping a writable granted folder is refused.
        let program = vec![child.join("bin")];
        assert!(matches!(
            Profile {
                folders: &folders,
                programs: &program,
                ..layout.profile(None, &[], false)
            }
            .arguments(),
            Err(SandboxError::WritableProgramDirectory { .. })
        ));

        // Granted folder inside hidden path or overlapping scratch is refused.
        let inside_hidden = vec![(hidden_dir.join("sub"), false)];
        assert!(matches!(
            Profile {
                folders: &inside_hidden,
                ..layout.profile(None, &hidden, false)
            }
            .check_folders(),
            Err(SandboxError::HiddenFolder { .. })
        ));
        let overlaps_scratch = vec![(layout.scratch.parent().unwrap().to_path_buf(), false)];
        assert!(matches!(
            Profile {
                folders: &overlaps_scratch,
                ..layout.profile(None, &[], false)
            }
            .check_folders(),
            Err(SandboxError::ReservedFolder { .. })
        ));

        // A read-only child covered by a writable parent must not emit a
        // separate `--ro-bind` mount that would block authorized parent writes.
        let ro_child = vec![(parent.clone(), true), (child.clone(), false)];
        let args = Profile {
            folders: &ro_child,
            ..layout.profile(None, &[], false)
        }
        .arguments()
        .unwrap();
        let parent_pos = args
            .iter()
            .position(|arg| arg == parent.as_os_str())
            .unwrap();
        assert_eq!(args[parent_pos - 1], "--bind");
        assert!(
            !args.iter().any(|arg| arg == child.as_os_str()),
            "redundant read-only child must be omitted under writable parent"
        );
    }
}
