//! Policy and host calls, exercised without a worker process. The end-to-end
//! path through the real worker is covered by the app's smoke test.
use super::*;

mod browser;
mod fetch;
mod git;
mod git_branch;
mod git_commit;
mod git_stage;
mod git_switch;
mod git_tag;
mod patch;
use a206_extensions::abi::{EntryKind, SearchMatch};

fn store() -> (tempfile::TempDir, Arc<Mutex<Store>>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).unwrap();
    (dir, Arc::new(Mutex::new(store)))
}
/// Host calls for a freshly installed, enabled extension with no grants.
fn host_calls(
    store: &Arc<Mutex<Store>>,
    workspace: Option<PathBuf>,
    effective: &[Capability],
) -> HostCalls {
    let id = uuid::Uuid::new_v4().to_string();
    let mut plugin = workspace_extension().summary(true, &BTreeSet::new());
    plugin.id = id.clone();
    store.lock().unwrap().state.plugins.push(plugin);
    calls_for(&id, store, workspace, effective)
}
/// Host calls for the bundled workspace extension, with the same grant
/// stored for it as the invocation's effective set.
fn workspace_calls(
    store: &Arc<Mutex<Store>>,
    workspace: Option<PathBuf>,
    effective: &[Capability],
) -> HostCalls {
    let id = workspace_extension().id;
    grant(store, &id, effective);
    calls_for(&id, store, workspace, effective)
}
fn calls_for(
    id: &str,
    store: &Arc<Mutex<Store>>,
    workspace: Option<PathBuf>,
    effective: &[Capability],
) -> HostCalls {
    let browser = Arc::new(super::browser::BrowserManager::new(
        &store.lock().unwrap().root,
    ));
    HostCalls {
        skills_root: store.lock().unwrap().root.join("skills"),
        project_skills: None,
        folders: None,
        folder: None,
        extension: id.into(),
        effective: effective.iter().copied().collect(),
        declared: effective.iter().copied().collect(),
        current: None,
        workspace,
        store: Arc::clone(store),
        hosts: Vec::new(),
        net: Arc::new(crate::network::Internet),
        searcher: None,
        browser,
        use_for: None,
        // Tests never read the machine's own git configuration.
        user_git: || Ok(super::git_commit::UserGit::default()),
        deadline: tokio::time::Instant::now() + TIMEOUT,
        write_reserve: GIT_WRITE_RESERVE,
        source: PluginSource::Bundled,
        logs: 0,
        last_failure: None,
        last_report: None,
        pending_report: None,
    }
}
fn code(reply: HostReply) -> Option<HostErrorCode> {
    match reply {
        HostReply::Failed(failure) => Some(failure.code),
        _ => None,
    }
}
fn read(path: &str) -> HostRequest {
    HostRequest::ReadFile { path: path.into() }
}

#[tokio::test]
async fn host_calls_stop_once_the_package_is_replaced() {
    let (_dir, store) = store();
    let digest = || PluginSource::Installed {
        digest: uuid::Uuid::new_v4().simple().to_string(),
    };
    let running = digest();
    let mut calls = host_calls(&store, None, &[]);
    calls.source = running.clone();
    let get = || HostRequest::StateGet { key: "k".into() };
    let set = |source: PluginSource| {
        let mut store = store.lock().unwrap();
        let plugin = store.state.plugins.last_mut().unwrap();
        plugin.source = source;
    };
    set(running.clone());
    assert_eq!(calls.handle(get()).await, HostReply::State(None));
    // An update recorded while the old module runs ends its authority, even
    // once the extension is enabled again.
    set(digest());
    assert_eq!(code(calls.handle(get()).await), Some(HostErrorCode::Denied));
}

#[tokio::test]
async fn workspace_calls_need_the_effective_grant() {
    let (dir, store) = store();
    let body = uuid::Uuid::new_v4().to_string();
    std::fs::write(dir.path().join("note.txt"), &body).unwrap();
    let mut denied = host_calls(&store, Some(dir.path().into()), &[]);
    assert_eq!(
        code(denied.handle(read("note.txt")).await),
        Some(HostErrorCode::Denied)
    );
    // The gateway, not the guest, records why the call failed.
    assert_eq!(
        denied.last_failure.map(|f| f.code),
        Some(HostErrorCode::Denied)
    );
    let mut granted = workspace_calls(
        &store,
        Some(dir.path().into()),
        &[Capability::ReadWorkspace],
    );
    assert_eq!(
        granted.handle(read("note.txt")).await,
        HostReply::File(body.into_bytes().into())
    );
    let mut no_workspace = workspace_calls(&store, None, &[Capability::ReadWorkspace]);
    assert_eq!(
        code(no_workspace.handle(read("note.txt")).await),
        Some(HostErrorCode::NoWorkspace)
    );
}

#[tokio::test]
async fn workspace_calls_stay_inside_the_root() {
    let (dir, store) = store();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(dir.path().join("outside.txt"), "secret").unwrap();
    std::fs::write(root.join("big.bin"), vec![0; MAX_FILE as usize + 1]).unwrap();
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::ReadWorkspace]);
    let outside = dir.path().join("outside.txt");
    // A relative escape is invalid; an absolute path outside the project
    // and every granted folder is refused (FILE-040).
    for (path, expected) in [
        ("../outside.txt", HostErrorCode::Invalid),
        (outside.to_str().unwrap(), HostErrorCode::Denied),
    ] {
        assert_eq!(
            code(host.handle(read(path)).await),
            Some(expected),
            "{path}"
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        assert_eq!(
            code(host.handle(read("link")).await),
            Some(HostErrorCode::Invalid)
        );
    }
    assert_eq!(
        code(host.handle(read("big.bin")).await),
        Some(HostErrorCode::TooLarge)
    );
    assert_eq!(
        code(host.handle(read("sub")).await),
        Some(HostErrorCode::Invalid)
    );
    assert_eq!(
        code(host.handle(read("missing")).await),
        Some(HostErrorCode::NotFound)
    );
    let HostReply::Directory(mut entries) = host
        .handle(HostRequest::ListDirectory { path: ".".into() })
        .await
    else {
        panic!("listing failed");
    };
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let kinds: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.kind)).collect();
    assert!(kinds.contains(&("sub", EntryKind::Directory)));
    assert!(kinds.contains(&("big.bin", EntryKind::File)));
    assert_eq!(
        code(
            host.handle(HostRequest::ListDirectory { path: "..".into() })
                .await
        ),
        Some(HostErrorCode::Invalid)
    );
}

/// A call in a granted folder uses no more than the invoked tool declares,
/// and the folder is opened without following links (FILE-040, FILE-041).
#[tokio::test]
async fn granted_folders_keep_to_the_tool_and_to_the_folder_granted() {
    let (dir, store) = store();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let granted = base.join("granted");
    let elsewhere = base.join("elsewhere");
    for folder in [&granted, &elsewhere] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(granted.join("a.txt"), "inside").unwrap();
    std::fs::write(elsewhere.join("a.txt"), "secret").unwrap();
    let thread = a206_core::Thread::new("t".into(), a206_core::Mode::Chat);
    let id = thread.id;
    {
        let mut held = store.lock().unwrap();
        held.state.threads.push(thread);
        held.state
            .settings
            .folder_grants
            .push(crate::folders::for_conversation(
                id,
                granted.clone(),
                true,
                None,
                None,
                0,
            ));
    }
    let mut calls = workspace_calls(
        &store,
        None,
        &[Capability::ReadWorkspace, Capability::WriteWorkspace],
    );
    calls.declared = [Capability::ReadWorkspace].into();
    calls.folders = Some(id);
    let file = |folder: &std::path::Path, name: &str| folder.join(name).display().to_string();
    assert_eq!(
        calls.handle(read(&file(&granted, "a.txt"))).await,
        HostReply::File(b"inside".to_vec().into())
    );
    assert_eq!(
        code(
            calls
                .handle(write(&file(&granted, "b.txt"), "x", false))
                .await
        ),
        Some(HostErrorCode::Denied),
        "the tool declares only reading, though the folder allows writing"
    );
    assert!(!granted.join("b.txt").exists());
    #[cfg(unix)]
    {
        std::fs::rename(&granted, base.join("moved")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &granted).unwrap();
        assert_eq!(
            code(calls.handle(read(&file(&granted, "a.txt"))).await),
            Some(HostErrorCode::Denied),
            "a folder replaced by a link is refused"
        );
    }
}

