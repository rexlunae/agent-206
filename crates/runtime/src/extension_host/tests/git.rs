//! Git host calls against repositories built with gitoxide, so the tests need
//! no `git` binary.
use super::*;
use a206_extensions::abi::{GitArea, GitChange, GitDiff};

#[tokio::test]
async fn success_after_the_deadline_remains_a_budget_failure() {
    let reply = super::super::git_call_with_timeout(
        |interrupt| {
            while !interrupt.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::yield_now();
            }
            Ok(HostReply::Commits(Vec::new()))
        },
        std::time::Duration::ZERO,
    )
    .await
    .unwrap_err();
    assert_eq!(reply.code, HostErrorCode::Budget);
}

#[tokio::test]
async fn pathological_line_counts_are_refused_before_diff_computation() {
    let (dir, store) = store();
    repository(dir.path(), &[("many.txt", &"a\n".repeat(40_000))]);
    std::fs::write(dir.path().join("many.txt"), "b\n".repeat(40_000)).unwrap();
    let mut host = workspace_calls(&store, Some(dir.path().into()), &[Capability::GitRead]);
    assert_eq!(
        code(
            host.handle(HostRequest::GitDiff {
                path: "many.txt".into(),
                staged: false,
            })
            .await
        ),
        Some(HostErrorCode::Budget)
    );
}

/// What takes long is what differs, not how long the file is.
#[tokio::test]
async fn a_long_file_is_compared_wherever_it_changed() {
    let (dir, store) = store();
    let mut lines: Vec<String> = (0..9_000).map(|_| unique("line")).collect();
    let before = lines.join("\n") + "\n";
    repository(dir.path(), &[("long.txt", &before)]);
    let mut host = workspace_calls(&store, Some(dir.path().into()), &[Capability::GitRead]);
    // One line alone, then another far from it.
    for (changed, at) in [(1, 8_000), (2, 1_000)] {
        lines[at] = unique("other");
        std::fs::write(dir.path().join("long.txt"), lines.join("\n") + "\n").unwrap();
        let reply = host.handle(HostRequest::GitDiff {
            path: "long.txt".into(),
            staged: false,
        });
        let HostReply::Diff(diff) = reply.await else {
            panic!("{at} was not compared");
        };
        let starting = |mark| diff.text.lines().filter(|l| l.starts_with(mark)).count();
        assert_eq!((starting('-'), starting('+')), (changed, changed));
        assert_eq!(starting('@'), changed);
        assert!(diff.text.contains(&lines[at]));
    }
}

/// A repository at `root` whose single commit holds `files`, with a matching
/// index and working tree.
pub(super) fn repository(root: &std::path::Path, files: &[(&str, &str)]) -> (String, String) {
    let repo = gix::init(root).unwrap();
    let mut entries: Vec<_> = files
        .iter()
        .map(|(name, text)| gix::objs::tree::Entry {
            mode: gix::objs::tree::EntryKind::Blob.into(),
            filename: (*name).into(),
            oid: repo.write_blob(text.as_bytes()).unwrap().detach(),
        })
        .collect();
    entries.sort_by(|a, b| a.filename.cmp(&b.filename));
    let tree = repo
        .write_object(gix::objs::Tree { entries })
        .unwrap()
        .detach();
    let (name, summary) = (unique("author"), unique("summary"));
    let signature = gix::actor::Signature {
        name: name.as_str().into(),
        email: "author@example.invalid".into(),
        time: gix::date::Time::new(1_000_000, 0),
    };
    let (mut first, mut second) = (Default::default(), Default::default());
    repo.commit_as(
        signature.to_ref(&mut first),
        signature.to_ref(&mut second),
        "HEAD",
        &summary,
        tree,
        Vec::<gix::ObjectId>::new(),
    )
    .unwrap();
    let mut index = repo.index_from_tree(&tree).unwrap();
    index.write(Default::default()).unwrap();
    for (name, text) in files {
        std::fs::write(root.join(name), text).unwrap();
    }
    (name, summary)
}
pub(super) fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

