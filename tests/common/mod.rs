// Kanged and expanded from [1]
#[macro_export]
macro_rules! test_case {
    ($fname:expr) => {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("test")
            .join($fname)
    };
}

/// Show a skip reason in a default `cargo test` run.
///
/// libtest captures `eprintln!` and drops that buffer when the test
/// passes. There is no stable way to mark a test ignored after it has
/// started, and a missing tool must still panic when `CI` or
/// `READCON_REQUIRE_TOOLS` is set. `std::io::stderr` is outside that
/// capture, so the line is visible without `--nocapture`.
///
/// Not every integration test calls this. The allow keeps those crates
/// quiet under `-D warnings`.
#[allow(dead_code)]
pub fn report_skip(message: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{message}");
}

// References
// [1]: https://stackoverflow.com/a/74550371/1895378
