use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=services/api/proto/scheduler.proto");
    println!("cargo:rerun-if-changed=src/image/content.proto");
    println!("cargo:rerun-if-changed=src/image/build_history.proto");
    emit_git_rerun_inputs();

    tonic_prost_build::configure()
        .build_server(false)
        .build_client(true)
        .compile_protos(
            &["services/api/proto/scheduler.proto"],
            &["services/api/proto"],
        )
        .expect("failed to compile scheduler proto for Rust gRPC client");

    tonic_prost_build::configure()
        .build_server(true)
        .compile_protos(
            &["src/image/content.proto", "src/image/build_history.proto"],
            &["src/image"],
        )
        .expect("failed to compile content store client");

    let commit = resolve_git_commit().unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=AENV_GIT_COMMIT={commit}");

    build_reseal_helper();
}

/// Compile the guest clone-reseal helper and place it in `OUT_DIR`, where
/// `src/sandbox/reseal.rs` embeds it. Firecracker guests run the host's
/// architecture, so a native `-static` build is the exact binary the guest
/// needs: no cross toolchain and no tools-image change.
///
/// Non-Linux hosts cannot run a guest at all (no KVM/Firecracker backend), so
/// they get an empty marker; the reseal then fails closed with a clear error
/// instead of silently starting an unresealed clone.
fn build_reseal_helper() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    let dest = out_dir.join("aenv-reseal-helper");
    let source = PathBuf::from("guest/reseal-helper.c");
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-env-changed=CC");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "linux" {
        std::fs::write(&dest, []).expect("write empty reseal helper marker");
        return;
    }

    // `cc` builds for the *host* architecture; a cross-target Linux build would
    // silently embed a helper the guest cannot execute. Firecracker guests run
    // the host architecture, so require them to match.
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let host_arch = std::env::consts::ARCH;
    let arch_matches = matches!(
        (target_arch.as_str(), host_arch),
        ("x86_64", "x86_64") | ("aarch64", "aarch64")
    );
    if !arch_matches {
        panic!(
            "cannot build the clone reseal helper for target arch {target_arch:?} on a \
             {host_arch} host: build.rs compiles it with the host C compiler, and \
             Firecracker restores run the host architecture, so a cross-target server \
             would embed a helper the guest cannot execute. Build the server on a \
             {target_arch} host (the arch guard fires before any C compiler or CC is \
             consulted, so setting CC does not bypass it)."
        );
    }

    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut command = Command::new(&cc);
    command
        .args(["-O2", "-static", "-s", "-Wl,--build-id=none"])
        .args(["-Wall", "-Wextra"])
        .args(["-fno-asynchronous-unwind-tables", "-fno-unwind-tables"])
        .arg("-o")
        .arg(&dest)
        .arg(&source);
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("failed to run {cc} for the clone reseal helper: {error}"));
    if !output.status.success() {
        panic!(
            "failed to compile {} with `{cc}`: {}\n\
             The clone reseal helper is a static C binary compiled at build time; \
             install a C compiler or set CC.",
            source.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let size = std::fs::metadata(&dest)
        .expect("stat compiled clone reseal helper")
        .len();
    assert!(size > 0, "compiled clone reseal helper is empty");
}

fn emit_git_rerun_inputs() {
    if let Some(path) = git_path("HEAD") {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let Some(head_ref) = git_stdout(["symbolic-ref", "-q", "HEAD"]) else {
        return;
    };
    let head_ref = head_ref.trim();
    if head_ref.is_empty() {
        return;
    }

    if let Some(path) = git_path(head_ref) {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    // Track packed refs as well as the loose branch ref so changes after
    // repacking or worktree-local HEAD updates still refresh the embedded SHA.
    if let Some(path) = git_path("packed-refs").filter(|path| path.exists()) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

fn git_path(path: &str) -> Option<PathBuf> {
    git_stdout(["rev-parse", "--git-path", path]).map(|path| PathBuf::from(path.trim()))
}

fn resolve_git_commit() -> Option<String> {
    let commit = git_stdout(["rev-parse", "--short", "HEAD"])?;
    let commit = commit.trim();
    (!commit.is_empty()).then(|| commit.to_string())
}

fn git_stdout<const N: usize>(args: [&str; N]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;

    if !output.status.success() {
        return None;
    }

    String::from_utf8(output.stdout).ok()
}
