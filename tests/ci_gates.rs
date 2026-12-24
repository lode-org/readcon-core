//! Structural gates for CI permission split, release action pins,
//! language-package version lockstep, wrap source_hash lockstep, and the
//! toolchain of the cxx packager.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn run_gate(rel: &str) {
    let script = repo_root().join(rel);
    assert!(script.is_file(), "missing {}", script.display());
    let status = Command::new("bash")
        .arg(&script)
        .current_dir(repo_root())
        .status()
        .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", script.display()));
    assert!(status.success(), "{rel} failed (exit {:?})", status.code());
}

#[test]
fn ci_docs_and_coverage_keep_oidc_off_pr_jobs() {
    run_gate("scripts/check_ci_permissions.sh");
}

#[test]
fn release_workflow_pins_actions_and_verifies_installers() {
    run_gate("scripts/check_release_pins.sh");
}

#[test]
fn language_package_versions_match_cargo() {
    run_gate("scripts/check_version_lockstep.sh");
}

#[test]
fn rpc_feature_has_no_ucx_dependency() {
    run_gate("scripts/check_rpc_no_ucx.sh");
}

#[test]
fn wrap_source_hash_matches_published_cxx_tarball() {
    run_gate("scripts/check_wrap_hash.sh");
}

fn read(rel: &str) -> String {
    fs::read_to_string(repo_root().join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

/// Value of `key = "..."` on its own line in Cargo.toml.
fn cargo_field(key: &str) -> String {
    let prefix = format!("{key} = \"");
    read("Cargo.toml")
        .lines()
        .find_map(|line| {
            line.strip_prefix(&prefix)?
                .strip_suffix('"')
                .map(str::to_owned)
        })
        .unwrap_or_else(|| panic!("Cargo.toml has no {key}"))
}

/// Each `      - ` step of a workflow, with the lines under it.
fn workflow_steps(rel: &str) -> Vec<String> {
    let mut steps: Vec<String> = Vec::new();
    for line in read(rel).lines() {
        if line.starts_with("      - ") {
            steps.push(String::new());
        }
        if let Some(step) = steps.last_mut() {
            step.push_str(line);
            step.push('\n');
        }
    }
    steps
}

#[test]
fn cxx_dist_jobs_add_the_packager_toolchain_before_the_dist_check() {
    let packager = read("scripts/package-cxx.sh")
        .lines()
        .find_map(|line| {
            line.strip_prefix("export RUSTUP_TOOLCHAIN=")
                .map(str::to_owned)
        })
        .expect("scripts/package-cxx.sh exports no RUSTUP_TOOLCHAIN");
    let library = cargo_field("rust-version");
    let packager_action = format!(
        "uses: dtolnay/rust-toolchain@5445741acf05630efa19e221cc588ebe0842b13d # {packager}\n"
    );
    for rel in [
        ".github/workflows/ci_cxx.yml",
        ".github/workflows/build_test.yml",
    ] {
        let steps = workflow_steps(rel);
        let check = steps
            .iter()
            .position(|step| step.contains("run: bash scripts/check-cxx-dist.sh"))
            .unwrap_or_else(|| panic!("{rel} does not run scripts/check-cxx-dist.sh"));
        let before = &steps[..check];
        let packager_at = before
            .iter()
            .position(|step| step.contains(&packager_action))
            .unwrap_or_else(|| {
                panic!("{rel} does not install Rust {packager} with the SHA-pinned action")
            });
        let default_at = before
            .iter()
            .rposition(|step| step.contains("uses: dtolnay/rust-toolchain@"))
            .unwrap_or_else(|| panic!("{rel} installs no default Rust before the dist check"));
        assert!(
            packager_at < default_at,
            "{rel} must install Rust {packager} before the library toolchain"
        );
        let default = &before[default_at];
        assert!(
            default.contains(&format!("# {library}\n")),
            "{rel} must keep Rust {library} as the default toolchain:\n{default}"
        );
        assert!(
            !before.iter().any(|step| step.contains("rustup default")),
            "{rel} changes the default toolchain before scripts/check-cxx-dist.sh"
        );
        assert!(
            !before
                .iter()
                .any(|step| step.contains("rustup toolchain install")),
            "{rel} installs the packager with rustup instead of the SHA-pinned action"
        );
    }
}
