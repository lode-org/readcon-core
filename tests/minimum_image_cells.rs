//! Shortest image with three periodic axes, in cells that are not
//! perpendicular.
//!
//! Rounding each fraction to the nearest integer is only the shortest image
//! where the lattice vectors are perpendicular. A hexagonal cell and the
//! primitive cells of the face-centred and body-centred cubic lattices
//! already have shorter ones.

use readcon_core::correspondence::{CorrespondenceError, IdentityCheck};
use readcon_core::types::ConFrameBuilder;
use readcon_core::{minimum_image_delta, minimum_image_displacements};

type Rows = [[f64; 3]; 3];

const HALF_SQRT_3: f64 = 0.866_025_403_784_438_6;

const HEXAGONAL: Rows = [
    [5.0, 0.0, 0.0],
    [-2.5, 5.0 * HALF_SQRT_3, 0.0],
    [0.0, 0.0, 9.0],
];
const FCC: Rows = [[0.0, 5.4, 5.4], [5.4, 0.0, 5.4], [5.4, 5.4, 0.0]];
const BCC: Rows = [[-4.3, 4.3, 4.3], [4.3, -4.3, 4.3], [4.3, 4.3, -4.3]];
const TRICLINIC: Rows = [[6.0, 0.0, 0.0], [1.7, 7.0, 0.0], [-2.1, 2.9, 8.0]];

fn length(v: [f64; 3]) -> f64 {
    v.iter().map(|x| x * x).sum::<f64>().sqrt()
}

/// `coefficients` times the rows.
fn combine(coefficients: [f64; 3], rows: &Rows) -> [f64; 3] {
    let mut out = [0.0; 3];
    for (coefficient, row) in coefficients.iter().zip(rows) {
        for k in 0..3 {
            out[k] += coefficient * row[k];
        }
    }
    out
}

/// Shortest image within three cells of the rounded one. `rows` are compact,
/// so no shorter image lies outside that window.
fn searched(fraction: [f64; 3], rows: &Rows) -> f64 {
    let start = fraction.map(|x| x - x.round());
    let mut best = f64::INFINITY;
    for i in -3..=3 {
        for j in -3..=3 {
            for k in -3..=3 {
                let image = [
                    start[0] + f64::from(i),
                    start[1] + f64::from(j),
                    start[2] + f64::from(k),
                ];
                best = best.min(length(combine(image, rows)));
            }
        }
    }
    best
}

fn rounded(fraction: [f64; 3], rows: &Rows) -> [f64; 3] {
    combine(fraction.map(|x| x - x.round()), rows)
}

/// Fractions in `[-2, 2)`, the same on every run.
fn fractions(n: usize) -> Vec<[f64; 3]> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1_u64 << 53) as f64 * 4.0 - 2.0
    };
    (0..n).map(|_| [next(), next(), next()]).collect()
}

/// Other rows of the same lattice, slanted by `shear` cells.
fn slanted(rows: &Rows, shear: f64) -> Rows {
    let b = combine([shear, 1.0, 0.0], rows);
    let c = combine([(0.3 * shear).round(), -(0.7 * shear).round(), 1.0], rows);
    [rows[0], b, c]
}

#[test]
fn ordinary_cells_give_the_shortest_image() {
    for (name, rows) in [
        ("hexagonal", HEXAGONAL),
        ("fcc", FCC),
        ("bcc", BCC),
        ("triclinic", TRICLINIC),
    ] {
        let mut rounding_was_longer = 0;
        for fraction in fractions(1000) {
            let delta = combine(fraction, &rows);
            let got = length(minimum_image_delta(rows, [true; 3], delta).unwrap());
            let want = searched(fraction, &rows);
            assert!(
                (got - want).abs() < 1e-9,
                "{name} {delta:?}: {got} vs {want}"
            );
            if length(rounded(fraction, &rows)) > want + 1e-9 {
                rounding_was_longer += 1;
            }
        }
        assert!(rounding_was_longer > 100, "{name}: {rounding_was_longer}");
    }
}

