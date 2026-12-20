//! A malformed type table must not abort the process.
//!
//! `rkr_frame_copy_masses` falls back to the per-type masses when the mass
//! column is empty. Type counts that overflow `usize` when added are a
//! validation error, not a panic inside `extern "C"`.

use readcon_core::ffi::{RKRConFrame, RKRStatus, rkr_frame_copy_masses};
use readcon_core::iterators::frames_from_text;
use readcon_core::storage_dtype::FloatArray1;
use readcon_core::types::ConFrame;

const ONE_ATOM: &str = "overflow\n{\"con_spec_version\":2}\n10.0 10.0 10.0\n90.0 90.0 90.0\n\n\n1\n1\n63.546\nCu\nCoordinates of Component 1\n0.0 0.0 0.0 0 0\n";

fn one_atom_frame() -> ConFrame {
    let mut frames = frames_from_text(ONE_ATOM, Some(1)).unwrap();
    assert_eq!(frames.len(), 1);
    frames.remove(0)
}

fn copy_masses(frame: &ConFrame) -> RKRStatus {
    let handle = frame as *const ConFrame as *const RKRConFrame;
    let mut out = [0.0f64; 1];
    unsafe { rkr_frame_copy_masses(handle, out.as_mut_ptr(), out.len()) }
}

#[test]
fn counts_that_overflow_are_a_validation_error() {
    let mut frame = one_atom_frame();
    frame.masses = FloatArray1::from_f64_vec(Vec::new());
    frame.header.natm_types = 2;
    frame.header.natms_per_type = vec![usize::MAX, usize::MAX];
    frame.header.masses_per_type = vec![1.0, 2.0];
    assert_eq!(copy_masses(&frame), RKRStatus::RKR_STATUS_VALIDATION_ERROR);
}

#[test]
fn counts_that_wrap_to_the_atom_count_are_a_validation_error() {
    // usize::MAX + 2 wraps to 1, which is the atom count.
    let mut frame = one_atom_frame();
    frame.masses = FloatArray1::from_f64_vec(Vec::new());
    frame.header.natm_types = 2;
    frame.header.natms_per_type = vec![usize::MAX, 2];
    frame.header.masses_per_type = vec![1.0, 2.0];
    assert_eq!(frame.atom_data.len(), 1);
    assert_eq!(copy_masses(&frame), RKRStatus::RKR_STATUS_VALIDATION_ERROR);
}

#[test]
fn honest_counts_still_fill_the_masses() {
    let mut frame = one_atom_frame();
    frame.masses = FloatArray1::from_f64_vec(Vec::new());
    assert_eq!(copy_masses(&frame), RKRStatus::RKR_STATUS_SUCCESS);
}
