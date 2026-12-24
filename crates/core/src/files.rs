//! A project's files and its Git changes, as clients show them.
pub use a206_extension_abi::{DirEntry, EntryKind, GitDiff};

/// What Git says of a project, read from the text `Command::GitStatus`
/// answers with (`git status --short --branch`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatus {
    pub branch: Option<Branch>,
    /// In the order Git lists them. A file that is staged and changed again
    /// is in it twice.
    pub changes: Vec<Change>,
}

/// The branch a project is on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Branch {
    /// `None` when a commit is checked out rather than a branch.
    pub name: Option<String>,
    /// The branch has no commit yet.
    pub unborn: bool,
    pub upstream: Option<Upstream>,
}

/// The remote branch a branch follows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Upstream {
    pub name: String,
    /// Commits it does not have yet.
    pub ahead: u32,
    /// Commits only it has.
    pub behind: u32,
    /// It was deleted.
    pub gone: bool,
}

/// One path that differs from the last commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub area: Area,
    pub kind: ChangeKind,
    /// Below the project, `/`-separated; a folder Git does not track ends
    /// with `/`.
    pub path: String,
    /// What it was called before a rename, or was copied from.
    pub from: Option<String>,
}

/// Where a change is, in the order clients list them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Area {
    /// Both sides of a merge changed it.
    Conflict,
    /// In the index: part of the next commit.
    Staged,
    /// In the working tree only.
    Unstaged,
    /// Git does not track it.
    Untracked,
}

impl Area {
    pub const ALL: [Self; 4] = [
        Self::Conflict,
        Self::Staged,
        Self::Unstaged,
        Self::Untracked,
    ];

    pub fn words(self) -> &'static str {
        match self {
            Self::Conflict => "In conflict",
            Self::Staged => "Staged",
            Self::Unstaged => "Not staged",
            Self::Untracked => "Not tracked",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    /// A file became a link, or the other way around.
    Type,
}

impl ChangeKind {
    fn of(code: u8) -> Option<Self> {
        Some(match code {
            // `m` and `?`: a submodule with changes or new files in it.
            b'M' | b'm' | b'?' => Self::Modified,
            b'A' => Self::Added,
            b'D' => Self::Deleted,
            b'R' => Self::Renamed,
            b'C' => Self::Copied,
            b'T' => Self::Type,
            _ => return None,
        })
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::Modified => "Changed",
            Self::Added => "New",
            Self::Deleted => "Deleted",
            Self::Renamed => "Renamed",
            Self::Copied => "Copied",
            Self::Type => "Type changed",
        }
    }
}

impl GitStatus {
    pub fn parse(text: &str) -> Self {
        let mut status = Self::default();
        for line in text.lines() {
            if let Some(branch) = line.strip_prefix("## ") {
                status.branch = Some(Branch::parse(branch));
            } else {
                status
                    .changes
                    .extend(changes(line).into_iter().flatten().flatten());
            }
        }
        status
    }

    /// The changes in `area`.
    pub fn within(&self, area: Area) -> impl Iterator<Item = &Change> {
        self.changes.iter().filter(move |c| c.area == area)
    }
}

/// What a line of the short format tells: at most one change in the index and
/// one in the working tree.
fn changes(line: &str) -> Option<[Option<Change>; 2]> {
    let (&[index, tree], paths) = line.as_bytes().split_first_chunk::<2>()?;
    let paths = std::str::from_utf8(paths).ok()?.strip_prefix(' ')?;
    let (first, rest) = path(paths)?;
    // A renamed or copied file: where it was, then where it is.
    let (from, path) = match rest.strip_prefix(" -> ") {
        Some(rest) => (Some(first), self::path(rest)?.0),
        None => (None, first),
    };
    let change = |area, kind| Change {
        area,
        kind,
        path: path.clone(),
        from: from
            .clone()
            .filter(|_| matches!(kind, ChangeKind::Renamed | ChangeKind::Copied)),
    };
    if (index, tree) == (b'?', b'?') {
        return Some([Some(change(Area::Untracked, ChangeKind::Added)), None]);
    }
    if index == b'U' || tree == b'U' || matches!((index, tree), (b'A', b'A') | (b'D', b'D')) {
        let kind = match (index, tree) {
            (b'D', _) | (_, b'D') => ChangeKind::Deleted,
            (b'A', _) | (_, b'A') => ChangeKind::Added,
            _ => ChangeKind::Modified,
        };
        return Some([Some(change(Area::Conflict, kind)), None]);
    }
    Some([
        ChangeKind::of(index).map(|kind| change(Area::Staged, kind)),
        ChangeKind::of(tree).map(|kind| change(Area::Unstaged, kind)),
    ])
}

/// The path `text` starts with, and what follows it. Git quotes a path with
/// special characters in it as C does.
fn path(text: &str) -> Option<(String, &str)> {
    let Some(quoted) = text.strip_prefix('"') else {
        let end = text.find(" -> ").unwrap_or(text.len());
        return Some((text[..end].to_owned(), &text[end..]));
    };
    let bytes = quoted.as_bytes();
    let mut path = Vec::new();
    let mut at = 0;
    loop {
        match *bytes.get(at)? {
            b'"' => break,
            b'\\' => {
                let escaped = *bytes.get(at + 1)?;
                at += 1;
                path.push(match escaped {
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 0x0b,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    b'0'..=b'7' => {
                        let digits = std::str::from_utf8(bytes.get(at..at + 3)?).ok()?;
                        at += 2;
                        u8::from_str_radix(digits, 8).ok()?
                    }
                    other => other,
                });
            }
            byte => path.push(byte),
        }
        at += 1;
    }
    Some((
        String::from_utf8_lossy(&path).into_owned(),
        &quoted[at + 1..],
    ))
}

