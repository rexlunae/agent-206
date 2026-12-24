//! The sample projects' files, their changes and what is remembered in them.
//! The second project has no repository and remembers nothing.
use a206_core::extension::Value;
use a206_core::files::{DirEntry, EntryKind, GitDiff};
use a206_core::{Command, ErrorKind, ErrorReport, Id, Reply};
use std::collections::BTreeMap;

const APP: [(&str, &str); 14] = [
    (".gitignore", "/target\n"),
    (
        "Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\"]\n\n[workspace.lints.rust]\nunsafe_code = \"forbid\"\n",
    ),
    (
        "MEMORY.md",
        "# Memory\n\n- The web client stays on Dioxus.\n- Release notes follow [the decisions](memory/decisions.md).\n",
    ),
    (
        "README.md",
        "# Agent 206\n\nAgents that work beside you.\n\n## Start\n\n```sh\ncargo run -- desktop\n```\n\nSee [the status](docs/status.md) and [the source](crates/desktop/src/main.rs).\n",
    ),
    ("crates/desktop/src/empty.rs", ""),
    (
        "crates/desktop/src/main.rs",
        r#"//! The desktop app.
use std::collections::BTreeMap;

/// How many rows a list shows before it scrolls.
const ROWS: usize = 24;

#[derive(Debug, Clone, Default)]
pub struct Rail {
    pub entries: BTreeMap<String, usize>,
    open: bool,
}

impl Rail {
    /// Add an entry named `label` at the end.
    pub fn add(&mut self, label: &str) -> usize {
        let at = self.entries.len();
        self.entries.insert(label.to_owned(), at);
        at
    }
}

fn main() {
    let mut rail = Rail::default();
    for label in ["Home", "Chat", "Inbox"] {
        rail.add(label);
    }
    // One line for each entry.
    println!("{} of {ROWS} rows: {rail:?}", rail.entries.len());
}
"#,
    ),
    (
        "crates/desktop/src/rail.rs",
        "pub fn width() -> f32 {\n    64.0\n}\n",
    ),
    (
        "docs/status.md",
        "# Status\n\n| Page | State |\n| --- | --- |\n| Chat | Done |\n| Files | Under way |\n",
    ),
    ("docs/logo.png", "\0"),
    (
        "memory/decisions.md",
        "# Decisions\n\n## Release notes\n\nRelease notes name what changed for the reader, not the files.\n\n## Window\n\nThe rail shrinks to icons beside a list.\n",
    ),
    (
        "memory/people/reviewers.md",
        "# Reviewers\n\n- Ask for a review before a release.\n",
    ),
    ("notes/ideas.txt", "A page for files.\n"),
    (
        "scripts/build.sh",
        "#!/bin/sh\nset -eu\ncargo build --release \"$@\"\n",
    ),
    ("target/.keep", ""),
];

const SITE: [(&str, &str); 2] = [
    (
        "index.html",
        "<!doctype html>\n<title>Website</title>\n<h1 class=\"hero\">Hello</h1>\n",
    ),
    ("style.css", ".hero {\n  color: rebeccapurple;\n}\n"),
];

const STATUS: &str = "## files-page...origin/files-page [ahead 2, behind 1]
M  crates/desktop/src/main.rs
A  crates/desktop/src/rail.rs
R  scripts/make.sh -> scripts/build.sh
 M crates/desktop/src/main.rs
 M docs/status.md
 M docs/logo.png
 D docs/old-status.md
?? notes/
";

const STAGED: &str = r#"@@ -4,5 +4,5 @@
 /// How many rows a list shows before it scrolls.
