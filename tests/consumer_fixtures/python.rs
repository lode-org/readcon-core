// Copyright (c) readcon-core developers
use std::path::Path;
use std::process::Command;

/// `--offline` keeps a warm cache off the network. A default-feature
/// job has not fetched the python crates, so a download error retries
/// once without `--offline`.
fn python_cdylib(root: &Path, target_dir: &Path) -> std::process::ExitStatus {
    let invoke = |offline: bool| {
        let mut cmd = Command::new("cargo");
        cmd.arg("rustc").arg("--locked");
        if offline {
            cmd.arg("--offline");
        }
        cmd.args([
            "--release",
            "--lib",
            "--features",
            "python",
            "--crate-type",
            "cdylib",
            "--target-dir",
        ])
        .arg(target_dir)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .output()
        .expect("cargo rustc wheel module")
    };

    let offline = invoke(true);
    if offline.status.success() {
        return offline.status;
    }
    let stderr = String::from_utf8_lossy(&offline.stderr);
    let missing_crate =
        stderr.contains("failed to download") || stderr.contains("--offline was specified");
    if !missing_crate {
        eprint!("{}", String::from_utf8_lossy(&offline.stdout));
        eprint!("{stderr}");
        return offline.status;
    }
    eprintln!("python cdylib: crate was not downloaded; retrying without --offline");
    let online = invoke(false);
    if !online.status.success() {
        eprint!("{}", String::from_utf8_lossy(&online.stdout));
        eprint!("{}", String::from_utf8_lossy(&online.stderr));
    }
    online.status
}

/// The pyo3 requirement of this crate.
/// The consumer builds with `--offline`, so it can only use a pyo3 that
/// the build of this crate has downloaded.
fn pyo3_requirement(root: &Path) -> String {
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    manifest
        .lines()
        .find_map(|line| line.strip_prefix("pyo3 = { version = \""))
        .and_then(|rest| rest.split('"').next())
        .expect("Cargo.toml has no pyo3 version")
        .to_owned()
}

pub fn build(root: &Path, work: &Path) {
    std::fs::create_dir_all(work.join("consumer/src")).expect("consumer source");

    let wheel_target = work.join("wheel-target");
    assert!(
        python_cdylib(root, &wheel_target).success(),
        "Python module build failed"
    );

    let manifest = format!(
        r#"[package]
name = "readcon-rlib-consumer"
version = "0.0.0"
edition = "2024"

[lib]
name = "_consumer"
crate-type = ["cdylib"]

[dependencies]
pyo3 = {{ version = "{}", features = ["extension-module"] }}
readcon-core = {{ path = "{}" }}
"#,
        pyo3_requirement(root),
        root.display()
    );
    std::fs::write(work.join("consumer/Cargo.toml"), manifest).expect("consumer manifest");
    std::fs::write(
        work.join("consumer/src/lib.rs"),
        r#"use pyo3::prelude::*;

#[pyfunction]
fn atomic_number(symbol: &str) -> u64 {
    readcon_core::helpers::symbol_to_atomic_number(symbol)
}

#[pymodule]
fn _consumer(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(atomic_number, module)?)?;
    Ok(())
}
"#,
    )
    .expect("consumer source");

    let consumer_target = work.join("consumer-target");
    let consumer_build = Command::new("cargo")
        .args(["build", "--release", "--offline", "--target-dir"])
        .arg(&consumer_target)
        .current_dir(work.join("consumer"))
        .status()
        .expect("cargo build consumer");
    assert!(consumer_build.success(), "consumer extension build failed");
}
