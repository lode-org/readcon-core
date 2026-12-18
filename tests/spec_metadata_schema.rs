//! The published metadata schema (schema/con-metadata.schema.json) accepts
//! every metadata line the reference writer emits and rejects the invalid
//! shapes the spec calls out.
mod common;
use readcon_core::iterators::ConFrameIterator;
use readcon_core::writer::ConFrameWriter;
use std::fs;
use std::path::Path;

fn schema_validator() -> jsonschema::Validator {
    let schema_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("schema")
        .join("con-metadata.schema.json");
    let schema_text = fs::read_to_string(schema_path).expect("schema file readable");
    let schema: serde_json::Value =
        serde_json::from_str(&schema_text).expect("schema is valid JSON");
    jsonschema::validator_for(&schema).expect("schema compiles as draft 2020-12")
}

fn assert_valid(validator: &jsonschema::Validator, doc: &str) {
    let instance: serde_json::Value = serde_json::from_str(doc).expect("instance parses");
    assert!(
        validator.is_valid(&instance),
        "expected schema acceptance for {doc}"
    );
}

fn assert_invalid(validator: &jsonschema::Validator, doc: &str) {
    let instance: serde_json::Value = serde_json::from_str(doc).expect("instance parses");
    assert!(
        !validator.is_valid(&instance),
        "expected schema rejection for {doc}"
    );
}