fn write(path: &str, contents: &str, overwrite: bool) -> HostRequest {
    HostRequest::WriteFile {
        path: path.into(),
        contents: contents.as_bytes().to_vec().into(),
        overwrite,
    }
}

#[tokio::test]
async fn writes_need_the_write_grant_and_stay_inside_the_root() {
    let (dir, store) = store();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let body = uuid::Uuid::new_v4().to_string();
    let mut read_only = workspace_calls(&store, Some(root.clone()), &[Capability::ReadWorkspace]);
    assert_eq!(
        code(read_only.handle(write("new.txt", &body, false)).await),
        Some(HostErrorCode::Denied)
    );
    assert!(!root.join("new.txt").exists());

    let mut host = workspace_calls(
        &store,
        Some(root.clone()),
        &[Capability::ReadWorkspace, Capability::WriteWorkspace],
    );
    let outside = dir.path().join("outside.txt");
    for path in [
        "../outside.txt",
        outside.to_str().unwrap(),
        ".git/config",
        "sub/../../outside.txt",
        "",
    ] {
        let expected = if path.starts_with('/') {
            HostErrorCode::Denied
        } else {
            HostErrorCode::Invalid
        };
        assert_eq!(
            code(host.handle(write(path, &body, true)).await),
            Some(expected),
            "{path:?}"
        );
    }
    assert!(!outside.exists());
    assert!(!root.join(".git/config").exists());
    #[cfg(unix)]
    {
        std::fs::write(&outside, "kept").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        assert_eq!(
            code(host.handle(write("link", &body, true)).await),
            Some(HostErrorCode::Invalid)
        );
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "kept");

        // A relative link stays inside the root, so cap-std allows it; it
        // still must not lead a write into `.git`.
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::os::unix::fs::symlink(".git", root.join("repo")).unwrap();
        assert_eq!(
            code(host.handle(write("repo/config", &body, false)).await),
            Some(HostErrorCode::Invalid)
        );
        assert_eq!(
            code(
                host.handle(HostRequest::CreateDirectory {
                    path: "repo/hooks".into()
                })
                .await
            ),
            Some(HostErrorCode::Invalid)
        );
        assert!(!root.join(".git/config").exists());
        assert!(!root.join(".git/hooks").exists());
    }
    let huge = "x".repeat(MAX_FILE as usize + 1);
    assert_eq!(
        code(host.handle(write("huge.txt", &huge, false)).await),
        Some(HostErrorCode::TooLarge)
    );
}

#[tokio::test]
async fn writes_create_replace_and_edit_files() {
    let (dir, store) = store();
    let root = dir.path().to_path_buf();
    let mut host = workspace_calls(
        &store,
        Some(root.clone()),
        &[Capability::ReadWorkspace, Capability::WriteWorkspace],
    );
    let (first, second) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    assert_eq!(
        host.handle(HostRequest::CreateDirectory { path: "a/b".into() })
            .await,
        HostReply::Done
    );
    assert_eq!(
        host.handle(write("a/b/f.txt", &first, false)).await,
        HostReply::Done
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a/b/f.txt")).unwrap(),
        first
    );
    assert_eq!(
        code(host.handle(write("a/b/f.txt", &second, false)).await),
        Some(HostErrorCode::Exists)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(root.join("a/b/f.txt"), mode).unwrap();
    }
    assert_eq!(
        host.handle(write("a/b/f.txt", &second, true)).await,
        HostReply::Done
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a/b/f.txt")).unwrap(),
        second
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(root.join("a/b/f.txt"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "replacing keeps permissions");
    }
    // No temporary file is left behind.
    assert_eq!(std::fs::read_dir(root.join("a/b")).unwrap().count(), 1);
    assert_eq!(
        code(
            host.handle(HostRequest::CreateDirectory {
                path: "a/b/f.txt".into()
            })
            .await
        ),
        Some(HostErrorCode::Exists)
    );

    let edit = |old: &str, new: &str| HostRequest::EditFile {
        path: "a/b/f.txt".into(),
        old: old.into(),
        new: new.into(),
    };
    std::fs::write(
        root.join("a/b/f.txt"),
        format!("{first}\n{second}\n{second}\n"),
    )
    .unwrap();
    assert_eq!(host.handle(edit(&first, "one")).await, HostReply::Done);
    assert_eq!(
        code(host.handle(edit(&first, "again")).await),
        Some(HostErrorCode::Conflict),
        "the text is gone"
    );
    assert_eq!(
        code(host.handle(edit(&second, "two")).await),
        Some(HostErrorCode::Conflict),
        "the text is ambiguous"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a/b/f.txt")).unwrap(),
        format!("one\n{second}\n{second}\n")
    );
}

#[tokio::test]
async fn search_is_bounded_and_does_not_follow_links() {
    let (dir, store) = store();
    let root = dir.path().join("project");
    let needle = uuid::Uuid::new_v4().to_string();
    std::fs::create_dir_all(root.join("src/deep")).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(root.join("src/a.txt"), format!("x\n{needle} here\n")).unwrap();
    std::fs::write(root.join("src/deep/b.txt"), format!("{needle}\n")).unwrap();
    std::fs::write(root.join(".git/c.txt"), &needle).unwrap();
    std::fs::write(root.join("binary.bin"), [0xff, 0xfe, 0x00]).unwrap();
    // After `src/` in name order, though it is nearer the search root.
    std::fs::write(root.join("top.txt"), &needle).unwrap();
    std::fs::write(dir.path().join("outside.txt"), &needle).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path(), root.join("escape")).unwrap();
    let search = |path: &str, max_matches| HostRequest::Search {
        path: path.into(),
        query: needle.clone(),
        max_matches,
    };
    let mut denied = workspace_calls(&store, Some(root.clone()), &[]);
    assert_eq!(
        code(denied.handle(search(".", 10)).await),
        Some(HostErrorCode::Denied)
    );

    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::ReadWorkspace]);
    let HostReply::Matches(found) = host.handle(search(".", 10)).await else {
        panic!("search failed");
    };
    assert!(!found.truncated);
    assert_eq!(
        found.matches,
        vec![
            SearchMatch {
                path: "src/a.txt".into(),
                line: 2,
                text: format!("{needle} here")
            },
            SearchMatch {
                path: "src/deep/b.txt".into(),
                line: 1,
                text: needle.clone()
            },
            SearchMatch {
                path: "top.txt".into(),
                line: 1,
                text: needle.clone()
            },
        ]
    );
    let HostReply::Matches(first) = host.handle(search(".", 1)).await else {
        panic!("search failed");
    };
    assert!(first.truncated);
    assert_eq!(
        first
            .matches
            .iter()
            .map(|m| &m.path[..])
            .collect::<Vec<_>>(),
        ["src/a.txt"]
    );
    assert_eq!(
        code(host.handle(search("..", 10)).await),
        Some(HostErrorCode::Invalid)
    );
    let empty = HostRequest::Search {
        path: ".".into(),
        query: String::new(),
        max_matches: 1,
    };
    assert_eq!(code(host.handle(empty).await), Some(HostErrorCode::Invalid));
}

