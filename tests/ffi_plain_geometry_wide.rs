//! A wide parallel coordinate read must still report constraints.
//!
//! `rkr_frame_plain_geometry` returns 0 when any atom is fixed or an id is
//! not its index. The wide block read has to say so as well as the
//! one-row loop does, at any worker count.

use readcon_core::compression::write_gzip_members_n;
use readcon_core::ffi::{RKRConFrame, rkr_frame_plain_geometry};
use readcon_core::iterators::{frames_from_text, read_all_frames_phased};
use readcon_core::types::ConFrame;

const ATOMS: usize = 5000;

/// One species, `ATOMS` rows. `edit` may change the flag or id of a row.
fn file(edit: impl Fn(usize) -> (u8, usize)) -> String {
    let mut text = String::from(
        "wide plain geometry\n{\"con_spec_version\":2}\n10.0 10.0 10.0\n90.0 90.0 90.0\n\n\n1\n",
    );
    text.push_str(&format!(
        "{ATOMS}\n63.546\nCu\nCoordinates of Component 1\n"
    ));
    for row in 0..ATOMS {
        let (flag, id) = edit(row);
        let x = (row % 97) as f64 * 0.1;
        text.push_str(&format!(
            "{x:.6} {:.6} {:.6} {flag} {id}\n",
            x + 0.5,
            x + 1.0
        ));
    }
    text
}

fn plain_geometry(text: &str, workers: usize) -> i32 {
    let frames = frames_from_text(text, Some(workers)).unwrap();
    geometry_flag(&frames)
}

fn geometry_flag(frames: &[ConFrame]) -> i32 {
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].atom_data.len(), ATOMS);
    let handle = &frames[0] as *const ConFrame as *const RKRConFrame;
    let mut numbers = [0u64; 4];
    let mut masses = [0.0f64; 4];
    let mut counts = [0u64; 4];
    let mut n_types = 4usize;
    let mut cell = [0.0f64; 3];
    let mut angles = [0.0f64; 3];
    unsafe {
        rkr_frame_plain_geometry(
            handle,
            numbers.as_mut_ptr(),
            masses.as_mut_ptr(),
            counts.as_mut_ptr(),
            &mut n_types,
            cell.as_mut_ptr(),
            angles.as_mut_ptr(),
        )
    }
}

#[test]
fn plain_rows_stay_plain_at_one_and_two_workers() {
    let text = file(|row| (0, row));
    assert_eq!(plain_geometry(&text, 1), 1);
    assert_eq!(plain_geometry(&text, 2), 1);
    assert_eq!(plain_geometry(&text, 4), 1);
}

#[test]
fn a_fixed_atom_is_not_plain_at_any_worker_count() {
    let text = file(|row| (if row == 100 { 1 } else { 0 }, row));
    assert_eq!(plain_geometry(&text, 1), 0);
    assert_eq!(plain_geometry(&text, 2), 0);
    assert_eq!(plain_geometry(&text, 4), 0);
}

#[test]
fn an_id_that_is_not_its_index_is_not_plain_at_any_worker_count() {
    let text = file(|row| (0, if row == 4000 { 4001 } else { row }));
    assert_eq!(plain_geometry(&text, 1), 0);
    assert_eq!(plain_geometry(&text, 2), 0);
    assert_eq!(plain_geometry(&text, 4), 0);
}

#[test]
fn a_fixed_atom_in_the_last_chunk_is_found() {
    let text = file(|row| (if row == ATOMS - 1 { 7 } else { 0 }, row));
    assert_eq!(plain_geometry(&text, 2), 0);
}

fn plain_geometry_from_gzip(text: &str) -> i32 {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.con.gz");
    let members = write_gzip_members_n(&path, text.as_bytes(), 4).unwrap();
    assert!(members > 1);
    let read = read_all_frames_phased(&path, Some(4)).unwrap();
    geometry_flag(&read.frames)
}

#[test]
fn the_indexed_gzip_read_reports_constraints_too() {
    assert_eq!(plain_geometry_from_gzip(&file(|row| (0, row))), 1);
    assert_eq!(
        plain_geometry_from_gzip(&file(|row| (if row == 100 { 1 } else { 0 }, row))),
        0
    );
    assert_eq!(
        plain_geometry_from_gzip(&file(|row| (0, if row == 4000 { 4001 } else { row }))),
        0
    );
}
