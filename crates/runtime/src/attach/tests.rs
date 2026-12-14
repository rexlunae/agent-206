use super::*;
use uuid::Uuid;

fn name() -> String {
    Uuid::new_v4().simple().to_string()
}

struct Layout {
    _base: tempfile::TempDir,
    rules: Rules,
    project: PathBuf,
    home: PathBuf,
}

fn layout() -> Layout {
    let base = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(base.path()).unwrap();
    let home = root.join(name());
    let project = home.join(name());
    let state = home.join(name());
    let secret = home.join(name());
    for path in [&project, &state, &secret] {
        std::fs::create_dir_all(path).unwrap();
    }
    Layout {
        _base: base,
        rules: Rules {
            project: Some(project.clone()),
            home: Some(home.clone()),
            state_root: state,
            hidden: vec![secret],
        },
        project,
        home,
    }
}

fn text(attached: Attached) -> TextAttachment {
    match attached {
        Attached::Text(text) => text,
        Attached::Image { .. } => panic!("expected text"),
    }
}

#[test]
fn a_project_file_is_attached_with_its_canonical_path() {
    let layout = layout();
    let (file, body) = (format!("{}.txt", name()), name());
    std::fs::write(layout.project.join(&file), &body).unwrap();
    let attached = text(read(&layout.rules, &file, MAX_ROOM).unwrap());
    assert_eq!(attached.name, file);
    assert_eq!(attached.text, body);
    let path = attached.path.unwrap();
    assert_eq!(path.kind, PathKind::File);
    assert_eq!(path.path, layout.project.join(&file).display().to_string());
}

#[test]
fn a_folder_lists_everything_but_ignored_files_and_includes_their_text() {
    let layout = layout();
    let folder = layout.project.join("src");
    std::fs::create_dir_all(folder.join("nested")).unwrap();
    std::fs::create_dir_all(layout.project.join(".git")).unwrap();
    let (kept, ignored, nested) = (name(), name(), name());
    std::fs::write(
        layout.project.join(".gitignore"),
        format!("{ignored}.txt\n"),
    )
    .unwrap();
    std::fs::write(folder.join(format!("{kept}.txt")), &kept).unwrap();
    std::fs::write(folder.join(format!("{ignored}.txt")), &ignored).unwrap();
    std::fs::write(folder.join("nested").join("a.txt"), &nested).unwrap();
    std::fs::write(folder.join("blob.bin"), [0_u8, 1, 2]).unwrap();
    let attached = text(read(&layout.rules, "src", MAX_ROOM).unwrap());
    assert_eq!(attached.name, "src/");
    assert!(attached.text.contains(&format!("{kept}.txt\n")));
    assert!(
        attached
            .text
            .contains(&format!("==> {kept}.txt <==\n{kept}"))
    );
    assert!(
        attached
            .text
            .contains(&format!("==> nested/a.txt <==\n{nested}"))
    );
    assert!(attached.text.contains("blob.bin (binary, not included)"));
    assert!(!attached.text.contains(&ignored));
    let path = attached.path.unwrap();
    assert_eq!(
        (path.kind, path.included, path.omitted),
        (PathKind::Directory, 2, 1)
    );
}

#[test]
fn a_folder_keeps_within_its_room_leaving_out_later_files() {
    let layout = layout();
    let folder = layout.project.join(name());
    std::fs::create_dir_all(&folder).unwrap();
    let (first, second) = ("a".repeat(600), "b".repeat(600));
    std::fs::write(folder.join("a.txt"), &first).unwrap();
    std::fs::write(folder.join("b.txt"), &second).unwrap();
    let room = 1000;
    let typed = folder.display().to_string();
    let attached = text(read(&layout.rules, &typed, room).unwrap());
    assert!(attached.text.len() <= room);
    assert!(attached.text.contains(&first));
    assert!(!attached.text.contains(&second));
    assert!(attached.text.contains("b.txt (too large, not included)"));
    let path = attached.path.unwrap();
    assert_eq!((path.included, path.omitted), (1, 1));
}

#[test]
fn an_image_file_is_returned_for_staging() {
    let layout = layout();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend(name().bytes());
    std::fs::write(layout.project.join("picture.png"), &png).unwrap();
    match read(&layout.rules, "picture.png", 16).unwrap() {
        Attached::Image { name, data } => assert_eq!((name.as_str(), data), ("picture.png", png)),
        Attached::Text(_) => panic!("expected an image"),
    }
}

#[test]
fn binary_and_oversized_files_are_refused() {
    let layout = layout();
    std::fs::write(layout.project.join("blob"), [0_u8, 159, 146, 150]).unwrap();
    std::fs::write(layout.project.join("big.txt"), "x".repeat(64)).unwrap();
    assert!(matches!(
        read(&layout.rules, "blob", MAX_ROOM),
        Err(AttachError::Binary { .. })
    ));
    assert!(matches!(
        read(&layout.rules, "big.txt", 63),
        Err(AttachError::TooLarge { .. })
    ));
}

#[test]
fn protected_paths_and_folders_holding_them_are_refused() {
    let layout = layout();
    let secret = layout.rules.hidden[0].join("key");
    std::fs::write(&secret, name()).unwrap();
    let state_file = layout.rules.state_root.join("state");
    std::fs::write(&state_file, name()).unwrap();
    for path in [&secret, &state_file] {
        assert!(matches!(
            read(&layout.rules, &path.display().to_string(), MAX_ROOM),
            Err(AttachError::Protected { .. })
        ));
    }
    for folder in ["~", &layout.home.parent().unwrap().display().to_string()] {
        assert!(matches!(
            read(&layout.rules, folder, MAX_ROOM),
            Err(AttachError::TooBroad { .. })
        ));
    }
    // A symlink into a protected path is refused as its target.
    let link = layout.project.join(name());
    std::os::unix::fs::symlink(&secret, &link).unwrap();
    assert!(matches!(
        read(&layout.rules, &link.display().to_string(), MAX_ROOM),
        Err(AttachError::Protected { .. })
    ));
}