-const ROWS: usize = 12;
+const ROWS: usize = 24;
 
 #[derive(Debug, Clone, Default)]
 pub struct Rail {
"#;

const UNSTAGED: &str = r#"@@ -20,8 +20,9 @@
 
 fn main() {
     let mut rail = Rail::default();
-    for label in ["Home", "Chat"] {
+    for label in ["Home", "Chat", "Inbox"] {
         rail.add(label);
     }
-    println!("{} rows", rail.entries.len());
+    // One line for each entry.
+    println!("{} of {ROWS} rows: {rail:?}", rail.entries.len());
 }
"#;

const DOCUMENT: &str = "@@ -4,2 +4,3 @@
 | --- | --- |
 | Chat | Done |
+| Files | Under way |
";

const DELETED: &str = "@@ -1,3 +0,0 @@
-# Status
-
-Nothing is done yet.
";

fn failure(kind: ErrorKind, message: &str) -> ErrorReport {
    ErrorReport::new(kind, message)
}

/// What is directly in the folder `path` of `files`.
fn entries(files: &[(&str, &str)], path: &str, repository: bool) -> Option<Vec<DirEntry>> {
    let below = if path.is_empty() {
        String::new()
    } else {
        format!("{path}/")
    };
    let mut found = BTreeMap::new();
    if path.is_empty() && repository {
        found.insert(".git", (EntryKind::Directory, None));
    }
    for (file, text) in files {
        let Some(rest) = file.strip_prefix(&below) else {
            continue;
        };
        match rest.split_once('/') {
            Some((folder, _)) => found.insert(folder, (EntryKind::Directory, None)),
            None => found.insert(rest, (EntryKind::File, Some(text.len() as u64))),
        };
    }
    let entries = found.into_iter().map(|(name, (kind, size))| DirEntry {
        name: name.to_owned(),
        kind,
        size,
    });
    let entries: Vec<_> = entries.collect();
    (!entries.is_empty()).then_some(entries)
}

fn diff(path: &str, staged: bool) -> Option<GitDiff> {
    let text = match (path, staged) {
        ("crates/desktop/src/main.rs", true) => STAGED,
        ("crates/desktop/src/main.rs", false) => UNSTAGED,
        ("crates/desktop/src/rail.rs", true) => {
            "@@ -0,0 +1,3 @@\n+pub fn width() -> f32 {\n+    64.0\n+}\n"
        }
        ("scripts/build.sh", true) => {
            "@@ -1,3 +1,3 @@\n #!/bin/sh\n-set -e\n+set -eu\n cargo build --release \"$@\"\n"
        }
        ("docs/status.md", false) => DOCUMENT,
        ("docs/old-status.md", false) => DELETED,
        ("docs/logo.png", false) => "",
        _ => return None,
    };
    Some(GitDiff {
        text: text.to_owned(),
        binary: path == "docs/logo.png",
        truncated: false,
    })
}

/// What the memory extension finds of `query`: the lines that have it.
fn search(files: &[(&str, &str)], query: &str) -> String {
    let query = query.to_lowercase();
    let notes = files.iter().filter(|(path, _)| is_note(path));
    let hits: Vec<_> = notes
        .flat_map(|(path, text)| (1..).zip(text.lines()).map(move |line| (path, line)))
        .filter(|(_, (_, line))| line.to_lowercase().contains(&query))
        .map(|(path, (at, line))| format!("{path}:{at}-{at} (score 1.00)\n{line}"))
        .collect();
    if hits.is_empty() {
        return "no matches in 3 memory files".to_owned();
    }
    hits.join("\n\n")
}

fn is_note(path: &str) -> bool {
    path == "MEMORY.md" || path.starts_with("memory/")
}

pub fn answers(app: Id, site: Id) -> impl Fn(&Command) -> Option<Reply> {
    move |command| {
        let files = |project: &Id| -> &[(&str, &str)] {
            if *project == app {
                &APP
            } else if *project == site {
                &SITE
            } else {
                &[]
            }
        };
        let missing = || failure(ErrorKind::NotFound, "There is no such file");
        let answer = match command {
            Command::ListFiles { project, path } => entries(files(project), path, *project == app)
                .map(Reply::Files)
                .ok_or_else(missing),
            Command::ReadDocument { project, path } => {
                let file = files(project).iter().find(|(file, _)| file == path);
                match file {
                    Some((_, "\0")) => Err(failure(
                        ErrorKind::InvalidRequest,
                        "Documents must be UTF-8 text",
                    )),
                    Some((_, text)) => Ok(Reply::Text((*text).to_owned())),
                    None => Err(missing()),
                }
            }
            Command::GitStatus { project } if *project == app => Ok(Reply::Text(STATUS.to_owned())),
            Command::GitStatus { .. } => Err(failure(
                ErrorKind::Internal,
                "process failed (exit status: 128)",
            )),
            Command::GitDiff { path, staged, .. } => {
                diff(path, *staged).map(Reply::Diff).ok_or_else(missing)
            }
            Command::CallTool {
                extension,
                tool,
                args,
                project: Some(project),
            } if extension == "agent206.memory" => match (tool.as_str(), args.get("query")) {
                ("memory_search", Some(Value::Str(query))) => {
                    Ok(Reply::Text(search(files(project), query)))
                }
                _ => return None,
            },
            _ => return None,
        };
        Some(answer.unwrap_or_else(Reply::Error))
    }
}
