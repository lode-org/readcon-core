//! CON 4.0.0: units.time, the cell window, and persistent ids.

use readcon_core::error::ParseError;
use readcon_core::iterators::ConFrameIterator;
use readcon_core::types::ConFrameBuilder;
use readcon_core::units::{NATURAL_TIME_UNIT, velocity_file_time_unit};

fn text(meta: &str, angles: &str, body: &str) -> String {
    format!("t\n{meta}\n10 10 10\n{angles}\n0 0\n0 0 0\n{body}")
}

fn atoms() -> &'static str {
    "1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 1\n"
}

fn with_velocity(meta: &str) -> String {
    text(
        meta,
        "90 90 90",
        &format!("{}\nH\nVelocities of Component 1\n0.1 0 0 0 1\n", atoms()),
    )
}

fn parse(body: &str) -> Result<Vec<readcon_core::types::ConFrame>, ParseError> {
    ConFrameIterator::new(body).collect()
}

fn class_of(body: &str) -> String {
    parse(body).unwrap_err().class_name().to_string()
}

/// CON-status.3, CON-status.4, CON-status.5, CON-status.6, CON-line2.15, CON-line2.16, CON-line2.17.
/// The identity is major.minor.patch. A missing patch means patch 0, and a
/// patch that is not an integer is InvalidMetadataJson. A minor does not
/// change the meaning of units.time: major 3 keeps the old meaning at every minor.
#[test]
fn patch_identity_and_major3_time() {
    let units = r#""units":{"length":"angstrom","energy":"eV","mass":"amu"}"#;
    let ok = parse(&text(
        &format!(r#"{{"con_spec_version":4,"con_spec_minor":0,{units},"sections":[]}}"#),
        "90 90 90",
        atoms(),
    ))
    .unwrap();
    assert!(ok[0].header.metadata.get("con_spec_patch").is_none());
    assert_eq!(
        class_of(&text(
            &format!(r#"{{"con_spec_version":4,{units},"sections":[],"con_spec_patch":"0"}}"#),
            "90 90 90",
            atoms(),
        )),
        "InvalidMetadataJson"
    );
    let header = r#"{"con_spec_version":3,"con_spec_minor":1,"units":{"length":"angstrom","energy":"eV","mass":"amu","time":"fs"},"sections":["velocities"]}"#;
    let frames = parse(&with_velocity(header)).unwrap();
    let map = serde_json::Value::Object(frames[0].header.metadata.to_map().into_iter().collect());
    assert_eq!(
        velocity_file_time_unit(
            frames[0].header.spec_version,
            map.as_object().unwrap(),
            None
        )
        .unwrap(),
        NATURAL_TIME_UNIT
    );
    let bare = r#"{"con_spec_version":3,"units":{"length":"angstrom","energy":"eV","mass":"amu"},"sections":["velocities"]}"#;
    assert!(parse(&with_velocity(bare)).is_ok());
}

/// CON-status.1. A reader of major 4 accepts every patch below
/// [`readcon_core::CON_SPEC_PATCH`]. Each earlier stamp stays valid.
#[test]
fn reader_accepts_every_earlier_con_spec_patch() {
    let units = r#""units":{"length":"angstrom","energy":"eV"},"sections":[]"#;
    for patch in 0..readcon_core::CON_SPEC_PATCH {
        let meta = format!(
            r#"{{"con_spec_version":4,"con_spec_minor":0,"con_spec_patch":{patch},{units}}}"#
        );
        let frames = parse(&text(&meta, "90 90 90", atoms())).unwrap_or_else(|err| {
            panic!("patch {patch} rejected: {err}");
        });
        assert_eq!(frames.len(), 1, "patch {patch}");
        assert_eq!(
            frames[0]
                .header
                .metadata
                .get("con_spec_patch")
                .and_then(|value| value.as_u64()),
            Some(u64::from(patch)),
            "patch {patch}"
        );
    }
}

#[test]
fn major3_keeps_exact_legacy_aliases() {
    let legacy = r#"{"con_spec_version":3,"units":{"length":"Angstrom","energy":"Ha","mass":"AMU"},"sections":[]}"#;
    let frames = parse(&text(legacy, "90 90 90", atoms())).unwrap();
    let mut out = Vec::new();
    readcon_core::writer::ConFrameWriter::new(&mut out)
        .write_frame(&frames[0])
        .unwrap();
    let written = String::from_utf8(out).unwrap();
    assert!(written.contains(r#""length":"angstrom""#), "{written}");
    assert!(written.contains(r#""energy":"hartree""#), "{written}");
    assert!(parse(&written).is_ok(), "{written}");

    let legacy_vel = r#"{"con_spec_version":3,"units":{"length":"Angstrom","energy":"Ha","time":"fs"},"sections":["velocities"]}"#;
    let vel_frames = parse(&with_velocity(legacy_vel)).unwrap();
    let rewritten = readcon_core::writer::binding_rewrite_frame(&vel_frames[0]).unwrap();
    let mut vel_out = Vec::new();
    readcon_core::writer::ConFrameWriter::new(&mut vel_out)
        .write_frame(&rewritten)
        .unwrap();
    let vel_written = String::from_utf8(vel_out).unwrap();
    assert!(
        vel_written.contains(r#""con_spec_version":4"#),
        "{vel_written}"
    );
    assert!(
        vel_written.contains(r#""energy":"hartree""#),
        "{vel_written}"
    );
    assert!(parse(&vel_written).is_ok(), "{vel_written}");

    let canon = readcon_core::units::canonicalize_units_metadata(&serde_json::json!({
        "length": "Angstrom",
        "energy": "Ha",
        "mass": "AMU"
    }))
    .unwrap();
    assert_eq!(canon["length"], "angstrom");
    assert_eq!(canon["energy"], "hartree");
    assert_eq!(canon["mass"], "amu");

    for (energy, expected, canonical) in [("MeV", 1.0e6, "MeV"), ("mev", 1.0e-3, "meV")] {
        let line = format!(
            r#"{{"con_spec_version":3,"units":{{"length":"angstrom","energy":"{energy}"}}}}"#
        );
        let frames = parse(&text(&line, "90 90 90", atoms())).unwrap();
        let read = frames[0].conversion_factor_to("energy", "eV").unwrap();
        assert!((read - expected).abs() < 1e-9, "{energy}: {read}");
        let mut out = Vec::new();
        readcon_core::writer::ConFrameWriter::new(&mut out)
            .write_frame(&frames[0])
            .unwrap();
        let written = String::from_utf8(out).unwrap();
        assert!(
            written.contains(&format!(r#""energy":"{canonical}""#)),
            "{written}"
        );
        let back = parse(&written).unwrap();
        assert_eq!(
            back[0].conversion_factor_to("energy", "eV").unwrap(),
            read,
            "{written}"
        );
    }

    let metadata = serde_json::Map::new();
    assert_eq!(
        velocity_file_time_unit(3, &metadata, Some("not-a-time-unit")).unwrap(),
        NATURAL_TIME_UNIT
    );
}

/// CON-line2.22.
/// `con_spec_minor`, `con_spec_patch`, and `con_spec_version` reject an
/// integer literal above u64. `schema_version` is not a reserved version
/// field, so that integer parses. 2^64-1 still fits. Threads 1 and 4 use
/// that same check.
#[test]
fn con_line2_22_minor_above_u64_is_metadata() {
    let units = r#""units":{"length":"angstrom","energy":"eV","mass":"amu"},"sections":[]"#;
    let reject = |meta: &str| {
        let err = parse(&text(meta, "90 90 90", atoms())).unwrap_err();
        assert_eq!(err.class_name(), "InvalidMetadataJson", "{meta}: {err}");
        assert_eq!(err.line(), 2, "{meta}");
        assert!(
            err.to_string()
                .contains("fits in an unsigned 64-bit integer"),
            "{meta}: {err}"
        );
    };
    reject(r#"{"con_spec_version":2,"con_spec_minor":18446744073709551616}"#);
    reject(&format!(
        r#"{{"con_spec_version":4,"con_spec_minor":1000000000000000000000000000000000000007,{units}}}"#
    ));
    reject(&format!(
        r#"{{"con_spec_version":4,"con_spec_patch":18446744073709551616,{units}}}"#
    ));
    reject(r#"{"con_spec_version":18446744073709551616}"#);
    let schema_over = parse(&text(
        &format!(r#"{{"con_spec_version":4,{units},"schema_version":18446744073709551616}}"#),
        "90 90 90",
        atoms(),
    ))
    .unwrap();
    assert!(
        schema_over[0]
            .header
            .metadata
            .get("schema_version")
            .is_some()
    );
    let ok = parse(&text(
        &format!(r#"{{"con_spec_version":4,"con_spec_minor":18446744073709551615,{units}}}"#),
        "90 90 90",
        atoms(),
    ))
    .unwrap();
    assert_eq!(ok[0].header.con_spec_minor_saturating(), u64::MAX);

    let dir = tempfile::tempdir().unwrap();
    let over = text(
        r#"{"con_spec_version":2,"con_spec_minor":18446744073709551616}"#,
        "90 90 90",
        atoms(),
    );
    let over_path = dir.path().join("over.con");
    std::fs::write(&over_path, &over).unwrap();
    let max = text(
        &format!(r#"{{"con_spec_version":4,"con_spec_minor":18446744073709551615,{units}}}"#),
        "90 90 90",
        atoms(),
    );
    let max_path = dir.path().join("max.con");
    std::fs::write(&max_path, &max).unwrap();
    let huge = text(
        &format!(
            r#"{{"con_spec_version":4,"con_spec_patch":1000000000000000000000000000000000000007,{units}}}"#
        ),
        "90 90 90",
        atoms(),
    );
    let huge_path = dir.path().join("huge.con");
    std::fs::write(&huge_path, &huge).unwrap();
    for threads in [1usize, 4] {
        let err = readcon_core::iterators::read_all_frames_with_threads(&over_path, Some(threads))
            .unwrap_err();
        let located = err
            .downcast_ref::<readcon_core::error::LocatedParseError>()
            .expect("located");
        assert_eq!(located.error.class_name(), "InvalidMetadataJson");
        assert_eq!(located.line, 2, "threads {threads}");
        let err = readcon_core::iterators::read_all_frames_with_threads(&huge_path, Some(threads))
            .unwrap_err();
        let located = err
            .downcast_ref::<readcon_core::error::LocatedParseError>()
            .expect("located");
        assert_eq!(located.line, 2, "threads {threads}");
        let frames =
            readcon_core::iterators::read_all_frames_with_threads(&max_path, Some(threads))
                .unwrap();
        assert_eq!(frames[0].header.con_spec_minor_saturating(), u64::MAX);
    }
}

/// CON-line2.15, CON-line2.22.
/// A negative patch is InvalidMetadataJson. `schema_version` -1 parses,
/// as it did before the u64 ceiling. Threads 1 and 4 use that same split.
#[test]
fn negative_patch_is_rejected_and_schema_version_minus_one_parses() {
    let units = r#""units":{"length":"angstrom","energy":"eV","mass":"amu"},"sections":[]"#;
    let sentence =
        "con_spec_patch must be a JSON integer >= 0 that fits in an unsigned 64-bit integer";
    let patch = format!(r#"{{"con_spec_version":4,{units},"con_spec_patch":-1}}"#);
    let err = parse(&text(&patch, "90 90 90", atoms())).unwrap_err();
    assert_eq!(err.class_name(), "InvalidMetadataJson");
    assert_eq!(err.line(), 2);
    assert!(err.to_string().contains(sentence), "{err}");
    let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
    let built = builder.set_metadata_json(&patch).unwrap_err();
    assert!(built.to_string().contains(sentence), "{built}");

    let schema = format!(r#"{{"con_spec_version":4,{units},"schema_version":-1}}"#);
    let frames = parse(&text(&schema, "90 90 90", atoms())).unwrap();
    assert_eq!(
        frames[0]
            .header
            .metadata
            .get("schema_version")
            .and_then(|value| value.as_i64()),
        Some(-1)
    );
    let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
    builder.set_metadata_json(&schema).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let patch_path = dir.path().join("patch.con");
    std::fs::write(&patch_path, text(&patch, "90 90 90", atoms())).unwrap();
    let schema_path = dir.path().join("schema.con");
    std::fs::write(&schema_path, text(&schema, "90 90 90", atoms())).unwrap();
    for threads in [1usize, 4] {
        let err = readcon_core::iterators::read_all_frames_with_threads(&patch_path, Some(threads))
            .unwrap_err();
        let located = err
            .downcast_ref::<readcon_core::error::LocatedParseError>()
            .expect("located");
        assert_eq!(located.error.class_name(), "InvalidMetadataJson");
        assert_eq!(located.line, 2, "threads {threads}");
        assert!(located.error.to_string().contains(sentence));
        let frames =
            readcon_core::iterators::read_all_frames_with_threads(&schema_path, Some(threads))
                .unwrap();
        assert_eq!(
            frames[0]
                .header
                .metadata
                .get("schema_version")
                .and_then(|value| value.as_i64()),
            Some(-1),
            "threads {threads}"
        );
    }
}

/// CON-line2.22 bounds a reserved version field from above, and only
/// when the token is an integer literal. `schema_version` -1 parsed
/// before the ceiling and still does. This fails while a negative
/// integer on every `*_version` key is treated as past that ceiling.
#[test]
fn schema_version_minus_one_is_accepted() {
    let units = r#""units":{"length":"angstrom","energy":"eV","mass":"amu"},"sections":[]"#;
    let schema = format!(r#"{{"con_spec_version":4,{units},"schema_version":-1}}"#);
    let frames = parse(&text(&schema, "90 90 90", atoms())).unwrap();
    assert_eq!(
        frames[0]
            .header
            .metadata
            .get("schema_version")
            .and_then(|value| value.as_i64()),
        Some(-1)
    );
    let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
    builder
        .add_atom("H", 0.0, 0.0, 0.0, [false; 3], 1, 1.0)
        .set_metadata_json(&schema)
        .unwrap();
    let built = builder.build().unwrap();
    assert_eq!(
        built
            .header
            .metadata
            .get("schema_version")
            .and_then(|value| value.as_i64()),
        Some(-1)
    );
}

/// CON-file.2.
/// U+FEFF at the start of a later frame is a byte-order mark.
#[test]
fn bom_on_a_later_frame_is_rejected() {
    let one = text(r#"{"con_spec_version":2}"#, "90 90 90", atoms());
    let two = format!("\u{feff}{one}");
    let body = format!("{one}{two}");
    assert_eq!(class_of(&body), "ValidationError");
}

/// CON-units.3, CON-units.8, CON-units.9, CON-units.10, CON-units.11, CON-units.12.
/// Major 4 reads units.time and rejects velocities that omit it. The builder
/// writes the natural time unit for in-memory velocities.
#[test]
fn major4_time_is_authoritative() {
    let fs = r#"{"con_spec_version":4,"con_spec_minor":0,"con_spec_patch":0,"units":{"length":"angstrom","energy":"eV","mass":"amu","time":"fs"},"sections":["velocities"]}"#;
    let frames = parse(&with_velocity(fs)).unwrap();
    let map = serde_json::Value::Object(frames[0].header.metadata.to_map().into_iter().collect());
    assert_eq!(
        velocity_file_time_unit(4, map.as_object().unwrap(), None).unwrap(),
        "fs"
    );
    let missing = r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV","mass":"amu"},"sections":["velocities"]}"#;
    assert_eq!(class_of(&with_velocity(missing)), "InvalidUnits");

    let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
    builder
        .add_atom("H", 0.0, 0.0, 0.0, [false; 3], 1, 1.0)
        .with_velocity([0.1, 0.0, 0.0]);
    let built = builder.build().unwrap();
    assert_eq!(built.header.spec_version, 4);
    assert_eq!(
        built
            .header
            .metadata
            .get("con_spec_patch")
            .and_then(|v| v.as_u64()),
        Some(u64::from(readcon_core::CON_SPEC_PATCH))
    );
    assert_eq!(
        built
            .header
            .metadata
            .get("units")
            .and_then(|u| u.get("time"))
            .and_then(|v| v.as_str()),
        Some(NATURAL_TIME_UNIT)
    );
}

/// CON-cell.7. A radicand inside -1e-12 is accepted. The next angle is not.
#[test]
fn cell_window_boundary() {
    let meta = r#"{"con_spec_version":4,"con_spec_minor":0,"units":{"length":"angstrom","energy":"eV"},"sections":[]}"#;
    assert!(parse(&text(meta, "60 60 120.00000000003307", atoms())).is_ok());
    assert_eq!(
        class_of(&text(meta, "60 60 120.00000000003308", atoms())),
        "ValidationError"
    );
}

/// CON-id.10, CON-id.11, CON-id.12. A true ids_persistent links the id set.
/// Absent on every frame, ids are not linked. A non-boolean is InvalidMetadataJson.
#[test]
fn persistent_ids() {
    let on = r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"},"sections":[],"ids_persistent":true}"#;
    let off = r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"},"sections":[]}"#;
    let one = |meta: &str, id: u64| {
        text(
            meta,
            "90 90 90",
            &format!("1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 {id}\n"),
        )
    };
    assert_eq!(parse(&(one(on, 7) + &one(on, 7))).unwrap().len(), 2);
    assert_eq!(class_of(&(one(on, 7) + &one(on, 8))), "ValidationError");
    assert_eq!(parse(&(one(off, 7) + &one(off, 8))).unwrap().len(), 2);
    let bad = r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"},"sections":[],"ids_persistent":1}"#;
    assert_eq!(class_of(&one(bad, 7)), "InvalidMetadataJson");
}

/// CON-line2.21. `schema_version` `1e309` is an unreserved number that
/// is not a finite binary64. The frame parses. The pre-parse scan used
/// to reject it as a version field above u64. The builder still reports
/// the JSON number error, as it did before that scan.
#[test]
fn schema_version_1e309_does_not_reject_the_frame() {
    let units = r#""units":{"length":"angstrom","energy":"eV","mass":"amu"},"sections":[]"#;
    let schema = format!(r#"{{"con_spec_version":4,{units},"schema_version":1e309}}"#);
    let frames = parse(&text(&schema, "90 90 90", atoms())).unwrap();
    assert_eq!(
        frames[0]
            .header
            .metadata
            .get("schema_version")
            .and_then(|value| value.as_str()),
        Some("1e309")
    );
    let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
    let err = builder.set_metadata_json(&schema).unwrap_err();
    assert!(err.to_string().contains("number out of range"), "{err}");
}

/// Unreserved keys keep the value they had before the u64 ceiling.
///
/// The ceiling matches `con_spec_version`, `con_spec_minor`, and
/// `con_spec_patch` by exact name. `schema_version`, `abi_version`,
/// and `generator_version` are not those names. `-0`, `-0.0`, `-0e0`,
/// `-1e-400`, and `-1` parse on the reader and the builder. `1e309`
/// parses on the reader and is the JSON `number out of range` error on
/// the builder. The reader keeps the metadata text it was given.
#[test]
fn unreserved_version_keys_match_base() {
    let units = r#""units":{"length":"angstrom","energy":"eV","mass":"amu"},"sections":[]"#;
    let keys = ["schema_version", "abi_version", "generator_version"];
    let tokens = ["-0", "-0.0", "-0e0", "-1e-400", "-1", "1e309"];
    for key in keys {
        for token in tokens {
            let meta = format!(r#"{{"con_spec_version":4,{units},"{key}":{token}}}"#);
            let label = format!("{key} {token}");
            let frames = parse(&text(&meta, "90 90 90", atoms())).expect(&label);
            assert_eq!(
                frames[0].header.prebox_header.metadata_line(),
                meta,
                "{label}"
            );
            let got = frames[0].header.metadata.get(key).expect(&label);
            if token == "1e309" {
                assert_eq!(got.as_str(), Some(token), "{label}");
                let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
                let err = builder.set_metadata_json(&meta).expect_err(&label);
                let serde_err = serde_json::from_str::<serde_json::Value>(&meta)
                    .expect_err(&label)
                    .to_string();
                assert!(
                    err.to_string().contains(&serde_err),
                    "{label}: {err} vs {serde_err}"
                );
                continue;
            }
            let expected: serde_json::Value = serde_json::from_str(&meta).expect(&label);
            let expect = &expected[key];
            assert_eq!(got, expect, "{label}");
            if matches!(token, "-0" | "-0.0" | "-0e0" | "-1e-400") {
                assert_eq!(
                    got.as_f64().unwrap().to_bits(),
                    (-0.0f64).to_bits(),
                    "{label}"
                );
            } else {
                assert_eq!(got.as_i64(), Some(-1), "{label}");
            }

            let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
            builder
                .add_atom("H", 0.0, 0.0, 0.0, [false; 3], 1, 1.0)
                .set_metadata_json(&meta)
                .expect(&label);
            let built = builder.build().expect(&label);
            let built_val = built.header.metadata.get(key).expect(&label);
            assert_eq!(built_val, expect, "{label} builder");
            if matches!(token, "-0" | "-0.0" | "-0e0" | "-1e-400") {
                assert_eq!(
                    built_val.as_f64().unwrap().to_bits(),
                    (-0.0f64).to_bits(),
                    "{label} builder"
                );
            }
            let mut buf = Vec::new();
            readcon_core::writer::ConFrameWriter::new(&mut buf)
                .write_frame(&built)
                .expect(&label);
            let written = String::from_utf8(buf).unwrap();
            let reread = parse(&written).expect(&label);
            assert_eq!(
                reread[0].header.prebox_header.metadata_line(),
                written.lines().nth(1).unwrap(),
                "{label}"
            );
            let again = reread[0].header.metadata.get(key).expect(&label);
            if matches!(token, "-0" | "-0.0" | "-0e0" | "-1e-400") {
                assert_eq!(
                    again.as_f64().unwrap().to_bits(),
                    (-0.0f64).to_bits(),
                    "{label} reread"
                );
            } else {
                assert_eq!(again.as_i64(), Some(-1), "{label} reread");
            }
        }
    }
}

/// CON-line2.2, CON-line2.21. Only a JSON number that overflows binary64 is
/// relaxed under an unreserved key. A token outside the JSON number grammar
/// is malformed JSON.
#[test]
fn con_line2_21_relaxes_overflow_not_malformed_numbers() {
    let units = r#""units":{"length":"angstrom","energy":"eV"}"#;
    let line = |value: &str| format!(r#"{{"con_spec_version":4,{units},"x":{value}}}"#);
    for value in ["1e999", "-1e999", "[1e999]"] {
        assert!(
            parse(&text(&line(value), "90 90 90", atoms())).is_ok(),
            "{value}"
        );
    }
    for value in [
        "1.2.3", "-", "1e", "1e+", "2-3", "1.5e3e4", "--1", "1.", "[1.2.3]",
    ] {
        assert_eq!(
            class_of(&text(&line(value), "90 90 90", atoms())),
            "InvalidMetadataJson",
            "{value}"
        );
    }
    let nested_unreserved =
        format!(r#"{{"con_spec_version":4,{units},"extra":{{"energy":1e999}}}}"#);
    assert!(
        parse(&text(&nested_unreserved, "90 90 90", atoms())).is_ok(),
        "{nested_unreserved}"
    );
    for bad in [
        format!(r#"{{"con_spec_version":4,{units},"\u0074ime":1e999}}"#),
        format!(r#"{{"con_spec_version":4,{units},"section_arity":{{"widgets":1e999}}}}"#),
        r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV","time":"fs","time":"ps"}}"#.to_string(),
        r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV","mass":"amu","mass":"u"}}"#.to_string(),
        r#"{"con_spec_version":2,"units":{},"units":{}}"#.to_string(),
        r#"{"units":{}"con_spec_version":2}"#.to_string(),
    ] {
        assert_eq!(
            class_of(&text(&bad, "90 90 90", atoms())),
            "InvalidMetadataJson",
            "{bad}"
        );
    }
}

/// CON-line2.5. The builder writes only a major this reader reads back, so a
/// requested major above the current one is UnsupportedVersion at build.
#[test]
fn builder_refuses_a_major_it_cannot_read_back() {
    for major in [0, 1, 2, 3, 4] {
        let mut builder = ConFrameBuilder::new([10.0; 3], [90.0; 3]);
        builder.spec_version(major);
        builder.add_atom("H", 0.0, 0.0, 0.0, [false; 3], 1, 1.0);
        assert!(builder.build().is_ok(), "{major}");
    }
    for major in [5, 99] {
        let mut builder = ConFrameBuilder::new([10.0; 3], [90.0; 3]);
        builder.spec_version(major);
        builder.add_atom("H", 0.0, 0.0, 0.0, [false; 3], 1, 1.0);
        let err = builder.build().unwrap_err();
        assert_eq!(err.class_name(), "UnsupportedVersion", "{major}");
    }
}