#[test]
fn a_slanted_cell_gives_the_image_of_its_compact_form() {
    for rows in [HEXAGONAL, FCC, BCC, TRICLINIC] {
        for shear in [1.0, 7.0, 40.0, 1e3, 1e5] {
            let mut cell = slanted(&rows, shear);
            // The compact vectors are up to `shear` copies of rows that are
            // rounded themselves, so that much of the last digit is lost
            // in the cell before the call.
            let tolerance = 1e-9 + 1e-15 * shear * length(cell[2]);
            for turn in 0..3 {
                for fraction in fractions(100) {
                    let delta = combine(fraction, &rows);
                    let got = length(minimum_image_delta(cell, [true; 3], delta).unwrap());
                    let want = searched(fraction, &rows);
                    assert!(
                        (got - want).abs() < tolerance,
                        "shear {shear}, turn {turn}, {delta:?}: {got} vs {want}"
                    );
                }
                cell.rotate_left(1);
            }
        }
    }
}

#[test]
fn the_image_differs_from_the_delta_by_lattice_vectors() {
    let cell = slanted(&TRICLINIC, 7.0);
    let delta = combine([1.3, -0.6, 0.4], &TRICLINIC);
    let image = minimum_image_delta(cell, [true; 3], delta).unwrap();
    let step = [
        delta[0] - image[0],
        delta[1] - image[1],
        delta[2] - image[2],
    ];
    // TRICLINIC is lower triangular, so its coefficients follow in turn.
    let k = step[2] / TRICLINIC[2][2];
    let j = (step[1] - k * TRICLINIC[2][1]) / TRICLINIC[1][1];
    let i = (step[0] - j * TRICLINIC[1][0] - k * TRICLINIC[2][0]) / TRICLINIC[0][0];
    for coefficient in [i, j, k] {
        assert!((coefficient - coefficient.round()).abs() < 1e-9, "{step:?}");
    }
}

#[test]
fn perpendicular_rows_keep_the_rounded_image() {
    let upright = [[10.0, 0.0, 0.0], [0.0, 12.0, 0.0], [0.0, 0.0, 14.0]];
    let turned = [[3.0, 4.0, 0.0], [-8.0, 6.0, 0.0], [0.0, 0.0, 7.0]];
    let long = [[3.0, 0.0, 0.0], [0.0, 3.0, 0.0], [0.0, 0.0, 600.0]];
    for rows in [upright, turned, long] {
        for fraction in fractions(200) {
            let got = minimum_image_delta(rows, [true; 3], combine(fraction, &rows)).unwrap();
            let want = rounded(fraction, &rows);
            for k in 0..3 {
                assert!((got[k] - want[k]).abs() < 1e-9, "{got:?} vs {want:?}");
            }
        }
    }
    // Half a cell goes away from zero before the subtraction.
    let half = minimum_image_delta(upright, [true; 3], [5.0, -6.0, 7.0]).unwrap();
    assert!(
        length([half[0] + 5.0, half[1] - 6.0, half[2] + 7.0]) < 1e-12,
        "{half:?}"
    );
}

#[test]
fn images_of_one_length_keep_the_rounded_one() {
    // The centre of a triangle of lattice points is as far from each.
    let centre = combine([2.0 / 3.0, 1.0 / 3.0, 0.0], &HEXAGONAL);
    let want = combine([-1.0 / 3.0, 1.0 / 3.0, 0.0], &HEXAGONAL);
    for sign in [1.0, -1.0] {
        let got = minimum_image_delta(HEXAGONAL, [true; 3], centre.map(|x| sign * x)).unwrap();
        for k in 0..3 {
            assert!((got[k] - sign * want[k]).abs() < 1e-12, "{got:?}");
        }
    }
}

#[test]
fn a_flat_slanted_cell_is_rejected() {
    let flat = [[5.0, 0.0, 0.0], [35.0, 0.0, 0.0], [1.0, 2.0, 3.0]];
    let err = minimum_image_delta(flat, [true; 3], [1.0, 0.0, 0.0]).unwrap_err();
    assert!(matches!(err, CorrespondenceError::SingularCell { .. }));
}

#[test]
fn frames_in_a_hexagonal_cell_get_the_shorter_image() {
    let frame = |position: [f64; 3]| {
        let mut builder = ConFrameBuilder::new([5.0, 5.0, 9.0], [90.0, 90.0, 120.0]);
        let [x, y, z] = position;
        builder.add_atom("Cu", x, y, z, [false; 3], 1, 63.546);
        builder.build().expect("frame")
    };
    let reference = frame([1.841, 2.095, 8.839]);
    let other = frame([-1.486, 4.083, 8.867]);
    let disp = minimum_image_displacements(&reference, &other, IdentityCheck::Strict).unwrap();
    let got = length(disp[0]);
    assert!((got - 2.484).abs() < 1e-3, "{got}; rounding gives 3.876");
}