#[tokio::test]
async fn git_calls_need_the_git_read_grant() {
    let (dir, store) = store();
    repository(dir.path(), &[("a.txt", "one\n")]);
    let mut host = workspace_calls(
        &store,
        Some(dir.path().into()),
        &[Capability::ReadWorkspace],
    );
    assert_eq!(
        code(host.handle(HostRequest::GitStatus).await),
        Some(HostErrorCode::Denied)
    );
}

#[tokio::test]
async fn status_log_and_diff_describe_the_repository() {
    let (dir, store) = store();
    let root = dir.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    let (author, summary) = repository(
        root.as_path(),
        &[("a.txt", "one\ntwo\n"), ("b.txt", "keep\n")],
    );
    std::fs::write(root.as_path().join("a.txt"), "one\nTWO\n").unwrap();
    std::fs::write(root.as_path().join("new.txt"), "fresh\n").unwrap();
    std::fs::remove_file(root.as_path().join("b.txt")).unwrap();
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::GitRead]);

    let HostReply::GitStatus(status) = host.handle(HostRequest::GitStatus).await else {
        panic!("status failed");
    };
    assert!(status.branch.is_some());
    assert!(status.head.is_some());
    let entries: Vec<_> = status
        .entries
        .iter()
        .map(|e| (e.path.as_str(), e.area, e.change))
        .collect();
    assert_eq!(
        entries,
        vec![
            ("a.txt", GitArea::Unstaged, GitChange::Modified),
            ("b.txt", GitArea::Unstaged, GitChange::Removed),
            ("new.txt", GitArea::Untracked, GitChange::Added),
        ]
    );

    let HostReply::Commits(commits) = host.handle(HostRequest::GitLog { max: 10 }).await else {
        panic!("log failed");
    };
    assert_eq!(commits.len(), 1);
    assert_eq!(
        (commits[0].author.as_str(), commits[0].summary.as_str()),
        (author.as_str(), summary.as_str())
    );
    assert_eq!(Some(&commits[0].id), status.head.as_ref());

    let diff = |path: &str, staged| HostRequest::GitDiff {
        path: path.into(),
        staged,
    };
    let HostReply::Diff(unstaged) = host.handle(diff("a.txt", false)).await else {
        panic!("diff failed");
    };
    assert_eq!(unstaged.text, "@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n");
    assert_eq!(
        host.handle(diff("a.txt", true)).await,
        HostReply::Diff(GitDiff::default())
    );
    for path in ["../a.txt", ".git/config", "/etc/passwd"] {
        assert_eq!(
            code(host.handle(diff(path, false)).await),
            Some(HostErrorCode::Invalid),
            "{path}"
        );
    }
}

#[tokio::test]
async fn a_workspace_without_a_repository_is_reported() {
    let (dir, store) = store();
    // A repository above the workspace is not the workspace's.
    repository(dir.path(), &[("a.txt", "x\n")]);
    let inner = dir.path().join("inner");
    std::fs::create_dir(&inner).unwrap();
    let mut host = workspace_calls(&store, Some(inner), &[Capability::GitRead]);
    assert_eq!(
        code(host.handle(HostRequest::GitStatus).await),
        Some(HostErrorCode::NotFound)
    );
}

