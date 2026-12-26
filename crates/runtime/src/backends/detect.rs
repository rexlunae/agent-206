//! Probe the gateway host for an installed coding agent and derive
//! sandbox-safe `executable`, `runtime_root`, and `adapter_script` paths.
use a206_core::{AcpAgentPreset, CodingBackend, DetectedCodingAgent};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Probe the gateway host for `kind` (and optional ACP preset/program `agent`).
pub fn detect(kind: CodingBackend, agent: Option<&str>, state_root: &Path) -> DetectedCodingAgent {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path_env = std::env::var_os("PATH");
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let fnm_dir = std::env::var_os("FNM_DIR").map(PathBuf::from);
    let nvm_dir = std::env::var_os("NVM_DIR").map(PathBuf::from);
    let search_dirs = search_dirs_for(
        home.as_deref(),
        path_env.as_deref(),
        xdg_data_home.as_deref(),
        fnm_dir.as_deref(),
        nvm_dir.as_deref(),
    );
    let shared_dirs = env_shared_user_dirs();
    detect_in_with_shared(
        kind,
        agent,
        &search_dirs,
        home.as_deref(),
        &shared_dirs,
        state_root,
    )
}

fn env_shared_user_dirs() -> Vec<PathBuf> {
    [
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ]
    .into_iter()
    .filter_map(std::env::var_os)
    .map(PathBuf::from)
    .filter(|path| path.is_absolute())
    .collect()
}

fn search_dirs_for(
    home: Option<&Path>,
    path_env: Option<&OsStr>,
    xdg_data_home: Option<&Path>,
    fnm_dir: Option<&Path>,
    nvm_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push = |dir: PathBuf| {
        if !dir.as_os_str().is_empty() && seen.insert(dir.clone()) {
            dirs.push(dir);
        }
    };
    if let Some(path) = path_env {
        for dir in std::env::split_paths(path) {
            push(dir);
        }
    }
    if let Some(home) = home {
        for rel in [
            ".local/bin",
            ".npm-global/bin",
            ".volta/bin",
            ".bun/bin",
            ".cargo/bin",
            ".opencode/bin",
            ".antigravity/bin",
            ".gemini/antigravity/bin",
            ".local/share/antigravity/bin",
            ".claude/local",
        ] {
            push(home.join(rel));
        }
    }
    // Prefer the newest managed Node versions first so npm-installed agents
    // and their sibling `node` share one dedicated prefix.
    if let Some(nvm) = nvm_dir {
        for bin in versioned_node_bins(&nvm.join("versions/node"), "bin") {
            push(bin);
        }
    }
    if let Some(home) = home {
        for bin in versioned_node_bins(&home.join(".nvm/versions/node"), "bin") {
            push(bin);
        }
    }
    let mut fnm_roots = Vec::new();
    if let Some(fnm) = fnm_dir {
        fnm_roots.push(fnm.join("node-versions"));
    }
    if let Some(xdg) = xdg_data_home {
        fnm_roots.push(xdg.join("fnm/node-versions"));
    }
    if let Some(home) = home {
        fnm_roots.push(home.join(".local/share/fnm/node-versions"));
        fnm_roots.push(home.join("Library/Application Support/fnm/node-versions"));
        fnm_roots.push(home.join(".fnm/node-versions"));
    }
    for root in fnm_roots {
        for bin in versioned_node_bins(&root, "installation/bin") {
            push(bin);
        }
    }
    for system in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        push(PathBuf::from(system));
    }
    dirs
}

fn version_key(path: &Path) -> (Vec<u64>, String) {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let stripped = name.strip_prefix('v').unwrap_or(name);
    let numbers = stripped
        .split('.')
        .map(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().unwrap_or(0)
        })
        .collect();
    (numbers, name.to_owned())
}

