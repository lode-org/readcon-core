//! Clearing a velocity or force on a parsed atom.
//!
//! The setter of a parsed atom stores into the frame's column. A clear has
//! to leave the column holding what the atom reports, which is nothing,
//! written as zeros.

use readcon_core::iterators::read_all_frames;
use readcon_core::writer::ConFrameWriter;
use std::path::Path;

fn parsed() -> readcon_core::types::ConFrame {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/test/tiny_cuh2_vel_forces.con");
    read_all_frames(&path).unwrap().remove(0)
}

fn bits(row: [f64; 3]) -> [u64; 3] {
    row.map(f64::to_bits)
}

#[test]
fn clearing_a_velocity_zeroes_its_column_row() {
    let mut frame = parsed();
    let before = frame.velocities.as_f64_row(1);
    assert_ne!(bits(before), [0; 3], "the fixture must carry a velocity");
    frame.atom_data[1].set_velocity(None);
    assert_eq!(frame.atom_data[1].velocity(), None);
    assert_eq!(bits(frame.velocities.as_f64_row(1)), [0; 3]);
    // The neighbours keep their rows.
    assert_ne!(bits(frame.velocities.as_f64_row(0)), [0; 3]);
    assert_ne!(bits(frame.velocities.as_f64_row(2)), [0; 3]);
}

#[test]
fn clearing_a_force_zeroes_its_column_row() {
    let mut frame = parsed();
    let before = frame.forces.as_f64_row(2);
    assert_ne!(bits(before), [0; 3], "the fixture must carry a force");
    frame.atom_data[2].set_force(None);
    assert_eq!(frame.atom_data[2].force(), None);
    assert_eq!(bits(frame.forces.as_f64_row(2)), [0; 3]);
    assert_ne!(bits(frame.forces.as_f64_row(1)), [0; 3]);
}

#[test]
fn a_written_file_agrees_with_the_column_after_a_clear() {
    let mut frame = parsed();
    frame.atom_data[1].set_velocity(None);
    frame.atom_data[2].set_force(None);
    let mut buf = Vec::new();
    ConFrameWriter::new(&mut buf)
        .extend(std::iter::once(&frame))
        .unwrap();
    let text = String::from_utf8(buf).unwrap();
    let again = readcon_core::iterators::frames_from_text(&text, Some(1))
        .unwrap()
        .remove(0);
    for atom in 0..frame.atom_data.len() {
        let column = frame.velocities.as_f64_row(atom);
        assert_eq!(bits(again.velocities.as_f64_row(atom)), bits(column));
        let column = frame.forces.as_f64_row(atom);
        assert_eq!(bits(again.forces.as_f64_row(atom)), bits(column));
    }
}
