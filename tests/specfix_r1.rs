//! Reader regressions for the spec clauses the mutant triage named.
//!
//! The handoff did not include the mutant generator, so each case is the
//! frame shape that triage describes.

use readcon_core::iterators::ConFrameIterator;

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
    assert_eq!(got[1], "InvalidNumberFormat", "{got:?}");

    let forces = format!("{HEADER_V2}\nPt\nForces of Component 1\n0 0 0 0 0\n");
    let got = frames(&forces);
    assert_eq!(got[0], "ok", "{got:?}");
    assert_eq!(got[1], "InvalidNumberFormat", "{got:?}");

    let short_row = format!("{HEADER_V2}\nPt\nVelocities of Component 1\n0 0 0 0\n");
    let got = frames(&short_row);
    assert_eq!(got[0], "ok", "{got:?}");
    assert_eq!(got[1], "InvalidNumberFormat", "{got:?}");

    let blank_symbol = format!("{HEADER_V2}\n\nVelocities of Component 1\n0.1 0.0 0.0 0 0\n");
    assert_eq!(
        frames(&blank_symbol).join(","),
        "ok-vel:Some([0.1, 0.0, 0.0])",
        "a blank symbol and five-field rows are one velocity frame"
    );
}
