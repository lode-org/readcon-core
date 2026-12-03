//! The shipped C header macros and `CON_SPEC_VERSION` are one value.

use readcon_core::CON_SPEC_VERSION;

fn header_macro(source: &str, name: &str) -> u32 {
    let prefix = format!("#define {name} ");
    let mut found = None;
    for line in source.lines() {
        let Some(rest) = line.trim().strip_prefix(&prefix) else {
            continue;
        };
        let token = rest.split_whitespace().next().unwrap_or(rest);
        let value = token
            .parse::<u32>()
            .unwrap_or_else(|_| panic!("#define {name} is not an integer: {token}"));
        assert!(found.is_none(), "#define {name} is defined more than once");
        found = Some(value);
    }
    found.unwrap_or_else(|| panic!("include/readcon-core.h has no #define {name}"))
}

#[test]
fn shipped_header_spec_macros_match_the_crate_constant() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("include/readcon-core.h");
    let source = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    let con_spec = header_macro(&source, "CON_SPEC_VERSION");
    let rkr = header_macro(&source, "RKR_CON_SPEC_VERSION");
    assert_eq!(con_spec, rkr, "the two header macros disagree");
    assert_eq!(con_spec, CON_SPEC_VERSION);
    #[cfg(feature = "capi")]
    assert_eq!(readcon_core::ffi::RKR_CON_SPEC_VERSION, CON_SPEC_VERSION);
}
