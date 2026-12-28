// Copyright (c) readcon-core developers
use std::path::{Path, PathBuf};
use std::process::Command;

/// Meson builds these libraries before it starts the test clock. Standalone
/// Cargo uses the same builders in the test's own target directory.
pub fn build_or_verify(name: &str, work: PathBuf, build: fn(&Path, &Path)) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(report) = std::env::var_os("READCON_MESON_TEST_FIXTURES") {
        let report = PathBuf::from(report);
        assert!(
            report.is_absolute(),
            "expected an absolute fixture manifest"
        );
        let checked = Command::new("python3")
            .arg(root.join("tests/consumer_fixtures/stage.py"))
            .arg("verify")
            .arg(&report)
            .arg(name)
            .status()
            .expect("verify consumer fixtures");
        assert!(checked.success(), "invalid consumer fixture: {name}");
        return report
            .parent()
            .unwrap()
            .join("cargo-test-fixtures")
            .join(name);
    }
    let _ = std::fs::remove_dir_all(&work);
    build(root, &work);
    work
}
