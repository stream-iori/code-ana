use std::{env, path::Path, process::Command};

fn git(root: &Path, args: &[&str]) -> Option<String> {
    if !root.join(".git").exists() {
        return None;
    }
    let output = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn watch_git_path(root: &Path, name: &str) {
    if let Some(path) = git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-path", name],
    ) {
        let path = Path::new(&path);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        } else if name.starts_with("refs/")
            && let Some(parent) = path.parent().filter(|parent| parent.is_dir())
        {
            println!("cargo:rerun-if-changed={}", parent.display());
        }
    }
}

fn main() {
    let directory = env::var("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let root = Path::new(&directory).join("../..");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../scripts/build-rust-identity.rs");
    watch_git_path(&root, "HEAD");
    watch_git_path(&root, "packed-refs");
    if let Some(reference) = git(&root, &["symbolic-ref", "-q", "HEAD"]) {
        watch_git_path(&root, &reference);
    }
    let commit = git(&root, &["rev-parse", "--verify", "HEAD"])
        .filter(|sha| {
            matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .unwrap_or_else(|| "unknown".into());
    let profile = env::var("PROFILE").expect("Cargo profile");
    println!("cargo:rustc-env=CODEANA_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=CODEANA_BUILD_PROFILE={profile}");
}
