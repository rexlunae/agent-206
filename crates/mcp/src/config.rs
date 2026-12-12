//! Static validation of user-authored MCP server entries.
use crate::{McpError, SERVER_CAPABILITIES};
use a206_core::{Capability, McpHttp, McpServerConfig};
use std::{collections::BTreeSet, path::Path};

/// Longest per-call timeout a server entry may request, in seconds.
pub const MAX_TIMEOUT_SECONDS: u64 = 1800;

/// Variables the sandbox sets for every server; an entry cannot replace them,
/// so a server's home and temporary directory stay inside its private scratch.
pub const RESERVED_ENV: [&str; 5] = ["HOME", "TMPDIR", "PATH", "LANG", "NO_COLOR"];

/// Check every entry, and that names are unique. Paths are checked again,
/// against the filesystem, when a server starts.
pub fn validate(servers: &[McpServerConfig]) -> Result<(), McpError> {
    let mut names = BTreeSet::new();
    for server in servers {
        validate_one(server)?;
        if !names.insert(server.name.as_str()) {
            return Err(McpError::DuplicateName);
        }
    }
    Ok(())
}

fn validate_one(server: &McpServerConfig) -> Result<(), McpError> {
    if !valid_name(&server.name) {
        return Err(McpError::Name);
    }
    if let Some(http) = &server.http {
        return validate_remote(server, http);
    }
    if !Path::new(&server.executable).is_absolute()
        || !Path::new(&server.runtime_root).is_absolute()
    {
        return Err(McpError::RelativePath);
    }
    let texts = [&server.executable, &server.runtime_root]
        .into_iter()
        .chain(&server.args)
        .chain(server.env.keys())
        .chain(server.env.values());
    for text in texts {
        if text.contains('\0') {
            return Err(McpError::Nul);
        }
    }
    if server
        .env
        .keys()
        .any(|key| key.is_empty() || key.contains('='))
    {
        return Err(McpError::Environment);
    }
    if let Some(key) = server
        .env
        .keys()
        .find(|key| RESERVED_ENV.contains(&key.as_str()))
    {
        return Err(McpError::ReservedEnvironment { key: key.clone() });
    }
    if let Some(&capability) = server
        .capabilities
        .iter()
        .find(|c| !SERVER_CAPABILITIES.contains(c))
    {
        return Err(McpError::Capability { capability });
    }
    let reads = server.capabilities.contains(&Capability::ReadWorkspace);
    if server.capabilities.contains(&Capability::WriteWorkspace) && !reads {
        return Err(McpError::WriteWithoutRead);
    }
    match (reads, server.project) {
        (true, None) => return Err(McpError::ProjectRequired),
        (false, Some(_)) => return Err(McpError::ProjectUnused),
        _ => {}
    }
    timeout(server)
}

fn timeout(server: &McpServerConfig) -> Result<(), McpError> {
    if server
        .timeout_seconds
        .is_some_and(|t| t == 0 || t > MAX_TIMEOUT_SECONDS)
    {
        return Err(McpError::TimeoutRange {
            max: MAX_TIMEOUT_SECONDS,
        });
    }
    Ok(())
}

/// A remote server is its URL, credential, policies and timeout: nothing
/// that would start or confine a program, and only network authority.
fn validate_remote(server: &McpServerConfig, http: &McpHttp) -> Result<(), McpError> {
    if !server.executable.is_empty()
        || !server.runtime_root.is_empty()
        || !server.args.is_empty()
        || !server.env.is_empty()
        || server.project.is_some()
        || server.program_directories
    {
        return Err(McpError::RemoteFields);
    }
    if server.capabilities != BTreeSet::from([Capability::Network]) {
        return Err(McpError::RemoteCapabilities);
    }
    if !remote_url(&http.url) {
        return Err(McpError::RemoteUrl);
    }
    if http.credential.as_deref().is_some_and(|name| {
        !(1..=256).contains(&name.chars().count()) || name.chars().any(char::is_control)
    }) {
        return Err(McpError::CredentialName);
    }
    timeout(server)
}

/// HTTPS, or plain HTTP only to this machine, with no credentials in the
/// URL: the vault broker sends to nothing else.
fn remote_url(url: &str) -> bool {
    let Ok(url) = url::Url::parse(url) else {
        return false;
    };
    let loopback = matches!(
        url.host(),
        Some(url::Host::Domain("localhost"))
            | Some(url::Host::Ipv4(std::net::Ipv4Addr::LOCALHOST))
            | Some(url::Host::Ipv6(std::net::Ipv6Addr::LOCALHOST))
    );
    url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (url.scheme() == "https" || (url.scheme() == "http" && loopback))
}

