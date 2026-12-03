//! A doc that states the library spec major must match `CON_SPEC_VERSION`.
//!
//! Feature gates (`#if RKR_CON_SPEC_VERSION >= 2`) are not current-value claims.

use readcon_core::CON_SPEC_VERSION;
use std::fs;
use std::path::Path;

fn docs(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for dir in ["docs/orgmode", "docs/source"] {
        collect(root, &root.join(dir), &mut found);
    }
    found.sort();
    found
}

fn collect(repo: &Path, dir: &Path, found: &mut Vec<String>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|err| panic!("read {}: {err}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|err| panic!("read {}: {err}", dir.display()));
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|name| name.to_str()) == Some("crates") {
                continue;
            }
            collect(repo, &path, found);
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.ends_with(".org") || name.ends_with(".rst") || name.ends_with(".md") {
            let rel = path
                .strip_prefix(repo)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            found.push(rel);
        }
    }
}

fn leading_digits(text: &str) -> Option<u32> {
    let digits: String = text.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(
            digits
                .parse()
                .unwrap_or_else(|_| panic!("spec major {digits} does not fit u32")),
        )
    }
}

fn stated_assert(line: &str) -> Option<u32> {
    let marker = "assert_eq!(CON_SPEC_VERSION,";
    let rest = line.split_once(marker)?.1.trim_start();
    leading_digits(rest)
}

fn stated_comment(line: &str) -> Option<u32> {
    let rest = line.split_once("CON_SPEC_VERSION)")?.1.trim_start();
    let rest = rest.strip_prefix('#')?.trim_start();
    leading_digits(rest)
}

fn stated_define(line: &str) -> Option<u32> {
    if line.contains("#if") {
        return None;
    }
    let marker = "#define RKR_CON_SPEC_VERSION ";
    let rest = line.split_once(marker)?.1;
    leading_digits(rest)
}

#[test]
fn doc_stated_spec_major_matches_the_crate_constant() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut asserts = 0u32;
    let mut comments = 0u32;
    let mut defines = 0u32;
    for rel in docs(root) {
        let text =
            fs::read_to_string(root.join(&rel)).unwrap_or_else(|err| panic!("read {rel}: {err}"));
        for (index, line) in text.lines().enumerate() {
            let line_no = index + 1;
            for (kind, value) in [
                ("assert_eq!(CON_SPEC_VERSION, N)", stated_assert(line)),
                ("CON_SPEC_VERSION comment", stated_comment(line)),
                ("#define RKR_CON_SPEC_VERSION N", stated_define(line)),
            ] {
                let Some(value) = value else {
                    continue;
                };
                assert_eq!(
                    value, CON_SPEC_VERSION,
                    "{rel}:{line_no} states {kind} as {value}; crate CON_SPEC_VERSION is {CON_SPEC_VERSION}"
                );
                match kind {
                    "assert_eq!(CON_SPEC_VERSION, N)" => asserts += 1,
                    "CON_SPEC_VERSION comment" => comments += 1,
                    "#define RKR_CON_SPEC_VERSION N" => defines += 1,
                    _ => unreachable!(),
                }
            }
        }
    }
    assert!(asserts >= 2, "expected the howto assert_eq examples");
    assert!(
        comments >= 4,
        "expected the Python CON_SPEC_VERSION comments"
    );
    assert!(
        defines >= 2,
        "expected the architecture #define RKR_CON_SPEC_VERSION examples"
    );
}

fn read_repo(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap_or_else(|err| panic!("read {rel}: {err}"))
}

fn toml_description(text: &str) -> String {
    text.lines()
        .find_map(|line| {
            let rest = line.trim().strip_prefix("description = ")?;
            Some(rest.trim_matches('"').to_string())
        })
        .unwrap_or_else(|| panic!("metadata has no description"))
}

/// Package-facing blurbs name the current spec major. A compatibility
/// sentence may still say an older spec.
#[test]
fn package_metadata_names_the_current_spec_major() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let current = format!("CON spec v{CON_SPEC_VERSION}");
    let stale = [
        "CON spec v3",
        "CON spec 3",
        "Spec v3",
        "spec v2-v3",
        "v2-v3",
    ];

    let cargo = toml_description(&read_repo(root, "Cargo.toml"));
    assert!(
        cargo.contains(&current),
        "Cargo.toml description must say {current}"
    );
    for phrase in stale {
        assert!(
            !cargo.contains(phrase),
            "Cargo.toml description still says {phrase}"
        );
    }

    let readme = read_repo(root, "README.md");
    let readme_src = read_repo(root, "readme_src.org");
    assert!(
        readme.contains(&format!("Spec v{CON_SPEC_VERSION}")),
        "README.md must name the current spec major"
    );
    assert!(
        readme.contains(&format!("v2-v{CON_SPEC_VERSION}")),
        "README.md must include the current spec in the metadata range"
    );
    for text in [&readme, &readme_src] {
        for phrase in stale {
            assert!(!text.contains(phrase), "readme still says {phrase}");
        }
    }

    let citation = read_repo(root, "CITATION.cff");
    assert!(
        citation.contains(&format!("implements {current}")),
        "CITATION.cff must say the library implements {current}"
    );
    assert!(
        !citation.contains("implements CON spec v3"),
        "CITATION.cff still says the library implements CON spec v3"
    );
    assert!(!citation.contains("CON spec 3"));

    for rel in [
        "pyproject.toml",
        "pyproject.chemfiles.toml",
        "ase-readcon/pyproject.toml",
    ] {
        let description = toml_description(&read_repo(root, rel));
        for phrase in stale {
            assert!(
                !description.contains(phrase),
                "{rel} description still says {phrase}"
            );
        }
    }
}