#[test]
fn spec_examples_validate() {
    let v = schema_validator();
    // Minimal v2 (spec: Version 2+ files)
    assert_valid(&v, r#"{"con_spec_version":2}"#);
    // Declared sections + validation mode (spec: Section declaration)
    assert_valid(
        &v,
        r#"{"con_spec_version":2,"sections":["velocities","forces"],"validate":true}"#,
    );
    // Frame topology (spec: bonds)
    assert_valid(
        &v,
        r#"{"con_spec_version":2,"bonds":[[0,1],[0,2],{"i":1,"j":2,"order":1}]}"#,
    );
    // v3 with required units and recommended keys (spec: Examples)
    assert_valid(
        &v,
        r#"{"con_spec_version":3,"generator":"eOn 3.1","units":{"length":"angstrom","energy":"eV"},"frame_index":7,"energy":-42.5,"pbc":[true,true,false]}"#,
    );
    // storage_dtypes with hosted element types (spec: Storage dtypes)
    assert_valid(
        &v,
        r#"{"con_spec_version":3,"units":{"length":"angstrom","energy":"eV"},"storage_dtypes":{"positions":"float32","atom_ids":"uint64"}}"#,
    );
    // Unknown keys are permitted and preserved
    assert_valid(
        &v,
        r#"{"con_spec_version":2,"x_custom":{"anything":[1,2]}}"#,
    );
}

#[test]
fn spec_violations_rejected() {
    let v = schema_validator();
    // v3 requires units with length and energy
    assert_invalid(&v, r#"{"con_spec_version":3}"#);
    assert_invalid(
        &v,
        r#"{"con_spec_version":3,"units":{"length":"angstrom"}}"#,
    );
    // The schema does not name the majors a reader supports. That is
    // CON-line2.6. Major 4 still requires units.length and units.energy.
    assert_valid(&v, r#"{"con_spec_version":1}"#);
    assert_invalid(&v, r#"{"con_spec_version":4}"#);
    assert_valid(
        &v,
        r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"}}"#,
    );
    // pbc must have exactly three booleans
    assert_invalid(&v, r#"{"con_spec_version":2,"pbc":[true,true]}"#);
    // Dtypes without a host are rejected in storage_dtypes
    assert_invalid(
        &v,
        r#"{"con_spec_version":3,"units":{"length":"angstrom","energy":"eV"},"storage_dtypes":{"positions":"bfloat16"}}"#,
    );
    // bonds entries are pairs or {i, j} objects
    assert_invalid(&v, r#"{"con_spec_version":2,"bonds":[[0]]}"#);
}

/// `bonds` order is an integer. Endpoints are the signed
/// 64-bit bounds. A fraction is not an integer.
#[test]
fn bond_order_schema_endpoints_are_informative() {
    let v = schema_validator();
    assert_valid(
        &v,
        r#"{"con_spec_version":2,"bonds":[{"i":0,"j":1,"order":1}]}"#,
    );
    assert_valid(
        &v,
        r#"{"con_spec_version":2,"bonds":[{"i":0,"j":1,"order":-1}]}"#,
    );
    assert_valid(
        &v,
        r#"{"con_spec_version":2,"bonds":[{"i":0,"j":1,"order":9223372036854775807}]}"#,
    );
    assert_valid(
        &v,
        r#"{"con_spec_version":2,"bonds":[{"i":0,"j":1,"order":-9223372036854775808}]}"#,
    );
    assert_invalid(
        &v,
        r#"{"con_spec_version":2,"bonds":[{"i":0,"j":1,"order":1.5}]}"#,
    );
    assert_invalid(
        &v,
        r#"{"con_spec_version":2,"bonds":[{"i":0,"j":1,"order":9223372036854775808}]}"#,
    );
}

/// `CON-line2.15`, `CON-line2.22`. `con_spec_patch` is an integer
/// from 0 through 2^64-1. A negative, a fraction, and a string are not.
#[test]
fn con_spec_patch_is_an_unsigned_64_bit_integer() {
    let v = schema_validator();
    assert_valid(&v, r#"{"con_spec_version":2}"#);
    assert_valid(
        &v,
        r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"},"con_spec_patch":0}"#,
    );
    assert_valid(
        &v,
        r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"},"con_spec_patch":18446744073709551615}"#,
    );
    assert_invalid(&v, r#"{"con_spec_version":2,"con_spec_patch":-1}"#);
    assert_invalid(&v, r#"{"con_spec_version":2,"con_spec_patch":1.5}"#);
    assert_invalid(&v, r#"{"con_spec_version":2,"con_spec_patch":"0"}"#);
}

#[test]
fn reference_writer_output_validates() {
    let v = schema_validator();
    for name in [
        "tiny_cuh2.con",
        "tiny_cuh2.convel",
        "tiny_cuh2_forces.con",
        "tiny_multi_cuh2.con",
    ] {
        let fdat = fs::read_to_string(test_case!(name)).expect("test file readable");
        let frames: Vec<_> = ConFrameIterator::new(&fdat)
            .map(|r| r.expect("test file parses"))
            .collect();
        assert!(!frames.is_empty());

        let mut buffer: Vec<u8> = Vec::new();
        {
            let mut writer = ConFrameWriter::new(&mut buffer);
            writer.extend(frames.iter()).expect("write to buffer");
        }
        let written = String::from_utf8(buffer).expect("writer output is UTF-8");

        // Every frame's line 2 the writer emits must satisfy the schema.
        let mut validated = 0;
        for frame in ConFrameIterator::new(&written).map(|r| r.expect("roundtrip parses")) {
            let line = frame.header.prebox_header.metadata_line();
            if line.trim_start().starts_with('{') {
                assert_valid(&v, line);
                validated += 1;
            }
        }
        assert!(
            validated > 0,
            "{name}: writer emitted no JSON metadata line"
        );
    }
}

#[test]
fn writer_line2_canonicalizes_unit_aliases() {
    use readcon_core::types::ConFrameBuilder;
    let mut b = ConFrameBuilder::new([10.0; 3], [90.0; 3]);
    b.add_atom("H", 0.0, 0.0, 0.0, [false; 3], 0, 1.0);
    let mut fr = b.build().unwrap();
    fr.header.spec_version = 3;
    fr.header.set_units(serde_json::json!({
        "length": "A",
        "energy": "ev",
        "time": "femtosecond"
    }));
    let mut buf = Vec::new();
    {
        let mut w = ConFrameWriter::new(&mut buf);
        w.write_frame(&fr).unwrap();
    }
    let s = String::from_utf8(buf).unwrap();
    let line2 = s.lines().nth(1).expect("line 2");
    assert!(line2.starts_with('{'), "{line2}");
    let meta: serde_json::Value = serde_json::from_str(line2).unwrap();
    assert_eq!(meta["units"]["length"], "angstrom");
    assert_eq!(meta["units"]["energy"], "eV");
    assert_eq!(meta["units"]["time"], "fs");
    assert!(
        !line2.contains("\"A\""),
        "alias must not remain on line 2: {line2}"
    );
}

/// `CON-line2.24`. An integer one below the signed 64-bit minimum
/// is still schema-valid. The strict check rejects it.
#[test]
fn bond_order_just_below_i64_min_is_schema_valid_and_strict_rejected() {
    let v = schema_validator();
    let order = "-9223372036854775809";
    assert_valid(
        &v,
        &format!(r#"{{"con_spec_version":2,"bonds":[{{"i":0,"j":1,"order":{order}}}]}}"#),
    );
    let text = format!(
        "\
gen
{{\"con_spec_version\":2,\"sections\":[],\"validate\":true,\"bonds\":[{{\"i\":0,\"j\":0,\"order\":{order}}}]}}
10.0 10.0 10.0
90.0 90.0 90.0


1
1
1.0
H
Coordinates of Component 1
0.0 0.0 0.0 0 0
"
    );
    let err = ConFrameIterator::new(&text)
        .next()
        .expect("a frame result")
        .expect_err("strict check rejects the order");
    assert_eq!(err.class_name(), "InvalidMetadataJson");
    assert_eq!(err.line(), 2);
    let msg = err.to_string();
    assert!(msg.contains("order must be an integer"), "{msg}");
}
