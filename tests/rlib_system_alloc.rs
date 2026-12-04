//! A default Rust dependency must not install an allocator in its consumer.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Show a skip reason in a default `cargo test` run.
///
/// libtest captures `eprintln!` and drops that buffer when the test
/// passes. There is no stable way to mark a test ignored after it has
/// started, and a missing `llvm-nm` must still panic when `CI` or
/// `READCON_REQUIRE_TOOLS` is set. `std::io::stderr` is outside that
/// capture, so the line is visible without `--nocapture`.
#[cfg(target_os = "linux")]
fn report_skip(message: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{message}");
}

fn work_dir(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                root.join(path)
            }
        })
        .unwrap_or_else(|| root.join("target"));
    base.join(name)
}

fn llvm_nm() -> PathBuf {
    let sysroot = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .expect("rustc --print sysroot");
    assert!(sysroot.status.success(), "rustc --print sysroot failed");
    let version = Command::new("rustc")
        .arg("-vV")
        .output()
        .expect("rustc -vV");
    assert!(version.status.success(), "rustc -vV failed");
    let version = String::from_utf8_lossy(&version.stdout);
    let host = version
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .expect("rustc host");
    PathBuf::from(String::from_utf8_lossy(&sysroot.stdout).trim())
        .join("lib/rustlib")
        .join(host)
        .join("bin/llvm-nm")
}

fn env_truthy(var: &str) -> bool {
    matches!(
        std::env::var(var)
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

/// `llvm-nm` is the `llvm-tools-preview` rustup component. CI installs it
/// and sets `CI`. `READCON_REQUIRE_TOOLS=1` is that same requirement.
fn llvm_tools_required() -> bool {
    env_truthy("CI") || env_truthy("READCON_REQUIRE_TOOLS")
}

/// The default rlib must not define a process allocator.
///
/// `llvm-nm` comes from the `llvm-tools-preview` rustup component.
/// When `CI` or `READCON_REQUIRE_TOOLS` is set, a missing `llvm-nm`
/// fails the test. Otherwise the test skips with a message.
#[cfg(target_os = "linux")]
#[test]
fn default_rlib_defines_no_allocator_shim_or_mimalloc() {
    let nm = llvm_nm();
    if !nm.is_file() {
        if llvm_tools_required() {
            panic!(
                "missing {}; install the llvm-tools-preview rustup component \
                 (required when CI or READCON_REQUIRE_TOOLS is set)",
                nm.display()
            );
        }
        report_skip(&format!(
            "SKIP default_rlib_defines_no_allocator_shim_or_mimalloc: missing {}; \
             install llvm-tools-preview. Set CI=true or READCON_REQUIRE_TOOLS=1 \
             to fail instead of skipping",
            nm.display()
        ));
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let target = work_dir("rlib-system-alloc");
    let _ = std::fs::remove_dir_all(&target);
    let built = Command::new("cargo")
        .args([
            "rustc",
            "--locked",
            "--release",
            "--lib",
            "--crate-type",
            "rlib",
            "--target-dir",
        ])
        .arg(&target)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .status()
        .expect("cargo rustc");
    assert!(built.success(), "default rlib build failed");

    let rlib = target.join("release").join("libreadcon_core.rlib");
    assert!(rlib.is_file(), "missing {}", rlib.display());
    let output = Command::new(&nm)
        .args(["-A", "--defined-only"])
        .arg(&rlib)
        .output()
        .expect("llvm-nm");
    assert!(
        output.status.success(),
        "llvm-nm failed on {}",
        rlib.display()
    );
    let symbols = String::from_utf8_lossy(&output.stdout);
    let names = symbols
        .lines()
        .filter_map(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            (fields.len() >= 2 && fields[fields.len() - 2].len() == 1)
                .then(|| fields[fields.len() - 1])
        })
        .collect::<Vec<_>>();
    assert!(
        !names.is_empty(),
        "llvm-nm read zero defined symbols from {}",
        rlib.display()
    );
    let hits = names
        .into_iter()
        .filter(|symbol| {
            symbol.starts_with("__rust_alloc")
                || symbol.starts_with("__rg_")
                || symbol.starts_with("mi_")
        })
        .collect::<Vec<_>>();
    assert!(
        hits.is_empty(),
        "default rlib defines process allocator symbols:\n{}",
        hits.join("\n")
    );
}