#[tokio::test]
async fn a_pattern_search_matches_by_regex_or_case_and_chosen_files() {
    let (dir, store) = store();
    let root = dir.path().join("project");
    let word = uuid::Uuid::new_v4().simple().to_string();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/a.rs"),
        format!("{word}_1\n{}\nplain\n", word.to_uppercase()),
    )
    .unwrap();
    std::fs::write(root.join("src/b.txt"), format!("{word}_2\n")).unwrap();
    let search =
        |pattern: &str, regex, ignore_case, include: Option<&str>| HostRequest::SearchPattern {
            path: ".".into(),
            pattern: pattern.into(),
            regex,
            ignore_case,
            include: include.map(Into::into),
            max_matches: 10,
            include_ignored: false,
        };
    let found = |reply| match reply {
        HostReply::Matches(found) => found
            .matches
            .into_iter()
            .map(|m| (m.path, m.line))
            .collect::<Vec<_>>(),
        other => panic!("search failed: {other:?}"),
    };
    let mut denied = workspace_calls(&store, Some(root.clone()), &[]);
    assert_eq!(
        code(denied.handle(search(&word, false, false, None)).await),
        Some(HostErrorCode::Denied)
    );
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::ReadWorkspace]);
    let a = || ("src/a.rs".to_string(), 1);
    let b = || ("src/b.txt".to_string(), 1);
    let upper = || ("src/a.rs".to_string(), 2);
    let regex = format!("^{word}_[0-9]$");
    assert_eq!(
        found(host.handle(search(&regex, true, false, None)).await),
        [a(), b()]
    );
    // Without `regex` the same text is literal and matches nothing.
    assert_eq!(
        found(host.handle(search(&regex, false, false, None)).await),
        []
    );
    assert_eq!(
        found(host.handle(search(&word, false, true, None)).await),
        [a(), upper(), b()]
    );
    assert_eq!(
        found(host.handle(search(&word, false, false, None)).await),
        [a(), b()]
    );
    assert_eq!(
        found(host.handle(search(&word, false, false, Some("*.rs"))).await),
        [a()]
    );
    assert_eq!(
        found(
            host.handle(search(&word, false, false, Some("src/*.txt")))
                .await
        ),
        [b()]
    );
    assert_eq!(
        code(host.handle(search("(", true, false, None)).await),
        Some(HostErrorCode::Invalid)
    );
    assert_eq!(
        code(host.handle(search(&word, false, false, Some("["))).await),
        Some(HostErrorCode::Invalid)
    );
    // A repetition that compiles far past the size bound is refused.
    assert_eq!(
        code(
            host.handle(search(r"\w{1000}{1000}", true, false, None))
                .await
        ),
        Some(HostErrorCode::TooLarge)
    );
}

#[tokio::test]
async fn find_matches_names_or_paths_without_following_links() {
    let (dir, store) = store();
    let root = dir.path().join("project");
    // `z` sorts after `deep`, so the name order below is fixed.
    let name = format!("z{}", uuid::Uuid::new_v4().simple());
    std::fs::create_dir_all(root.join("src/deep")).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(dir.path().join("outside")).unwrap();
    for path in [
        format!("src/{name}.rs"),
        format!("src/deep/{name}.rs"),
        format!(".git/{name}.rs"),
        format!("{name}.txt"),
        format!("outside/{name}.rs"),
    ] {
        let at = if path.starts_with("outside/") {
            dir.path().join(&path)
        } else {
            root.join(&path)
        };
        std::fs::write(at, "").unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path().join("outside"), root.join("src/link")).unwrap();
    let find = |path: &str, glob: &str, max_results| HostRequest::Find {
        path: path.into(),
        glob: glob.into(),
        max_results,
        include_ignored: false,
    };
    let found = |reply| match reply {
        HostReply::Found(found) => (
            found
                .entries
                .into_iter()
                .map(|e| (e.path, e.kind))
                .collect::<Vec<_>>(),
            found.truncated,
        ),
        other => panic!("find failed: {other:?}"),
    };
    let file = |path: String| (path, EntryKind::File);
    let mut denied = workspace_calls(&store, Some(root.clone()), &[]);
    assert_eq!(
        code(denied.handle(find(".", "*.rs", 10)).await),
        Some(HostErrorCode::Denied)
    );
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::ReadWorkspace]);
    let all_rs = [
        file(format!("src/deep/{name}.rs")),
        file(format!("src/{name}.rs")),
    ];
    assert_eq!(
        found(host.handle(find(".", "*.rs", 10)).await),
        (all_rs.to_vec(), false)
    );
    assert_eq!(
        found(host.handle(find(".", "src/*.rs", 10)).await),
        (vec![file(format!("src/{name}.rs"))], false)
    );
    assert_eq!(
        found(host.handle(find(".", "src/**/*.rs", 10)).await),
        (all_rs.to_vec(), false)
    );
    // Below `src`, results stay workspace-relative.
    assert_eq!(
        found(host.handle(find("src", "deep/*", 10)).await),
        (vec![file(format!("src/deep/{name}.rs"))], false)
    );
    assert_eq!(
        found(host.handle(find(".", "deep", 10)).await),
        (vec![("src/deep".to_string(), EntryKind::Directory)], false)
    );
    #[cfg(unix)]
    assert_eq!(
        found(host.handle(find(".", "link", 10)).await),
        (vec![("src/link".to_string(), EntryKind::Symlink)], false)
    );
    assert_eq!(
        found(host.handle(find(".", "*.rs", 1)).await),
        (vec![all_rs[0].clone()], true)
    );
    assert_eq!(
        code(host.handle(find("..", "*", 10)).await),
        Some(HostErrorCode::Invalid)
    );
    assert_eq!(
        code(host.handle(find(".", "", 10)).await),
        Some(HostErrorCode::Invalid)
    );
}

#[tokio::test]
async fn walks_skip_what_git_ignores_unless_asked() {
    let (dir, store) = store();
    let root = dir.path().join("project");
    let n = uuid::Uuid::new_v4().simple().to_string();
    for directory in [".git/info", "build/sub", "src/gen", "src/deep"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let rules = [
        (".git/info/exclude", format!("*.{n}.local\n")),
        // A directory rule, a pattern, and an exception to it.
        (".gitignore", format!("build/\n*.{n}\n!keep.{n}\n")),
        // Relative to `src/`, and re-including what the root ignores.
        ("src/.gitignore", format!("/gen/\n!src.{n}\n")),
    ];
    for (path, text) in &rules {
        std::fs::write(root.join(path), text).unwrap();
    }
    let files = [
        format!("a.{n}"),
        format!("keep.{n}"),
        format!("x.{n}.local"),
        "build/out".to_string(),
        "src/gen/code".to_string(),
        format!("src/src.{n}"),
        format!("src/deep/d.{n}"),
        "src/deep/gen".to_string(),
    ];
    for path in &files {
        std::fs::write(root.join(path), &n).unwrap();
    }
    // An ignore file that is a link is not read, as in git.
    #[cfg(unix)]
    {
        std::fs::write(dir.path().join("rules"), "*\n").unwrap();
        std::os::unix::fs::symlink(dir.path().join("rules"), root.join("src/deep/.gitignore"))
            .unwrap();
    }
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::ReadWorkspace]);
    let find = |path: &str, include_ignored| HostRequest::Find {
        path: path.into(),
        glob: "*".into(),
        max_results: 100,
        include_ignored,
    };
    let files_found = |reply| match reply {
        HostReply::Found(found) => found
            .entries
            .into_iter()
            .filter(|e| e.kind != EntryKind::Directory && !e.path.ends_with(".gitignore"))
            .map(|e| e.path)
            .collect::<Vec<_>>(),
        other => panic!("find failed: {other:?}"),
    };
    let kept = [
        format!("keep.{n}"),
        "src/deep/gen".to_string(),
        format!("src/src.{n}"),
    ];
    assert_eq!(files_found(host.handle(find(".", false)).await), kept);
    // Started below the root, the rules above still apply.
    assert_eq!(
        files_found(host.handle(find("src/deep", false)).await),
        ["src/deep/gen"]
    );
    // Started in an ignored directory, or below one, it finds nothing.
    for path in ["build", "build/sub", "src/gen"] {
        assert!(files_found(host.handle(find(path, false)).await).is_empty());
    }
    assert_eq!(
        files_found(host.handle(find("src/gen", true)).await),
        ["src/gen/code"]
    );
    let mut all = files.to_vec();
    all.sort();
    assert_eq!(files_found(host.handle(find(".", true)).await), all);
    // Searches skip the same files.
    let search = |include_ignored| HostRequest::SearchPattern {
        path: ".".into(),
        pattern: n.clone(),
        regex: false,
        ignore_case: false,
        include: None,
        max_matches: 100,
        include_ignored,
    };
    let searched = |reply| match reply {
        HostReply::Matches(found) => found
            .matches
            .into_iter()
            .map(|m| m.path)
            .filter(|path| !path.ends_with(".gitignore") && !path.contains(".git/"))
            .collect::<Vec<_>>(),
        other => panic!("search failed: {other:?}"),
    };
    assert_eq!(searched(host.handle(search(false)).await), kept);
    assert_eq!(searched(host.handle(search(true)).await), all);
}

