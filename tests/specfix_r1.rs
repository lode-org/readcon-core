//! Regressions for legacy velocity blanks, unknown sections, validate
//! mode, and version fields.
//!
//! With no `sections` key, a blank is the next frame unless
//! the velocity block is complete. A blank symbol line can
//! still complete that block.
//! Major 3 minor 1 reports unknown section `stress` as `UnknownSection`
//! on line 2.
//! In `validate` mode, an angle outside (0, 180) is reported before a
//! later count error.
//! A negative `con_spec_version` integer is `UnsupportedVersion`. A
//! non-integer stays `InvalidMetadataJson`.
//! A `con_spec_minor` of 2^64 is `InvalidMetadataJson`.
//! A version 2 units object with the wrong dimension or an unknown unit
//! is `InvalidUnits` on line 2, with or without another key.
//! A non-finite number under `bonds` is `InvalidMetadataJson`.

use readcon_core::iterators::{ConFrameIterator, frames_from_text_located};

fn class_of(text: &str) -> String {
    match ConFrameIterator::new(text).next() {
        Some(Err(err)) => err.class_name().to_string(),
        Some(Ok(_)) => "ok".into(),
        None => "empty".into(),
    }
}

fn frames(text: &str) -> Vec<String> {
    ConFrameIterator::new(text)
        .map(|item| match item {
            Ok(frame) => {
                if frame.has_velocities() {
                    format!("ok-vel:{:?}", frame.atom_data[0].velocity())
                } else {
                    "ok".into()
                }
            }
            Err(err) => err.class_name().to_string(),
        })
        .collect()
}