#[test]
fn a_file_in_home_outside_the_project_may_be_attached() {
    let layout = layout();
    let file = format!("{}.md", name());
    std::fs::write(layout.home.join(&file), "notes").unwrap();
    let attached = text(read(&layout.rules, &format!("~/{file}"), MAX_ROOM).unwrap());
    assert_eq!(attached.text, "notes");
}

#[test]
fn relative_paths_need_a_project() {
    let mut layout = layout();
    layout.rules.project = None;
    assert!(matches!(
        read(&layout.rules, "anything", MAX_ROOM),
        Err(AttachError::NoProject { .. })
    ));
    assert!(suggest(&layout.rules, "an").unwrap().is_empty());
}

#[test]
fn suggestions_complete_the_last_part_and_hide_protected_and_hidden_entries() {
    let layout = layout();
    let prefix = name();
    std::fs::create_dir_all(layout.project.join(format!("{prefix}-dir"))).unwrap();
    std::fs::write(layout.project.join(format!("{prefix}-file")), "").unwrap();
    std::fs::write(layout.project.join(format!(".{prefix}")), "").unwrap();
    let found = suggest(&layout.rules, &prefix[..8]).unwrap();
    assert_eq!(
        found,
        vec![
            PathSuggestion {
                path: format!("{prefix}-dir/"),
                kind: PathKind::Directory
            },
            PathSuggestion {
                path: format!("{prefix}-file"),
                kind: PathKind::File
            },
        ]
    );
    assert_eq!(
        suggest(&layout.rules, &format!(".{}", &prefix[..8]))
            .unwrap()
            .len(),
        1
    );
    // In home, the state directory and the credential path never appear.
    let home: Vec<String> = suggest(&layout.rules, "~/")
        .unwrap()
        .into_iter()
        .map(|found| found.path)
        .collect();
    let project = layout.project.file_name().unwrap().to_string_lossy();
    assert_eq!(home, vec![format!("~/{project}/")]);
}

#[test]
fn credentials_in_attached_files_are_removed_and_named() {
    let layout = layout();
    let folder = layout.project.join(name());
    std::fs::create_dir_all(&folder).unwrap();
    let token = format!("ghp_{}{}", name(), &name()[..4]);
    std::fs::write(folder.join("hosts.yml"), format!("oauth_token: {token}\n")).unwrap();
    let typed = folder.display().to_string();
    let attached = text(read(&layout.rules, &typed, MAX_ROOM).unwrap());
    assert!(!attached.text.contains(&token));
    assert_eq!(attached.redacted, vec!["github_token".to_owned()]);
    let file = text(read(&layout.rules, &format!("{typed}/hosts.yml"), MAX_ROOM).unwrap());
    assert!(!file.text.contains(&token));
    assert_eq!(file.redacted, vec!["github_token".to_owned()]);
}

#[test]
fn a_listing_cut_to_fit_says_so() {
    let layout = layout();
    let folder = layout.project.join(name());
    std::fs::create_dir_all(&folder).unwrap();
    for _ in 0..40 {
        std::fs::write(folder.join(name()), "").unwrap();
    }
    let typed = folder.display().to_string();
    let room = 600;
    let attached = text(read(&layout.rules, &typed, room).unwrap());
    assert!(attached.text.len() <= room);
    assert!(attached.text.ends_with(CUT), "{}", attached.text);
    assert!(attached.path.unwrap().truncated);
    // Not even the heading fits: refused rather than sent empty.
    assert!(matches!(
        read(&layout.rules, &typed, 40),
        Err(AttachError::TooLarge { .. })
    ));
}

#[test]
fn a_project_inside_a_checkout_keeps_the_checkouts_ignore_rules() {
    let mut layout = layout();
    let checkout = layout.project.clone();
    std::fs::create_dir_all(checkout.join(".git")).unwrap();
    let ignored = name();
    std::fs::write(checkout.join(".gitignore"), format!("*.{ignored}\n")).unwrap();
    let app = checkout.join("packages").join("app");
    std::fs::create_dir_all(app.join("docs")).unwrap();
    std::fs::write(
        app.join("docs").join(format!("index.{ignored}")),
        "generated",
    )
    .unwrap();
    std::fs::write(app.join("docs").join("kept.md"), "kept").unwrap();
    layout.rules.project = Some(app);
    let attached = text(read(&layout.rules, "docs", MAX_ROOM).unwrap());
    assert!(attached.text.contains("kept.md"));
    assert!(!attached.text.contains(&ignored), "{}", attached.text);
}

#[test]
fn stored_metadata_counts_the_path() {
    let short = TextAttachment::new(name(), String::new());
    let mut long = short.clone();
    long.path = Some(AttachedPath {
        path: "/".repeat(600),
        kind: PathKind::File,
        included: 1,
        omitted: 0,
        truncated: false,
    });
    assert!(metadata_size(&long) >= metadata_size(&short) + 600);
}

#[test]
fn a_file_that_grows_when_credentials_are_removed_must_still_fit() {
    let layout = layout();
    let body = format!("key AKIA{}\n", "A".repeat(16));
    std::fs::write(layout.project.join("keys.txt"), &body).unwrap();
    assert!(matches!(
        read(&layout.rules, "keys.txt", body.len()),
        Err(AttachError::TooLarge { .. })
    ));
    let attached = text(read(&layout.rules, "keys.txt", MAX_ROOM).unwrap());
    assert_eq!(attached.text, "key [redacted aws_access_key]\n");
}
