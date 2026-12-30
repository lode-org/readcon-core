// Copyright (c) readcon-core developers
//! Build the same consumers that standalone Cargo tests build inline.
mod allocator;
mod python;
mod rlib;
mod tls;

use std::path::PathBuf;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().expect("crate source directory"));
    let stage = PathBuf::from(args.next().expect("fixture staging directory"));
    let names: Vec<String> = args
        .map(|arg| arg.into_string().expect("utf-8 fixture name"))
        .collect();
    assert!(!names.is_empty(), "expected at least one fixture name");
    for name in &names {
        match name.as_str() {
            "python-rlib-dlopen" => python::build(&root, &stage.join(name)),
            "staticlib-system-alloc" => allocator::meson(&root, &stage.join(name)),
            "cmake-static-system-alloc" => allocator::cmake_static(&root, &stage.join(name)),
            "cmake-both-system-alloc" => allocator::cmake_both(&root, &stage.join(name)),
            "tls-cdylib" => tls::build(&root, &stage.join(name)),
            "rlib-system-alloc" => rlib::build(&root, &stage.join(name)),
            other => panic!("unknown consumer fixture: {other}"),
        }
    }
}
