//! The macOS form of a [`Profile`]: one Seatbelt (SBPL) policy that
//! `sandbox-exec` applies before it executes the runtime, inherited by every
//! process the runtime starts.
//!
//! The policy denies by default and then allows what the Linux layers allow:
//! the system libraries, the runtime's installation, its private scratch
//! directory, the granted project, `/usr/bin` and `/bin` with `execute`, the
//! program directories the user chose, and the network the profile names. Hidden paths are denied last, so they stay
//! invisible even inside a granted directory; Seatbelt applies the last
//! matching rule. Unlike bubblewrap, Seatbelt checks paths rather than
//! mounts, so a hidden path that is a file or does not exist yet is covered
//! too.
//!
//! Generating the text needs nothing from macOS, so it is tested everywhere.
use crate::{SandboxError, profile::NetworkAccess, profile::Profile};
use std::{collections::BTreeSet, path::Path};

/// System locations a process needs to load and link; readable and mappable,
/// never executable as programs.
const SYSTEM: &[&str] = &[
    "/System/Library",
    "/System/iOSSupport/System/Library",
    "/usr/lib",
    "/usr/share",
    "/Library/Apple",
    "/private/var/db/dyld",
];
/// Directories whose programs the Execute capability allows, as on Linux.
const EXECUTE_DIRECTORIES: &[&str] = &["/usr/bin", "/bin"];
/// `/bin/sh` picks the shell it runs from this link.
const SHELL_SELECTION: &str = "/private/var/select/sh";

