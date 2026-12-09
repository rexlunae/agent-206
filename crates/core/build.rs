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
    watch_git(&manifest_dir);

    let version = env!("CARGO_PKG_VERSION");
    let build = match git(&manifest_dir, &["rev-parse", "--short=12", "HEAD"]) {
        Some(commit) => {
            let status = git(&manifest_dir, &["status", "--porcelain"]).unwrap_or_default();
            if status.is_empty() {
                format!("{version}+{commit}")
            } else {
                let diff = git(&manifest_dir, &["diff", "HEAD"]).unwrap_or_default();
                let hash = fnv1a64(status.as_bytes(), diff.as_bytes());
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

/// Deterministic 32-bit-truncated FNV-1a fingerprint over status and diff bytes
/// so uncommitted dev rebuilds get a distinct build ID with zero build deps.
fn fnv1a64(first: &[u8], second: &[u8]) -> u32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in first.iter().chain(b"\0").chain(second.iter()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    ((hash >> 32) ^ hash) as u32
}