#[tokio::test]
async fn ignore_files_are_bounded() {
    use crate::extension_host::workspace::{MAX_IGNORE_LINE, MAX_IGNORE_RULES};
    let (dir, store) = store();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    let n = uuid::Uuid::new_v4().simple().to_string();
    std::fs::write(root.join(format!("{n}.txt")), &n).unwrap();
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::ReadWorkspace]);
    let find = |path: &str, include_ignored| HostRequest::Find {
        path: path.into(),
        glob: "*".into(),
        max_results: 100,
        include_ignored,
    };
    let rules = |count: usize| (0..count).map(|i| format!("{n}-{i}\n")).collect::<String>();
    // The rules in force add up across directories.
    std::fs::write(root.join(".gitignore"), rules(MAX_IGNORE_RULES / 2)).unwrap();
    std::fs::write(root.join("sub/.gitignore"), rules(MAX_IGNORE_RULES / 2)).unwrap();
    assert!(matches!(
        host.handle(find(".", false)).await,
        HostReply::Found(_)
    ));
    std::fs::write(root.join("sub/.gitignore"), rules(MAX_IGNORE_RULES / 2 + 1)).unwrap();
    for path in [".", "sub"] {
        assert_eq!(
            code(host.handle(find(path, false)).await),
            Some(HostErrorCode::TooLarge)
        );
    }
    std::fs::remove_file(root.join("sub/.gitignore")).unwrap();
    std::fs::write(root.join(".gitignore"), "x".repeat(MAX_IGNORE_LINE + 1)).unwrap();
    assert_eq!(
        code(host.handle(find(".", false)).await),
        Some(HostErrorCode::TooLarge)
    );
    // Taking ignored files too reads no ignore file.
    assert!(matches!(
        host.handle(find(".", true)).await,
        HostReply::Found(_)
    ));
}

#[tokio::test]
async fn walks_return_whole_paths_in_byte_order() {
    let (dir, store) = store();
    let root = dir.path().join("project");
    let n = uuid::Uuid::new_v4().simple().to_string();
    // `.` sorts before `/`, which sorts before `0`, so the directory `n`
    // must give way to `n.rs` before its own contents.
    std::fs::create_dir_all(root.join(&n)).unwrap();
    for path in [format!("{n}.rs"), format!("{n}/child.rs"), format!("{n}0")] {
        std::fs::write(root.join(path), &n).unwrap();
    }
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::ReadWorkspace]);
    let HostReply::Found(found) = host
        .handle(HostRequest::Find {
            path: ".".into(),
            glob: "*".into(),
            max_results: 10,
            include_ignored: false,
        })
        .await
    else {
        panic!("find failed");
    };
    let paths: Vec<_> = found.entries.into_iter().map(|e| e.path).collect();
    let expected = [
        n.clone(),
        format!("{n}.rs"),
        format!("{n}/child.rs"),
        format!("{n}0"),
    ];
    assert_eq!(paths, expected);
    let HostReply::Matches(found) = host
        .handle(HostRequest::Search {
            path: ".".into(),
            query: n.clone(),
            max_matches: 1,
        })
        .await
    else {
        panic!("search failed");
    };
    assert_eq!(found.matches[0].path, format!("{n}.rs"));
    assert!(found.truncated);
}

#[tokio::test]
async fn long_paths_end_a_find_before_its_reply_outgrows_the_worker_bound() {
    let (dir, store) = store();
    let root = dir.path().join("project");
    // About 1.2 KiB of directories above each file, made one level at a
    // time: the whole path is longer than macOS accepts in one call.
    std::fs::create_dir_all(&root).unwrap();
    let mut deep = cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
    for _ in 0..6 {
        let name = "d".repeat(200);
        deep.create_dir(&name).unwrap();
        deep = deep.open_dir(&name).unwrap();
    }
    for index in 0..workspace::MAX_FOUND {
        deep.create(format!("{index:04}.rs")).unwrap();
    }
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::ReadWorkspace]);
    let reply = host
        .handle(HostRequest::Find {
            path: ".".into(),
            glob: "*.rs".into(),
            max_results: workspace::MAX_FOUND,
            include_ignored: false,
        })
        .await;
    let encoded = rmp_serde::to_vec_named(&reply).unwrap().len();
    let HostReply::Found(found) = reply else {
        panic!("find failed: {reply:?}");
    };
    assert!(found.truncated);
    assert!(!found.entries.is_empty());
    assert!(found.entries.len() < workspace::MAX_FOUND as usize);
    assert!(encoded <= a206_extensions::Limits::default().host_reply_bytes);
}

#[tokio::test]
async fn a_directory_past_the_entry_bound_is_refused_not_cut() {
    let (dir, store) = store();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join("big")).unwrap();
    for index in 0..=workspace::MAX_WALK_ENTRIES {
        std::fs::File::create(root.join("big").join(index.to_string())).unwrap();
    }
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::ReadWorkspace]);
    let find = |path: &str| HostRequest::Find {
        path: path.into(),
        glob: "0".into(),
        max_results: 1,
        include_ignored: false,
    };
    // Reached from the root, the walk stops before it, with nothing cut.
    let HostReply::Found(found) = host.handle(find(".")).await else {
        panic!("find failed");
    };
    assert!(found.entries.is_empty());
    assert!(found.truncated);
    // Where the walk starts, nothing can be found within the bound.
    assert_eq!(
        code(host.handle(find("big")).await),
        Some(HostErrorCode::TooLarge)
    );
}

#[tokio::test]
async fn revoking_stops_calls_already_running() {
    let (dir, store) = store();
    std::fs::write(dir.path().join("note.txt"), "text").unwrap();
    let mut host = workspace_calls(
        &store,
        Some(dir.path().into()),
        &[Capability::ReadWorkspace],
    );
    assert!(matches!(
        host.handle(read("note.txt")).await,
        HostReply::File(_)
    ));
    let id = workspace_extension().id;
    grant(&store, &id, &[]);
    assert_eq!(
        code(host.handle(read("note.txt")).await),
        Some(HostErrorCode::Denied)
    );
    grant(&store, &id, &[Capability::ReadWorkspace]);
    store
        .lock()
        .unwrap()
        .state
        .plugins
        .iter_mut()
        .for_each(|p| p.enabled = false);
    assert_eq!(
        code(host.handle(read("note.txt")).await),
        Some(HostErrorCode::Denied)
    );
    // Disabling also stops calls that need no capability.
    let state = HostRequest::StateGet { key: "k".into() };
    assert_eq!(code(host.handle(state).await), Some(HostErrorCode::Denied));
    // A grant stored for an id is not authority for an invocation that was
    // never given it.
    store
        .lock()
        .unwrap()
        .state
        .plugins
        .iter_mut()
        .for_each(|p| p.enabled = true);
    let mut narrow = calls_for(&id, &store, Some(dir.path().into()), &[]);
    assert_eq!(
        code(narrow.handle(read("note.txt")).await),
        Some(HostErrorCode::Denied)
    );
}