/// Lowercase ASCII letters and digits, separated by single hyphens. Names never
/// contain `_`, so `mcp__<server>__<tool>` style identifiers stay unambiguous.
fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{Id, ToolPolicy};
    fn server(name: &str) -> McpServerConfig {
        McpServerConfig {
            name: name.into(),
            enabled: true,
            executable: "/opt/server/bin/server".into(),
            runtime_root: "/opt/server".into(),
            http: None,
            args: vec![],
            env: Default::default(),
            capabilities: Default::default(),
            project: None,
            default_policy: ToolPolicy::Ask,
            tools: Default::default(),
            timeout_seconds: None,
            program_directories: false,
        }
    }
    fn remote(url: &str) -> McpServerConfig {
        McpServerConfig {
            executable: String::new(),
            runtime_root: String::new(),
            http: Some(McpHttp {
                url: url.into(),
                credential: Some(uuid::Uuid::new_v4().to_string()),
            }),
            capabilities: [Capability::Network].into(),
            ..server("remote")
        }
    }
    #[test]
    fn a_remote_server_is_a_url_with_network_authority_only() {
        let host = uuid::Uuid::new_v4().simple().to_string();
        for url in [
            format!("https://{host}.example/mcp"),
            "http://127.0.0.1:8080/mcp".to_owned(),
            "http://localhost/mcp".to_owned(),
            "http://[::1]/mcp".to_owned(),
        ] {
            validate(&[remote(&url)]).unwrap_or_else(|e| panic!("{url}: {e}"));
        }
        let mut anonymous = remote(&format!("https://{host}.example/mcp"));
        anonymous.http.as_mut().unwrap().credential = None;
        validate(&[anonymous]).unwrap();
        for url in [
            format!("http://{host}.example/mcp"),
            format!("https://user:pass@{host}.example/mcp"),
            format!("https://{host}.example/mcp#part"),
            format!("ftp://{host}.example/mcp"),
            "not a url".to_owned(),
        ] {
            assert!(
                matches!(validate(&[remote(&url)]), Err(McpError::RemoteUrl)),
                "{url}"
            );
        }
        let url = format!("https://{host}.example/mcp");
        let fields: [fn(&mut McpServerConfig); 6] = [
            |e| e.executable = "/opt/x".into(),
            |e| e.runtime_root = "/opt".into(),
            |e| e.args = vec!["--x".into()],
            |e| _ = e.env.insert("A".into(), "b".into()),
            |e| e.project = Some(Id::new_v4()),
            |e| e.program_directories = true,
        ];
        for set in fields {
            let mut entry = remote(&url);
            set(&mut entry);
            assert!(matches!(validate(&[entry]), Err(McpError::RemoteFields)));
        }
        for capabilities in [
            vec![],
            vec![Capability::Network, Capability::Execute],
            vec![Capability::ReadWorkspace],
        ] {
            let mut entry = remote(&url);
            entry.capabilities = capabilities.into_iter().collect();
            assert!(matches!(
                validate(&[entry]),
                Err(McpError::RemoteCapabilities)
            ));
        }
        for name in [String::new(), "a\nb".into(), "x".repeat(257)] {
            let mut entry = remote(&url);
            entry.http.as_mut().unwrap().credential = Some(name);
            assert!(matches!(validate(&[entry]), Err(McpError::CredentialName)));
        }
        let mut entry = remote(&url);
        entry.timeout_seconds = Some(0);
        assert!(matches!(
            validate(&[entry]),
            Err(McpError::TimeoutRange { .. })
        ));
    }
    #[test]
    fn accepts_a_minimal_entry() {
        validate(&[server("files-2")]).unwrap();
    }
    #[test]
    fn rejects_ambiguous_or_unsafe_names() {
        for name in [
            "",
            "-a",
            "a-",
            "a--b",
            "A",
            "a_b",
            "a/b",
            "..",
            &"a".repeat(33),
        ] {
            assert!(
                matches!(validate(&[server(name)]), Err(McpError::Name)),
                "{name:?}"
            );
        }
        assert!(matches!(
            validate(&[server("a"), server("a")]),
            Err(McpError::DuplicateName)
        ));
    }
    #[test]
    fn rejects_authority_mcp_servers_cannot_hold() {
        let mut entry = server("a");
        entry.capabilities = [Capability::UseSecret].into();
        assert!(matches!(
            validate(&[entry]),
            Err(McpError::Capability {
                capability: Capability::UseSecret
            })
        ));
    }
    #[test]
    fn workspace_access_is_bound_to_exactly_one_project() {
        let mut entry = server("a");
        entry.capabilities = [Capability::WriteWorkspace].into();
        assert!(matches!(
            validate(std::slice::from_ref(&entry)),
            Err(McpError::WriteWithoutRead)
        ));
        entry.capabilities.insert(Capability::ReadWorkspace);
        assert!(matches!(
            validate(std::slice::from_ref(&entry)),
            Err(McpError::ProjectRequired)
        ));
        entry.project = Some(Id::new_v4());
        validate(std::slice::from_ref(&entry)).unwrap();
        entry.capabilities.clear();
        assert!(matches!(validate(&[entry]), Err(McpError::ProjectUnused)));
    }
    #[test]
    fn rejects_relative_paths_nul_and_bad_environment() {
        let mut entry = server("a");
        entry.executable = "server".into();
        assert!(matches!(validate(&[entry]), Err(McpError::RelativePath)));
        let mut entry = server("a");
        entry.args.push("a\0b".into());
        assert!(matches!(validate(&[entry]), Err(McpError::Nul)));
        let mut entry = server("a");
        entry.env.insert("A=B".into(), "c".into());
        assert!(matches!(validate(&[entry]), Err(McpError::Environment)));
        for key in RESERVED_ENV {
            let mut entry = server("a");
            entry.env.insert(key.into(), "/".into());
            assert!(
                matches!(validate(&[entry]), Err(McpError::ReservedEnvironment { key: k }) if k == key),
                "{key}"
            );
        }
        let mut entry = server("a");
        entry.timeout_seconds = Some(0);
        assert!(matches!(
            validate(&[entry]),
            Err(McpError::TimeoutRange { .. })
        ));
    }
}
