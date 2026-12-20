//! A section stored on an atom after the first is part of the written frame.
//!
//! The decision is made from the atoms held at write time. Moving the atom
//! buffer, cloning the frame, clearing the value, or editing disjoint atoms
//! from several threads cannot leave a stale answer behind.

use readcon_core::iterators::ConFrameIterator;
use readcon_core::types::{AtomDatum, ConFrame, ConFrameBuilder};
use readcon_core::writer::{ConFrameWriter, FloatFormat, binding_rewrite_frame};
use readcon_core::{IdentityCheck, reorder_like, subframe};

const VEL: [f64; 3] = [0.5, 0.25, 0.125];

fn hydrogen(n: u64) -> ConFrame {
    let mut builder = ConFrameBuilder::new([10.0, 12.0, 14.0], [90.0, 90.0, 90.0]);
    builder
        .set_metadata_json(&format!(
            r#"{{"units":{{"length":"angstrom","energy":"eV","mass":"amu","time":"{}"}}}}"#,
            readcon_core::units::NATURAL_TIME_UNIT
        ))
        .unwrap();
    for id in 0..n {
        builder.add_atom("H", id as f64, 0.0, 0.0, [false; 3], id, 1.00784);
    }
    builder.build().unwrap()
}

fn write_text(frame: &ConFrame) -> String {
    let mut buffer = Vec::new();
    ConFrameWriter::with_float_format(&mut buffer, FloatFormat::RoundTrip)
        .write_frame(frame)
        .unwrap();
    String::from_utf8(buffer).unwrap()
}

fn read_back(text: &str) -> ConFrame {
    let mut frames = ConFrameIterator::new(text);
    let frame = frames.next().unwrap().unwrap();
    assert!(frames.next().is_none());
    frame
}

fn assert_no_velocity_text(text: &str) {
    assert!(
        !text.contains("Velocities of Component"),
        "wrote a velocity section:\n{text}"
    );
    assert!(
        !text.contains("\"velocities\""),
        "named a velocities section:\n{text}"
    );
}

fn relocate(frame: &mut ConFrame) {
    let before = frame.atom_data.as_ptr();
    let atoms = std::mem::take(&mut frame.atom_data);
    let mut moved = Vec::with_capacity(atoms.capacity() + 64);
    moved.extend(atoms);
    frame.atom_data = moved;
    assert_ne!(
        frame.atom_data.as_ptr(),
        before,
        "the atom block did not move"
    );
}

fn assert_velocity_round_trip(frame: &ConFrame, index: usize) {
    assert_eq!(frame.atom_data[index].velocity(), Some(VEL));
    assert!(frame.has_velocities());
    let clone = frame.clone();
    assert_eq!(clone.atom_data[index].velocity(), Some(VEL));
    assert!(clone.has_velocities());
    for source in [frame, &clone] {
        let back = read_back(&write_text(source));
        assert_eq!(back.atom_data[index].velocity(), Some(VEL));
        assert_eq!(back.atom_data[0].velocity(), Some([0.0, 0.0, 0.0]));
    }
}

fn assert_absent(frame: &ConFrame) {
    assert!(frame.atom_data.iter().all(|atom| atom.velocity().is_none()));
    assert!(!frame.has_velocities());
    let clone = frame.clone();
    assert!(!clone.has_velocities());
    for source in [frame, &clone] {
        let text = write_text(source);
        assert_no_velocity_text(&text);
        let back = read_back(&text);
        assert!(back.atom_data.iter().all(|atom| atom.velocity().is_none()));
    }
}

#[test]
fn a_velocity_past_the_first_scan_group_is_written() {
    for (n, index) in [(20u64, 19usize), (32, 16), (17, 16)] {
        let mut frame = hydrogen(n);
        frame.atom_data[index].set_velocity(Some(VEL));
        assert_velocity_round_trip(&frame, index);
        frame.atom_data[0].set_velocity(Some([1.0, 0.0, 0.0]));
        frame.atom_data[index].set_energy(Some(1.0 / 3.0));
        assert!(frame.has_energies(), "n={n}");
        let back = read_back(&write_text(&frame));
        assert_eq!(
            back.atom_data[index].energy().unwrap().to_bits(),
            (1.0f64 / 3.0).to_bits()
        );
    }
}

#[test]
fn a_velocity_on_the_last_atom_is_written() {
    let mut frame = hydrogen(4);
    frame.atom_data[3].set_velocity(Some(VEL));
    assert_velocity_round_trip(&frame, 3);
}

#[test]
fn clearing_the_first_atom_keeps_a_later_velocity() {
    let mut frame = hydrogen(4);
    frame.atom_data[0].set_velocity(Some([9.0, 9.0, 9.0]));
    frame.atom_data[3].set_velocity(Some(VEL));
    frame.atom_data[0].set_velocity(None);
    assert!(frame.atom_data[0].velocity().is_none());
    assert_velocity_round_trip(&frame, 3);
}

