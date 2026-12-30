#![cfg(feature = "chemfiles")]

use readcon_core::chemfiles_import::con_frames_from_memory;

#[test]
fn the_first_chemfiles_frame_finds_its_constructors_run() {
    let frames = con_frames_from_memory("1\n\nHe 0 0 0\n", "XYZ").expect("read XYZ");
    assert_eq!(frames[0].atom_data[0].symbol.as_ref(), "He");
}

#[cfg(target_os = "linux")]
mod c_consumer {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const CONSUMER: &str = r#"
#include <stdio.h>
#include "readcon-core.h"
int main(int argc, char **argv) {
    struct RKRConFrame *f = rkr_read_chemfiles_first(argv[1]);
    if (!f) { fprintf(stderr, "capi null\n"); return 2; }
    free_rkr_frame(f);
    printf("capi ok\n");
    return 0;
}
"#;

    fn run(cmd: &mut Command, what: &str) -> std::process::Output {
        let out = cmd.output().unwrap_or_else(|e| panic!("{what}: {e}"));
        assert!(
            out.status.success(),
            "{what} failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn rust_lld_dir() -> PathBuf {
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let out = run(
            Command::new(rustc).args(["--print", "sysroot"]),
            "rustc --print sysroot",
        );
        let sysroot = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        let dir = sysroot
            .join("lib/rustlib")
            .join(format!("{}-unknown-linux-gnu", std::env::consts::ARCH))
            .join("bin/gcc-ld");
        assert!(
            dir.join("ld.lld").is_file(),
            "rust-lld missing in {}",
            dir.display()
        );
        dir
    }

    fn libstdcxx_search() -> Option<String> {
        let out = Command::new("g++")
            .arg("-print-file-name=libstdc++.so")
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if path.is_empty() || path == "libstdc++.so" {
            return None;
        }
        let dir = Path::new(&path).parent()?;
        dir.is_dir().then(|| format!("-L{}", dir.display()))
    }

    #[test]
    fn a_c_link_of_the_chemfiles_staticlib_with_rust_lld_needs_no_script_path() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let base = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("target"));
        let target = base.join("chemfiles-ctors-capi");
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        run(
            Command::new(cargo)
                .args([
                    "rustc",
                    "--locked",
                    "--lib",
                    "--crate-type",
                    "staticlib",
                    "--features",
                    "capi,chemfiles",
                    "--target-dir",
                ])
                .arg(&target)
                .arg("--manifest-path")
                .arg(root.join("Cargo.toml"))
                .env_remove("RUSTFLAGS")
                .env_remove("CARGO_ENCODED_RUSTFLAGS"),
            "cargo rustc staticlib",
        );
        let archive = target.join("debug/libreadcon_core.a");
        let work = target.join("c-consumer");
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).expect("workdir");
        std::fs::copy(&archive, work.join("libreadcon_core.a")).expect("copy staticlib");
        std::fs::write(work.join("consumer.c"), CONSUMER).expect("consumer.c");
        std::fs::write(work.join("one.xyz"), "1\n\nHe 0 0 0\n").expect("one.xyz");
        let scripts = std::fs::read_dir(&work)
            .expect("workdir entries")
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "ld"))
            .count();
        assert_eq!(scripts, 0, "consumer directory holds a linker script");
        let cc = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
        let lld = format!("-B{}", rust_lld_dir().display());
        // A clang driver does not always hand rust-lld GCC's libstdc++ directory.
        let stdcxx = libstdcxx_search();
        for (name, linker) in [
            ("lld", [lld.as_str(), "-fuse-ld=lld"]),
            ("gnu", ["-fuse-ld=bfd", "-fuse-ld=bfd"]),
        ] {
            let bin = work.join(format!("consumer-{name}"));
            run(
                Command::new(&cc)
                    .current_dir(&work)
                    .args(linker)
                    .arg("-I")
                    .arg(root.join("include"))
                    .args(["consumer.c", "libreadcon_core.a", "-o"])
                    .arg(&bin)
                    .args(stdcxx.as_deref())
                    .args([
                        "-lstdc++",
                        "-lm",
                        "-lpthread",
                        "-ldl",
                        "-lgcc_s",
                        "-lutil",
                        "-lrt",
                    ]),
                &format!("{name} C link of libreadcon_core.a"),
            );
            if name == "lld" {
                let sections = run(Command::new("readelf").arg("-SW").arg(&bin), "readelf");
                let sections = String::from_utf8_lossy(&sections.stdout).into_owned();
                let ctors = sections
                    .lines()
                    .find(|line| line.contains(" .ctors "))
                    .unwrap_or("");
                let size = ctors.split_whitespace().nth(5).unwrap_or("0");
                let size = u64::from_str_radix(size, 16).unwrap_or(0);
                assert!(
                    size > 16,
                    "rust-lld consumer .ctors is {size} bytes: {ctors}"
                );
            }
            let out = run(
                Command::new(&bin).current_dir(&work).arg("one.xyz"),
                &format!("{name} C consumer"),
            );
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "capi ok");
        }
    }
}
