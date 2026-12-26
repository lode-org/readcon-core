//! The Python module and a second PyO3 extension that consumes the default
//! readcon rlib must coexist even after the process static-TLS reserve is full.

#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::Command;

/// `--offline` keeps a warm cache off the network. A default-feature
/// job has not fetched the python crates, so a download error retries
/// once without `--offline`.
#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
fn work_dir() -> PathBuf {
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
    base.join("python-rlib-dlopen")
}

/// The pyo3 requirement of this crate.
/// The consumer builds with `--offline`, so it can only use a pyo3 that
/// the build of this crate has downloaded.
#[cfg(target_os = "linux")]
fn pyo3_requirement(root: &Path) -> String {
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    manifest
        .lines()
        .find_map(|line| line.strip_prefix("pyo3 = { version = \""))
        .and_then(|rest| rest.split('"').next())
        .expect("Cargo.toml has no pyo3 version")
        .to_owned()
}

#[cfg(target_os = "linux")]
#[test]
fn python_module_and_rlib_consumer_load_together() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let work = work_dir();
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("consumer/src")).expect("consumer source");

    let wheel_target = work.join("wheel-target");
    assert!(
        python_cdylib(root, &wheel_target).success(),
        "Python module build failed"
    );
    let wheel = wheel_target.join("release/libreadcon_core.so");
    assert!(wheel.is_file(), "missing {}", wheel.display());
    let wheel_symbols = Command::new("nm")
        .args(["--defined-only", wheel.to_str().unwrap()])
        .output()
        .expect("nm wheel module");
    assert!(wheel_symbols.status.success());
    assert!(
        String::from_utf8_lossy(&wheel_symbols.stdout)
            .lines()
            .any(|line| line
                .split_whitespace()
                .last()
                .is_some_and(|symbol| symbol.starts_with("mi_"))),
        "Python module contains no defined mimalloc symbol"
    );
    let wheel_dynamic = Command::new("readelf")
        .args(["-d", wheel.to_str().unwrap()])
        .output()
        .expect("readelf wheel dynamic section");
    assert!(wheel_dynamic.status.success());
    assert!(
        !String::from_utf8_lossy(&wheel_dynamic.stdout).contains("STATIC_TLS"),
        "Python module sets DF_STATIC_TLS"
    );
    let wheel_relocs = Command::new("readelf")
        .args(["-r", wheel.to_str().unwrap()])
        .output()
        .expect("readelf wheel relocations");
    assert!(wheel_relocs.status.success());
    assert!(
        !String::from_utf8_lossy(&wheel_relocs.stdout).contains("TPOFF"),
        "Python module contains initial-exec TLS relocations"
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
    let consumer = consumer_target.join("release/lib_consumer.so");
    assert!(consumer.is_file(), "missing {}", consumer.display());
    let consumer_symbols = Command::new("nm")
        .args(["--defined-only", consumer.to_str().unwrap()])
        .output()
        .expect("nm consumer");
    assert!(consumer_symbols.status.success());
    assert!(
        !String::from_utf8_lossy(&consumer_symbols.stdout)
            .lines()
            .any(|line| line
                .split_whitespace()
                .last()
                .is_some_and(|s| s.starts_with("mi_"))),
        "default rlib consumer contains mimalloc"
    );

    let wheel_module = work.join("readcon.so");
    let consumer_module = work.join("_consumer.so");
    std::fs::copy(&wheel, &wheel_module).expect("copy wheel module");
    std::fs::copy(&consumer, &consumer_module).expect("copy consumer module");

    let script = r#"
import ctypes
import importlib.util
import subprocess
import sys
from pathlib import Path

work = Path(sys.argv[1])
src = work / "filler.c"
src.write_text("__thread char slot[65536]; int bump(void) { slot[0] += 1; return slot[0]; }\n")
fillers = []
for i in range(64):
    path = work / f"filler-{i}.so"
    subprocess.run(
        ["gcc", "-shared", "-fPIC", "-ftls-model=initial-exec", "-o", str(path), str(src)],
        check=True,
    )
    try:
        fillers.append(ctypes.CDLL(str(path)))
    except OSError as err:
        if "static TLS" not in str(err):
            raise
        break
else:
    raise SystemExit("64 initial-exec objects did not exhaust static TLS")

def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise SystemExit(f"no import spec for {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module

readcon = load("readcon", work / "readcon.so")
consumer = load("_consumer", work / "_consumer.so")
if consumer.atomic_number("Cu") != 29:
    raise SystemExit("rlib consumer returned the wrong value")
print(f"coexist-ok fillers={len(fillers)}")
"#;
    let output = Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(&work)
        .output()
        .expect("python");
    assert!(
        output.status.success(),
        "coexistence load failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