/// A repository's own configuration must not run programs: here a clean
/// filter that would create a marker file whenever content is compared.
#[cfg(unix)]
#[tokio::test]
async fn repository_programs_never_run() {
    let (dir, store) = store();
    let root = dir.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    repository(
        &root,
        &[
            ("a.txt", "same\n"),
            (".gitattributes", "* filter=probe diff=probe\n"),
        ],
    );
    let marker = dir.path().join("ran");
    let config = root.join(".git/config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    let touch = format!("touch {}", marker.display());
    text.push_str(&format!(
        "[filter \"probe\"]\n\tclean = {touch}; cat\n\trequired = true\n[diff \"probe\"]\n\tcommand = {touch}\n\ttextconv = {touch}; cat\n[core]\n\tfsmonitor = {touch}\n\thooksPath = /nonexistent\n"
    ));
    std::fs::write(&config, text).unwrap();
    // Same size, new content: status has to compare content.
    std::fs::write(root.join("a.txt"), "diff\n").unwrap();
    let mut host = workspace_calls(&store, Some(root), &[Capability::GitRead]);
    let HostReply::GitStatus(status) = host.handle(HostRequest::GitStatus).await else {
        panic!("status failed");
    };
    assert!(status.entries.iter().any(|e| e.path == "a.txt"));
    let HostReply::Diff(diff) = host
        .handle(HostRequest::GitDiff {
            path: "a.txt".into(),
            staged: false,
        })
        .await
    else {
        panic!("diff failed");
    };
    assert!(diff.text.contains("+diff"));
    assert!(!marker.exists(), "a repository-configured program ran");
}

#[tokio::test]
async fn git_tools_need_a_project() {
    let (dir, store) = store();
    let host = ExtensionHost::new(Arc::clone(&store), dir.path().into());
    let id = "agent206.git";
    grant(&store, id, &[Capability::GitRead]);
    let error = host
        .call_tool(id, "git_status", Args::new(), Scope::default())
        .await
        .unwrap_err();
    assert!(matches!(error, ExtensionError::NoProject), "{error:?}");
}

#[tokio::test]
async fn a_bare_repository_at_the_root_is_read() {
    let (dir, store) = store();
    let root = dir.path().join("bare.git");
    gix::init_bare(&root).unwrap();
    let mut host = workspace_calls(&store, Some(root), &[Capability::GitRead]);
    let HostReply::GitStatus(status) = host.handle(HostRequest::GitStatus).await else {
        panic!("status failed");
    };
    assert!(status.head.is_none() && status.entries.is_empty());
    assert_eq!(
        host.handle(HostRequest::GitLog { max: 5 }).await,
        HostReply::Commits(Vec::new())
    );
    assert_eq!(
        code(
            host.handle(HostRequest::GitDiff {
                path: "a.txt".into(),
                staged: false
            })
            .await
        ),
        Some(HostErrorCode::Unsupported)
    );
}

/// Metadata that resolves outside the project is never followed: a `.git`
/// file or symlink, a linked worktree's `commondir` or alternates are
/// refused, and a configured worktree elsewhere is ignored.
#[tokio::test]
async fn repository_metadata_outside_the_project_is_refused() {
    let (dir, store) = store();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    repository(&outside, &[("secret.txt", "hidden\n")]);
    let outside_git = outside.join(".git");
    let status = |root: PathBuf| {
        let mut host = workspace_calls(&store, Some(root), &[Capability::GitRead]);
        async move { code(host.handle(HostRequest::GitStatus).await) }
    };
    let project = |name: &str| {
        let root = dir.path().join(name);
        std::fs::create_dir(&root).unwrap();
        root
    };

    let gitfile = project("gitfile");
    std::fs::write(
        gitfile.join(".git"),
        format!("gitdir: {}\n", outside_git.display()),
    )
    .unwrap();
    assert_eq!(status(gitfile).await, Some(HostErrorCode::Unsupported));

    #[cfg(unix)]
    {
        let linked = project("linked");
        std::os::unix::fs::symlink(&outside_git, linked.join(".git")).unwrap();
        assert_eq!(status(linked).await, Some(HostErrorCode::Unsupported));
    }

    #[cfg(unix)]
    {
        let packs = project("packs");
        repository(&packs, &[("a.txt", "a\n")]);
        let pack = packs.join(".git/objects/pack");
        std::fs::remove_dir_all(&pack).unwrap();
        std::os::unix::fs::symlink(outside_git.join("objects/pack"), &pack).unwrap();
        assert_eq!(status(packs).await, Some(HostErrorCode::Unsupported));
    }

    let alternates = project("alternates");
    repository(&alternates, &[("a.txt", "a\n")]);
    std::fs::write(
        alternates.join(".git/objects/info/alternates"),
        format!("{}\n", outside_git.join("objects").display()),
    )
    .unwrap();
    assert_eq!(status(alternates).await, Some(HostErrorCode::Unsupported));

    let common = project("common");
    repository(&common, &[("a.txt", "a\n")]);
    std::fs::write(
        common.join(".git/commondir"),
        format!("{}\n", outside_git.display()),
    )
    .unwrap();
    assert_eq!(status(common).await, Some(HostErrorCode::Unsupported));

    let worktree = project("worktree");
    repository(&worktree, &[("a.txt", "a\n")]);
    let config = worktree.join(".git/config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&format!("[core]\n\tworktree = {}\n", outside.display()));
    std::fs::write(&config, text).unwrap();
    let mut host = workspace_calls(&store, Some(worktree), &[Capability::GitRead]);
    let HostReply::GitStatus(listed) = host.handle(HostRequest::GitStatus).await else {
        panic!("status failed");
    };
    assert!(listed.entries.is_empty(), "{:?}", listed.entries);
}

/// A renamed file is compared with what it was called before.
#[tokio::test]
async fn a_renamed_file_differs_in_what_changed_in_it() {
    let (dir, _store) = store();
    let (kept, old, new) = (unique("kept"), unique("old"), unique("new"));
    repository(dir.path(), &[("before.txt", &format!("{kept}\n{old}\n"))]);
    let repo = gix::open(dir.path()).unwrap();
    let mut index = repo.index_or_empty().unwrap().as_ref().clone();
    let moved = repo.write_blob(format!("{kept}\n{new}\n")).unwrap();
    index.remove_entries(|_, _, _| true);
    index.dangerously_push_entry(
        Default::default(),
        moved.detach(),
        gix::index::entry::Flags::empty(),
        gix::index::entry::Mode::FILE,
        "after.txt".into(),
    );
    index.write(Default::default()).unwrap();
    let diff = async |from: Option<&str>| {
        let root = dir.path().to_path_buf();
        let from = from.map(str::to_owned);
        let diff = super::super::diff(root, "after.txt".into(), from, true);
        diff.await.map(|diff| diff.text)
    };
    let renamed = diff(Some("before.txt")).await.unwrap();
    assert!(
        renamed.contains(&format!(" {kept}\n-{old}\n+{new}\n")),
        "{renamed}"
    );
    let added = diff(None).await.unwrap();
    assert!(added.contains(&format!("+{kept}\n+{new}\n")), "{added}");
    let outside = diff(Some("../before.txt")).await.unwrap_err();
    assert_eq!(outside.code, HostErrorCode::Invalid);
}

/// Run Git's own program in `root`.
fn run(root: &std::path::Path, args: &[&str]) {
    let done = std::process::Command::new("git")
        .args(["-c", "user.name=author", "-c", "user.email="])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", root.join("no-such-file"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(done.status.success(), "{args:?}: {done:?}");
}

/// What the user is told has changed can be compared, also where a tool may
/// not look: in a linked worktree and in a folder of a larger repository.
#[tokio::test]
async fn the_user_can_compare_every_change_they_are_told_of() {
    use a206_core::files::{Area, GitStatus};
    let (dir, store) = store();
    let (main, linked) = (dir.path().join("main"), dir.path().join("linked"));
    let folder = |root: &std::path::Path| root.join("inner folder");
    std::fs::create_dir_all(folder(&main)).unwrap();
    run(&main, &["init", "-q"]);
    let (old, staged, new) = (unique("old"), unique("staged"), unique("new"));
    std::fs::write(main.join("outside.txt"), &old).unwrap();
    std::fs::write(folder(&main).join("a.txt"), &old).unwrap();
    run(&main, &["add", "."]);
    run(&main, &["commit", "-q", "-m", "first"]);
    let path = linked.to_str().unwrap();
    run(&main, &["worktree", "add", "-q", path]);
    // Settings that change what `git status` prints.
    run(&main, &["config", "color.status", "always"]);
    run(&main, &["config", "status.relativePaths", "false"]);
    for root in [&main, &linked] {
        std::fs::write(root.join("outside.txt"), &new).unwrap();
        std::fs::write(folder(root).join("a.txt"), &staged).unwrap();
        run(root, &["add", "inner folder"]);
        std::fs::write(folder(root).join("a.txt"), &new).unwrap();
    }
    let changed = async |root: &std::path::Path| {
        let status = super::super::git_status(root.to_owned()).await.unwrap();
        let mut changed = vec![];
        for change in GitStatus::parse(&status).changes {
            let staged = change.area == Area::Staged;
            let path = change.path.clone();
            let diff = super::super::diff(root.to_owned(), change.path, change.from, staged);
            changed.push((path, change.area, diff.await.unwrap().text));
        }
        changed.sort();
        changed
    };
    let differs = |from: &str, to: &str| format!("@@ -1,1 +1,1 @@\n-{from}\n+{to}\n");
    for root in [&main, &linked] {
        let inner = |path: &str| {
            [
                (path.to_owned(), Area::Staged, differs(&old, &staged)),
                (path.to_owned(), Area::Unstaged, differs(&staged, &new)),
            ]
        };
        let mut whole = inner("inner folder/a.txt").to_vec();
        whole.push(("outside.txt".into(), Area::Unstaged, differs(&old, &new)));
        assert_eq!(changed(root).await, whole);
        assert_eq!(changed(&folder(root)).await, inner("a.txt"));
    }
    // A tool still reads no metadata from outside its project.
    for root in [folder(&main), linked] {
        let mut host = workspace_calls(&store, Some(root), &[Capability::GitRead]);
        let diff = HostRequest::GitDiff {
            path: "a.txt".into(),
            staged: true,
        };
        assert!(code(host.handle(diff).await).is_some());
    }
}

/// Git stores a symbolic link as its target text, so the working-tree side
/// is the link itself, never the file it points to.
#[cfg(unix)]
#[tokio::test]
async fn symbolic_links_diff_as_their_targets() {
    let (dir, store) = store();
    let root = dir.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    let (old, new) = (unique("old"), unique("new"));
    repository(&root, &[(old.as_str(), "contents\n")]);
    let repo = gix::open(&root).unwrap();
    let mut index = repo.index_or_empty().unwrap().as_ref().clone();
    let target = repo.write_blob(old.as_bytes()).unwrap().detach();
    index.dangerously_push_entry(
        Default::default(),
        target,
        gix::index::entry::Flags::empty(),
        gix::index::entry::Mode::SYMLINK,
        "link".into(),
    );
    index.sort_entries();
    index.write(Default::default()).unwrap();
    std::fs::write(root.join(&new), "other\n").unwrap();
    std::os::unix::fs::symlink(&old, root.join("link")).unwrap();
    let mut host = workspace_calls(&store, Some(root.clone()), &[Capability::GitRead]);
    let diff = || HostRequest::GitDiff {
        path: "link".into(),
        staged: false,
    };
    assert_eq!(
        host.handle(diff()).await,
        HostReply::Diff(GitDiff::default())
    );
    std::fs::remove_file(root.join("link")).unwrap();
    std::os::unix::fs::symlink(&new, root.join("link")).unwrap();
    let HostReply::Diff(changed) = host.handle(diff()).await else {
        panic!("diff failed");
    };
    assert!(
        changed.text.contains(&format!("-{old}")) && changed.text.contains(&format!("+{new}")),
        "{}",
        changed.text
    );
}

#[tokio::test]
async fn oversized_blobs_are_refused() {
    let (dir, store) = store();
    let root = dir.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    // The documented per-side limit, written out so the test pins it.
    let big = "x".repeat(512 * 1024 + 1);
    repository(&root, &[("big.txt", big.as_str())]);
    let mut host = workspace_calls(&store, Some(root), &[Capability::GitRead]);
    assert_eq!(
        code(
            host.handle(HostRequest::GitDiff {
                path: "big.txt".into(),
                staged: true
            })
            .await
        ),
        Some(HostErrorCode::TooLarge)
    );
}

/// The metadata walk stops once the call's deadline passes or its caller is
/// gone, rather than finishing a slow traversal first.
#[test]
fn the_metadata_check_stops_when_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    repository(dir.path(), &[("a.txt", "a\n")]);
    let git_dir = dir.path().join(".git");
    let flag = std::sync::atomic::AtomicBool::new(false);
    assert!(super::super::git::contained(&git_dir, &flag).is_ok());
    flag.store(true, std::sync::atomic::Ordering::Relaxed);
    let refused = super::super::git::contained(&git_dir, &flag).unwrap_err();
    assert_eq!(refused.code, HostErrorCode::Budget);
}
