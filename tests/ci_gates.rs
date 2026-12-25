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

const LIBRARY_ACTION: &str =
    "dtolnay/rust-toolchain@fb7dfc7c8b9dca345b1e79d24cccb47b5bbd5de6 # 1.91.1";
const PACKAGER_ACTION: &str =
    "dtolnay/rust-toolchain@5445741acf05630efa19e221cc588ebe0842b13d # 1.88.0";

fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let start_at = text
        .find(start)
        .unwrap_or_else(|| panic!("missing start marker {start:?}"));
    let rest = &text[start_at..];
    let end_at = rest
        .find(end)
        .unwrap_or_else(|| panic!("missing end marker {end:?} after {start:?}"));
    &rest[..end_at]
}

fn workflow_files() -> Vec<(String, String)> {
    let dir = repo_root().join(".github/workflows");
    let mut names: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|ent| ent.expect("workflow entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "yml"))
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {name}: {e}"));
            (name, text)
        })
        .collect()
}

#[test]
fn feature_scripts_default_to_the_library_toolchain() {
    for rel in ["scripts/check_meson_cc.sh", "scripts/check_cross_cmake.sh"] {
        let line = read(rel)
            .lines()
            .find(|line| line.contains("RUSTUP_TOOLCHAIN="))
            .unwrap_or_else(|| panic!("{rel} does not set RUSTUP_TOOLCHAIN"))
            .to_owned();
        assert!(
            line.contains("${RUSTUP_TOOLCHAIN:-1.91.1}"),
            "{rel} defaults away from Rust 1.91.1: {line}"
        );
    }
}

#[test]
fn pixi_locks_rust_1_91_1() {
    let spec = read("pixi.toml")
        .lines()
        .find(|line| line.trim_start().starts_with("rust = "))
        .unwrap_or_else(|| panic!("pixi.toml has no rust dependency"))
        .trim()
        .to_owned();
    assert_eq!(spec, "rust = \"1.91.1.*\"");
    let lock = read("pixi.lock");
    assert!(
        lock.contains("rust-1.91.1-"),
        "pixi.lock does not lock the rust 1.91.1 packages"
    );
    assert!(
        !lock.contains("rust-1.96.0-"),
        "pixi.lock still locks rust 1.96.0"
    );
}

/// The Rust setup of the manylinux container script, with the `.ci-cargo`
/// directory moved to `$CARGO_HOME`.
#[cfg(unix)]
fn clib_rust_setup() -> String {
    let text = read(".github/workflows/c_lib_tarball.yml");
    let setup = between(
        &text,
        "export PATH=\"/io/src/.ci-cargo/bin:$PATH\"",
        "bash /io/packager/scripts/package-clib.sh",
    );
    setup
        .split("feat_args=()")
        .next()
        .unwrap()
        .replace("/io/src/.ci-cargo", "$CARGO_HOME")
}

#[cfg(unix)]
fn host_tool(name: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("PATH is set"))
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("no {name} on PATH"))
}