fn versioned_node_bins(versions_root: &Path, suffix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(versions_root) else {
        return Vec::new();
    };
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    versions.sort_by_key(|path| std::cmp::Reverse(version_key(path)));
    versions
        .into_iter()
        .map(|dir| dir.join(suffix))
        .filter(|bin| bin.is_dir())
        .collect()
}

fn target_programs(kind: CodingBackend, agent: Option<&str>) -> Vec<String> {
    match kind {
        CodingBackend::Native => Vec::new(),
        CodingBackend::Codex => vec!["codex".to_owned()],
        CodingBackend::ClaudeAgent => {
            vec!["claude-agent-acp".to_owned(), "claude-code-acp".to_owned()]
        }
        CodingBackend::Acp => {
            if let Some(id) = agent {
                if let Some(preset) = AcpAgentPreset::find(id) {
                    vec![preset.program.to_owned()]
                } else if !id.is_empty() && !id.contains('/') && !id.contains('\\') {
                    vec![id.to_owned()]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        }
    }
}

fn target_label(kind: CodingBackend, agent: Option<&str>) -> String {
    match kind {
        CodingBackend::Acp => agent
            .and_then(AcpAgentPreset::find)
            .map(|preset| preset.label.to_owned())
            .or_else(|| agent.map(str::to_owned))
            .unwrap_or_else(|| kind.label().to_owned()),
        other => other.label().to_owned(),
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn is_node_script(canonical: &Path) -> bool {
    if matches!(
        canonical.extension().and_then(|ext| ext.to_str()),
        Some("js" | "mjs" | "cjs")
    ) {
        return true;
    }
    let Ok(mut file) = File::open(canonical) else {
        return false;
    };
    let mut header = [0u8; 256];
    let Ok(read) = file.read(&mut header) else {
        return false;
    };
    let head = &header[..read];
    let first_line = head
        .split(|&b| b == b'\n' || b == b'\r')
        .next()
        .unwrap_or_default();
    let Ok(line) = std::str::from_utf8(first_line) else {
        return false;
    };
    let Some(shebang) = line.strip_prefix("#!") else {
        return false;
    };
    shebang.split_whitespace().any(|token| {
        token == "node"
            || Path::new(token)
                .file_name()
                .is_some_and(|name| name == "node")
    })
}

fn common_ancestor(a: &Path, b: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for (ca, cb) in a.components().zip(b.components()) {
        if ca == cb {
            out.push(ca.as_os_str());
        } else {
            break;
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn is_root_dir(path: &Path) -> bool {
    let mut components = path.components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::RootDir), None)
    )
}

fn is_broad_system_dir(path: &Path) -> bool {
    is_root_dir(path)
        || matches!(
            path.to_str(),
            Some("/usr" | "/opt" | "/var" | "/etc" | "/home" | "/Users")
        )
}

enum RootProblem {
    HomeDirectory,
    SharedUserDirectory,
    AppState,
    Profile,
    FilesystemRoot,
}

impl RootProblem {
    fn explain(&self, found: &Path) -> String {
        let shown = found.display();
        match self {
            Self::HomeDirectory => format!(
                "Found {shown}, but its folder would expose your home directory; \
                 install it in a dedicated folder instead."
            ),
            Self::SharedUserDirectory => format!(
                "Found {shown}, but its folder would expose unrelated user application data; \
                 install it in a dedicated folder instead."
            ),
            Self::AppState => {
                format!("Found {shown}, but its folder overlaps Agent 206’s private state.")
            }
            Self::Profile => {
                format!("Found {shown}, but its folder overlaps the agent’s private profile.")
            }
            Self::FilesystemRoot => format!(
                "Found {shown}, but it shares no dedicated installation folder with Node; \
                 install both under one prefix (such as nvm or an npm prefix with its own node)."
            ),
        }
    }
}

fn check_root(
    root: &Path,
    home: Option<&Path>,
    shared_user_dirs: &[PathBuf],
    state_root: &Path,
    profile: Option<&Path>,
) -> Result<(), RootProblem> {
    if is_broad_system_dir(root) {
        return Err(RootProblem::FilesystemRoot);
    }
    if let Some(home) = home {
        if home.starts_with(root) {
            return Err(RootProblem::HomeDirectory);
        }
        // Never recommend a shared multi-app user directory (such as `~/.local`
        // or `~/.local/share`) as a runtime root: mounting it would expose
        // unrelated application data even without a workspace grant.
        for rel in [
            ".local",
            ".local/share",
            ".local/state",
            ".config",
            ".cache",
            "Library",
            "Library/Application Support",
        ] {
            if home.join(rel).starts_with(root) {
                return Err(RootProblem::SharedUserDirectory);
            }
        }
    }
    if shared_user_dirs.iter().any(|dir| dir.starts_with(root)) {
        return Err(RootProblem::SharedUserDirectory);
    }
    if state_root.starts_with(root) || root.starts_with(state_root) {
        return Err(RootProblem::AppState);
    }
    if profile.is_some_and(|profile| profile.starts_with(root) || root.starts_with(profile)) {
        return Err(RootProblem::Profile);
    }
    Ok(())
}

fn candidate_nodes(
    candidate_bin_dir: &Path,
    canonical_script: &Path,
    search_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let mut nodes = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_node = |path: PathBuf| {
        if is_executable_file(&path)
            && let Ok(canonical) = std::fs::canonicalize(&path)
            && canonical.is_file()
            && seen.insert(canonical.clone())
        {
            nodes.push(canonical);
        }
    };
    // 1. Prefer `node` installed inside the resolved script's own prefix,
    //    stopping before broad system directories such as `/` or `/usr`.
    for ancestor in canonical_script.ancestors().skip(1) {
        if is_broad_system_dir(ancestor) {
            break;
        }
        push_node(ancestor.join("bin/node"));
    }
    // 2. Try `node` beside the launcher itself.
    push_node(candidate_bin_dir.join("node"));
    // 3. Fall back to any `node` on the search path.
    for dir in search_dirs {
        push_node(dir.join("node"));
    }
    nodes
}

fn safe_native_root(
    executable: &Path,
    home: Option<&Path>,
    shared_user_dirs: &[PathBuf],
    state_root: &Path,
    profile: Option<&Path>,
) -> Result<PathBuf, RootProblem> {
    let parent = executable.parent().ok_or(RootProblem::FilesystemRoot)?;
    if parent.file_name().is_some_and(|name| name == "bin")
        && let Some(prefix) = parent.parent()
        && check_root(prefix, home, shared_user_dirs, state_root, profile).is_ok()
    {
        return Ok(prefix.to_path_buf());
    }
    check_root(parent, home, shared_user_dirs, state_root, profile)?;
    Ok(parent.to_path_buf())
}

fn path_string(path: &Path) -> Option<String> {
    path.to_str().map(str::to_owned)
}

#[cfg(test)]
pub(crate) fn detect_in(
    kind: CodingBackend,
    agent: Option<&str>,
    search_dirs: &[PathBuf],
    home: Option<&Path>,
    state_root: &Path,
) -> DetectedCodingAgent {
    detect_in_with_shared(kind, agent, search_dirs, home, &[], state_root)
}

pub(crate) fn detect_in_with_shared(
    kind: CodingBackend,
    agent: Option<&str>,
    search_dirs: &[PathBuf],
    home: Option<&Path>,
    shared_user_dirs: &[PathBuf],
    state_root: &Path,
) -> DetectedCodingAgent {
    let programs = target_programs(kind, agent);
    if programs.is_empty() {
        return DetectedCodingAgent::default();
    }
    let canon_home = home.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
    let canon_shared: Vec<PathBuf> = shared_user_dirs
        .iter()
        .map(|d| std::fs::canonicalize(d).unwrap_or_else(|_| d.clone()))
        .collect();
    let canon_state =
        std::fs::canonicalize(state_root).unwrap_or_else(|_| state_root.to_path_buf());
    let canon_profile = (kind == CodingBackend::Acp)
        .then_some(agent)
        .flatten()
        .map(|id| {
            let profile = super::acp_profile(&canon_state, id);
            std::fs::canonicalize(&profile).unwrap_or(profile)
        });

    let mut fallback_note: Option<String> = None;

    for program in &programs {
        for dir in search_dirs {
            let candidate = dir.join(program);
            if !is_executable_file(&candidate) {
                continue;
            }
            let Ok(canonical) = std::fs::canonicalize(&candidate) else {
                continue;
            };
            if !canonical.is_file() {
                continue;
            }
            if is_node_script(&canonical) {
                if kind == CodingBackend::Codex {
                    fallback_note.get_or_insert_with(|| {
                        format!(
                            "Found {}, which is a Node script; Codex requires a native binary.",
                            canonical.display()
                        )
                    });
                    continue;
                }
                let nodes = candidate_nodes(dir, &canonical, search_dirs);
                if nodes.is_empty() {
                    fallback_note.get_or_insert_with(|| {
                        format!(
                            "Found {}, but no `node` binary was found beside it.",
                            canonical.display()
                        )
                    });
                    continue;
                }
                for node in nodes {
                    let Some(root) = common_ancestor(&node, &canonical) else {
                        fallback_note
                            .get_or_insert_with(|| RootProblem::FilesystemRoot.explain(&canonical));
                        continue;
                    };
                    if let Err(problem) = check_root(
                        &root,
                        canon_home.as_deref(),
                        &canon_shared,
                        &canon_state,
                        canon_profile.as_deref(),
                    ) {
                        fallback_note.get_or_insert_with(|| problem.explain(&canonical));
                        continue;
                    }
                    if let (Some(exec), Some(root_str), Some(script_str)) = (
                        path_string(&node),
                        path_string(&root),
                        path_string(&canonical),
                    ) {
                        return DetectedCodingAgent {
                            executable: Some(exec),
                            runtime_root: Some(root_str),
                            adapter_script: Some(script_str),
                            note: None,
                        };
                    }
                }
            } else {
                if kind == CodingBackend::ClaudeAgent {
                    fallback_note.get_or_insert_with(|| {
                        format!(
                            "Found {}, but Claude Agent needs a Node runtime and JavaScript ACP adapter.",
                            canonical.display()
                        )
                    });
                    continue;
                }
                match safe_native_root(
                    &canonical,
                    canon_home.as_deref(),
                    &canon_shared,
                    &canon_state,
                    canon_profile.as_deref(),
                ) {
                    Ok(root) => {
                        if let (Some(exec), Some(root_str)) =
                            (path_string(&canonical), path_string(&root))
                        {
                            return DetectedCodingAgent {
                                executable: Some(exec),
                                runtime_root: Some(root_str),
                                adapter_script: None,
                                note: None,
                            };
                        }
                    }
                    Err(problem) => {
                        fallback_note.get_or_insert_with(|| problem.explain(&canonical));
                    }
                }
            }
        }
    }

    DetectedCodingAgent {
        note: Some(fallback_note.unwrap_or_else(|| {
            format!(
                "No {} installation was found on the gateway host.",
                target_label(kind, agent)
            )
        })),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::validate_config;
    use a206_core::{ACP_AGENT_PRESETS, BackendConfig};
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[cfg(unix)]
    fn write_exec(path: &Path, content: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn detects_native_binary_inside_dedicated_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let state = home.join(".agent206");
        fs::create_dir_all(&state).unwrap();
        let prefix = dir.path().join("opt/codex");
        let bin = prefix.join("bin/codex");
        write_exec(&bin, b"\x7fELF");

        let found = detect_in(
            CodingBackend::Codex,
            None,
            &[prefix.join("bin")],
            Some(&home),
            &state,
        );
        let expected_bin = fs::canonicalize(&bin).unwrap();
        let expected_root = fs::canonicalize(&prefix).unwrap();
        assert_eq!(
            found.executable.as_deref(),
            Some(expected_bin.to_str().unwrap())
        );
        assert_eq!(
            found.runtime_root.as_deref(),
            Some(expected_root.to_str().unwrap())
        );
        assert_eq!(found.adapter_script, None);
        assert_eq!(found.note, None);
        let config = BackendConfig {
            kind: CodingBackend::Codex,
            executable: found.executable.unwrap(),
            runtime_root: found.runtime_root.unwrap(),
            adapter_script: found.adapter_script,
            program_directories: false,
            agent: None,
        };
        assert!(validate_config(&config).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn detects_npm_shim_and_unwraps_to_node_and_script_in_same_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let state = home.join(".agent206");
        fs::create_dir_all(&state).unwrap();
        let prefix = dir.path().join("opt/nvm/v22");
        let node = prefix.join("bin/node");
        let entry = prefix.join("lib/node_modules/@google/gemini-cli/dist/index.js");
        let shim = prefix.join("bin/gemini");
        write_exec(&node, b"\x7fELF");
        write_exec(&entry, b"#!/usr/bin/env node\nconsole.log('hi');\n");
        symlink(
            "../lib/node_modules/@google/gemini-cli/dist/index.js",
            &shim,
        )
        .unwrap();

        let found = detect_in(
            CodingBackend::Acp,
            Some("gemini"),
            &[prefix.join("bin")],
            Some(&home),
            &state,
        );
        let expected_node = fs::canonicalize(&node).unwrap();
        let expected_root = fs::canonicalize(&prefix).unwrap();
        let expected_entry = fs::canonicalize(&entry).unwrap();
        assert_eq!(
            found.executable.as_deref(),
            Some(expected_node.to_str().unwrap())
        );
        assert_eq!(
            found.runtime_root.as_deref(),
            Some(expected_root.to_str().unwrap())
        );
        assert_eq!(
            found.adapter_script.as_deref(),
            Some(expected_entry.to_str().unwrap())
        );
        let preset = ACP_AGENT_PRESETS.iter().find(|p| p.id == "gemini").unwrap();
        let config = BackendConfig {
            kind: CodingBackend::Acp,
            executable: found.executable.unwrap(),
            runtime_root: found.runtime_root.unwrap(),
            adapter_script: found.adapter_script,
            program_directories: false,
            agent: Some(preset.agent()),
        };
        assert!(validate_config(&config).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_installation_whose_root_exposes_home_directory() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let state = home.join(".agent206");
        fs::create_dir_all(&state).unwrap();
        let bin = home.join("agy");
        write_exec(&bin, b"\x7fELF");

        let found = detect_in(
            CodingBackend::Acp,
            Some("antigravity"),
            std::slice::from_ref(&home),
            Some(&home),
            &state,
        );
        assert_eq!(found.executable, None);
        assert_eq!(found.runtime_root, None);
        assert!(
            found
                .note
                .as_deref()
                .is_some_and(|n| n.contains("home directory")),
            "{found:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn reports_note_when_agent_is_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let state = home.join(".agent206");
        fs::create_dir_all(&state).unwrap();

        let found = detect_in(CodingBackend::Codex, None, &[], Some(&home), &state);
        assert_eq!(found.executable, None);
        assert_eq!(found.runtime_root, None);
        assert!(found.note.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn native_binary_in_dot_local_bin_does_not_expose_dot_local_share() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let state = home.join(".agent206");
        let local_bin = home.join(".local/bin");
        let local_share = home.join(".local/share");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&local_share).unwrap();
        let bin = local_bin.join("agy");
        write_exec(&bin, b"\x7fELF");

        let found = detect_in(
            CodingBackend::Acp,
            Some("antigravity"),
            std::slice::from_ref(&local_bin),
            Some(&home),
            &state,
        );
        let expected_bin = fs::canonicalize(&bin).unwrap();
        let expected_root = fs::canonicalize(&local_bin).unwrap();
        assert_eq!(
            found.executable.as_deref(),
            Some(expected_bin.to_str().unwrap())
        );
        assert_eq!(
            found.runtime_root.as_deref(),
            Some(expected_root.to_str().unwrap()),
            "must stay scoped to ~/.local/bin instead of exposing ~/.local/share"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_npm_agent_tries_prefix_node_when_sibling_node_is_unrelated() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let state = home.join(".agent206");
        let local_bin = home.join(".local/bin");
        fs::create_dir_all(&state).unwrap();
        // An unrelated node sits beside the symlink in ~/.local/bin.
        write_exec(&local_bin.join("node"), b"\x7fELF");

        // The real Gemini installation lives in its own prefix with its own node.
        let prefix = dir.path().join("opt/gemini");
        let prefix_node = prefix.join("bin/node");
        let entry = prefix.join("lib/node_modules/@google/gemini-cli/dist/index.js");
        write_exec(&prefix_node, b"\x7fELF");
        write_exec(&entry, b"#!/usr/bin/env node\nconsole.log('ok');\n");
        symlink(&entry, local_bin.join("gemini")).unwrap();

        let found = detect_in(
            CodingBackend::Acp,
            Some("gemini"),
            std::slice::from_ref(&local_bin),
            Some(&home),
            &state,
        );
        let expected_node = fs::canonicalize(&prefix_node).unwrap();
        let expected_root = fs::canonicalize(&prefix).unwrap();
        let expected_entry = fs::canonicalize(&entry).unwrap();
        assert_eq!(
            found.executable.as_deref(),
            Some(expected_node.to_str().unwrap())
        );
        assert_eq!(
            found.runtime_root.as_deref(),
            Some(expected_root.to_str().unwrap())
        );
        assert_eq!(
            found.adapter_script.as_deref(),
            Some(expected_entry.to_str().unwrap())
        );
    }

    #[cfg(unix)]
    #[test]
    fn versioned_node_bins_orders_semver_numerically() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("versions");
        for ver in ["v22.9.0", "v22.10.0", "v20.18.1", "v24.0.0"] {
            fs::create_dir_all(root.join(ver).join("bin")).unwrap();
        }
        let ordered = versioned_node_bins(&root, "bin");
        let names: Vec<&str> = ordered
            .iter()
            .map(|p| p.parent().unwrap().file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(names, vec!["v24.0.0", "v22.10.0", "v22.9.0", "v20.18.1"]);
    }

    #[cfg(unix)]
    #[test]
    fn default_search_dirs_includes_xdg_fnm_node_versions() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let xdg_fnm_bin = home.join(".local/share/fnm/node-versions/v22.10.0/installation/bin");
        fs::create_dir_all(&xdg_fnm_bin).unwrap();

        let dirs = search_dirs_for(Some(&home), None, None, None, None);
        assert!(
            dirs.contains(&xdg_fnm_bin),
            "expected {xdg_fnm_bin:?} in {dirs:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_common_root_at_custom_xdg_data_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let state = home.join(".agent206");
        fs::create_dir_all(&state).unwrap();
        let xdg_data = dir.path().join("xdg-data");
        let node = xdg_data.join("node-runtime/bin/node");
        let entry = xdg_data.join("npm-global/lib/node_modules/@google/gemini-cli/dist/index.js");
        let bin_dir = xdg_data.join("npm-global/bin");
        write_exec(&node, b"\x7fELF");
        write_exec(&entry, b"#!/usr/bin/env node\n");
        fs::create_dir_all(&bin_dir).unwrap();
        symlink(&entry, bin_dir.join("gemini")).unwrap();

        let found = detect_in_with_shared(
            CodingBackend::Acp,
            Some("gemini"),
            &[bin_dir, xdg_data.join("node-runtime/bin")],
            Some(&home),
            std::slice::from_ref(&xdg_data),
            &state,
        );
        assert_eq!(found.executable, None);
        assert_eq!(found.runtime_root, None);
        assert!(
            found
                .note
                .as_deref()
                .is_some_and(|n| n.contains("unrelated user application data")),
            "{found:?}"
        );
    }

    #[test]
    fn check_root_refuses_broad_system_ancestors_like_usr() {
        let home = PathBuf::from("/home/example");
        let state = PathBuf::from("/home/example/.agent206");
        for broad in ["/", "/usr", "/opt"] {
            assert!(
                check_root(Path::new(broad), Some(&home), &[], &state, None).is_err(),
                "{broad} must not be accepted as a runtime root"
            );
        }
        assert!(check_root(Path::new("/usr/local"), Some(&home), &[], &state, None).is_ok());
        assert!(check_root(Path::new("/opt/gemini"), Some(&home), &[], &state, None).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn path_discovered_dot_local_bin_agy_works_for_direct_and_symlinked_installs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let state = home.join(".agent206");
        let local_bin = home.join(".local/bin");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&local_bin).unwrap();
        let path_env = std::env::join_paths([&local_bin]).unwrap();
        let search = search_dirs_for(Some(&home), Some(&path_env), None, None, None);

        // 1. Direct binary in ~/.local/bin/agy found via $PATH.
        let direct = local_bin.join("agy");
        write_exec(&direct, b"\x7fELF");
        let found_direct = detect_in(
            CodingBackend::Acp,
            Some("antigravity"),
            &search,
            Some(&home),
            &state,
        );
        let preset = ACP_AGENT_PRESETS
            .iter()
            .find(|p| p.id == "antigravity")
            .unwrap();
        assert_eq!(
            found_direct.executable.as_deref(),
            Some(fs::canonicalize(&direct).unwrap().to_str().unwrap())
        );
        assert_eq!(
            found_direct.runtime_root.as_deref(),
            Some(fs::canonicalize(&local_bin).unwrap().to_str().unwrap())
        );
        let direct_cfg = BackendConfig {
            kind: CodingBackend::Acp,
            executable: found_direct.executable.unwrap(),
            runtime_root: found_direct.runtime_root.unwrap(),
            adapter_script: found_direct.adapter_script,
            program_directories: false,
            agent: Some(preset.agent()),
        };
        assert!(crate::backends::validate_installed_paths(&direct_cfg, &state).is_ok());

        // 2. Symlink ~/.local/bin/agy -> /opt/antigravity/bin/agy found via $PATH.
        fs::remove_file(&direct).unwrap();
        let opt_root = dir.path().join("opt/antigravity");
        let opt_agy = opt_root.join("bin/agy");
        write_exec(&opt_agy, b"\x7fELF");
        symlink(&opt_agy, &direct).unwrap();
        let found_link = detect_in(
            CodingBackend::Acp,
            Some("antigravity"),
            &search,
            Some(&home),
            &state,
        );
        assert_eq!(
            found_link.executable.as_deref(),
            Some(fs::canonicalize(&opt_agy).unwrap().to_str().unwrap())
        );
        assert_eq!(
            found_link.runtime_root.as_deref(),
            Some(fs::canonicalize(&opt_root).unwrap().to_str().unwrap())
        );
        let link_cfg = BackendConfig {
            kind: CodingBackend::Acp,
            executable: found_link.executable.unwrap(),
            runtime_root: found_link.runtime_root.unwrap(),
            adapter_script: found_link.adapter_script,
            program_directories: false,
            agent: Some(preset.agent()),
        };
        assert!(crate::backends::validate_installed_paths(&link_cfg, &state).is_ok());
    }
}