#[tokio::test]
async fn a_withdrawn_caller_grant_stops_calls_already_running() {
    let (dir, store) = store();
    std::fs::write(dir.path().join("note.txt"), "text").unwrap();
    let mut host = workspace_calls(
        &store,
        Some(dir.path().into()),
        &[Capability::ReadWorkspace],
    );
    let ceiling = Arc::new(Mutex::new(Some(BTreeSet::from([
        Capability::ReadWorkspace,
    ]))));
    let read_ceiling = Arc::clone(&ceiling);
    host.current = Some(CurrentCeiling::new(move || {
        read_ceiling.lock().unwrap().clone()
    }));
    assert!(matches!(
        host.handle(read("note.txt")).await,
        HostReply::File(_)
    ));
    *ceiling.lock().unwrap() = Some(BTreeSet::new());
    assert_eq!(
        code(host.handle(read("note.txt")).await),
        Some(HostErrorCode::Denied)
    );
    // A call that needs nothing from the caller still runs.
    let state = HostRequest::StateGet { key: "k".into() };
    assert!(code(host.handle(state.clone()).await).is_none());
    *ceiling.lock().unwrap() = None;
    assert_eq!(code(host.handle(state).await), Some(HostErrorCode::Denied));
}

#[cfg(unix)]
#[tokio::test]
async fn special_files_are_refused_without_blocking() {
    let (dir, store) = store();
    nix::unistd::mkfifo(
        &dir.path().join("pipe"),
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    let mut host = workspace_calls(
        &store,
        Some(dir.path().into()),
        &[Capability::ReadWorkspace],
    );
    // A blocking open would wait for a writer that never comes.
    assert_eq!(
        code(host.handle(read("pipe")).await),
        Some(HostErrorCode::Invalid)
    );
}

#[tokio::test]
async fn state_is_private_to_each_extension() {
    let (_dir, store) = store();
    let mut first = host_calls(&store, None, &[]);
    let mut second = host_calls(&store, None, &[]);
    let value = uuid::Uuid::new_v4().as_bytes().to_vec();
    let put = |value: Option<Vec<u8>>| HostRequest::StatePut {
        key: "k".into(),
        value: value.map(Into::into),
    };
    let get = || HostRequest::StateGet { key: "k".into() };
    assert_eq!(
        first.handle(put(Some(value.clone()))).await,
        HostReply::Done
    );
    assert_eq!(
        first.handle(get()).await,
        HostReply::State(Some(value.into()))
    );
    assert_eq!(second.handle(get()).await, HostReply::State(None));
    let invalid = HostRequest::StateGet { key: "a/b".into() };
    assert_eq!(
        code(first.handle(invalid).await),
        Some(HostErrorCode::Invalid)
    );
    let huge = HostRequest::StatePut {
        key: "big".into(),
        value: Some(vec![0; STATE_QUOTA.bytes as usize].into()),
    };
    assert_eq!(code(first.handle(huge).await), Some(HostErrorCode::Budget));
}

#[tokio::test]
async fn logs_are_budgeted() {
    let (_dir, store) = store();
    let mut host = host_calls(&store, None, &[]);
    let log = || HostRequest::Log {
        level: LogLevel::Debug,
        message: "m".into(),
    };
    for _ in 0..MAX_LOGS {
        assert_eq!(host.handle(log()).await, HostReply::Done);
    }
    assert_eq!(code(host.handle(log()).await), Some(HostErrorCode::Budget));
}

fn workspace_extension() -> Manifest {
    a206_extensions::builtin("agent206.workspace")
        .unwrap()
        .unwrap()
        .manifest
}
fn grant(store: &Arc<Mutex<Store>>, id: &str, capabilities: &[Capability]) {
    let mut store = store.lock().unwrap();
    let plugin = store.state.plugins.iter_mut().find(|p| p.id == id).unwrap();
    plugin.granted = capabilities.iter().copied().collect();
}

/// These checks run before a worker is spawned, so they need no binary.
#[tokio::test]
async fn policy_is_checked_before_the_guest_runs() {
    let (dir, store) = store();
    let host = ExtensionHost::new(Arc::clone(&store), dir.path().into());
    let id = workspace_extension().id;
    let tool = workspace_extension().tools[0].clone();
    let path = |p: &str| -> Args { [("path".to_string(), Value::Str(p.into()))].into() };
    let workspace = || Scope {
        workspace: Some(dir.path().into()),
        ceiling: None,
        current: None,
        project_skills: None,
        folders: None,
        use_for: None,
    };
    let kind = |error: ExtensionError| crate::error::report(&error).kind;
    use a206_core::extension::Value;

    // Revoke default bundled grants and disable other extensions so this test
    // isolates `agent206.workspace`'s grant transitions.
    {
        let mut s = store.lock().unwrap();
        for plugin in &mut s.state.plugins {
            plugin.granted.clear();
            if plugin.id != id {
                plugin.enabled = false;
            }
        }
    }
    assert!(host.tools().unwrap().is_empty(), "no tools before a grant");
    let error = host
        .call_tool(&id, &tool.name, path("."), workspace())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ExtensionError::NotGranted {
            capability: Capability::ReadWorkspace,
            ..
        }
    ));
    assert_eq!(kind(error), ErrorKind::PermissionDenied);

    // Only tools whose every declared capability is granted are offered.
    let listed = |granted: &[Capability]| {
        grant(&store, &id, granted);
        let offered: Vec<_> = host
            .tools()
            .unwrap()
            .into_iter()
            .map(|t| t.spec.name)
            .collect();
        let expected: Vec<_> = workspace_extension()
            .tools
            .into_iter()
            .filter(|t| t.capabilities.iter().all(|c| granted.contains(c)))
            .map(|t| t.name)
            .collect();
        assert_eq!(offered, expected);
        offered.len()
    };
    let all = [Capability::ReadWorkspace, Capability::WriteWorkspace];
    assert!(listed(&all) > listed(&[Capability::ReadWorkspace]));
    let error = host
        .call_tool(&id, &tool.name, path("."), Scope::default())
        .await
        .unwrap_err();
    assert!(matches!(error, ExtensionError::NoProject));
    let narrow = Scope {
        ceiling: Some(BTreeSet::new()),
        ..workspace()
    };
    let error = host
        .call_tool(&id, &tool.name, path("."), narrow)
        .await
        .unwrap_err();
    assert!(matches!(error, ExtensionError::OutOfScope { .. }));
    let wrong: Args = [("path".to_string(), Value::Int(1))].into();
    let error = host
        .call_tool(&id, &tool.name, wrong, workspace())
        .await
        .unwrap_err();
    assert_eq!(kind(error), ErrorKind::InvalidRequest);
    let error = host
        .call_tool(&id, "missing", Args::new(), workspace())
        .await
        .unwrap_err();
    assert_eq!(kind(error), ErrorKind::NotFound);
    let error = host
        .open_panel("missing.extension", "overview", None, workspace())
        .await
        .unwrap_err();
    assert_eq!(kind(error), ErrorKind::NotFound);

    store
        .lock()
        .unwrap()
        .state
        .plugins
        .iter_mut()
        .for_each(|p| p.enabled = false);
    assert!(host.tools().unwrap().is_empty());
    let error = host
        .open_panel(&id, "overview", None, workspace())
        .await
        .unwrap_err();
    assert!(matches!(error, ExtensionError::Disabled(_)));
}