#[test]
fn a_clone_after_reorder_like_keeps_a_later_velocity() {
    let frame = hydrogen(4);
    let reference = subframe(&frame, &[3, 2, 1, 0]).unwrap();
    let mut reordered = reorder_like(&reference, &frame, IdentityCheck::Strict).unwrap();
    assert_eq!(reordered.atom_data[3].atom_id, 0);
    reordered.atom_data[3].set_velocity(Some(VEL));
    assert_velocity_round_trip(&reordered, 3);
}

#[test]
fn a_clone_after_a_full_subframe_keeps_a_later_velocity() {
    let frame = hydrogen(4);
    let mut child = subframe(&frame, &[0, 1, 2, 3]).unwrap();
    child.atom_data[3].set_velocity(Some(VEL));
    assert_velocity_round_trip(&child, 3);
}

#[test]
fn a_clone_after_the_atom_block_moves_keeps_a_later_velocity() {
    let mut frame = hydrogen(4);
    relocate(&mut frame);
    frame.atom_data[3].set_velocity(Some(VEL));
    assert_velocity_round_trip(&frame, 3);

    let before = frame.atom_data.as_ptr();
    frame.atom_data.reserve(frame.atom_data.capacity() + 8192);
    assert_ne!(frame.atom_data.as_ptr(), before, "reserve did not move");
    assert_velocity_round_trip(&frame, 3);
}

#[test]
fn clearing_after_the_atom_block_moves_writes_no_velocity_section() {
    let mut frame = hydrogen(4);
    frame.atom_data[3].set_velocity(Some(VEL));
    relocate(&mut frame);
    frame.atom_data[3].set_velocity(None);
    assert_absent(&frame);
}

#[test]
fn a_plain_atom_replacing_the_only_later_velocity_writes_no_section() {
    let mut frame = hydrogen(4);
    frame.atom_data[3].set_velocity(Some(VEL));
    let mut plain = frame.atom_data[0].clone();
    plain.atom_id = frame.atom_data[3].atom_id;
    frame.atom_data[3] = plain;
    assert_absent(&frame);
}

#[test]
fn a_velocity_atom_assigned_into_a_later_slot_is_written() {
    let mut frame = hydrogen(4);
    let mut donor = frame.atom_data[0].clone();
    donor.atom_id = 2;
    donor.set_velocity(Some(VEL));
    frame.atom_data[2] = donor;
    assert_velocity_round_trip(&frame, 2);
}

#[test]
fn a_binding_rewrite_keeps_a_velocity_set_after_the_block_moves() {
    let mut frame = hydrogen(4);
    relocate(&mut frame);
    frame.atom_data[3].set_velocity(Some(VEL));
    let rewritten = binding_rewrite_frame(&frame).unwrap();
    assert_velocity_round_trip(&rewritten, 3);
    assert_velocity_round_trip(&frame, 3);
}

#[test]
fn a_later_force_does_not_invent_a_velocity_section() {
    let mut frame = hydrogen(4);
    frame.atom_data[3].set_force(Some([1.0, 2.0, 3.0]));
    assert!(frame.has_forces());
    assert!(!frame.has_velocities());
    let text = write_text(&frame);
    assert_no_velocity_text(&text);
    let back = read_back(&text);
    assert_eq!(back.atom_data[3].force(), Some([1.0, 2.0, 3.0]));
    assert!(back.atom_data.iter().all(|atom| atom.velocity().is_none()));
    let clone = frame.clone();
    assert!(clone.has_forces());
    assert!(!clone.has_velocities());
}

#[test]
fn a_later_energy_does_not_invent_a_velocity_section() {
    let mut frame = hydrogen(4);
    let energy = 1.0f64 / 3.0;
    frame.atom_data[2].set_energy(Some(energy));
    assert!(frame.has_energies());
    assert!(!frame.has_velocities());
    let text = write_text(&frame);
    assert_no_velocity_text(&text);
    let back = read_back(&text);
    assert_eq!(
        back.atom_data[2].energy().unwrap().to_bits(),
        energy.to_bits()
    );
    assert_eq!(back.atom_data[0].energy(), Some(0.0));
    assert!(back.atom_data.iter().all(|atom| atom.velocity().is_none()));
}

#[test]
fn every_later_section_round_trips() {
    let mut frame = hydrogen(4);
    for index in [1usize, 2, 3] {
        set_every_section(&mut frame.atom_data[index]);
    }
    let back = read_back(&write_text(&frame));
    for index in [1usize, 2, 3] {
        assert_every_section(&back.atom_data[index]);
    }
    assert_eq!(back.atom_data[0].velocity(), Some([0.0, 0.0, 0.0]));
    assert_eq!(back.atom_data[0].force(), Some([0.0, 0.0, 0.0]));
    assert_eq!(back.atom_data[0].energy(), Some(0.0));
    assert_eq!(
        back.atom_data[0].charge().unwrap().to_bits(),
        0.0f64.to_bits()
    );
    let clone = frame.clone();
    let cloned = read_back(&write_text(&clone));
    assert_every_section(&cloned.atom_data[3]);
}

