// Copyright (c) readcon-core developers
//! Build the same consumers that standalone Cargo tests build inline.
mod allocator;
mod python;

use std::path::PathBuf;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().expect("crate source directory"));
    let stage = PathBuf::from(args.next().expect("fixture staging directory"));
    python::build(&root, &stage.join("python-rlib-dlopen"));
    allocator::meson(&root, &stage.join("staticlib-system-alloc"));
    allocator::cmake_static(&root, &stage.join("cmake-static-system-alloc"));
    allocator::cmake_both(&root, &stage.join("cmake-both-system-alloc"));
}
