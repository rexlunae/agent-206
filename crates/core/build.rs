use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    println!("cargo:rerun-if-env-changed=A206_BUILD_ID");
    if let Ok(explicit) = std::env::var("A206_BUILD_ID")
        && !explicit.trim().is_empty()
    {
        println!("cargo:rustc-env=A206_BUILD_ID={}", explicit.trim());
        return;
    }

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(&manifest_dir)
        .to_path_buf();
    watch_git(&manifest_dir);
    watch_workspace_sources(&workspace_root);

    let version = env!("CARGO_PKG_VERSION");
    let build = match git(&manifest_dir, &["rev-parse", "--short=12", "HEAD"]) {
        Some(commit) => {
            let status =
                git(&manifest_dir, &["status", "--porcelain", "-uall"]).unwrap_or_default();
            if status.is_empty() {
                format!("{version}+{commit}")
            } else {
                let diff = git(&manifest_dir, &["diff", "HEAD"]).unwrap_or_default();
                let untracked = untracked_contents(&workspace_root, &status);
                let hash = fnv1a64(&[status.as_bytes(), diff.as_bytes(), &untracked]);
                format!("{version}+{commit}-dirty-{hash:08x}")
            }
        }
        None => format!("{version}+unknown"),
    };
    println!("cargo:rustc-env=A206_BUILD_ID={build}");
}

fn watch_git(dir: &Path) {
    let Some(git_dir_raw) = git(dir, &["rev-parse", "--git-dir"]) else {
        return;
    };
    let git_dir = if Path::new(&git_dir_raw).is_absolute() {
        PathBuf::from(git_dir_raw)
    } else {
        dir.join(git_dir_raw)
    };
    let head = git_dir.join("HEAD");
    if head.exists() {
        println!("cargo:rerun-if-changed={}", head.display());
        if let Ok(contents) = std::fs::read_to_string(&head)
            && let Some(reference) = contents.trim().strip_prefix("ref: ")
        {
            let ref_path = git_dir.join(reference);
            if ref_path.exists() {
                println!("cargo:rerun-if-changed={}", ref_path.display());
            }
        }
    }
    let index = git_dir.join("index");
    if index.exists() {
        println!("cargo:rerun-if-changed={}", index.display());
    }
}

/// Watch workspace Rust and manifest sources so uncommitted edits outside
/// `a206-core` also invalidate `A206_BUILD_ID`.
fn watch_workspace_sources(workspace_root: &Path) {
    for top in ["crates", "plugins"] {
        let dir = workspace_root.join(top);
        if dir.is_dir() {
            watch_dir(&dir);
        }
    }
    for file in ["Cargo.toml", "Cargo.lock"] {
        let path = workspace_root.join(file);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

fn watch_dir(dir: &Path) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name == "target" || name == ".git" || name == "node_modules" {
            continue;
        }
        if path.is_dir() {
            watch_dir(&path);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("rs" | "toml" | "css")
        ) {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

/// Collect contents of untracked source files reported by `git status --porcelain`
/// so edits to untracked files loaded by tracked modules change the fingerprint.
fn untracked_contents(workspace_root: &Path, status: &str) -> Vec<u8> {
    let mut paths: Vec<&str> = status
        .lines()
        .filter_map(|line| line.strip_prefix("?? "))
        .filter(|rel| {
            rel.starts_with("crates/")
                || rel.starts_with("plugins/")
                || rel.ends_with(".rs")
                || rel.ends_with(".toml")
        })
        .collect();
    paths.sort_unstable();
    let mut out = Vec::new();
    for rel in paths {
        let path = workspace_root.join(rel);
        if let Ok(bytes) = std::fs::read(&path) {
            out.extend_from_slice(rel.as_bytes());
            out.push(0);
            out.extend_from_slice(&bytes);
            out.push(0);
        }
    }
    out
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Deterministic 32-bit-truncated FNV-1a fingerprint over status, diff, and
/// untracked source bytes so uncommitted dev rebuilds get a distinct build ID.
fn fnv1a64(chunks: &[&[u8]]) -> u32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for chunk in chunks {
        for byte in *chunk {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    ((hash >> 32) ^ hash) as u32
}