fn set_every_section(atom: &mut AtomDatum) {
    atom.set_velocity(Some(VEL));
    atom.set_force(Some([1.0, -2.0, 3.5]));
    atom.set_energy(Some(1.0 / 3.0));
    atom.set_charge(Some(-0.0));
    atom.set_spin(Some(0.5));
    atom.set_magmom(Some([0.25, 0.5, 0.75]));
    atom.set_displacement(Some([-1.0, 0.0, 1.0]));
    atom.set_spread(Some([0.1, 0.2, 0.3]));
}

fn assert_every_section(atom: &AtomDatum) {
    assert_eq!(atom.velocity(), Some(VEL));
    assert_eq!(atom.force(), Some([1.0, -2.0, 3.5]));
    assert_eq!(atom.energy().unwrap().to_bits(), (1.0f64 / 3.0).to_bits());
    assert_eq!(atom.charge().unwrap().to_bits(), (-0.0f64).to_bits());
    assert_eq!(atom.spin(), Some(0.5));
    assert_eq!(atom.magmom(), Some([0.25, 0.5, 0.75]));
    assert_eq!(atom.displacement(), Some([-1.0, 0.0, 1.0]));
    assert_eq!(atom.spread(), Some([0.1, 0.2, 0.3]));
}

#[test]
fn a_velocity_column_keeps_a_later_energy() {
    let mut builder = ConFrameBuilder::new([10.0, 12.0, 14.0], [90.0, 90.0, 90.0]);
    builder
        .set_metadata_json(&format!(
            r#"{{"units":{{"length":"angstrom","energy":"eV","mass":"amu","time":"{}"}}}}"#,
            readcon_core::units::NATURAL_TIME_UNIT
        ))
        .unwrap();
    builder
        .add_atom("H", 0.0, 0.0, 0.0, [false; 3], 0, 1.00784)
        .with_velocity(VEL);
    builder
        .add_atom("H", 1.0, 0.0, 0.0, [false; 3], 1, 1.00784)
        .with_velocity([0.0, 0.0, 0.0]);
    let mut frame = builder.build().unwrap();
    let energy = 1.0f64 / 3.0;
    frame.atom_data[1].set_energy(Some(energy));
    assert!(frame.has_velocities());
    assert!(frame.has_energies());
    let back = read_back(&write_text(&frame));
    assert_eq!(back.atom_data[0].velocity(), Some(VEL));
    assert_eq!(
        back.atom_data[1].energy().unwrap().to_bits(),
        energy.to_bits()
    );
    assert_eq!(back.atom_data[0].energy(), Some(0.0));
}

#[test]
fn a_velocity_column_still_round_trips() {
    let mut builder = ConFrameBuilder::new([10.0, 12.0, 14.0], [90.0, 90.0, 90.0]);
    builder
        .set_metadata_json(&format!(
            r#"{{"units":{{"length":"angstrom","energy":"eV","mass":"amu","time":"{}"}}}}"#,
            readcon_core::units::NATURAL_TIME_UNIT
        ))
        .unwrap();
    builder
        .add_atom("H", 0.0, 0.0, 0.0, [false; 3], 0, 1.00784)
        .with_velocity(VEL);
    builder.add_atom("H", 1.0, 0.0, 0.0, [false; 3], 1, 1.00784);
    let frame = builder.build().unwrap();
    assert!(frame.has_velocities());
    let back = read_back(&write_text(&frame));
    assert_eq!(back.atom_data[0].velocity(), Some(VEL));
    assert_eq!(back.atom_data[1].velocity(), Some([0.0, 0.0, 0.0]));
}

#[test]
fn concurrent_edits_of_disjoint_atoms_stay_consistent() {
    let mut frame = hydrogen(8);
    for trial in 0..20 {
        let keep_last = trial % 2 == 0;
        std::thread::scope(|scope| {
            for (index, slot) in frame.atom_data.chunks_mut(1).enumerate() {
                let keep = keep_last && index == 7;
                scope.spawn(move || {
                    for step in 0..200 {
                        if step % 2 == 0 {
                            slot[0].set_velocity(Some(VEL));
                        } else {
                            slot[0].set_velocity(None);
                        }
                    }
                    if keep {
                        slot[0].set_velocity(Some(VEL));
                    } else {
                        slot[0].set_velocity(None);
                    }
                });
            }
        });
        let any = frame.atom_data.iter().any(|atom| atom.velocity().is_some());
        assert_eq!(frame.has_velocities(), any, "trial {trial}");
        if keep_last {
            assert!(any, "trial {trial}");
            let back = read_back(&write_text(&frame));
            assert_eq!(back.atom_data[7].velocity(), Some(VEL));
            assert_eq!(back.atom_data[0].velocity(), Some([0.0, 0.0, 0.0]));
        } else {
            assert!(!any, "trial {trial}");
            assert_no_velocity_text(&write_text(&frame));
        }
    }
}
