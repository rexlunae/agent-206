//! Probe the gateway host for an installed coding agent and derive
//! sandbox-safe `executable`, `runtime_root`, and `adapter_script` paths.
use a206_core::{AcpAgentPreset, CodingBackend, DetectedCodingAgent};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Probe the gateway host for `kind` (and optional ACP preset/program `agent`).
pub fn detect(kind: CodingBackend, agent: Option<&str>, state_root: &Path) -> DetectedCodingAgent {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let search_dirs = default_search_dirs(home.as_deref());
    detect_in(kind, agent, &search_dirs, home.as_deref(), state_root)
}

fn default_search_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push = |dir: PathBuf| {
        if !dir.as_os_str().is_empty() && seen.insert(dir.clone()) {
            dirs.push(dir);
        }
    };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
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
            ".claude/local",
        ] {
            push(home.join(rel));
        }
        // Prefer the newest managed Node versions first so npm-installed
        // agents and their sibling `node` share one dedicated prefix.
        for bin in versioned_node_bins(&home.join(".nvm/versions/node"), "bin") {
            push(bin);
        }
        for bin in versioned_node_bins(&home.join(".fnm/node-versions"), "installation/bin") {
            push(bin);
        }
    }
    for system in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        push(PathBuf::from(system));
    }
    dirs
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
    versions.sort();
    versions.reverse();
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

enum RootProblem {
    HomeDirectory,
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
    state_root: &Path,
    profile: Option<&Path>,
) -> Result<(), RootProblem> {
    if is_root_dir(root) {
        return Err(RootProblem::FilesystemRoot);
    }
    if home.is_some_and(|home| home.starts_with(root)) {
        return Err(RootProblem::HomeDirectory);
    }
    if state_root.starts_with(root) || root.starts_with(state_root) {
        return Err(RootProblem::AppState);
    }
    if profile.is_some_and(|profile| profile.starts_with(root) || root.starts_with(profile)) {
        return Err(RootProblem::Profile);
    }
    Ok(())
}

fn find_node(
    candidate_bin_dir: &Path,
    canonical_script: &Path,
    search_dirs: &[PathBuf],
) -> Option<PathBuf> {
    // 1. Prefer `node` right beside the launcher (nvm, volta, dedicated prefix).
    let sibling = candidate_bin_dir.join("node");
    if is_executable_file(&sibling)
        && let Ok(canonical) = std::fs::canonicalize(&sibling)
        && canonical.is_file()
    {
        return Some(canonical);
    }
    // 2. Walk up from `.../lib/node_modules/...` to `<prefix>/bin/node`.
    for ancestor in canonical_script.ancestors().skip(1) {
        let node = ancestor.join("bin/node");
        if is_executable_file(&node)
            && let Ok(canonical) = std::fs::canonicalize(&node)
            && canonical.is_file()
        {
            return Some(canonical);
        }
    }
    // 3. Fall back to `node` on the search path.
    for dir in search_dirs {
        let node = dir.join("node");
        if is_executable_file(&node)
            && let Ok(canonical) = std::fs::canonicalize(&node)
            && canonical.is_file()
        {
            return Some(canonical);
        }
    }
    None
}

fn safe_native_root(
    executable: &Path,
    home: Option<&Path>,
    state_root: &Path,
    profile: Option<&Path>,
) -> Result<PathBuf, RootProblem> {
    let parent = executable.parent().ok_or(RootProblem::FilesystemRoot)?;
    if parent.file_name().is_some_and(|name| name == "bin")
        && let Some(prefix) = parent.parent()
        && !is_root_dir(prefix)
        && prefix != Path::new("/usr")
        && check_root(prefix, home, state_root, profile).is_ok()
    {
        return Ok(prefix.to_path_buf());
    }
    check_root(parent, home, state_root, profile)?;
    Ok(parent.to_path_buf())
}

fn path_string(path: &Path) -> Option<String> {
    path.to_str().map(str::to_owned)
}

pub(crate) fn detect_in(
    kind: CodingBackend,
    agent: Option<&str>,
    search_dirs: &[PathBuf],
    home: Option<&Path>,
    state_root: &Path,
) -> DetectedCodingAgent {
    let programs = target_programs(kind, agent);
    if programs.is_empty() {
        return DetectedCodingAgent::default();
    }
    let canon_home = home.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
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
                let Some(node) = find_node(dir, &canonical, search_dirs) else {
                    fallback_note.get_or_insert_with(|| {
                        format!(
                            "Found {}, but no `node` binary was found beside it.",
                            canonical.display()
                        )
                    });
                    continue;
                };
                let Some(root) = common_ancestor(&node, &canonical) else {
                    fallback_note
                        .get_or_insert_with(|| RootProblem::FilesystemRoot.explain(&canonical));
                    continue;
                };
                if let Err(problem) = check_root(
                    &root,
                    canon_home.as_deref(),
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
}
