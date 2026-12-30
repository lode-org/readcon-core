// Copyright (c) readcon-core developers
use std::path::Path;
use std::process::Command;

pub fn meson(root: &Path, work: &Path) {
    std::fs::create_dir_all(work).expect("workdir");
    let status = Command::new("python3")
        .arg(root.join("scripts/meson_cargo_build.py"))
        .args([
            "--cargo",
            "cargo",
            "--src-root",
            root.to_str().unwrap(),
            "--target-dir",
            work.join("cargo-target").to_str().unwrap(),
            "--profile",
            "release",
            "--separate-crate-types",
            "--cdylib-features",
            "capi,mimalloc-allocator",
            "--staticlib-features",
            "capi,static_system_alloc",
            "--staticlib-no-lto",
            "--cxx-link-features",
            "zstd,chemfiles",
            "--meson-cc-file-env",
            "READCON_MESON_CC_FILE",
            "--meson-link-args-file-env",
            "READCON_MESON_LINK_ARGS_FILE",
            "--shared-name",
            "libreadcon_core.so",
            "--static-name",
            "libreadcon_core.a",
            "--out-shared",
            work.join("libreadcon_core.so").to_str().unwrap(),
            "--out-static",
            work.join("libreadcon_core.a").to_str().unwrap(),
        ])
        .status()
        .expect("meson cargo build");
    assert!(status.success(), "staticlib build failed");
}

pub fn cmake_static(root: &Path, work: &Path) {
    std::fs::create_dir_all(work).expect("workdir");
    let configure = Command::new("cmake")
        .args([
            "-S",
            root.to_str().unwrap(),
            "-B",
            work.to_str().unwrap(),
            "-DREADCON_CORE_INSTALL_BOTH_STATIC_SHARED=OFF",
            "-DBUILD_SHARED_LIBS=OFF",
            "-DCMAKE_BUILD_TYPE=debug",
        ])
        .status()
        .expect("cmake");
    assert!(configure.success(), "cmake configure failed");
    let built = Command::new("cmake")
        .args([
            "--build",
            work.to_str().unwrap(),
            "--target",
            "cargo-build-readcon-core",
        ])
        .status()
        .expect("cmake build");
    assert!(built.success(), "cmake static archive build failed");
}

pub fn cmake_both(root: &Path, work: &Path) {
    std::fs::create_dir_all(work).expect("workdir");
    // The default installs both libraries. Do not force the static-only option.
    let configure = Command::new("cmake")
        .args([
            "-S",
            root.to_str().unwrap(),
            "-B",
            work.to_str().unwrap(),
            "-DCMAKE_BUILD_TYPE=debug",
        ])
        .status()
        .expect("cmake");
    assert!(configure.success(), "cmake configure failed");
    let built = Command::new("cmake")
        .args([
            "--build",
            work.to_str().unwrap(),
            "--target",
            "cargo-build-readcon-core",
        ])
        .status()
        .expect("cmake build");
    assert!(built.success(), "cmake both-libraries build failed");
}