const HEADER_V2: &str = "\
gen
{\"con_spec_version\":2}
10.0 10.0 10.0
90.0 90.0 90.0


1
1
1.0
H
Coordinates of Component 1
0.0 0.0 0.0 0 0
";

/// Sections paragraph, CON-section.21, CON-section.23.
/// With no `sections` key, a blank opens a velocity block only when that
/// block is complete. A blank symbol is legal when `validate` is not true.
#[test]
fn legacy_blank_is_the_next_frame_unless_the_velocity_block_is_complete() {
    let incomplete = format!("{HEADER_V2}\nPt\nVelocities of Component 01\n0 0 0 0 0\n");
    let got = frames(&incomplete);
    assert_eq!(
        got[0], "ok",
        "the coordinate frame has no velocity block: {got:?}"
    );
    assert_eq!(got[1], "IncompleteFrame", "{got:?}");

    let forces = format!("{HEADER_V2}\nPt\nForces of Component 1\n0 0 0 0 0\n");
    let got = frames(&forces);
    assert_eq!(got[0], "ok", "{got:?}");
    assert_eq!(got[1], "IncompleteFrame", "{got:?}");

    let short_row = format!("{HEADER_V2}\nPt\nVelocities of Component 1\n0 0 0 0\n");
    let got = frames(&short_row);
    assert_eq!(got[0], "ok", "{got:?}");
    assert_eq!(got[1], "IncompleteFrame", "{got:?}");

    let blank_symbol = format!("{HEADER_V2}\n\nVelocities of Component 1\n0.1 0.0 0.0 0 0\n");
    assert_eq!(
        frames(&blank_symbol).join(","),
        "ok-vel:Some([0.1, 0.0, 0.0])",
        "a blank symbol and five-field rows are one velocity frame"
    );
}

/// CON-section.7, CON-section.8. Major 3 implements minor 1, so minor 1
/// with `stress` and `section_arity` is UnknownSection on line 2, ahead of
/// a later body error.
#[test]
fn major_3_minor_1_stress_is_unknown_section() {
    let text = "\
PRE
{\"con_spec_version\":3,\"con_spec_minor\":1,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"},\"sections\":[\"stress\"],\"section_arity\":{\"stress\":6}}
10 10 10
90 90 90

1
1
1.0
H
Coordinates of Component 1
0 0 0
";
    let mut iter = ConFrameIterator::new(text);
    let err = iter.next().unwrap().unwrap_err();
    assert_eq!(err.class_name(), "UnknownSection");
    assert_eq!(iter.error_line(&err), 2);
}

/// CON-validate.4, CON-error.4. The angle check is the angles line, before
/// a count token that is not an unsigned integer.
#[test]
fn validate_mode_reports_the_angle_before_the_count_line() {
    let text = "\
PRE
{\"con_spec_version\":3,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"},\"sections\":[],\"validate\":true}
10.0 10.0 10.0
90.0 90.0 0

1
x
1.0
H
Coordinates of Component 1
0 0 0 0 0
";
    let mut iter = ConFrameIterator::new(text);
    let err = iter.next().unwrap().unwrap_err();
    assert_eq!(err.class_name(), "ValidationError");
    assert_eq!(iter.error_line(&err), 4);
}

/// CON-line2.6, CON-line2.4. A negative integer major is UnsupportedVersion.
/// A non-integer stays InvalidMetadataJson.
#[test]
fn negative_con_spec_version_is_unsupported_version() {
    let only = "\
PRE
{\"con_spec_version\":-2}
10 10 10
90 90 90

1
1
1.0
H
Coordinates of Component 1
0 0 0 0 0
";
    assert_eq!(class_of(only), "UnsupportedVersion");

    let with_arity = "\
PRE
{\"con_spec_version\":-3,\"section_arity\":{\"forces\":1}}
10 10 10
90 90 90

1
1
1.0
H
Coordinates of Component 1
0 0 0 0 0
";
    assert_eq!(class_of(with_arity), "UnsupportedVersion");

    let fraction = "\
PRE
{\"con_spec_version\":-1.5}
10 10 10
90 90 90

0

";
    assert_eq!(class_of(fraction), "InvalidMetadataJson");
}

/// CON-line2.22. `con_spec_minor` 2^64 does not fit in an unsigned 64-bit
/// integer, so the frame is InvalidMetadataJson.
#[test]
fn con_spec_minor_two_to_the_64_is_invalid_metadata() {
    let text = "\
PRE
{\"con_spec_version\":3,\"con_spec_minor\":18446744073709551616,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"}}
10.0 10.0 10.0
90.0 90.0 0

1
1
1.0
H
Coordinates of Component 1
0 0 0 0 0
";
    let mut iter = ConFrameIterator::new(text);
    let err = iter.next().unwrap().unwrap_err();
    assert_eq!(err.class_name(), "InvalidMetadataJson");
    assert_eq!(iter.error_line(&err), 2);
}

/// `1e20` is an exponent, not a decimal integer above an unsigned
/// 64-bit value, so a missing version stays `MissingSpecVersion`.
#[test]
fn exponent_minor_without_a_version_is_missing_spec_version() {
    assert_eq!(
        class_of("user\n{\"con_spec_minor\":1e20}\n10 10 10\n"),
        "MissingSpecVersion"
    );
}

/// CON-error.6, CON-line2.22, CON-line2.3. Seed 1 case 2729.
/// `con_spec_minor` does not fit in an unsigned 64-bit integer, and
/// the object omits `con_spec_version`. The integer check is
/// `InvalidMetadataJson` on line 2, before `MissingSpecVersion`.
#[test]
fn oversized_minor_precedes_a_missing_version() {
    let text = "\
gen
{\"con_spsion\":3,\"con_spec_minor\":18446744073709551616,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"}}
10.0 10H0 10.0
90.0 90.0 90.0


1
2
1.0
H
Coordinates of Component 1
0Coordinates of Component 10 0.0 0.0 0 0
1.0 1.0 1.0 0 1
";
    let err = frames_from_text_located(text, Some(1)).unwrap_err();
    assert_eq!(err.error.class_name(), "InvalidMetadataJson");
    assert_eq!(err.line, 2);
    assert_eq!(err.frame_index, 0);
    assert!(
        err.error
            .to_string()
            .contains("fits in an unsigned 64-bit integer"),
        "{err:?}"
    );
}

/// CON-error.6, CON-line2.19, CON-units.1. Seed 1 case 5.
/// `lattice_vectors` holds `1e999`, and the units key is `units180`.
/// The reserved non-finite number is `InvalidMetadataJson` on line 2,
/// before `InvalidUnits`.
#[test]
fn non_finite_lattice_precedes_invalid_units() {
    let text = "\
gen
{\"con_spec_version\":3,\"con_spec_minor\":1,\"units180\":{\"length\":\"angstrom\",\"energy\":\"eV\"},\"lattice_vectors\":[[10,0,0],[0,10,0],[0,0,1e999]]}
10.0 10.0 10.0
90.0 90.0 90.0


1
2
1.0
H
Coordinates of Component 1
0.0 0
Pt
Velocities of Component 1
0 0 0 0 0
0 0.0 0 0
1.0 1.0 1.0 0 1
";
    let err = frames_from_text_located(text, Some(1)).unwrap_err();
    assert_eq!(err.error.class_name(), "InvalidMetadataJson");
    assert_eq!(err.line, 2);
    assert_eq!(err.frame_index, 0);
    assert!(
        err.error.to_string().contains("number out of range"),
        "{err:?}"
    );
}

/// Class and line of the first error for a frame whose line 2 is `l2`.
fn line2_verdict(l2: &str) -> String {
    let text = format!(
        "gen\n{l2}\n10.0 10.0 10.0\n90.0 90.0 90.0\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n0.0 0.0 0.0 0 0\n"
    );
    match frames_from_text_located(&text, Some(1)) {
        Ok(_) => "ok".into(),
        Err(err) => format!("{}@{}", err.error.class_name(), err.line),
    }
}

/// CON-error.6, CON-line2.2. Malformed JSON is `InvalidMetadataJson` on
/// line 2, with no version and beside a mistyped units key.
#[test]
fn malformed_json_precedes_a_missing_version_and_bad_units() {
    for body in [
        "\"a\":[1",
        "\"a\":1} x",
        "\"a\":1,}",
        "\"a\":NaN}",
        "\"a\":+1}",
    ] {
        for head in ["", "\"con_spec_version\":4,\"unitz\":{},"] {
            let l2 = format!("{{{head}{body}");
            assert_eq!(line2_verdict(&l2), "InvalidMetadataJson@2", "{l2}");
        }
    }
}

/// CON-error.6, CON-line2.22. `con_spec_version` and `con_spec_patch`
/// above an unsigned 64-bit value are `InvalidMetadataJson` on line 2,
/// before `MissingSpecVersion` and before `InvalidUnits`.
#[test]
fn oversized_patch_and_version_precede_a_missing_version_and_bad_units() {
    let big = "18446744073709551616";
    for l2 in [
        format!("{{\"con_spec_patch\":{big}}}"),
        format!("{{\"con_spec_version\":4,\"unitz\":{{}},\"con_spec_patch\":{big}}}"),
        format!("{{\"con_spec_version\":4,\"unitz\":{{}},\"con_spec_minor\":{big}}}"),
        format!(
            "{{\"con_spec_version\":3,\"units\":{{\"length\":\"eV\",\"energy\":\"eV\"}},\"con_spec_patch\":{big}}}"
        ),
        format!("{{\"unitz\":{{}},\"con_spec_version\":{big}}}"),
    ] {
        assert_eq!(line2_verdict(&l2), "InvalidMetadataJson@2", "{l2}");
    }
}

/// CON-error.6. A negative token, an exponent, and a trailing `.0` on a
/// version field are not the oversized integer. With no version the
/// frame is `MissingSpecVersion`. With a version and a mistyped units key
/// it is `InvalidUnits`.
#[test]
fn version_field_exclusions_keep_the_later_classes() {
    for field in ["con_spec_minor", "con_spec_patch"] {
        for token in [
            "-1",
            "-18446744073709551616",
            "1e20",
            "1.0",
            "18446744073709551616.0",
        ] {
            let bare = format!("{{\"{field}\":{token}}}");
            assert_eq!(line2_verdict(&bare), "MissingSpecVersion@2", "{bare}");
            let units = format!("{{\"con_spec_version\":4,\"unitz\":{{}},\"{field}\":{token}}}");
            assert_eq!(line2_verdict(&units), "InvalidUnits@2", "{units}");
        }
    }
}

/// CON-error.6, CON-line2.19. A reserved number that is not a finite
/// binary64 is `InvalidMetadataJson` on line 2, before
/// `MissingSpecVersion` and before a wrong-dimension unit. The same
/// number under an unreserved key leaves the later class.
#[test]
fn non_finite_reserved_number_precedes_a_missing_version() {
    for l2 in [
        "{\"energy\":1e999}",
        "{\"con_spec_minor\":1e999}",
        "{\"lattice_vectors\":[[1e999,0,0],[0,10,0],[0,0,10]]}",
        "{\"con_spec_version\":4,\"units\":{\"length\":\"eV\",\"energy\":\"eV\"},\"timestep\":-1e999}",
    ] {
        assert_eq!(line2_verdict(l2), "InvalidMetadataJson@2", "{l2}");
    }
    assert_eq!(line2_verdict("{\"foo\":1e999}"), "MissingSpecVersion@2");
}

/// The same metadata with one extra unreserved key.
fn with_unreserved_note(shape: &str) -> String {
    assert!(
        shape.ends_with('}'),
        "line 2 object must end with a brace: {shape}"
    );
    let mut extra = shape.to_string();
    extra.pop();
    extra.push_str(r#","note":1}"#);
    extra
}

/// CON-units.7, CON-units.16. Version 2 may carry `units`. A wrong
/// dimension or an unknown spelling is `InvalidUnits` on line 2, and that
/// verdict matches the same units plus an unreserved key. A matching
/// dimension stays accepted.
#[test]
fn version_two_unit_dimensions_match_with_or_without_an_extra_key() {
    let cases = [
        (
            r#"{"con_spec_version":2,"units":{"length":"eV","energy":"eV"}}"#,
            "InvalidUnits@2",
        ),
        (
            r#"{"units":{"length":"eV","energy":"eV"},"con_spec_version":2}"#,
            "InvalidUnits@2",
        ),
        (
            r#"{"con_spec_version":2,"con_spec_minor":0,"units":{"length":"eV","energy":"eV"}}"#,
            "InvalidUnits@2",
        ),
        (
            r#"{"con_spec_minor":18446744073709551615,"con_spec_version":2,"units":{"energy":"angstrom","length":"eV"}}"#,
            "InvalidUnits@2",
        ),
        (
            r#"{"con_spec_version": 2, "units": {"length": "eV", "energy": "eV"}}"#,
            "InvalidUnits@2",
        ),
        (
            r#"{"con_spec_version":2,"units":{"length":"eV"}}"#,
            "InvalidUnits@2",
        ),
        (
            r#"{"con_spec_version":2,"units":{"length":"angstrom","energy":"angstrom"}}"#,
            "InvalidUnits@2",
        ),
        (
            r#"{"con_spec_version":2,"units":{"length":"furlong"}}"#,
            "InvalidUnits@2",
        ),
        (
            r#"{"con_spec_version":2,"units":{"energy":""}}"#,
            "InvalidUnits@2",
        ),
        (
            r#"{"con_spec_version":2,"units":{"length":"angstrom","energy":"eV"}}"#,
            "ok",
        ),
        (
            r#"{"con_spec_version":2,"con_spec_minor":1,"units":{"length":"A","energy":"ev"}}"#,
            "ok",
        ),
    ];
    let mut mismatches = Vec::new();
    for (shape, expect) in cases {
        let extra = with_unreserved_note(shape);
        let plain = line2_verdict(shape);
        let with_key = line2_verdict(&extra);
        if plain != with_key || plain != expect {
            mismatches.push(format!(
                "shape {shape}\n  plain {plain}\n  extra {with_key}\n  expect {expect}"
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// CON-line2.19. Bond indices are integers. A JSON number under `bonds`
/// that is not a finite binary64 is `InvalidMetadataJson` on line 2,
/// including before a missing version. A finite index stays accepted.
/// `potential` is an object and a number inside it is not that class.
#[test]
fn non_finite_bond_index_is_invalid_metadata() {
    let rejected = [
        r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"},"bonds":[[0,1e999]]}"#,
        r#"{"con_spec_version":2,"bonds":[[0,1e999]]}"#,
        r#"{"bonds":[[0,1e999]]}"#,
        r#"{"con_spec_version":2,"bonds":[{"i":0,"j":1e999}]}"#,
        r#"{"con_spec_version":2,"bonds":[{"i":0,"j":1,"order":1e999}]}"#,
        r#"{"con_spec_version":3,"units":{"length":"angstrom","energy":"eV"},"bonds":[[1e999,0]]}"#,
    ];
    let mut mismatches = Vec::new();
    for shape in rejected {
        let got = line2_verdict(shape);
        if got != "InvalidMetadataJson@2" {
            mismatches.push(format!(
                "shape {shape}\n  got {got}\n  expect InvalidMetadataJson@2"
            ));
        }
    }
    let accepted = [
        r#"{"con_spec_version":2,"bonds":[[0,1]]}"#,
        r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"},"bonds":[{"i":0,"j":1,"order":2}]}"#,
        r#"{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"},"potential":{"k":1e999}}"#,
        r#"{"foo":1e999}"#,
    ];
    let accepted_expect = ["ok", "ok", "ok", "MissingSpecVersion@2"];
    for (shape, expect) in accepted.iter().zip(accepted_expect) {
        let got = line2_verdict(shape);
        if got != expect {
            mismatches.push(format!("shape {shape}\n  got {got}\n  expect {expect}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
