//! Routing file host calls by path: a relative path names a project file, an
//! absolute one (or one starting with `~/`) a file in the project or in a
//! folder the user granted the conversation (FILE-040, FILE-041).
use super::failure;
use a206_core::folders::FolderAccess;
use a206_extensions::abi::{HostErrorCode, HostFailure, HostReply, HostRequest};
use std::path::{Path, PathBuf};

/// Where a file call goes.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Routed {
    /// The granted folder the call is confined to; `None` for the project.
    pub folder: Option<PathBuf>,
    /// The directory the caller's absolute paths were relative to, put back
    /// in front of the paths a reply names; `None` for relative paths.
    pub shown: Option<PathBuf>,
}

/// The paths a file request names, to be rewritten in place.
fn paths(request: &mut HostRequest) -> Vec<&mut String> {
    match request {
        HostRequest::ReadFile { path }
        | HostRequest::ListDirectory { path }
        | HostRequest::StatPath { path }
        | HostRequest::DiskSpace { path }
        | HostRequest::Search { path, .. }
        | HostRequest::SearchPattern { path, .. }
        | HostRequest::Find { path, .. }
        | HostRequest::WriteFile { path, .. }
        | HostRequest::EditFile { path, .. }
        | HostRequest::CreateDirectory { path }
        | HostRequest::DeletePath { path, .. }
        | HostRequest::WebDownload { path, .. } => vec![path],
        HostRequest::MovePath { from, to, .. } | HostRequest::CopyPath { from, to, .. } => {
            vec![from, to]
        }
        HostRequest::PatchFiles { files, .. } => files.iter_mut().map(|f| &mut f.path).collect(),
        _ => vec![],
    }
}

/// Route `request`, rewriting its absolute paths relative to the project or
/// to the granted folder that holds them all. `write` says whether the call
/// changes files; `held` reads the folders the caller holds now.
pub(super) fn route(
    request: &mut HostRequest,
    write: bool,
    project: Option<&Path>,
    home: Option<&Path>,
    held: impl FnOnce() -> Vec<FolderAccess>,
) -> Result<Routed, HostFailure> {
    let mut paths = paths(request);
    let mut absolute = Vec::with_capacity(paths.len());
    for path in &paths {
        match crate::folders::absolute(path, home) {
            None => {}
            Some(Ok(clean)) => absolute.push(clean),
            Some(Err(_)) => {
                return Err(failure(
                    HostErrorCode::Invalid,
                    "a path may not contain `..`",
                ));
            }
        }
    }
    if absolute.is_empty() {
        return Ok(Routed::default());
    }
    if absolute.len() != paths.len() {
        return Err(failure(
            HostErrorCode::Invalid,
            "give every path of one call as absolute, or every one relative to the project",
        ));
    }
    let relative = |root: &Path, path: &Path| -> Option<String> {
        Some(path.strip_prefix(root).ok()?.to_str()?.to_owned())
    };
    let rewrite = |paths: &mut Vec<&mut String>, root: &Path| -> Option<()> {
        let rewritten: Vec<String> = absolute
            .iter()
            .map(|path| relative(root, path))
            .collect::<Option<_>>()?;
        for (path, new) in paths.iter_mut().zip(rewritten) {
            **path = new;
        }
        Some(())
    };
    if let Some(project) = project {
        // Project files are reached only as project files, under the
        // project's own grant, even through a folder that holds the project.
        let inside = absolute.iter().filter(|p| p.starts_with(project)).count();
        if inside == absolute.len() && rewrite(&mut paths, project).is_some() {
            return Ok(Routed {
                folder: None,
                shown: Some(project.to_owned()),
            });
        }
        if inside > 0 {
            return Err(failure(
                HostErrorCode::Invalid,
                "one call may not name both project files and files outside the project",
            ));
        }
        // A writable ancestor folder grant must never delete or relocate a
        // directory that encloses the conversation's project root.
        if write && absolute.iter().any(|p| project.starts_with(p)) {
            return Err(failure(
                HostErrorCode::Denied,
                "cannot modify or remove a directory containing the project through a folder grant",
            ));
        }
    }
    let folders = held();
    // The nearest folder that holds every path with the access needed, so
    // the order of a patch's files never changes where it goes.
    let root = folders
        .iter()
        .filter(|folder| folder.write || !write)
        .filter(|folder| absolute.iter().all(|path| path.starts_with(&folder.path)))
        .max_by_key(|folder| folder.path.components().count())
        .map(|folder| folder.path.clone());
    let Some(root) = root.filter(|root| rewrite(&mut paths, root).is_some()) else {
        let access = if write { "write" } else { "read" };
        return Err(failure(
            HostErrorCode::Denied,
            &format!(
                "this conversation may not {access} there: it is outside the project and every folder granted to it; ask the user with `request_folder_access`"
            ),
        ));
    };
    Ok(Routed {
        folder: Some(root.clone()),
        shown: Some(root),
    })
}

