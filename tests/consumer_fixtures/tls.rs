// Copyright (c) readcon-core developers
use std::path::Path;
use std::process::Command;

pub fn build(root: &Path, work: &Path) {
    let status = Command::new("cargo")
        .args([
            "rustc",
            "--locked",
            "--release",
            "--lib",
            "--crate-type",
            "cdylib",
            "--features",
            "capi,mimalloc-allocator",
            "--target-dir",
        ])
        .arg(work)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .status()
        .expect("cargo rustc");
    assert!(status.success(), "cdylib build failed");
}