#[tokio::test]
async fn skill_imports_are_builtin_scoped_and_recheck_current_approval() {
    let (_dir, store) = store();
    let root = store.lock().unwrap().root.join("skills/notes");
    std::fs::create_dir_all(&root).unwrap();
    let body = uuid::Uuid::new_v4().to_string();
    let source = format!("---\nname: notes\ndescription: Approved instructions\n---\n{body}");
    std::fs::write(root.join("SKILL.md"), &source).unwrap();
    let digest = a206_skills::parse(&source, "notes").unwrap().digest;
    store
        .lock()
        .unwrap()
        .state
        .settings
        .enabled_skills
        .insert("notes".into(), digest);
    let request = HostRequest::SkillRead {
        name: "notes".into(),
        path: None,
    };
    let mut unrelated = host_calls(&store, None, &[]);
    assert_eq!(
        code(unrelated.handle(request.clone()).await),
        Some(HostErrorCode::Denied)
    );
    let mut builtin = calls_for(crate::skill_tool::EXTENSION, &store, None, &[]);
    let HostReply::File(bytes) = builtin.handle(request.clone()).await else {
        panic!("approved read failed");
    };
    assert_eq!(String::from_utf8(bytes.into_vec()).unwrap(), body);
    store.lock().unwrap().state.settings.enabled_skills.clear();
    assert_eq!(
        code(builtin.handle(request).await),
        Some(HostErrorCode::Denied)
    );
}

#[tokio::test]
async fn oversized_skill_index_keeps_its_size_error_at_the_wasm_boundary() {
    let (_dir, store) = store();
    let root = store.lock().unwrap().root.join("skills/notes");
    std::fs::create_dir_all(&root).unwrap();
    let source = format!(
        "---\nname: notes\ndescription: {}\n---\nBody",
        "x".repeat(crate::tools::MAX_OUTPUT)
    );
    std::fs::write(root.join("SKILL.md"), &source).unwrap();
    let digest = a206_skills::parse(&source, "notes").unwrap().digest;
    store
        .lock()
        .unwrap()
        .state
        .settings
        .enabled_skills
        .insert("notes".into(), digest);
    let mut builtin = calls_for(crate::skill_tool::EXTENSION, &store, None, &[]);
    assert_eq!(
        code(builtin.handle(HostRequest::SkillList).await),
        Some(HostErrorCode::TooLarge)
    );
}

/// ENV-004: an agent in a sealed environment prepares no extension, whose
/// package would be written in the clear.
#[tokio::test]
async fn a_sealed_environment_keeps_no_prepared_package() {
    let dir = tempfile::tempdir().unwrap();
    let key = [(); 2].map(|()| uuid::Uuid::new_v4().simple().to_string());
    let key = crate::store::StoreKey::new(key.concat()).unwrap();
    let store = Store::open_sealed(dir.path(), &key).unwrap();
    let host = ExtensionHost::new(Arc::new(Mutex::new(store)), dir.path().into());
    let builtin = a206_extensions::builtin("agent206.workspace")
        .unwrap()
        .unwrap();
    let manifest = include_str!("../../../../plugins/workspace/plugin.toml").replacen(
        "id = \"agent206.workspace\"",
        &format!("id = \"test.{}\"", uuid::Uuid::new_v4().simple()),
        1,
    );
    let prepared = host
        .propose(uuid::Uuid::new_v4(), manifest, builtin.wasm.to_vec(), 0)
        .await;
    assert!(
        matches!(prepared, Err(ExtensionError::Sealed)),
        "{prepared:?}"
    );
    assert!(!packages::directory(dir.path()).exists());
}

#[tokio::test]
async fn starting_keeps_proposed_packages_but_prunes_unrecorded_ones() {
    let (dir, store) = store();
    let host = ExtensionHost::new(Arc::clone(&store), dir.path().into());
    let builtin = a206_extensions::builtin("agent206.workspace")
        .unwrap()
        .unwrap();
    let id = format!("test.{}", uuid::Uuid::new_v4().simple());
    let manifest = include_str!("../../../../plugins/workspace/plugin.toml").replacen(
        "id = \"agent206.workspace\"",
        &format!("id = \"{id}\""),
        1,
    );
    let proposal = host
        .propose(uuid::Uuid::new_v4(), manifest, builtin.wasm.to_vec(), 0)
        .await
        .unwrap();
    let packages = packages::directory(dir.path());
    let stray = packages.join(uuid::Uuid::new_v4().simple().to_string().repeat(2));
    std::fs::create_dir(&stray).unwrap();
    // A gateway start prunes what nothing records, and only that.
    ExtensionHost::new(Arc::clone(&store), dir.path().into());
    assert!(packages.join(&proposal.digest).exists());
    assert!(!stray.exists());
    // A proposal is not an installed extension: it cannot run.
    assert!(matches!(
        host.load(&id),
        Err(ExtensionError::NotInstalled(_))
    ));
}

#[tokio::test]
async fn project_skills_follow_the_conversations_current_grant() {
    let (_dir, store) = store();
    let project = tempfile::tempdir().unwrap();
    let project_id = uuid::Uuid::new_v4();
    let write = |root: PathBuf| {
        std::fs::create_dir_all(&root).unwrap();
        let body = uuid::Uuid::new_v4().to_string();
        let source = format!("---\nname: notes\ndescription: Instructions\n---\n{body}");
        std::fs::write(root.join("SKILL.md"), &source).unwrap();
        (body, a206_skills::parse(&source, "notes").unwrap().digest)
    };
    let project_root = std::fs::canonicalize(project.path()).unwrap();
    let (profile_body, profile_digest) = write(store.lock().unwrap().root.join("skills/notes"));
    let (project_body, project_digest) = write(project_root.join(".agent206/skills/notes"));
    {
        let settings = &mut store.lock().unwrap().state.settings;
        settings
            .enabled_skills
            .insert("notes".into(), profile_digest);
        settings
            .enabled_project_skills
            .entry(project_id)
            .or_default()
            .insert("notes".into(), project_digest);
        settings.trusted_workspaces.insert(
            project_root.to_string_lossy().into_owned(),
            a206_core::WorkspaceTrustRecord {
                trusted: true,
                updated_at_ms: 0,
                note: None,
            },
        );
    }
    let mut host = calls_for(crate::skill_tool::EXTENSION, &store, None, &[]);
    host.project_skills = Some(crate::skill_tool::ProjectSkills {
        project: project_id,
        root: project_root,
    });
    let ceiling = Arc::new(Mutex::new(Some(BTreeSet::from([
        Capability::ReadWorkspace,
    ]))));
    let read_ceiling = Arc::clone(&ceiling);
    host.current = Some(CurrentCeiling::new(move || {
        read_ceiling.lock().unwrap().clone()
    }));
    let read = |name: &str| HostRequest::SkillRead {
        name: name.into(),
        path: None,
    };
    let text = |reply: HostReply| match reply {
        HostReply::File(bytes) => String::from_utf8(bytes.into_vec()).unwrap(),
        other => panic!("read failed: {other:?}"),
    };
    assert_eq!(text(host.handle(read("project:notes")).await), project_body);
    // Revoking the project grant during the call withdraws project skills
    // at the next read; profile skills stay readable.
    *ceiling.lock().unwrap() = Some(BTreeSet::new());
    assert!(code(host.handle(read("project:notes")).await).is_some());
    assert_eq!(text(host.handle(read("notes")).await), profile_body);
    *ceiling.lock().unwrap() = None;
    assert!(code(host.handle(read("project:notes")).await).is_some());

    // A revocation that lands while a read runs withdraws a project result
    // but never a profile one. The last ceiling read of a call is the check
    // after the file read; count the reads a call makes, then revoke there.
    let reads = Arc::new(Mutex::new(0usize));
    let revoke_at = Arc::new(Mutex::new(usize::MAX));
    let (counted, at) = (Arc::clone(&reads), Arc::clone(&revoke_at));
    host.current = Some(CurrentCeiling::new(move || {
        let mut reads = counted.lock().unwrap();
        *reads += 1;
        (*reads < *at.lock().unwrap()).then(|| BTreeSet::from([Capability::ReadWorkspace]))
    }));
    assert_eq!(text(host.handle(read("project:notes")).await), project_body);
    let per_call = std::mem::take(&mut *reads.lock().unwrap());
    *revoke_at.lock().unwrap() = per_call;
    assert!(code(host.handle(read("project:notes")).await).is_some());
    *reads.lock().unwrap() = 0;
    assert_eq!(text(host.handle(read("notes")).await), profile_body);

    store
        .lock()
        .unwrap()
        .state
        .settings
        .enabled_project_skills
        .remove(&project_id);
    *reads.lock().unwrap() = 0;
    *revoke_at.lock().unwrap() = 3;
    let listing = text(host.handle(HostRequest::SkillList).await);
    assert!(listing.contains("notes"));
    assert_eq!(*reads.lock().unwrap(), 2);
}