/// Quote `path` as an SBPL string literal. Control characters are refused
/// rather than escaped, so no path can end a rule early.
fn quote(path: &Path) -> Result<String, SandboxError> {
    let text = path.to_str().ok_or_else(|| SandboxError::Path {
        path: path.to_path_buf(),
    })?;
    if text.chars().any(char::is_control) {
        return Err(SandboxError::Path {
            path: path.to_path_buf(),
        });
    }
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for c in text.chars() {
        if matches!(c, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    Ok(quoted)
}

impl Profile<'_> {
    /// The Seatbelt policy for this launch. All paths must be canonical, as
    /// Seatbelt compares resolved paths.
    pub fn seatbelt(&self) -> Result<String, SandboxError> {
        self.check_programs()?;
        let root = quote(self.root)?;
        let scratch = quote(self.scratch)?;
        let mut policy = String::from(
            r#"(version 1)
(deny default)
(allow process-fork)
(allow signal (target same-sandbox))
(allow sysctl-read)
(allow system-mac-syscall (mac-policy-name "vnguard"))
(allow system-mac-syscall (require-all (mac-policy-name "Sandbox") (mac-syscall-number 67)))
(allow file-read* (literal "/"))
(allow file-read-metadata (literal "/var") (literal "/tmp") (literal "/etc"))
(allow mach-lookup (global-name "com.apple.system.logger") (global-name "com.apple.system.opendirectoryd"))
(allow file-read* file-write* (literal "/dev/null"))
(allow file-read* (literal "/dev/urandom") (literal "/dev/random") (literal "/dev/zero"))
"#,
        );
        let mut rule = |text: String| policy.push_str(&text);
        let system = SYSTEM
            .iter()
            .map(|path| quote(Path::new(path)).map(|path| format!(" (subpath {path})")))
            .collect::<Result<String, _>>()?;
        rule(format!(
            "(allow file-read* file-map-executable{system} (subpath {root}) (subpath {scratch}))\n"
        ));
        rule(format!("(allow process-exec (subpath {root}))\n"));
        rule(format!("(allow file-write* (subpath {scratch}))\n"));
        let mut traversed: Vec<&Path> = vec![self.root, self.scratch, self.cwd];
        if let Some(home) = self.home {
            let quoted = quote(home)?;
            rule(format!(
                "(allow file-read* file-write* (subpath {quoted}))\n"
            ));
            traversed.push(home);
        }
        traversed.extend(SYSTEM.iter().map(Path::new));
        if let Some((workspace, writable)) = self.workspace {
            let quoted = quote(workspace)?;
            rule(format!("(allow file-read* (subpath {quoted}))\n"));
            if writable {
                rule(format!("(allow file-write* (subpath {quoted}))\n"));
            }
            traversed.push(workspace);
        }
        for (folder, writable) in self.folders {
            let quoted = quote(folder)?;
            rule(format!("(allow file-read* (subpath {quoted}))\n"));
            if *writable {
                rule(format!("(allow file-write* (subpath {quoted}))\n"));
            }
            traversed.push(folder.as_path());
        }
        if self.execute {
            let directories = EXECUTE_DIRECTORIES
                .iter()
                .map(|path| quote(Path::new(path)).map(|path| format!(" (subpath {path})")))
                .collect::<Result<String, _>>()?;
            rule(format!(
                "(allow process-exec file-read* file-map-executable{directories})\n"
            ));
            rule(format!(
                "(allow file-read* (literal {}))\n",
                quote(Path::new(SHELL_SELECTION))?
            ));
            traversed.push(Path::new(SHELL_SELECTION));
        }
        for program in self.programs {
            rule(format!(
                "(allow process-exec file-read* file-map-executable (subpath {}))\n",
                quote(program)?
            ));
            traversed.push(program);
        }
        if let Some(terminal) = self.terminal {
            rule(format!(
                "(allow file-read* file-write* file-ioctl (literal {}) (literal \"/dev/tty\"))\n",
                quote(terminal)?
            ));
        }
        match self.network {
            NetworkAccess::None => {}
            NetworkAccess::Proxy(port) => rule(format!(
                "(allow network-outbound (remote ip \"localhost:{port}\"))\n"
            )),
            // The tunnel, and what verifying its TLS needs: the trust
            // daemon and the system certificates.
            NetworkAccess::Tunnel(port) => rule(format!(
                "(allow network-outbound (remote ip \"localhost:{port}\"))\n(allow mach-lookup (global-name \"com.apple.trustd.agent\"))\n(allow file-read* (subpath \"/private/etc/ssl\"))\n"
            )),
            // IP networks and the system resolver only: a blanket
            // network-outbound would also reach every filesystem socket on
            // the host, which the Linux mount view keeps out of sight.
            // Listening on loopback, as the host network namespace allows
            // on Linux, lets a browser sign-in receive its callback.
            NetworkAccess::Host => rule(
                r#"(allow network-outbound (remote ip "*:*"))
(allow network-bind (local ip "localhost:*"))
(allow network-inbound (local ip "localhost:*"))
(allow network-outbound (remote unix-socket (path-literal "/private/var/run/mDNSResponder")))
(allow system-socket)
(allow mach-lookup (global-name "com.apple.dnssd.service") (global-name "com.apple.SystemConfiguration.configd") (global-name "com.apple.trustd.agent"))
(allow file-read* (subpath "/private/etc/ssl") (literal "/private/etc/resolv.conf") (literal "/private/etc/hosts") (literal "/private/etc/services") (literal "/private/etc/protocols"))
"#
                .into(),
            ),
        }
        // Resolving a path needs the metadata of each ancestor, and only that:
        // nothing else elsewhere in the filesystem becomes visible.
        let ancestors: BTreeSet<&Path> = traversed
            .iter()
            .flat_map(|path| path.ancestors().skip(1))
            .collect();
        for ancestor in ancestors {
            rule(format!(
                "(allow file-read-metadata (literal {}))\n",
                quote(ancestor)?
            ));
        }
        // The control directory belongs to the gateway, as on Linux.
        rule(format!(
            "(deny file-write* (subpath {}))\n",
            quote(self.control)?
        ));
        // Last, so they win over every grant above.
        for hidden in self.hidden {
            rule(format!(
                "(deny file-read* file-write* (subpath {}))\n",
                quote(hidden)?
            ));
        }
        Ok(policy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Paths {
        root: PathBuf,
        scratch: PathBuf,
        control: PathBuf,
        project: PathBuf,
        hidden: Vec<PathBuf>,
    }

    fn paths() -> Paths {
        let base = PathBuf::from("/private/var/folders").join(uuid::Uuid::new_v4().to_string());
        let scratch = base.join("scratch");
        let project = base.join("project");
        Paths {
            root: base.join("root"),
            control: scratch.join("control"),
            hidden: vec![project.join("state")],
            scratch,
            project,
        }
    }

    impl Paths {
        fn profile<'a>(
            &'a self,
            workspace: Option<(&'a Path, bool)>,
            execute: bool,
        ) -> Profile<'a> {
            Profile {
                helper: &self.root,
                executable: &self.root,
                root: &self.root,
                scratch: &self.scratch,
                home: None,
                control: &self.control,
                workspace,
                folders: &[],
                execute,
                programs: &[],
                hidden: &self.hidden,
                cwd: &self.scratch,
                network: NetworkAccess::None,
                stderr: false,
                terminal: None,
            }
        }
    }

    fn quoted(path: &Path) -> String {
        quote(path).unwrap()
    }

    #[test]
    fn grants_follow_capabilities() {
        let paths = paths();
        let project = quoted(&paths.project);
        let none = paths.profile(None, false).seatbelt().unwrap();
        assert!(none.starts_with("(version 1)\n(deny default)\n"));
        assert!(!none.contains(&format!("(subpath {project})")));
        assert!(!none.contains("\"/usr/bin\""));
        assert!(!none.contains("network-outbound"));

        let read = paths
            .profile(Some((&paths.project, false)), false)
            .seatbelt()
            .unwrap();
        assert!(read.contains(&format!("(allow file-read* (subpath {project}))")));
        assert!(!read.contains(&format!("(allow file-write* (subpath {project}))")));

        let write = paths
            .profile(Some((&paths.project, true)), true)
            .seatbelt()
            .unwrap();
        assert!(write.contains(&format!("(allow file-write* (subpath {project}))")));
        assert!(write.contains(
            "(allow process-exec file-read* file-map-executable (subpath \"/usr/bin\") (subpath \"/bin\"))"
        ));
        // Only the runtime's own installation runs without Execute.
        let exec = |policy: &str| {
            policy
                .lines()
                .filter(|line| line.contains("process-exec"))
                .count()
        };
        assert_eq!(exec(&none), 1);
        assert_eq!(exec(&write), 2);
    }

    #[test]
    fn only_a_terminal_session_may_use_its_terminal() {
        let paths = paths();
        let piped = paths.profile(None, true);
        assert!(!piped.seatbelt().unwrap().contains("file-ioctl"));
        let device = paths.scratch.join("ttys");
        let terminal = Profile {
            terminal: Some(&device),
            ..piped
        }
        .seatbelt()
        .unwrap();
        assert!(terminal.contains(&format!(
            "(allow file-read* file-write* file-ioctl (literal {}) (literal \"/dev/tty\"))",
            quoted(&device)
        )));
    }

    #[test]
    fn hidden_paths_and_control_are_denied_after_every_grant() {
        let paths = paths();
        let policy = paths
            .profile(Some((&paths.project, true)), true)
            .seatbelt()
            .unwrap();
        let line = |needle: &str| {
            policy
                .lines()
                .position(|line| line == needle)
                .unwrap_or_else(|| panic!("{needle} missing from\n{policy}"))
        };
        let hidden = line(&format!(
            "(deny file-read* file-write* (subpath {}))",
            quoted(&paths.hidden[0])
        ));
        let control = line(&format!(
            "(deny file-write* (subpath {}))",
            quoted(&paths.control)
        ));
        let last_allow = policy
            .lines()
            .collect::<Vec<_>>()
            .iter()
            .rposition(|line| line.starts_with("(allow"))
            .unwrap();
        assert!(hidden > last_allow && control > last_allow);
    }

    #[test]
    fn network_follows_the_profile() {
        let paths = paths();
        let with = |network| {
            Profile {
                network,
                ..paths.profile(None, false)
            }
            .seatbelt()
            .unwrap()
        };
        let proxy = with(NetworkAccess::Proxy(4242));
        assert!(proxy.contains("(allow network-outbound (remote ip \"localhost:4242\"))"));
        assert!(!proxy.contains("(allow network-outbound)\n"));
        let host = with(NetworkAccess::Host);
        assert!(host.contains("(allow network-outbound (remote ip \"*:*\"))"));
        assert!(
            !host.contains("(allow network-outbound)"),
            "the host network grant must not cover filesystem sockets"
        );
        assert!(host.contains("com.apple.dnssd.service"));
        assert!(host.contains("(allow network-inbound (local ip \"localhost:*\"))"));
        assert!(!proxy.contains("network-inbound"));
    }

    #[test]
    fn ancestors_get_metadata_only() {
        let paths = paths();
        let policy = paths
            .profile(Some((&paths.project, false)), false)
            .seatbelt()
            .unwrap();
        let parent = quoted(paths.project.parent().unwrap());
        assert!(policy.contains(&format!("(allow file-read-metadata (literal {parent}))")));
        assert!(!policy.contains(&format!("(subpath {parent})")));
    }

    #[test]
    fn quoting_cannot_end_a_rule() {
        assert_eq!(
            quoted(Path::new(r#"/a "b" \c"#)),
            r#""/a \"b\" \\c""#.to_string()
        );
        let paths = paths();
        let hostile = paths.project.join("x\")) (allow default) (\"\n");
        let profile = Profile {
            root: &hostile,
            ..paths.profile(None, false)
        };
        assert!(matches!(profile.seatbelt(), Err(SandboxError::Path { .. })));
        let hostile = paths.project.join("x\")) (allow default");
        let profile = Profile {
            root: &hostile,
            ..paths.profile(None, false)
        };
        let policy = profile.seatbelt().unwrap();
        assert!(!policy.lines().any(|line| line == "(allow default)"));
        assert!(policy.contains(r#"x\")) (allow default"#));
    }

    #[test]
    fn program_directories_may_run_and_hidden_paths_still_win() {
        let paths = paths();
        let tools = paths.root.with_file_name("tools");
        let programs = vec![tools.clone()];
        let policy = Profile {
            programs: &programs,
            ..paths.profile(None, false)
        }
        .seatbelt()
        .unwrap();
        let quoted_tools = quoted(&tools);
        let grant = policy
            .find(&format!(
                "(allow process-exec file-read* file-map-executable (subpath {quoted_tools}))"
            ))
            .unwrap();
        let parent = quoted(tools.parent().unwrap());
        assert!(policy.contains(&format!("(allow file-read-metadata (literal {parent}))")));
        let hidden = policy.find("(deny file-read* file-write*").unwrap();
        assert!(hidden > grant);
        assert!(
            !paths
                .profile(None, false)
                .seatbelt()
                .unwrap()
                .contains(&quoted_tools)
        );
        let inside = vec![paths.hidden[0].join("bin")];
        assert!(matches!(
            Profile {
                programs: &inside,
                ..paths.profile(None, false)
            }
            .seatbelt(),
            Err(SandboxError::HiddenProgramDirectory { .. })
        ));
    }

    #[test]
    fn granted_folders_allow_read_or_write_and_hidden_paths_still_win() {
        let paths = paths();
        let ro = paths.root.with_file_name("ro");
        let rw = paths.root.with_file_name("rw");
        let folders = vec![(ro.clone(), false), (rw.clone(), true)];
        let policy = Profile {
            folders: &folders,
            ..paths.profile(None, false)
        }
        .seatbelt()
        .unwrap();
        let qro = quoted(&ro);
        let qrw = quoted(&rw);
        assert!(policy.contains(&format!("(allow file-read* (subpath {qro}))")));
        assert!(!policy.contains(&format!("(allow file-write* (subpath {qro}))")));
        assert!(policy.contains(&format!("(allow file-read* (subpath {qrw}))")));
        assert!(policy.contains(&format!("(allow file-write* (subpath {qrw}))")));
        assert!(!policy.contains(&format!("process-exec (subpath {qrw})")));
        let parent = quoted(ro.parent().unwrap());
        assert!(policy.contains(&format!("(allow file-read-metadata (literal {parent}))")));
        let last_allow = policy
            .lines()
            .collect::<Vec<_>>()
            .iter()
            .rposition(|line| line.starts_with("(allow"))
            .unwrap();
        let hidden = policy
            .lines()
            .position(|line| line.starts_with("(deny file-read* file-write*"))
            .unwrap();
        assert!(hidden > last_allow);
    }
}