#[cfg(unix)]
fn write_exe(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// The rustup installer that the stub curl prints: it puts rustup proxies
/// for the requested default toolchain in `$CARGO_HOME/bin`.
const STUB_RUSTUP_INIT: &str = r#"#!/bin/sh
cat <<'INIT'
set -eu
toolchain=
while [ $# -gt 0 ]; do
  if [ "$1" = --default-toolchain ]; then toolchain=$2; fi
  shift
done
mkdir -p "$CARGO_HOME/bin"
printf '#!/bin/sh\necho "rustc %s (rustup proxy)"\n' "$toolchain" > "$CARGO_HOME/bin/rustc"
printf '#!/bin/sh\n' > "$CARGO_HOME/bin/rustup"
chmod +x "$CARGO_HOME/bin/rustc" "$CARGO_HOME/bin/rustup"
INIT
"#;

/// Runs the manylinux Rust setup with `image_rustc` as the only Rust of the
/// image, if any.
#[cfg(unix)]
fn run_clib_rust_setup(image_rustc: Option<&str>) -> std::process::Output {
    let scratch = tempfile::Builder::new()
        .prefix("clib-rust-setup-")
        .tempdir()
        .unwrap();
    let root = scratch.path().to_path_buf();
    let (image_bin, tools) = (root.join("image"), root.join("tools"));
    fs::create_dir_all(&image_bin).unwrap();
    fs::create_dir_all(&tools).unwrap();
    if let Some(version) = image_rustc {
        write_exe(
            &image_bin.join("rustc"),
            &format!("#!/bin/sh\necho \"rustc {version} (image)\"\n"),
        );
    }
    write_exe(&tools.join("curl"), STUB_RUSTUP_INIT);
    for name in ["sh", "cat", "mkdir", "chmod", "grep"] {
        std::os::unix::fs::symlink(host_tool(name), tools.join(name)).unwrap();
    }
    Command::new(host_tool("bash"))
        .arg("-c")
        .arg(format!("set -euo pipefail\n{}", clib_rust_setup()))
        .env_clear()
        .env("HOME", &root)
        .env("CARGO_HOME", root.join("cargo"))
        .env(
            "PATH",
            format!("{}:{}", image_bin.display(), tools.display()),
        )
        .output()
        .expect("run the manylinux Rust setup")
}

#[cfg(unix)]
#[test]
fn manylinux_clib_packages_only_with_the_library_toolchain() {
    let library = cargo_field("rust-version");
    for image_rustc in [None, Some(library.as_str())] {
        let out = run_clib_rust_setup(image_rustc);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains(&format!("rustc {library} ")),
            "with image rustc {image_rustc:?} and no rustup the manylinux job does not \
             end on Rust {library}\nstatus: {:?}\nstdout:\n{stdout}\nstderr:\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let out = run_clib_rust_setup(Some("1.80.0"));
    assert!(
        !out.status.success(),
        "the manylinux job packages with an image rustc 1.80.0:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// The lines of `job` in a workflow, up to the next job.
fn workflow_job<'a>(text: &'a str, rel: &str, job: &str) -> &'a str {
    let header = format!("\n  {job}:\n");
    let start = text
        .find(&header)
        .unwrap_or_else(|| panic!("{rel} has no job {job}"))
        + header.len();
    let rest = &text[start..];
    let end = rest
        .match_indices("\n  ")
        .map(|(at, _)| at)
        .find(|&at| !rest[at + 3..].starts_with([' ', '\n']))
        .unwrap_or(rest.len());
    &rest[..end]
}

#[test]
fn release_jobs_that_run_cargo_pin_1_91_1() {
    for (rel, jobs) in [
        (
            ".github/workflows/release.yml",
            [
                "plan",
                "build-local-artifacts",
                "build-global-artifacts",
                "host",
            ],
        ),
        (
            ".github/workflows/dist_backfill.yml",
            [
                "plan",
                "build-local-artifacts",
                "build-global-artifacts",
                "upload",
            ],
        ),
    ] {
        let text = read(rel);
        for job in jobs {
            let lines: Vec<&str> = workflow_job(&text, rel, job).lines().collect();
            let install = lines
                .iter()
                .position(|line| line.contains(LIBRARY_ACTION))
                .unwrap_or_else(|| panic!("{rel} job {job} does not install Rust 1.91.1"));
            if let Some(dist) = lines
                .iter()
                .position(|line| line.trim_start().starts_with("dist "))
            {
                assert!(
                    install < dist,
                    "{rel} job {job} runs dist before it installs Rust 1.91.1"
                );
            }
        }
        assert!(
            !text.contains("if command -v cargo > /dev/null 2>&1; then\n            exit 0\n"),
            "{rel} leaves a container on its image cargo"
        );
        let container = between(
            &text,
            "if ! command -v rustup >/dev/null 2>&1; then",
            "      - name: Install dist",
        );
        assert!(container.contains("--default-toolchain 1.91.1"));
        assert!(container.contains("rustup default 1.91.1"));
    }
}

#[test]
fn sdist_maturin_pins_the_library_toolchain() {
    let text = read(".github/workflows/python_wheels.yml");
    let body = between(
        &text,
        "      - name: Build sdist\n",
        "      - name: Validate sdist\n",
    );
    assert!(
        body.contains("rust-toolchain: 1.91.1"),
        "the sdist maturin step has no Rust 1.91.1 pin:\n{body}"
    );
}

#[test]
fn changelog_records_the_1_91_1_requirement() {
    let text = read("CHANGELOG.md");
    let start = text
        .find("## v0.27.4 ")
        .expect("CHANGELOG.md has no v0.27.4 section");
    let rest = &text[start..];
    let end = rest[1..]
        .find("\n## ")
        .map(|index| index + 1)
        .unwrap_or(rest.len());
    let section = &rest[..end];
    assert!(section.contains("1.91.1"), "{section}");
    assert!(section.contains("1.88.0"), "{section}");
}

#[test]
fn coverage_installs_the_sha_pinned_packager_before_1_91_1() {
    let text = read(".github/workflows/coverage.yml");
    assert!(
        !text.contains("rustup toolchain install 1.88.0"),
        "coverage.yml installs the cxx packager with rustup"
    );
    let packager_at = text
        .find(PACKAGER_ACTION)
        .expect("coverage.yml does not SHA-pin the cxx packager");
    assert!(
        !text[..packager_at].contains(LIBRARY_ACTION),
        "coverage.yml installs Rust 1.91.1 before the cxx packager, so 1.88.0 becomes the default"
    );
    assert!(
        text[packager_at..].contains(LIBRARY_ACTION),
        "coverage.yml does not install Rust 1.91.1 after the packager"
    );
}

#[test]
fn ecosystem_readme_keeps_the_compiler_of_the_recorded_cuda_check() {
    let text = read("bench/ecosystem/README.md");
    let rustc = text
        .lines()
        .find_map(|line| line.strip_prefix("- Rust: rustc "))
        .and_then(|rest| rest.split(',').next())
        .expect("bench/ecosystem/README.md records no rustc for the run");
    assert!(
        text.contains(&format!("cargo +{rustc} check --features cuda")),
        "the recorded cuda compile result no longer names rustc {rustc} of the run"
    );
}

#[test]
fn workflows_and_scripts_do_not_float_the_library_toolchain() {
    for (name, text) in workflow_files() {
        assert!(!text.contains("# stable\n"), "{name} still installs stable");
        assert!(
            !text.contains("default-toolchain stable"),
            "{name} still defaults stable"
        );
        assert!(
            !text.contains("rustup toolchain install 1.88.0"),
            "{name} installs 1.88.0 with rustup"
        );
    }
    for rel in [
        "scripts/check_meson_cc.sh",
        "scripts/check_cross_cmake.sh",
        "scripts/run_doc_examples.sh",
    ] {
        assert!(
            !read(rel).contains(":-stable"),
            "{rel} still defaults RUSTUP_TOOLCHAIN to stable"
        );
    }
    assert_eq!(
        read("scripts/package-cxx.sh")
            .lines()
            .find(|line| line.starts_with("export RUSTUP_TOOLCHAIN="))
            .map(str::trim),
        Some("export RUSTUP_TOOLCHAIN=1.88.0")
    );
}