/// INT-027 / AUTH-042: Installed extensions declaring `[[hooks]]` start
/// disabled, ungranted hooks are neither listed nor callable, and scope/filter
/// checks gate execution before spawning a worker.
#[tokio::test]
async fn hook_policy_enforces_disabled_by_default_grants_and_filters() {
    let (dir, store) = store();
    let host = ExtensionHost::new(Arc::clone(&store), dir.path().into());
    let ext_id = format!("community.hooks.{}", uuid::Uuid::new_v4().simple());
    let manifest = format!(
        "id = \"{ext_id}\"\nname = \"Hook Guard\"\ndescription = \"Guard\"\nversion = \"0.1.0\"\nabi = {ABI}\ncapabilities = [\"read_workspace\"]\n[[hooks]]\nname = \"check_reads\"\nevent = \"pre_tool_use\"\ndescription = \"Checks read tools.\"\ntool_filter = \"ext__workspace__*\"\ncapabilities = [\"read_workspace\"]\n[[hooks]]\nname = \"on_stop\"\nevent = \"run_stop\"\ndescription = \"Logs stop.\"\n"
    );
    // Minimal valid WebAssembly 1.0 header (\0asm\1\0\0\0).
    let wasm = b"\0asm\x01\x00\x00\x00".to_vec();
    let installed = host.install(manifest, wasm).await.unwrap();
    assert!(!installed.enabled, "hook extensions must install disabled");
    assert!(installed.granted.is_empty());
    assert_eq!(installed.hooks.len(), 2);

    let full_scope = Scope {
        workspace: Some(dir.path().into()),
        ceiling: Some([Capability::ReadWorkspace].into()),
        ..Scope::default()
    };

    // Disabled extension: hooks_for returns empty and call_hook refuses with Disabled.
    assert!(
        host.hooks_for(
            HookEvent::PreToolUse,
            Some("ext__workspace__read"),
            &full_scope
        )
        .unwrap()
        .is_empty()
    );
    assert!(matches!(
        host.call_hook(
            &ext_id,
            "on_stop",
            HookEvent::RunStop,
            HookPayload::default(),
            full_scope.clone()
        )
        .await,
        Err(ExtensionError::Disabled(_))
    ));

    // Enable without granting ReadWorkspace: capability-free RunStop is eligible,
    // ReadWorkspace PreToolUse hook is NOT eligible and refuses with NotGranted.
    {
        let mut s = store.lock().unwrap();
        let p = s.state.plugins.iter_mut().find(|p| p.id == ext_id).unwrap();
        p.enabled = true;
    }
    assert_eq!(
        host.hooks_for(HookEvent::RunStop, None, &full_scope)
            .unwrap()
            .len(),
        1
    );
    assert!(
        host.hooks_for(
            HookEvent::PreToolUse,
            Some("ext__workspace__read"),
            &full_scope
        )
        .unwrap()
        .is_empty()
    );
    assert!(matches!(
        host.call_hook(
            &ext_id,
            "check_reads",
            HookEvent::PreToolUse,
            HookPayload::default(),
            full_scope.clone()
        )
        .await,
        Err(ExtensionError::NotGranted {
            capability: Capability::ReadWorkspace,
            ..
        })
    ));

    // Grant ReadWorkspace: tool_filter matches prefix, rejects non-matching tool,
    // and conversation ceiling without ReadWorkspace refuses with OutOfScope.
    grant(&store, &ext_id, &[Capability::ReadWorkspace]);
    let matched = host
        .hooks_for(
            HookEvent::PreToolUse,
            Some("ext__workspace__read"),
            &full_scope,
        )
        .unwrap();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].spec.name, "check_reads");
    assert!(
        host.hooks_for(HookEvent::PreToolUse, Some("ext__git__status"), &full_scope)
            .unwrap()
            .is_empty()
    );

    let narrow_scope = Scope {
        workspace: Some(dir.path().into()),
        ceiling: Some(BTreeSet::new()),
        ..Scope::default()
    };
    assert!(
        host.hooks_for(
            HookEvent::PreToolUse,
            Some("ext__workspace__read"),
            &narrow_scope
        )
        .unwrap()
        .is_empty()
    );
    assert!(matches!(
        host.call_hook(
            &ext_id,
            "check_reads",
            HookEvent::PreToolUse,
            HookPayload::default(),
            narrow_scope
        )
        .await,
        Err(ExtensionError::OutOfScope {
            capability: Capability::ReadWorkspace
        })
    ));

    // A stale static ceiling with a live CurrentCeiling that revoked ReadWorkspace
    // must exclude the hook from hooks_for and refuse call_hook with OutOfScope.
    let revoked_live = Scope {
        workspace: Some(dir.path().into()),
        ceiling: Some([Capability::ReadWorkspace].into()),
        current: Some(CurrentCeiling::new(|| Some(BTreeSet::new()))),
        ..Scope::default()
    };
    assert!(
        host.hooks_for(
            HookEvent::PreToolUse,
            Some("ext__workspace__read"),
            &revoked_live
        )
        .unwrap()
        .is_empty()
    );
    assert!(matches!(
        host.call_hook(
            &ext_id,
            "check_reads",
            HookEvent::PreToolUse,
            HookPayload::default(),
            revoked_live
        )
        .await,
        Err(ExtensionError::OutOfScope {
            capability: Capability::ReadWorkspace
        })
    ));
}

#[tokio::test]
async fn hook_patch_and_git_write_budgets_honor_check_only_and_hook_reserve() {
    use a206_extensions::abi::{FileChange, FilePatch, Hunk, PatchLine};

    let (dir, store) = store();
    let root = dir.path().join("proj");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.txt"), "before\n").unwrap();

    let patch = |check_only| HostRequest::PatchFiles {
        files: vec![FilePatch {
            path: "note.txt".into(),
            change: FileChange::Modify,
            hunks: vec![Hunk {
                old_start: 1,
                lines: vec![
                    PatchLine::Remove("before\n".into()),
                    PatchLine::Add("after\n".into()),
                ],
            }],
        }],
        check_only,
    };

    // Check-only patch has no point of no return: it succeeds even when less
    // than GIT_WRITE_RESERVE remains (such as under HOOK_TIMEOUT).
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::WriteWorkspace]);
    host.deadline = tokio::time::Instant::now() + HOOK_TIMEOUT;
    let check_reply = host.handle(patch(true)).await;
    assert!(
        matches!(
            check_reply,
            HostReply::Patched(PatchResult { failed: None, .. })
        ),
        "unexpected check-only reply: {check_reply:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).unwrap(),
        "before\n"
    );

    // Mutating patch under hook bounds (HOOK_TIMEOUT + HOOK_WRITE_RESERVE)
    // has usable execution budget and applies cleanly.
    host.write_reserve = HOOK_WRITE_RESERVE;
    host.deadline = tokio::time::Instant::now() + HOOK_TIMEOUT;
    assert!(matches!(
        host.handle(patch(false)).await,
        HostReply::Patched(PatchResult {
            changed,
            failed: None,
        }) if changed == ["note.txt"]
    ));
    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).unwrap(),
        "after\n"
    );

    // Within HOOK_WRITE_RESERVE of the deadline, a mutating patch is still
    // refused with Budget and does not modify the file.
    std::fs::write(root.join("note.txt"), "before\n").unwrap();
    host.deadline = tokio::time::Instant::now() + HOOK_WRITE_RESERVE;
    assert_eq!(
        code(host.handle(patch(false)).await),
        Some(HostErrorCode::Budget)
    );
    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).unwrap(),
        "before\n"
    );

    // Mutating git writes (such as git_stage) likewise succeed under hook
    // bounds and refuse cleanly once within HOOK_WRITE_RESERVE of deadline.
    let git_root = dir.path().join("repo");
    std::fs::create_dir(&git_root).unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&git_root)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::write(git_root.join("tracked.txt"), "v1\n").unwrap();
    let mut git_host = host_calls(&store, Some(git_root), &[Capability::GitWrite]);
    grant(&store, &git_host.extension, &[Capability::GitWrite]);
    git_host.write_reserve = HOOK_WRITE_RESERVE;
    git_host.deadline = tokio::time::Instant::now() + HOOK_TIMEOUT;
    let stage = HostRequest::GitStage {
        paths: vec!["tracked.txt".into()],
        unstage: false,
    };
    assert_eq!(git_host.handle(stage.clone()).await, HostReply::Done);

    git_host.deadline = tokio::time::Instant::now() + HOOK_WRITE_RESERVE;
    assert_eq!(
        code(git_host.handle(stage).await),
        Some(HostErrorCode::Budget)
    );
}

