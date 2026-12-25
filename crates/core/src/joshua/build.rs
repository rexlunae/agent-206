//! What `joshua` is built with: the backends an install builds, in words and
//! as Cargo's flags, and why an installed build should be replaced.
use super::{JoshuaBackend, JoshuaHostBackends, JoshuaInstanceConfig, JoshuaInstanceState};

/// The backends by name, or "CPU only".
pub fn backend_names(backends: &[JoshuaBackend]) -> String {
    if backends.is_empty() {
        return "CPU only".to_owned();
    }
    let names: Vec<_> = backends.iter().map(|backend| backend.label()).collect();
    names.join(", ")
}

/// The `cargo install` flags that build `backends`, as the install runs them.
pub fn build_flags(backends: &[JoshuaBackend]) -> String {
    // Installs also build the features that need no GPU toolkit.
    let mut features: Vec<&str> = backends.iter().map(|b| b.feature()).collect();
    features.extend(["distributed", "tls"]);
    features.sort_unstable();
    features.dedup();
    format!("--features {}", features.join(","))
}

/// A commit id as people read it: its first 7 characters.
fn short_commit(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

impl JoshuaInstanceConfig {
    /// The backends the next install builds: the chosen ones, else the host's
    /// recommendation once the host has been probed.
    pub fn wanted_backends(&self, host: Option<&JoshuaHostBackends>) -> Option<Vec<JoshuaBackend>> {
        let mut wanted = match (&self.build_backends, host) {
            (Some(chosen), _) => chosen.clone(),
            (None, Some(host)) => host.recommended(),
            (None, None) => return None,
        };
        wanted.sort_unstable();
        wanted.dedup();
        Some(wanted)
    }

    /// What an install builds, in words: the chosen backends, or what the
    /// host probe recommends.
    pub fn build_summary(&self, host: Option<&JoshuaHostBackends>) -> String {
        let Some(wanted) = self.wanted_backends(host) else {
            return "Automatic: checked when installing".to_owned();
        };
        let names = backend_names(&wanted);
        match self.build_backends {
            Some(_) => format!("{names} (chosen)"),
            None => format!("Automatic: {names}"),
        }
    }
}

impl JoshuaInstanceState {
    /// The commit the installed binary was built from and whether a newer
    /// one is known, once it is known at all.
    pub fn commit_summary(&self) -> Option<String> {
        let installed = short_commit(self.installed_commit.as_ref()?);
        Some(match &self.latest_commit {
            Some(latest) if self.behind_latest() => {
                format!("{installed} (newest is {})", short_commit(latest))
            }
            Some(_) => format!("{installed} (newest)"),
            None => format!("{installed} (could not check the newest)"),
        })
    }

    /// Why the installed binary should be rebuilt, if it should: it was built
    /// without the backends this instance now wants, or outside Agent 206 (so
    /// its GPU support is unknown) on a host where a GPU backend is wanted.
    pub fn rebuild_reason(&self) -> Option<String> {
        // An embedded engine is compiled into Agent 206: there is no installed
        // binary to rebuild.
        if self.config.embedded {
            return None;
        }
        self.installed_version.as_ref()?;
        if self.behind_latest()
            && let (Some(installed), Some(latest)) = (&self.installed_commit, &self.latest_commit)
        {
            return Some(format!(
                "The installed joshua was built from commit {}, but the newest is {}. Reinstall to update it.",
                short_commit(installed),
                short_commit(latest)
            ));
        }
        let wanted = self.config.wanted_backends(self.host_backends.as_ref())?;
        match self.built_backends() {
            None if wanted.is_empty() => None,
            None => Some(format!(
                "This joshua was not built by Agent 206, so it may lack {} support. Reinstall to add it.",
                backend_names(&wanted)
            )),
            Some(mut installed) => {
                installed.sort_unstable();
                installed.dedup();
                (installed != wanted).then(|| {
                    format!(
                        "The installed build has {}, but this engine should use {}. Reinstall to rebuild it.",
                        backend_names(&installed),
                        backend_names(&wanted)
                    )
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::JoshuaHost;
    use super::*;

    #[test]
    fn a_build_without_the_wanted_backends_asks_for_a_reinstall() {
        let mut instance = JoshuaInstanceState::new(JoshuaInstanceConfig {
            id: uuid::Uuid::new_v4(),
            name: "Local".into(),
            host: JoshuaHost::Local,
            embedded: false,
            local_port: 18080,
            models_dir: "~/models".into(),
            auto_register_provider: true,
            build_backends: None,
            expose: None,
            options: Default::default(),
            credential: None,
        });
        instance.host_backends = Some(JoshuaHostBackends {
            ready: vec![JoshuaBackend::Cuda, JoshuaBackend::Vulkan],
            missing_toolkit: Vec::new(),
        });
        // Nothing installed: nothing to rebuild.
        assert_eq!(instance.rebuild_reason(), None);

        instance.installed_version = Some("joshua 0.1.0".into());
        instance.installed_backends = Some(Vec::new());
        let reason = instance
            .rebuild_reason()
            .expect("a CPU build on a CUDA host");
        assert!(
            reason.contains("CPU only") && reason.contains("CUDA"),
            "{reason}"
        );

        instance.installed_backends = Some(vec![JoshuaBackend::Cuda]);
        assert_eq!(
            instance.rebuild_reason(),
            None,
            "matches the recommendation"
        );

        instance.config.build_backends = Some(vec![JoshuaBackend::Cuda, JoshuaBackend::Vulkan]);
        let reason = instance.rebuild_reason().expect("the chosen set changed");
        assert!(reason.contains("Vulkan"), "{reason}");

        // Another instance's CUDA+Vulkan build on this account serves as is.
        instance.installed_backends = None;
        instance.binary_path = Some("/home/u/.cargo/joshua-builds/cuda-vulkan/bin/joshua".into());
        assert_eq!(instance.rebuild_reason(), None, "a matching shared build");

        instance.binary_path = Some("/home/u/.cargo/bin/joshua".into());
        let reason = instance.rebuild_reason().expect("built elsewhere");
        assert!(reason.contains("not built by Agent 206"), "{reason}");

        instance.config.build_backends = Some(Vec::new());
        assert_eq!(
            instance.rebuild_reason(),
            None,
            "CPU wanted: any build serves"
        );

        // An older commit asks for a reinstall whatever the backends.
        instance.installed_commit = Some("1111111aaaa".into());
        instance.latest_commit = Some("2222222bbbb".into());
        let reason = instance.rebuild_reason().expect("behind the newest commit");
        assert!(
            reason.contains("1111111") && reason.contains("2222222"),
            "{reason}"
        );
        instance.latest_commit = Some("1111111aaaa".into());
        assert_eq!(instance.rebuild_reason(), None, "up to date");
    }
}