impl Branch {
    /// The first line, without its `## `.
    fn parse(line: &str) -> Self {
        if line == "HEAD (no branch)" {
            return Self::default();
        }
        let unborn = ["No commits yet on ", "Initial commit on "]
            .iter()
            .find_map(|start| line.strip_prefix(start));
        // A branch name holds neither spaces nor `..`.
        let (branch, about) = unborn.unwrap_or(line).split_once(' ').map_or_else(
            || (unborn.unwrap_or(line), ""),
            |(branch, about)| (branch, about),
        );
        let (name, upstream) = match branch.split_once("...") {
            Some((name, upstream)) => (name, Some(upstream)),
            None => (branch, None),
        };
        let about = about.trim_start_matches('[').trim_end_matches(']');
        let commits = |which: &str| {
            about
                .split(", ")
                .find_map(|part| part.strip_prefix(which)?.trim().parse().ok())
                .unwrap_or(0)
        };
        Self {
            name: Some(name.to_owned()),
            unborn: unborn.is_some(),
            upstream: upstream.map(|name| Upstream {
                name: name.to_owned(),
                ahead: commits("ahead"),
                behind: commits("behind"),
                gone: about == "gone",
            }),
        }
    }
}

impl Upstream {
    /// How far apart the two branches are.
    pub fn words(&self) -> String {
        match (self.gone, self.ahead, self.behind) {
            (true, ..) => format!("{} is gone", self.name),
            (_, 0, 0) => format!("Up to date with {}", self.name),
            (_, ahead, 0) => format!("{ahead} ahead of {}", self.name),
            (_, 0, behind) => format!("{behind} behind {}", self.name),
            (_, ahead, behind) => format!("{ahead} ahead of {}, {behind} behind", self.name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(area: Area, kind: ChangeKind, path: &str) -> Change {
        Change {
            area,
            kind,
            path: path.into(),
            from: None,
        }
    }

    #[test]
    fn a_status_lists_changes_where_they_are() {
        let status = GitStatus::parse(concat!(
            "## main...origin/main [ahead 2, behind 1]\n",
            "M  staged.rs\n",
            " M changed here.rs\n",
            "MM both.rs\n",
            " D gone.rs\n",
            "R  old name.rs -> new name.rs\n",
            "UU fought.rs\n",
            "?? notes/\n",
        ));
        let branch = status.branch.clone().unwrap();
        assert_eq!(branch.name.as_deref(), Some("main"));
        assert_eq!(
            branch.upstream.unwrap().words(),
            "2 ahead of origin/main, 1 behind"
        );
        assert_eq!(
            status.changes,
            [
                change(Area::Staged, ChangeKind::Modified, "staged.rs"),
                change(Area::Unstaged, ChangeKind::Modified, "changed here.rs"),
                change(Area::Staged, ChangeKind::Modified, "both.rs"),
                change(Area::Unstaged, ChangeKind::Modified, "both.rs"),
                change(Area::Unstaged, ChangeKind::Deleted, "gone.rs"),
                Change {
                    from: Some("old name.rs".into()),
                    ..change(Area::Staged, ChangeKind::Renamed, "new name.rs")
                },
                change(Area::Conflict, ChangeKind::Modified, "fought.rs"),
                change(Area::Untracked, ChangeKind::Added, "notes/"),
            ]
        );
    }

    #[test]
    fn quoted_paths_are_read_as_they_are_on_disk() {
        let status = GitStatus::parse(concat!(
            "?? \"caf\\303\\251 \\\"bar\\\".md\"\n",
            "R  \"a\\tb\" -> \"c -> d\"\n",
            "?? \"cut short\\\n",
        ));
        assert_eq!(status.changes.len(), 2);
        assert_eq!(status.changes[0].path, "café \"bar\".md");
        assert_eq!(status.changes[1].path, "c -> d");
        assert_eq!(status.changes[1].from.as_deref(), Some("a\tb"));
    }

    #[test]
    fn a_branch_says_what_it_follows() {
        let branch = |line: &str| GitStatus::parse(line).branch.unwrap();
        assert_eq!(branch("## HEAD (no branch)"), Branch::default());
        let new = branch("## No commits yet on trunk");
        assert!(new.unborn);
        assert_eq!(new.name.as_deref(), Some("trunk"));
        let alone = branch("## fix/a.b");
        assert_eq!(alone.name.as_deref(), Some("fix/a.b"));
        assert_eq!(alone.upstream, None);
        let words = |line| branch(line).upstream.unwrap().words();
        assert_eq!(words("## a...o/a [gone]"), "o/a is gone");
        assert_eq!(words("## a...o/a"), "Up to date with o/a");
        assert_eq!(words("## a...o/a [behind 3]"), "3 behind o/a");
    }
}