/// Regression: an invocation never outlives the caller's absolute deadline,
/// so write budgets (and their reserve) derive from the time the caller
/// actually leaves, not from a fresh `HOOK_TIMEOUT`.
#[tokio::test(start_paused = true)]
async fn bounded_deadline_takes_the_earlier_of_timeout_and_caller_deadline() {
    use a206_extensions::abi::{FileChange, FilePatch, Hunk, PatchLine};

    let start = tokio::time::Instant::now();
    assert_eq!(
        bounded_deadline(start, HOOK_TIMEOUT, None),
        start + HOOK_TIMEOUT
    );
    let sooner = start + Duration::from_millis(300);
    assert_eq!(bounded_deadline(start, HOOK_TIMEOUT, Some(sooner)), sooner);
    let later = start + HOOK_TIMEOUT * 2;
    assert_eq!(
        bounded_deadline(start, HOOK_TIMEOUT, Some(later)),
        start + HOOK_TIMEOUT
    );

    // With less than the reserve left before that deadline, a mutating write
    // is refused rather than started.
    let (dir, store) = store();
    let root = dir.path().join("proj");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.txt"), "before\n").unwrap();
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::WriteWorkspace]);
    host.write_reserve = HOOK_WRITE_RESERVE;
    host.deadline = bounded_deadline(start, HOOK_TIMEOUT, Some(sooner));
    let patch = HostRequest::PatchFiles {
        files: vec![FilePatch {
            path: "note.txt".into(),
            change: FileChange::Modify,
            hunks: vec![Hunk {
                old_start: 1,
                lines: vec![
                    PatchLine::Remove("before\n".into()),
                    PatchLine::Add("after\n".into()),
                ],
            }],
        }],
        check_only: false,
    };
    assert_eq!(code(host.handle(patch).await), Some(HostErrorCode::Budget));
    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).unwrap(),
        "before\n"
    );

    // Mutating git writes are likewise refused when less than the reserve
    // remains before the caller's deadline, leaving the index untouched.
    let git_root = dir.path().join("repo");
    std::fs::create_dir(&git_root).unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&git_root)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::write(git_root.join("tracked.txt"), "v1\n").unwrap();
    let mut git_host = host_calls(&store, Some(git_root.clone()), &[Capability::GitWrite]);
    grant(&store, &git_host.extension, &[Capability::GitWrite]);
    git_host.write_reserve = HOOK_WRITE_RESERVE;
    git_host.deadline = bounded_deadline(start, HOOK_TIMEOUT, Some(sooner));
    assert_eq!(
        code(
            git_host
                .handle(HostRequest::GitStage {
                    paths: vec!["tracked.txt".into()],
                    unstage: false,
                })
                .await
        ),
        Some(HostErrorCode::Budget)
    );
    let staged = std::process::Command::new("git")
        .args(["diff", "--cached", "--name-only"])
        .current_dir(&git_root)
        .output()
        .unwrap();
    assert!(staged.status.success());
    assert!(
        staged.stdout.is_empty(),
        "refused git write must not stage files: {:?}",
        String::from_utf8_lossy(&staged.stdout)
    );

    // An already-elapsed caller deadline times out inside `call_hook_until`
    // before spawning a worker process.
    let ext_host = ExtensionHost::new(Arc::clone(&store), dir.path().into());
    let ext_id = format!("community.deadline.{}", uuid::Uuid::new_v4().simple());
    let manifest = format!(
        "id = \"{ext_id}\"\nname = \"Deadline\"\ndescription = \"Run-stop deadline test\"\nversion = \"0.1.0\"\nabi = {ABI}\ncapabilities = [\"write_workspace\"]\n[[hooks]]\nname = \"on_stop\"\nevent = \"run_stop\"\ndescription = \"Attempts a write on run stop.\"\ncapabilities = [\"write_workspace\"]\n"
    );
    ext_host
        .install(manifest, b"\0asm\x01\x00\x00\x00".to_vec())
        .await
        .unwrap();
    {
        let mut s = store.lock().unwrap();
        let p = s.state.plugins.iter_mut().find(|p| p.id == ext_id).unwrap();
        p.enabled = true;
    }
    grant(&store, &ext_id, &[Capability::WriteWorkspace]);
    let scope = Scope {
        workspace: Some(root),
        ceiling: Some([Capability::WriteWorkspace].into()),
        ..Scope::default()
    };
    assert!(matches!(
        ext_host
            .call_hook_until(
                &ext_id,
                "on_stop",
                HookEvent::RunStop,
                HookPayload::default(),
                scope,
                Some(tokio::time::Instant::now()),
            )
            .await,
        Err(ExtensionError::Timeout(_))
    ));
}

#[tokio::test]
async fn viewers_gateway_read_limit_and_case_insensitive_find_globs() {
    let (dir, store) = store();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join("docs")).unwrap();
    // Exact 512 KiB boundary vs 512 KiB + 1.
    std::fs::write(root.join("at_limit.csv"), vec![b'a'; MAX_FILE as usize]).unwrap();
    std::fs::write(
        root.join("over_limit.pdf"),
        vec![b'x'; MAX_FILE as usize + 1],
    )
    .unwrap();
    // Uppercase and mixed-case extensions must match the viewers panel globs.
    std::fs::write(root.join("docs/Report.PDF"), b"%PDF-1.4\n").unwrap();
    std::fs::write(root.join("Data.CSV"), b"a,b\n1,2\n").unwrap();
    std::fs::write(root.join("Metrics.Tsv"), b"a\tb\n1\t2\n").unwrap();
    std::fs::write(root.join("Lab.IPYNB"), b"{\"cells\":[]}").unwrap();

    grant(&store, "agent206.viewers", &[Capability::ReadWorkspace]);
    let mut host = calls_for(
        "agent206.viewers",
        &store,
        Some(root),
        &[Capability::ReadWorkspace],
    );

    match host.handle(read("at_limit.csv")).await {
        HostReply::File(bytes) => assert_eq!(bytes.len(), MAX_FILE as usize),
        other => panic!("expected 512 KiB file to succeed, got {other:?}"),
    }
    assert_eq!(
        code(host.handle(read("over_limit.pdf")).await),
        Some(HostErrorCode::TooLarge)
    );

    for (glob, expected_path) in [
        ("*.[pP][dD][fF]", "docs/Report.PDF"),
        ("*.[cC][sS][vV]", "Data.CSV"),
        ("*.[tT][sS][vV]", "Metrics.Tsv"),
        ("*.[iI][pP][yY][nN][bB]", "Lab.IPYNB"),
    ] {
        let HostReply::Found(found) = host
            .handle(HostRequest::Find {
                path: ".".into(),
                glob: glob.into(),
                max_results: 50,
                include_ignored: false,
            })
            .await
        else {
            panic!("find failed for glob {glob}");
        };
        assert!(
            found.entries.iter().any(|e| e.path == expected_path),
            "glob {glob} did not match {expected_path}: {:?}",
            found.entries
        );
    }
}
