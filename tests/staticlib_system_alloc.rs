// Copyright (c) readcon-core developers
//! The static archive is linked into C++ hosts beside other Rust
//! staticlibs. It must not install mimalloc; the cdylib opts into it.

#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::Command;

#[cfg(target_os = "linux")]
#[path = "consumer_fixtures/allocator.rs"]
mod allocator;
#[cfg(target_os = "linux")]
#[path = "consumer_fixtures/work.rs"]
mod work;

#[cfg(target_os = "linux")]
static BUILD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "linux")]
fn lock_build() -> std::sync::MutexGuard<'static, ()> {
    BUILD_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(target_os = "linux")]
fn defined_mimalloc(archive: &Path) -> String {
    let output = Command::new("nm")
        .args(["--defined-only"])
        .arg(archive)
        .output()
        .expect("nm");
    assert!(
        output.status.success(),
        "nm failed on {}",
        archive.display()
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| {
            let mut parts = line.split_whitespace();
            let _addr = parts.next();
            let kind = parts.next().unwrap_or("");
            let name = parts.next().unwrap_or("");
            matches!(kind, "T" | "t")
                && (name == "mi_malloc" || name == "mi_free" || name == "mi_malloc_aligned")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(target_os = "linux")]
fn assert_shared_mimalloc_is_dlopen_safe(shared: &Path) {
    let symbols = Command::new("nm")
        .args(["--defined-only"])
        .arg(shared)
        .output()
        .expect("nm shared library");
    assert!(
        symbols.status.success(),
        "nm failed on {}",
        shared.display()
    );
    let symbols = String::from_utf8_lossy(&symbols.stdout);
    assert!(
        symbols
            .lines()
            .any(|line| line.ends_with(" mi_malloc_aligned")),
        "C shared library does not contain mimalloc:\n{symbols}"
    );

    for flag in ["-d", "-r"] {
        let output = Command::new("readelf")
            .args([flag])
            .arg(shared)
            .output()
            .expect("readelf shared library");
        assert!(
            output.status.success(),
            "readelf {flag} failed on {}",
            shared.display()
        );
        let report = String::from_utf8_lossy(&output.stdout);
        assert!(
            !report.contains("STATIC_TLS") && !report.contains("TPOFF"),
            "C shared library contains initial-exec TLS:\n{report}"
        );
    }
}

#[cfg(target_os = "linux")]
fn alloc_work(name: &str) -> std::path::PathBuf {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
    base.join(name)
}

#[cfg(target_os = "linux")]
#[test]
fn static_archive_does_not_install_mimalloc() {
    let _build = lock_build();
    let name = "staticlib-system-alloc";
    let work = work::build_or_verify(name, alloc_work(name), allocator::meson);
    let archive = work.join("libreadcon_core.a");
    let hits = defined_mimalloc(&archive);
    assert!(
        hits.is_empty(),
        "static archive still installs mimalloc:\n{hits}"
    );
    assert_shared_mimalloc_is_dlopen_safe(&work.join("libreadcon_core.so"));
}

#[cfg(target_os = "linux")]
#[test]
fn cmake_static_archive_does_not_install_mimalloc() {
    let _build = lock_build();
    let name = "cmake-static-system-alloc";
    let work = work::build_or_verify(name, alloc_work(name), allocator::cmake_static);
    let archive = work.join("cargo-target/debug/libreadcon_core.a");
    assert!(archive.is_file(), "missing {}", archive.display());
    let hits = defined_mimalloc(&archive);
    assert!(
        hits.is_empty(),
        "CMake static archive still installs mimalloc:\n{hits}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn cmake_both_libraries_archive_does_not_install_mimalloc() {
    let _build = lock_build();
    let name = "cmake-both-system-alloc";
    let work = work::build_or_verify(name, alloc_work(name), allocator::cmake_both);
    let archive = work.join("cargo-target/debug/libreadcon_core.a");
    assert!(archive.is_file(), "missing {}", archive.display());
    let hits = defined_mimalloc(&archive);
    assert!(
        hits.is_empty(),
        "default CMake archive still installs mimalloc:\n{hits}"
    );
    let shared = work.join("cargo-target/debug/libreadcon_core.so");
    assert!(shared.is_file(), "missing {}", shared.display());
    assert_shared_mimalloc_is_dlopen_safe(&shared);
}