/// Put `shown` back in front of the paths `reply` names.
pub(super) fn show(reply: &mut HostReply, shown: &Path) {
    let full = |path: &mut String| {
        *path = shown.join(&*path).display().to_string();
    };
    match reply {
        HostReply::Found(found) => found.entries.iter_mut().for_each(|e| full(&mut e.path)),
        HostReply::Matches(result) => result.matches.iter_mut().for_each(|m| full(&mut m.path)),
        HostReply::Patched(result) => {
            result.changed.iter_mut().for_each(full);
            if let Some(failed) = &mut result.failed {
                full(&mut failed.path);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &str) -> HostRequest {
        HostRequest::ReadFile { path: path.into() }
    }
    fn folder(path: &str, write: bool) -> FolderAccess {
        FolderAccess {
            path: path.into(),
            write,
        }
    }

    #[test]
    fn relative_paths_stay_in_the_project() {
        let mut request = read("src/main.rs");
        let routed = route(&mut request, false, None, None, || panic!("not read")).unwrap();
        assert_eq!(routed, Routed::default());
        assert_eq!(request, read("src/main.rs"));
    }

    #[test]
    fn absolute_paths_reach_only_the_project_or_a_granted_folder() {
        let project = Path::new("/p");
        let held = || vec![folder("/docs", false), folder("/notes", true)];
        let mut request = read("/p/src/a.rs");
        let routed = route(&mut request, false, Some(project), None, held).unwrap();
        assert_eq!((routed.folder, request), (None, read("src/a.rs")));

        let mut request = read("~/x.txt");
        let routed = route(
            &mut request,
            false,
            Some(project),
            Some(Path::new("/docs")),
            held,
        );
        assert_eq!(routed.unwrap().folder, Some("/docs".into()));
        assert_eq!(request, read("x.txt"));

        let mut request = HostRequest::WriteFile {
            path: "/docs/a".into(),
            contents: Default::default(),
            overwrite: false,
        };
        let refused = route(&mut request, true, None, None, held).unwrap_err();
        assert_eq!(refused.code, HostErrorCode::Denied, "read-only folder");

        for outside in ["/etc/passwd", "/docsx/a", "/docs/../etc"] {
            let mut request = read(outside);
            assert!(
                route(&mut request, false, None, None, held).is_err(),
                "{outside}"
            );
            assert_eq!(request, read(outside), "nothing rewritten on refusal");
        }
    }

    #[test]
    fn a_patch_stays_in_one_folder() {
        use a206_extensions::abi::{FileChange, FilePatch};
        let patch = |paths: &[&str]| HostRequest::PatchFiles {
            files: paths
                .iter()
                .map(|path| FilePatch {
                    path: (*path).into(),
                    change: FileChange::Modify,
                    hunks: vec![],
                })
                .collect(),
            check_only: false,
        };
        let held = || vec![folder("/a", true), folder("/b", true)];
        let mut request = patch(&["/a/x", "/a/y/z"]);
        assert_eq!(
            route(&mut request, true, None, None, held).unwrap().folder,
            Some("/a".into())
        );
        assert_eq!(request, patch(&["x", "y/z"]));
        // Nested grants: `/a` writes, `/a/r` only reads. The patch goes to
        // `/a` whichever file comes first.
        let nested = || vec![folder("/a", true), folder("/a/r", false)];
        for order in [["/a/r/x", "/a/y"], ["/a/y", "/a/r/x"]] {
            let mut request = patch(&order);
            assert_eq!(
                route(&mut request, true, None, None, nested)
                    .unwrap()
                    .folder,
                Some("/a".into()),
                "{order:?}"
            );
        }
        // A folder holding the project never reaches project files: they
        // go to the project, and a call naming both is refused.
        let project = Path::new("/a/p");
        let mut request = patch(&["/a/p/src/x"]);
        let routed = route(&mut request, true, Some(project), None, held).unwrap();
        assert_eq!((routed.folder, request), (None, patch(&["src/x"])));
        let mut request = patch(&["/a/x", "/a/p/src/x"]);
        assert!(route(&mut request, true, Some(project), None, held).is_err());
        for mixed in [&["/a/x", "/b/y"][..], &["/a/x", "y"][..]] {
            let mut request = patch(mixed);
            assert!(
                route(&mut request, true, None, None, held).is_err(),
                "{mixed:?}"
            );
        }
    }

    #[test]
    fn write_through_ancestor_folder_grant_cannot_target_directory_containing_project() {
        let project = Path::new("/work/proj");
        let held = || vec![folder("/work", true)];
        let mut del = HostRequest::DeletePath {
            path: "/work".into(),
            recursive: true,
        };
        assert_eq!(
            route(&mut del, true, Some(project), None, held)
                .unwrap_err()
                .code,
            HostErrorCode::Denied
        );
        let mut mv = HostRequest::MovePath {
            from: "/work".into(),
            to: "/work/other".into(),
            overwrite: false,
        };
        assert_eq!(
            route(&mut mv, true, Some(project), None, held)
                .unwrap_err()
                .code,
            HostErrorCode::Denied
        );
        // Sibling outside the project remains reachable through the folder grant.
        let mut sibling = HostRequest::DeletePath {
            path: "/work/sibling".into(),
            recursive: true,
        };
        assert_eq!(
            route(&mut sibling, true, Some(project), None, held)
                .unwrap()
                .folder,
            Some(PathBuf::from("/work"))
        );
    }
}
